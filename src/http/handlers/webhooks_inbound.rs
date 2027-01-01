//! Signed inbound GitHub content-sync webhook handler (`T12.13`).
//!
//! Route: `POST /api/v1/webhooks/github-content-sync`
//!
//! Security invariants (strictly fail-closed):
//! - Disabled (`403 Forbidden`) unless `STOKE_GIT_WEBHOOK_SECRET` is configured and non-empty.
//! - Constant-time HMAC-SHA256 verification of GitHub's `X-Hub-Signature-256` (`sha256=<hex>`)
//!   header over the raw request body (`401` if missing, `403` if invalid).
//! - IPv6 `/64` rate-limited (`60/min`) via `request.ip_network()`.
//! - Bounded payload body (`1 MiB` max).
//! - Branch filter matching `git.branch` (`refs/heads/{branch}`) and repository slug check.
//! - Fetches and writes ONLY allowlisted flat files (`content/`, `blueprints/`, `fieldsets/`,
//!   `blocks/`, `templates/`, `config/stoke.yaml`, optional local media prefix) via `SafePath` +
//!   atomic writes, then reloads `ContentStore` and bumps the distributed HTML cache epoch.

use hmac::{Hmac, KeyInit as _, Mac as _};
use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use laravel::rate_limit::{self, Limit};
use laravel::time::ToSpan as _;
use serde::Deserialize;
use serde_json::json;
use sha2::Sha256;
use stoke_git::{fetch_changed_allowlisted_files_from_github, resolve_allowed_media_prefix};
use subtle::ConstantTimeEq as _;

use crate::console::workspace_db::parse_dotenv_file;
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
#[must_use]
pub fn verify_github_webhook_signature(secret: &str, body: &[u8], signature_header: &str) -> bool {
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

fn resolve_webhook_secret(workspace_root: &std::path::Path) -> Option<String> {
    if let Ok(val) = std::env::var(ENV_GIT_WEBHOOK_SECRET)
        && !val.trim().is_empty()
    {
        return Some(val);
    }
    let dotenv = parse_dotenv_file(&workspace_root.join(".env"));
    dotenv
        .get(ENV_GIT_WEBHOOK_SECRET)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// `POST /api/v1/webhooks/github-content-sync`
pub async fn github_content_sync(
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    mut request: Request,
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

    // 2. Fail closed unless `STOKE_GIT_WEBHOOK_SECRET` is configured.
    let Some(secret) = resolve_webhook_secret(state.root()) else {
        return Ok(json_no_store(
            StatusCode::FORBIDDEN,
            json!({
                "ok": false,
                "error": "webhook_disabled",
                "message": "GitHub content-sync webhook is disabled (STOKE_GIT_WEBHOOK_SECRET is not set).",
            }),
        ));
    };

    // 3. Require `X-Hub-Signature-256` header (`401` if missing).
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

    // 4. Read raw body with strict 1 MiB ceiling and verify HMAC-SHA256 in constant time.
    request.load_input().await?;
    let raw_body: Vec<u8> = request
        .content()
        .map(|b| b.as_ref().to_vec())
        .unwrap_or_default();
    if raw_body.len() > MAX_GITHUB_WEBHOOK_BODY_BYTES {
        return Ok(json_no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({
                "ok": false,
                "error": "payload_too_large",
                "message": "Webhook payload exceeds 1 MiB safety limit.",
            }),
        ));
    }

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

    let live_cfg = state.content_store.config();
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

    let allowed_media_prefix = resolve_allowed_media_prefix(state.root(), &live_cfg);
    let remote_opts = automation.build_remote_options(&state.root_dir, git_cfg);
    let target_ref = payload
        .after
        .as_deref()
        .map(str::trim)
        .filter(|s| {
            (7..=64).contains(&s.len())
                && s.bytes().all(|b| b.is_ascii_hexdigit())
                && !s.bytes().all(|b| b == b'0')
        });

    let sync_report = match fetch_changed_allowlisted_files_from_github(
        &remote_opts,
        state.root(),
        allowed_media_prefix.as_deref(),
        &final_upsert,
        &final_delete,
        target_ref,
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
        state.html_cache.bump_distributed_epoch().await;
        state.invalidate_git_summary_cache();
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
