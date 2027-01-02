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
    MAX_WEBHOOK_SYNC_PATHS, fetch_changed_allowlisted_files_from_github,
    filter_absent_remote_paths, resolve_remote_branch_tip, sync_allowlisted_tree_from_github,
    validate_allowlisted_path_lexical_with_media,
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

/// Cache key prefix tracking the last successfully synced commit SHA per `(repo, branch)` so
/// replayed current-tip deliveries (even with stripped/mutated `X-GitHub-Delivery` headers) are
/// short-circuited without hitting GitHub or reloading `ContentStore`, and consecutive/out-of-order
/// pushes detect missed gaps cleanly.
const WEBHOOK_LAST_TIP_PREFIX: &str = "stoke:git:webhook_last_tip:";

/// GitHub push webhooks truncate `payload.commits` at 20 commits.
const GITHUB_WEBHOOK_COMMIT_TRUNCATION_LIMIT: usize = 20;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Deserialize)]
struct GitHubPushWebhookPayload {
    #[serde(rename = "ref", default)]
    git_ref: String,
    #[serde(default)]
    before: Option<String>,
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    deleted: bool,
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

fn parse_non_zero_git_sha(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| {
        (7..=64).contains(&s.len())
            && s.bytes().all(|b| b.is_ascii_hexdigit())
            && !s.bytes().all(|b| b == b'0')
    })
}

async fn release_delivery_dedup_key(dedup_key: Option<&str>) {
    if let Some(key) = dedup_key {
        let _ = laravel::cache::forget(key).await;
    }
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
    //    Fail closed on cache errors, and track the claimed key so transient `5xx`/`502` errors
    //    release it rather than permanently dropping retries for 24h.
    let claimed_dedup_key: Option<String> = if let Some(ref delivery) = delivery_id {
        let dedup_key = format!("{WEBHOOK_DELIVERY_DEDUP_PREFIX}{delivery}");
        match laravel::cache::add(&dedup_key, &true, 24.hours()).await {
            Ok(true) => Some(dedup_key),
            Ok(false) => {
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
            Err(err) => {
                tracing::warn!(
                    target: "stoke::git::webhook",
                    error = %err,
                    "failed recording GitHub webhook delivery deduplication key; failing closed"
                );
                return Ok(json_no_store(
                    StatusCode::SERVICE_UNAVAILABLE,
                    json!({
                        "ok": false,
                        "error": "cache_unavailable",
                        "message": "Webhook replay protection store is temporarily unavailable.",
                    }),
                ));
            }
        }
    } else {
        None
    };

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

    // Never process branch-deletion events (`deleted: true` / all-zero `after`) as content deletes.
    if payload.deleted {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "ignored": true,
                "reason": "branch_deleted",
            }),
        ));
    }

    let Some(expected_after) = parse_non_zero_git_sha(payload.after.as_deref()) else {
        return Ok(json_no_store(
            StatusCode::BAD_REQUEST,
            json!({
                "ok": false,
                "error": "invalid_after_sha",
                "message": "GitHub push webhook must include a valid non-zero 'after' commit SHA.",
            }),
        ));
    };
    let payload_before = parse_non_zero_git_sha(payload.before.as_deref());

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

    let allowed_media_prefix = state.git_service.allowed_media_prefix_async().await;

    // Enforce `MAX_WEBHOOK_SYNC_PATHS` on lexically allowlisted paths BEFORE acquiring
    // `webhook_sync_lock` or making ANY GitHub API call (prevents `HEAD`-flood DoS / lock starvation).
    let allowlisted_path_count = final_upsert
        .iter()
        .chain(final_delete.iter())
        .filter(|p| {
            validate_allowlisted_path_lexical_with_media(p, allowed_media_prefix.as_deref()).is_ok()
        })
        .count();
    if allowlisted_path_count > MAX_WEBHOOK_SYNC_PATHS {
        return Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "too_many_changed_files",
                "message": format!(
                    "Push event touches {allowlisted_path_count} allowlisted files, exceeding webhook sync cap ({MAX_WEBHOOK_SYNC_PATHS})."
                ),
            }),
        ));
    }

    let tip_cache_repo = git_cfg
        .repository
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_ascii_lowercase();
    let last_tip_key = format!(
        "{WEBHOOK_LAST_TIP_PREFIX}{tip_cache_repo}:{}",
        git_cfg.branch.trim()
    );

    // Serialize disk writes + ContentStore reloads so concurrent webhook deliveries and boot sync
    // never interleave writes or leave torn workspace state.
    let _sync_guard = state.webhook_sync_lock().lock().await;

    let remote_opts = automation.build_remote_options(&state.root_dir, git_cfg);

    // Verify against GitHub's live branch tip so delayed, out-of-order, or replayed webhooks
    // cannot roll back newer content or delete files re-added by subsequent commits.
    let live_tip = match resolve_remote_branch_tip(&remote_opts).await {
        Ok(tip) => tip,
        Err(err) => {
            release_delivery_dedup_key(claimed_dedup_key.as_deref()).await;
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

    // Fail closed when the target branch does not exist on GitHub (never fall back to unverified
    // deletes or mutations against a nonexistent branch).
    let Some(current_tip) = live_tip else {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "ignored": true,
                "reason": "branch_not_found",
            }),
        ));
    };

    let last_synced_tip = laravel::cache::get::<String>(&last_tip_key)
        .await
        .ok()
        .flatten();
    let already_at_current_tip = last_synced_tip
        .as_deref()
        .is_some_and(|prev| prev.eq_ignore_ascii_case(&current_tip));

    if !current_tip.eq_ignore_ascii_case(expected_after) && already_at_current_tip {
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

    // Short-circuit replayed deliveries for an already-synced tip (even when an attacker strips or
    // randomizes the unsigned `X-GitHub-Delivery` header) so replays trigger zero file fetches or
    // `ContentStore` reloads.
    if already_at_current_tip {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "ignored": true,
                "reason": "already_synced",
                "ref": current_tip,
                "reloaded": false,
            }),
        ));
    }

    // Detect missed/truncated commit history (consecutive pushes arriving out of order where
    // `expected_after != current_tip`, a gap between `last_synced_tip` and `payload.before`, or
    // GitHub's 20-commit webhook truncation ceiling) and reconcile the full allowlisted tree at
    // `current_tip` so no changed or deleted files are permanently dropped.
    let has_missed_commit_gap = !current_tip.eq_ignore_ascii_case(expected_after)
        || payload.commits.len() >= GITHUB_WEBHOOK_COMMIT_TRUNCATION_LIMIT
        || match (last_synced_tip.as_deref(), payload_before) {
            (Some(prev), Some(before)) => !prev.eq_ignore_ascii_case(before),
            _ => false,
        };

    let sync_report = if has_missed_commit_gap {
        match sync_allowlisted_tree_from_github(
            &remote_opts,
            state.root(),
            allowed_media_prefix.as_deref(),
        )
        .await
        {
            Ok(report) => report,
            Err(err) => {
                release_delivery_dedup_key(claimed_dedup_key.as_deref()).await;
                tracing::warn!(
                    target: "stoke::git::webhook",
                    error_code = err.error_code(),
                    "inbound GitHub content-sync webhook failed reconciling tree at live branch tip"
                );
                return Ok(json_no_store(
                    StatusCode::BAD_GATEWAY,
                    json!({
                        "ok": false,
                        "error": err.error_code(),
                        "message": "Failed to reconcile content files from GitHub.",
                    }),
                ));
            }
        }
    } else {
        let verified_deletes = if !final_delete.is_empty() {
            match filter_absent_remote_paths(
                &remote_opts,
                allowed_media_prefix.as_deref(),
                &final_delete,
                &current_tip,
            )
            .await
            {
                Ok(confirmed) => confirmed,
                Err(err) => {
                    release_delivery_dedup_key(claimed_dedup_key.as_deref()).await;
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
            Vec::new()
        };

        match fetch_changed_allowlisted_files_from_github(
            &remote_opts,
            state.root(),
            allowed_media_prefix.as_deref(),
            &final_upsert,
            &verified_deletes,
            Some(&current_tip),
        )
        .await
        {
            Ok(report) => report,
            Err(err) => {
                release_delivery_dedup_key(claimed_dedup_key.as_deref()).await;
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
            release_delivery_dedup_key(claimed_dedup_key.as_deref()).await;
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

    let _ = laravel::cache::put(&last_tip_key, &current_tip, 7.days()).await;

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
