//! Signed inbound GitHub content-sync webhook handler (`T12.13`).
//!
//! Route: `POST /api/v1/webhooks/github-content-sync`
//!
//! Security invariants (strictly fail-closed):
//! - Disabled (`403 Forbidden`) unless `STOKE_GIT_WEBHOOK_SECRET` is configured and non-empty,
//!   and `git.enabled` is `true`.
//! - IPv6 `/64` rate-limited (`60/min`) via `request.ip_network()`.
//! - Bounded raw payload body (`1 MiB` max via route `LimitBody`/`LimitUploads` AND direct
//!   `axum::body::to_bytes`) read with zero JSON/multipart parsing BEFORE HMAC verification.
//! - Constant-time HMAC-SHA256 verification of GitHub's `X-Hub-Signature-256` (`sha256=<hex>`)
//!   header over the raw request body (`401` if missing, `403` if invalid).
//! - Replay protection via `X-GitHub-Delivery` deduplication in `laravel::cache` (24h TTL) and
//!   live remote branch-tip verification (`resolve_remote_branch_tip` + `filter_absent_remote_paths`)
//!   so delayed/replayed older push events can never overwrite newer content or delete re-added files.
//! - Fetches and writes ONLY allowlisted flat files (`content/`, `blueprints/`, `fieldsets/`,
//!   `blocks/`, `templates/`, `config/`, optional local media prefix) via symlink-rejecting
//!   `validate_allowlisted_path_with_media` + `SafePath` + atomic writes serialized under
//!   `AppState::webhook_sync_lock`, recording echo suppression, reloading `ContentStore`, and
//!   invalidating HTML/media caches.

use hmac::{Hmac, KeyInit as _, Mac as _};
use laravel::axum::body::to_bytes;
use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use laravel::rate_limit::{self, Limit};
use laravel::time::ToSpan as _;
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use stoke_git::{
    fetch_changed_allowlisted_files_from_github, filter_absent_remote_paths,
    resolve_remote_branch_tip,
};
use subtle::ConstantTimeEq as _;

use crate::http::handlers::cp::entries::json_no_store;
use crate::services::git_automation::GitAutomationService;
use crate::state::AppState;

/// Environment variable configuring the shared HMAC-SHA256 webhook secret for GitHub push sync.
pub const ENV_GIT_WEBHOOK_SECRET: &str = "STOKE_GIT_WEBHOOK_SECRET";

/// Environment variable enabling optional boot-time GitHub content refresh on `stoke serve`.
pub const ENV_GIT_SYNC_ON_BOOT: &str = "STOKE_GIT_SYNC_ON_BOOT";

/// Maximum inbound GitHub webhook JSON body accepted (1 MiB).
const MAX_GITHUB_WEBHOOK_BODY_BYTES: usize = 1024 * 1024;

/// Maximum inbound webhook deliveries per `/64` network per minute.
const WEBHOOK_SYNC_RATE_LIMIT_RPM: u32 = 60;

/// Cache key prefix for deduplicating verified `X-GitHub-Delivery` UUIDs (24h replay window).
const WEBHOOK_DELIVERY_DEDUP_PREFIX: &str = "stoke:git:webhook_delivery:";

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Deserialize)]
struct GitHubPushWebhookPayload {
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    repository: Option<GitHubWebhookRepository>,
    #[serde(default)]
    commits: Vec<GitHubWebhookCommit>,
}

#[derive(Debug, Deserialize)]
struct GitHubWebhookRepository {
    #[serde(default)]
    full_name: String,
}

#[derive(Debug, Deserialize)]
struct GitHubWebhookCommit {
    #[serde(default)]
    added: Vec<String>,
    #[serde(default)]
    modified: Vec<String>,
    #[serde(default)]
    removed: Vec<String>,
}

/// Verifies GitHub's `X-Hub-Signature-256: sha256=<64-hex>` header against `body` in constant time.
/// Fails closed if `secret` is empty or whitespace-only.
#[must_use]
pub fn verify_github_webhook_signature(secret: &str, body: &[u8], signature_header: &str) -> bool {
    if secret.trim().is_empty() {
        return false;
    }
    let Some(hex_sig) = signature_header.trim().strip_prefix("sha256=") else {
        return false;
    };
    let Ok(provided) = hex::decode(hex_sig.trim()) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    let expected = mac.finalize().into_bytes();
    bool::from(expected.as_slice().ct_eq(provided.as_slice()))
}

fn is_valid_delivery_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// `POST /api/v1/webhooks/github-content-sync`
pub async fn github_content_sync(
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    request: Request,
) -> laravel::Result<Response> {
    // 1. IPv6 `/64` rate limit before any signature or payload work.
    let network = request.ip_network();
    let rl_key = format!("webhook:github_content_sync:{network}");
    match rate_limit::attempt(&rl_key, Limit::per(WEBHOOK_SYNC_RATE_LIMIT_RPM, 1.minutes())).await {
        Ok(Ok(_)) => {}
        Ok(Err(too_many)) => {
            return Ok(json_no_store(
                StatusCode::TOO_MANY_REQUESTS,
                json!({
                    "ok": false,
                    "error": "too_many_requests",
                    "retryAfterSeconds": too_many.retry_after().as_secs().max(1),
                }),
            ));
        }
        Err(_) => {
            return Ok(json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "ok": false,
                    "error": "rate_limit_error",
                }),
            ));
        }
    }

    // 2. Fail closed unless `STOKE_GIT_WEBHOOK_SECRET` was resolved at boot and `git.enabled` is true.
    let Some(secret) = state.git_webhook_secret().map(str::to_owned) else {
        return Ok(json_no_store(
            StatusCode::FORBIDDEN,
            json!({
                "ok": false,
                "error": "webhook_disabled",
                "message": "GitHub content-sync webhook is disabled (STOKE_GIT_WEBHOOK_SECRET is not set).",
            }),
        ));
    };

    let live_cfg = state.content_store.config();
    if !live_cfg.git.enabled {
        return Ok(json_no_store(
            StatusCode::FORBIDDEN,
            json!({
                "ok": false,
                "error": "git_disabled",
                "message": "Git integration is disabled in config/stoke.yaml.",
            }),
        ));
    }

    // 3. Require `X-Hub-Signature-256` header (`401` if missing) before touching the body.
    let Some(sig_header) = request
        .headers()
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
    else {
        return Ok(json_no_store(
            StatusCode::UNAUTHORIZED,
            json!({
                "ok": false,
                "error": "missing_signature",
                "message": "Missing X-Hub-Signature-256 header.",
            }),
        ));
    };

    let event_name = request
        .headers()
        .get("x-github-event")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "push".to_owned());

    let delivery_id = request
        .headers()
        .get("x-github-delivery")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| is_valid_delivery_id(s));

    // 4. Read raw body bytes strictly capped at 1 MiB WITHOUT calling `request.load_input()`
    //    (preventing unauthenticated multipart disk streaming or JSON parsing before HMAC auth).
    let raw_body = match to_bytes(
        request.into_http().into_body(),
        MAX_GITHUB_WEBHOOK_BODY_BYTES,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(_) => {
            return Ok(json_no_store(
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({
                    "ok": false,
                    "error": "payload_too_large",
                    "message": "Webhook payload exceeds 1 MiB safety limit.",
                }),
            ));
        }
    };

    if !verify_github_webhook_signature(&secret, &raw_body, &sig_header) {
        return Ok(json_no_store(
            StatusCode::FORBIDDEN,
            json!({
                "ok": false,
                "error": "invalid_signature",
                "message": "Invalid X-Hub-Signature-256 signature.",
            }),
        ));
    }

    // 5. Deduplicate verified `X-GitHub-Delivery` UUIDs to prevent replay attacks.
    if let Some(ref delivery) = delivery_id {
        let dedup_key = format!("{WEBHOOK_DELIVERY_DEDUP_PREFIX}{delivery}");
        if let Ok(false) = laravel::cache::add(&dedup_key, &true, 24.hours()).await {
            return Ok(json_no_store(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "ignored": true,
                    "reason": "duplicate_delivery",
                    "deliveryId": delivery,
                }),
            ));
        }
    }

    if event_name == "ping" {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "event": "ping",
            }),
        ));
    }

    if event_name != "push" {
        return Ok(json_no_store(
            StatusCode::ACCEPTED,
            json!({
                "ok": true,
                "ignored": true,
                "reason": "unsupported_event",
                "event": event_name,
            }),
        ));
    }

    let payload: GitHubPushWebhookPayload = match serde_json::from_slice(&raw_body) {
        Ok(p) => p,
        Err(err) => {
            return Ok(json_no_store(
                StatusCode::BAD_REQUEST,
                json!({
                    "ok": false,
                    "error": "invalid_json",
                    "message": format!("Invalid GitHub push payload: {err}"),
                }),
            ));
        }
    };

    let git_cfg = live_cfg.git.clone();
    let expected_ref = format!("refs/heads/{}", git_cfg.branch.trim());
    if payload.git_ref.trim() != expected_ref {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "ignored": true,
                "reason": "branch_mismatch",
                "expectedRef": expected_ref,
                "receivedRef": payload.git_ref,
            }),
        ));
    }

    if let Some(expected_repo) = git_cfg
        .repository
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let incoming_repo = payload
            .repository
            .as_ref()
            .map(|r| r.full_name.trim())
            .filter(|s| !s.is_empty());
        if !incoming_repo.is_some_and(|r| r.eq_ignore_ascii_case(expected_repo)) {
            return Ok(json_no_store(
                StatusCode::FORBIDDEN,
                json!({
                    "ok": false,
                    "error": "repository_mismatch",
                    "message": "Webhook repository does not match configured git.repository.",
                }),
            ));
        }
    }

    // Collect changed/removed paths in chronological commit order so add->delete or delete->add
    // within a multi-commit push resolves to the final state.
    let mut final_upsert: Vec<String> = Vec::new();
    let mut final_delete: Vec<String> = Vec::new();
    let mut state_by_path: std::collections::BTreeMap<String, bool> =
        std::collections::BTreeMap::new();
    for commit in &payload.commits {
        for p in commit.added.iter().chain(commit.modified.iter()) {
            state_by_path.insert(p.clone(), true);
        }
        for p in &commit.removed {
            state_by_path.insert(p.clone(), false);
        }
    }
    for (path, is_upsert) in state_by_path {
        if is_upsert {
            final_upsert.push(path);
        } else {
            final_delete.push(path);
        }
    }

    // Serialize disk writes + ContentStore reloads so concurrent webhook deliveries and boot sync
    // never interleave writes or leave torn workspace state.
    let _sync_guard = state.webhook_sync_lock().lock().await;

    let allowed_media_prefix = state.git_service.allowed_media_prefix_async().await;
    let remote_opts = automation.build_remote_options(&state.root_dir, git_cfg);
    let payload_after = payload
        .after
        .as_deref()
        .map(str::trim)
        .filter(|s| {
            (7..=64).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_hexdigit())
                && !s.bytes().all(|b| b == b'0')
        });

    // Verify against GitHub's live branch tip so delayed, out-of-order, or replayed webhooks
    // cannot roll back newer content or delete files re-added by subsequent commits.
    let live_tip = match resolve_remote_branch_tip(&remote_opts).await {
        Ok(tip) => tip,
        Err(err) => {
            tracing::warn!(
                target: "stoke::git::webhook",
                error_code = err.error_code(),
                "inbound GitHub content-sync webhook failed resolving live branch tip"
            );
            return Ok(json_no_store(
                StatusCode::BAD_GATEWAY,
                json!({
                    "ok": false,
                    "error": err.error_code(),
                    "message": "Failed to verify target branch tip on GitHub.",
                }),
            ));
        }
    };

    if let (Some(expected_after), Some(current_tip)) = (payload_after, &live_tip)
        && !current_tip.eq_ignore_ascii_case(expected_after)
    {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "ignored": true,
                "reason": "stale_commit",
                "receivedAfter": expected_after,
                "currentTip": current_tip,
            }),
        ));
    }

    let effective_ref = live_tip.as_deref().or(payload_after);
    let verified_deletes = if let Some(ref_name) = effective_ref
        && !final_delete.is_empty()
    {
        match filter_absent_remote_paths(
            &remote_opts,
            allowed_media_prefix.as_deref(),
            &final_delete,
            ref_name,
        )
        .await
        {
            Ok(confirmed) => confirmed,
            Err(err) => {
                tracing::warn!(
                    target: "stoke::git::webhook",
                    error_code = err.error_code(),
                    "inbound GitHub content-sync webhook failed verifying deleted paths"
                );
                return Ok(json_no_store(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "ok": false,
                        "error": err.error_code(),
                        "message": "Failed to verify removed content files on GitHub.",
                    }),
                ));
            }
        }
    } else {
        final_delete
    };

    let sync_report = match fetch_changed_allowlisted_files_from_github(
        &remote_opts,
        state.root(),
        allowed_media_prefix.as_deref(),
        &final_upsert,
        &verified_deletes,
        effective_ref,
    )
    .await
    {
        Ok(report) => report,
        Err(err) => {
            tracing::warn!(
                target: "stoke::git::webhook",
                error_code = err.error_code(),
                "inbound GitHub content-sync webhook failed to fetch changed files"
            );
            return Ok(json_no_store(
                StatusCode::BAD_GATEWAY,
                json!({
                    "ok": false,
                    "error": err.error_code(),
                    "message": "Failed to fetch changed content files from GitHub.",
                }),
            ));
        }
    };

    let mutated = !sync_report.updated_files.is_empty() || !sync_report.deleted_files.is_empty();
    let mut reloaded = false;
    if mutated {
        let root_for_hash = state.root().to_path_buf();
        let updated_for_hash = sync_report.updated_files.clone();
        let hashed_updates = tokio::task::spawn_blocking(move || {
            updated_for_hash
                .into_iter()
                .filter_map(|rel| {
                    let bytes = std::fs::read(root_for_hash.join(&rel)).ok()?;
                    let hash = blake3::hash(&bytes).to_hex().to_string();
                    Some((rel, hash))
                })
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        for (rel, hash) in &hashed_updates {
            state
                .content_store
                .record_self_write(std::path::Path::new(rel), hash);
        }
        for rel in &sync_report.deleted_files {
            state
                .content_store
                .record_self_delete(std::path::Path::new(rel));
        }
        if let Err(err) = state.content_store.reload_full().await {
            tracing::error!(
                target: "stoke::git::webhook",
                error = %err,
                "failed to reload ContentStore after GitHub content-sync webhook"
            );
            return Ok(json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "ok": false,
                    "error": "reload_failed",
                    "message": "Updated files on disk, but failed to reload ContentStore.",
                }),
            ));
        }
        reloaded = true;
        let _ = state.templates.reload();
        state.html_cache.clear();
        state.invalidate_git_summary_cache();
        if let Some(ref mp) = allowed_media_prefix {
            let touched_media = sync_report
                .updated_files
                .iter()
                .chain(sync_report.deleted_files.iter())
                .any(|p| p.starts_with(mp.as_str()));
            if touched_media {
                state.invalidate_assets_count_cache();
            }
        }
    }

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "ref": sync_report.ref_name,
            "updatedFiles": sync_report.updated_files,
            "deletedFiles": sync_report.deleted_files,
            "skippedFiles": sync_report.skipped_files,
            "reloaded": reloaded,
        }),
    ))
}
