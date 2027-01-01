//! Control Panel AI / MCP Activity Log, Draft Approval Inbox & MCP Token Manager (`T5.7`).
//!
//! Implements Paraframe frames:
//! - `frame:1f1inwko08` — AI / MCP Inbox (real-time activity timeline + draft diff approval/rejection)
//! - `frame:g9a0kmamko` — Settings: MCP tokens & live Draft-only agent policy toggle
//! - `frame:2k6d5bpipq` — Settings: Create token modal
//! - `frame:0ng9zwo0tn` — Settings: One-time Token created reveal modal
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + session + CSRF + RBAC):
//! - `GET    /cp/ai-inbox`               — Real-time MCP activity + draft approval queue (`.live()` via Reverb)
//! - `POST   /cp/ai/reviews/{id}/approve` — Approve & atomically publish an AI/editorial draft review
//! - `POST   /cp/ai/reviews/{id}/reject`  — Reject & discard new AI draft (with backlink guard) or revert to baseline
//! - `GET    /cp/settings/tokens`         — MCP Personal Access Token manager & live policy state
//! - `POST   /cp/settings/tokens`         — Mint PAT (SHA-256 hash stored; plaintext returned strictly once with `no-store`)
//! - `DELETE /cp/settings/tokens/{id}`    — Revoke PAT immediately (invalidates `/mcp` Bearer auth on next call)
//! - `PUT    /cp/settings/tokens/policy`  — Toggle site-wide `mcp.draft_only_policy` live

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Duration, NaiveDate, Utc};
use futures_util::future::join_all;
use laravel::ai::PendingApproval;
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::db;
use laravel::http::header::{CACHE_CONTROL, PRAGMA, HeaderValue};
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{self, Inertia, props};
use laravel::model::{create, update};
use laravel::routing::Params;
use laravel::workflow::RunId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::schema::{CoercionOptions, EntryStatus, FieldValue};
use stoke_core::store::{StoreError, UpsertEntryInput, parse_entry_snapshot};
use stoke_mcp::McpScope;
use tokio::sync::OnceCell;

use crate::compat::inertia::{FieldError, live_on_private_pair, render_cp, to_invalid_input};
use crate::compat::workflow::{
    WorkflowController, WorkflowRunFilter, WorkflowRunStatus, chrono_to_jiff, jiff_to_chrono,
    review_token,
};
use crate::events::{EditorialReviewUpdated, McpActionLogged};
use crate::http::handlers::cp::ai_proposals::{
    load_pending_ai_proposals, user_can_view_assets, user_can_view_collection,
};
pub use crate::http::handlers::cp::ai_proposals::{
    approve_all_proposals, approve_proposal, cancel_workflow, reject_proposal,
};
use crate::http::handlers::cp::entries::{
    broadcast_entry_saved, collect_backlinks_for_targets, entry_display_title, forbidden_response,
    format_relative_time, format_table_timestamp, json_no_store, load_user_roles,
    map_store_error_to_field_errors, not_found_response, read_json_payload, record_cp_audit,
    resolve_blueprint_dto, resolve_blueprint_for_collection, roles_allow_any,
    roles_allow_permission, wants_json_api,
};
use crate::http::handlers::cp::revisions::{
    delete_all_autosaves_for_entry, field_map_to_json_value, record_entry_revision_best_effort,
};
use crate::http::handlers::cp::sites::delete_localization_states_for_entry;
use crate::http::handlers::cp::workflows::{
    cleanup_entry_workflows_on_delete, execute_observed_transaction, run_observed_transaction,
};
use crate::http::middleware::mcp_auth::generate_pat;
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::{AuditLog, EditorialReview, McpToken, Revision, Role, User};
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::state::AppState;
use crate::workflows::{
    AI_BULK_ALT_TEXT_WORKFLOW_NAME, AI_BULK_SEO_WORKFLOW_NAME, AI_EDITORIAL_TASK_WORKFLOW_NAME,
    AI_TASK_ADMIN_PERMISSIONS, BulkAltStepResult, BulkSeoStepResult, ReviewDecision,
    apply_review_decision_idempotent, approval_pause_step_name, broadcast_review_updated,
    delete_active_schedule_in_tx,
};

/// Permissions authorizing read access to `/cp/ai-inbox` (aligned 1:1 with `private-cp.ai.inbox`).
pub const AI_INBOX_VIEW_PERMISSIONS: &[&str] = &[
    "ai.view",
    "ai.manage",
    "mcp.view",
    "mcp.manage",
    "reviews.view",
    "reviews.approve",
    "reviews.manage",
    "settings.manage",
    "entries.publish",
];

/// Permissions authorizing MCP token & agent policy management under `/cp/settings/tokens*`.
pub const MCP_TOKENS_MANAGE_PERMISSIONS: &[&str] = &["mcp.manage", "settings.manage"];

const MAX_ACTIVITY_ROWS: usize = 150;
const MAX_PENDING_REVIEWS: usize = 200;
const MAX_DECIDED_REVIEWS: usize = 25;
const MAX_TOKEN_NAME_CHARS: usize = 120;
const MAX_REASON_CHARS: usize = 2_000;
const MAX_RATE_LIMIT_RPM: i32 = 10_000;
const MAX_EXPIRY_DAYS: i64 = 3_650;

// =============================================================================
// Wire DTOs — AI / MCP Inbox (`frame:1f1inwko08`)
// =============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpActivityRowDto {
    pub id: i64,
    /// `"mcp"` for external MCP agents; `"builtin_ai"` for in-app Laravel AI SDK runs (`frame:yldnzt3nrn`).
    pub source: String,
    pub tool_name: String,
    pub raw_action: String,
    pub actor_id: Option<String>,
    pub actor_label: String,
    pub transport: String,
    pub transport_badge: String,
    pub target_path: Option<String>,
    pub summary: String,
    pub subtitle: String,
    pub outcome: String,
    pub status_kind: String,
    pub status_label: String,
    pub duration_ms: Option<i64>,
    pub model: Option<String>,
    pub total_tokens: Option<u64>,
    pub usage_label: Option<String>,
    pub created_at: String,
    pub created_time_label: String,
    pub created_day_group: String,
    pub created_relative: String,
    pub linked_review_id: Option<i64>,
}

/// Active or recent durable AI workflow row rendered in the Inbox `Active workflows` strip
/// (`frame:vwfyyoovh6`, `frame:tkjr7j60pm`, `frame:yldnzt3nrn`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiActiveWorkflowDto {
    pub run_id: String,
    pub workflow: String,
    pub kind: String,
    pub task_id: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub status: String,
    pub awaiting_approval: bool,
    pub pending_approvals: Vec<PendingApproval>,
    pub can_approve: bool,
    pub can_reject: bool,
    pub can_cancel: bool,
    pub decide_url: Option<String>,
    pub cancel_url: String,
    pub created_relative: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub processed_items: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_items: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub succeeded_items: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_items: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
}

/// Staged raster alt-text proposal rendered in AI / MCP Inbox `Alt text` tab (`frame:vwfyyoovh6`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAltTextProposalDto {
    pub id: i64,
    pub path: String,
    pub filename: String,
    pub thumb_url: Option<String>,
    pub dimensions: Option<String>,
    pub backlink_count: usize,
    pub source: Option<String>,
    pub has_proposed_alt: bool,
    pub proposed_alt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_alt_by_site: Option<indexmap::IndexMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_site: Option<String>,
    pub proposed_caption: Option<String>,
    pub proposed_credit: Option<String>,
    pub proposed_focal_point: Option<[f32; 2]>,
    pub clear_alt: bool,
    pub clear_caption: bool,
    pub clear_credit: bool,
    pub has_non_alt_patch: bool,
    pub model: Option<String>,
    pub total_tokens: Option<u64>,
    pub created_relative: String,
    pub can_decide: bool,
    pub approve_url: String,
    pub reject_url: String,
}

/// Staged SEO metadata proposal rendered in AI / MCP Inbox `SEO metadata` tab (`frame:tkjr7j60pm`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSeoProposalDto {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub collection_title: String,
    pub site: String,
    pub site_domain: String,
    pub entry_title: String,
    pub entry_uri: String,
    pub entry_status: String,
    pub missing_summary: String,
    pub before_title: Option<String>,
    pub before_description: Option<String>,
    pub proposed_title: String,
    pub proposed_description: String,
    pub proposed_excerpt: Option<String>,
    pub model: Option<String>,
    pub total_tokens: Option<u64>,
    pub created_relative: String,
    pub can_decide: bool,
    pub edit_url: String,
    pub approve_url: String,
    pub reject_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiDiffFieldDefDto {
    pub handle: String,
    pub display: String,
    #[serde(rename = "type")]
    pub field_type: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiReviewItemDto {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub collection_title: String,
    pub site: String,
    pub status: String,
    pub entry_title: String,
    pub entry_slug: String,
    pub entry_uri: Option<String>,
    pub entry_exists: bool,
    pub is_new_entry: bool,
    pub is_ai_authored: bool,
    pub actor_label: String,
    pub notes: Option<String>,
    pub feedback: Option<String>,
    pub created_at: String,
    pub created_time_label: String,
    pub created_relative: String,
    pub decided_at: Option<String>,
    pub before_data: Value,
    pub before_body_markdown: String,
    pub after_data: Value,
    pub after_body_markdown: String,
    pub blueprint_fields: Vec<AiDiffFieldDefDto>,
    pub can_approve: bool,
    pub can_reject: bool,
    pub edit_url: String,
    pub approve_url: String,
    pub reject_url: String,
    pub policy_banner_title: String,
    pub policy_banner_body: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiInboxSummaryDto {
    pub total_calls_today: usize,
    pub total_calls: usize,
    pub mcp_count: usize,
    pub builtin_ai_count: usize,
    pub held_count: usize,
    pub failed_count: usize,
    pub passed_count: usize,
    pub alt_text_proposals_count: usize,
    pub seo_proposals_count: usize,
    pub active_workflows_count: usize,
    pub draft_only_policy: bool,
    pub can_manage_tokens: bool,
}

#[derive(Debug, Clone)]
struct AiInboxSnapshot {
    activity: Vec<McpActivityRowDto>,
    reviews: Vec<AiReviewItemDto>,
    workflows: Vec<AiActiveWorkflowDto>,
    alt_text_proposals: Vec<AiAltTextProposalDto>,
    seo_proposals: Vec<AiSeoProposalDto>,
    summary: AiInboxSummaryDto,
}

// =============================================================================
// Wire DTOs — MCP Token Manager (`frame:g9a0kmamko`, `2k6d5bpipq`, `0ng9zwo0tn`)
// =============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpTokenRowDto {
    pub id: i64,
    pub name: String,
    pub token_prefix: String,
    pub scopes: Vec<String>,
    pub draft_only: bool,
    pub rate_limit_rpm: i32,
    pub last_used_at: Option<String>,
    pub last_used_label: String,
    pub expires_at: Option<String>,
    pub expires_label: String,
    pub revoked_at: Option<String>,
    pub status: String,
    pub created_at: String,
    pub revoke_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpClientSnippetsDto {
    pub claude_code: String,
    pub cursor: String,
    pub curl: String,
    pub stdio: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ReviewActionPayload {
    #[serde(default, alias = "notes")]
    feedback: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    force: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreateTokenPayload {
    #[serde(default)]
    name: String,
    #[serde(default)]
    scopes: Vec<String>,
    #[serde(default, alias = "draft_only")]
    draft_only: bool,
    #[serde(default, alias = "expires_in_days")]
    expires_in_days: Option<i64>,
    #[serde(default, alias = "expires_at")]
    expires_at: Option<String>,
    #[serde(default, alias = "rate_limit_rpm")]
    rate_limit_rpm: Option<i32>,
}

/// Precognition-aware validated payload for `POST /cp/settings/tokens`.
pub struct ValidatedTokenCreate {
    clean_name: String,
    canonical_scopes: Vec<String>,
    draft_only: bool,
    rate_limit_rpm: i32,
    expires_dt: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedTokenCreate {
    type Rejection = AxumResponse;

    async fn from_request(
        http_req: laravel::axum::http::Request<Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut request = Request::from_request(http_req, state)
            .await
            .map_err(error_to_axum_response)?;
        let app_state = laravel::resolve::<AppState>()
            .await
            .map_err(error_to_axum_response)?;
        let config = app_state.content_store.config();

        let payload: CreateTokenPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let mut errors = Vec::new();

        let clean_name = payload.name.trim().to_owned();
        if clean_name.is_empty()
            || clean_name.chars().count() > MAX_TOKEN_NAME_CHARS
            || clean_name.chars().any(char::is_control)
        {
            errors.push(FieldError::new(
                "name",
                format!("Token name must be 1–{MAX_TOKEN_NAME_CHARS} printable characters."),
            ));
        }

        // Validate scopes strictly against canonical Stoke MCP scopes.
        let mut canonical_scopes: Vec<String> = Vec::new();
        if payload.scopes.len() > 16 {
            errors.push(FieldError::new("scopes", "Too many scopes specified."));
        } else {
            for raw_scope in &payload.scopes {
                match raw_scope.trim().parse::<McpScope>() {
                    Ok(parsed) => {
                        let s = parsed.as_str().to_owned();
                        if !canonical_scopes.contains(&s) {
                            canonical_scopes.push(s);
                        }
                    }
                    Err(_) => {
                        errors.push(FieldError::new(
                            "scopes",
                            format!(
                                "Invalid scope '{}'. Allowed scopes: mcp:read, mcp:schema, mcp:write, mcp:publish, mcp:submissions.",
                                raw_scope.trim()
                            ),
                        ));
                    }
                }
            }
        }
        if canonical_scopes.is_empty() {
            errors.push(FieldError::new(
                "scopes",
                "Select at least one MCP scope (for example mcp:read).",
            ));
        }
        // Sort scopes into deterministic canonical display order.
        let order = [
            "mcp:read",
            "mcp:schema",
            "mcp:write",
            "mcp:publish",
            "mcp:submissions",
        ];
        canonical_scopes.sort_by_key(|s| order.iter().position(|o| o == s).unwrap_or(99));

        let rate_limit_rpm = payload
            .rate_limit_rpm
            .unwrap_or_else(|| i32::try_from(config.mcp.rate_limit_rpm.max(1)).unwrap_or(60));
        if !(1..=MAX_RATE_LIMIT_RPM).contains(&rate_limit_rpm) {
            errors.push(FieldError::new(
                "rateLimitRpm",
                format!("Rate limit must be between 1 and {MAX_RATE_LIMIT_RPM} requests per minute."),
            ));
        }

        let now = Utc::now();
        let expires_dt: Option<DateTime<Utc>> = if let Some(raw_exp) = payload
            .expires_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let parsed = DateTime::parse_from_rfc3339(raw_exp)
                .map(|dt| dt.with_timezone(&Utc))
                .or_else(|_| {
                    NaiveDate::parse_from_str(raw_exp, "%Y-%m-%d").map(|d| {
                        d.and_hms_opt(23, 59, 59)
                            .expect("23:59:59 is valid")
                            .and_utc()
                    })
                });
            match parsed {
                Ok(dt) if dt > now => Some(dt),
                Ok(_) => {
                    errors.push(FieldError::new(
                        "expiresAt",
                        "Expiration date must be in the future.",
                    ));
                    None
                }
                Err(_) => {
                    errors.push(FieldError::new(
                        "expiresAt",
                        "Expiration date must be YYYY-MM-DD or RFC 3339.",
                    ));
                    None
                }
            }
        } else if let Some(days) = payload.expires_in_days {
            if !(1..=MAX_EXPIRY_DAYS).contains(&days) {
                errors.push(FieldError::new(
                    "expiresInDays",
                    format!("Expiration must be between 1 and {MAX_EXPIRY_DAYS} days."),
                ));
                None
            } else {
                Some(now + Duration::days(days))
            }
        } else {
            None
        };

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                clean_name,
                canonical_scopes,
                draft_only: payload.draft_only,
                rate_limit_rpm,
                expires_dt,
                now,
                request,
            });
        }

        if !errors.is_empty() {
            let resp = handle_validation_error(
                &request,
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
                errors,
            )
            .map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            clean_name,
            canonical_scopes,
            draft_only: payload.draft_only,
            rate_limit_rpm,
            expires_dt,
            now,
            request,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdatePolicyPayload {
    draft_only_policy: bool,
}

// =============================================================================
// Authorization & Formatting Helpers
// =============================================================================

/// Fail-closed reviewer authorization for `/cp/ai/reviews/{id}/approve` and `/reject`.
///
/// Requires super-admin, OR `entries.publish` on `review.collection` PLUS at least one of:
/// `reviews.approve`, `reviews.manage`, `ai.manage`, `settings.manage`, or explicit reviewer
/// assignment (`review.reviewer_id == Some(user.id)`).
pub(crate) fn user_can_decide_ai_review(
    user: &User,
    roles: &[Role],
    review: &EditorialReview,
) -> bool {
    if user.is_super_admin {
        return true;
    }
    let can_publish_collection =
        roles_allow_permission(user, roles, "entries.publish", Some(&review.collection));
    if !can_publish_collection {
        return false;
    }
    let has_review_perm = roles_allow_any(
        user,
        roles,
        &["reviews.approve", "reviews.manage", "ai.manage", "settings.manage"],
        None,
    );
    has_review_perm || review.reviewer_id == Some(user.id)
}

async fn resolve_live_draft_only_policy(state: &AppState) -> bool {
    if let Ok(rt) = laravel::resolve::<McpHttpRuntime>().await {
        return rt.auth_state().is_draft_only_policy();
    }
    state.content_store.config().mcp.draft_only_policy
}

fn format_day_group(dt: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let today = now.date_naive();
    let date = dt.date_naive();
    let date_label = dt.format("%b %d").to_string().to_uppercase();
    if date == today {
        format!("TODAY · {date_label}")
    } else if today.pred_opt() == Some(date) {
        format!("YESTERDAY · {date_label}")
    } else {
        date_label
    }
}

fn format_time_hms(dt: DateTime<Utc>) -> String {
    dt.format("%H:%M:%S").to_string()
}

fn format_token_expiry(dt: Option<DateTime<Utc>>, is_revoked: bool) -> String {
    if is_revoked {
        return "Revoked".to_owned();
    }
    match dt {
        Some(ts) => ts.format("%b %d, %Y").to_string(),
        None => "Never".to_owned(),
    }
}

fn clean_tool_name(raw_action: &str) -> String {
    raw_action
        .strip_prefix("mcp.tool.")
        .or_else(|| raw_action.strip_prefix("mcp.resource."))
        .or_else(|| raw_action.strip_prefix("mcp."))
        .unwrap_or(raw_action)
        .to_owned()
}

fn resolve_mcp_endpoint_url(state: &AppState, request: Option<&Request>) -> String {
    let cfg = state.content_store.config();
    let http_path = {
        let p = cfg.mcp.http_path.trim();
        if p.is_empty() {
            "/mcp".to_owned()
        } else if p.starts_with('/') {
            p.to_owned()
        } else {
            format!("/{p}")
        }
    };

    if let Some(base) = cfg
        .default_site()
        .map(|s| s.url.trim())
        .filter(|u| u.starts_with("http://") || u.starts_with("https://"))
    {
        return format!("{}{http_path}", base.trim_end_matches('/'));
    }

    if let Ok(app_url) = std::env::var("APP_URL") {
        let trimmed = app_url.trim();
        if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
            return format!("{}{http_path}", trimmed.trim_end_matches('/'));
        }
    }

    if let Some(req) = request
        && let Some(host) = req.headers().get("host").and_then(|h| h.to_str().ok())
    {
        let clean = host.trim();
        if let Ok(authority) = laravel::axum::http::uri::Authority::try_from(clean)
            && !authority.host().is_empty()
            && clean
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
        {
            return format!("http://{clean}{http_path}");
        }
    }

    format!("http://127.0.0.1:8000{http_path}")
}

/// Derives a deterministic, URL-safe, multi-project MCP server key for remote Streamable HTTP
/// client configurations (`claude_code`, `cursor`) from `brand_name` (`T10.4`).
///
/// - `"Fieldnotes Journal"` -> `"stoke-fieldnotes-journal"`
/// - `"Stoke"` or blank -> `"stoke"`
/// - `"Stoke Docs"` -> `"stoke-docs"` (avoids double `"stoke-stoke-..."` prefix)
#[must_use]
pub fn mcp_remote_server_key(brand_name: &str) -> String {
    let mut slug = String::with_capacity(brand_name.len());
    let mut prev_hyphen = true;
    for ch in brand_name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_hyphen = false;
        } else if !prev_hyphen {
            slug.push('-');
            prev_hyphen = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() || trimmed == "stoke" {
        return "stoke".to_owned();
    }
    let prefixed = if trimmed.starts_with("stoke-") {
        trimmed.to_owned()
    } else {
        format!("stoke-{trimmed}")
    };
    if prefixed.len() <= 64 {
        return prefixed;
    }
    let clamped = prefixed[..64].trim_end_matches('-');
    if clamped.is_empty() {
        "stoke".to_owned()
    } else {
        clamped.to_owned()
    }
}

fn build_client_snippets(
    endpoint_url: &str,
    token_placeholder: &str,
    brand_name: &str,
) -> McpClientSnippetsDto {
    let remote_key = mcp_remote_server_key(brand_name);
    let claude_code = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            remote_key.as_str(): {
                "type": "http",
                "url": endpoint_url,
                "headers": {
                    "Authorization": format!("Bearer {token_placeholder}")
                }
            }
        }
    }))
    .unwrap_or_default();

    let cursor = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            remote_key.as_str(): {
                "url": endpoint_url,
                "headers": {
                    "Authorization": format!("Bearer {token_placeholder}")
                }
            }
        }
    }))
    .unwrap_or_default();

    let curl = format!(
        "curl -X POST {endpoint_url} \\\n  -H \"Authorization: Bearer {token_placeholder}\" \\\n  -H \"Content-Type: application/json\" \\\n  -H \"Accept: application/json, text/event-stream\" \\\n  -d '{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{{}},\"clientInfo\":{{\"name\":\"curl\",\"version\":\"1.0\"}}}}}}'"
    );

    let stdio = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "stoke": {
                "command": "stoke",
                "args": ["mcp"]
            }
        }
    }))
    .unwrap_or_default();

    McpClientSnippetsDto {
        claude_code,
        cursor,
        curl,
        stdio,
    }
}

fn is_live(status: EntryStatus) -> bool {
    matches!(status, EntryStatus::Published | EntryStatus::Scheduled)
}

pub(crate) fn parse_optional_json_payload<T: for<'de> Deserialize<'de> + Default>(
    request: &Request,
) -> Result<T, laravel::Error> {
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new("payload", format!("Invalid JSON payload: {err}"))],
            None,
        )
        .into()
    })
}

pub(crate) fn json_no_store_strict(status: StatusCode, body: Value) -> Response {
    let mut resp = json_no_store(status, body);
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store, max-age=0"),
    );
    resp.headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    resp
}

fn handle_validation_error(
    request: &Request,
    status: StatusCode,
    code: &str,
    errors: Vec<FieldError>,
) -> laravel::Result<Response> {
    if wants_json_api(request) {
        let mut map = HashMap::new();
        for e in &errors {
            map.insert(e.field_path.clone(), Value::String(e.message.clone()));
        }
        let message = errors
            .first()
            .map_or_else(|| "Validation failed.".to_owned(), |e| e.message.clone());
        return Ok(json_no_store_strict(
            status,
            json!({
                "ok": false,
                "error": code,
                "message": message,
                "errors": map,
            }),
        ));
    }

    Err(to_invalid_input(&errors, None).into())
}

// =============================================================================
// AI Inbox Snapshot Loader
// =============================================================================

/// Returns `true` when `user` has global review/admin authority to see reviews across all
/// collections without per-collection filtering.
fn user_has_global_review_access(user: &User, roles: &[Role]) -> bool {
    user.is_super_admin || roles_allow_any(user, roles, &["reviews.manage", "settings.manage"], None)
}

/// Returns `true` when `user` has global AI/MCP audit authority to view the unfiltered global
/// activity stream across all collections, assets, and users' AI Studio tasks.
fn user_has_global_activity_access(user: &User, roles: &[Role]) -> bool {
    user.is_super_admin
        || roles_allow_any(
            user,
            roles,
            &["ai.manage", "mcp.manage", "settings.manage"],
            None,
        )
}

fn parse_user_actor_id(actor_id: &str) -> Option<i64> {
    let trimmed = actor_id.trim();
    let numeric = trimmed.strip_prefix("user:").unwrap_or(trimmed);
    if !numeric.is_empty() && numeric.bytes().all(|b| b.is_ascii_digit()) {
        numeric.parse::<i64>().ok().filter(|&id| id > 0)
    } else {
        None
    }
}

fn actor_matches_user(actor_id: Option<&str>, user_id: i64) -> bool {
    actor_id.and_then(parse_user_actor_id) == Some(user_id)
}

fn extract_collection_from_path(norm_path: &str) -> Option<&str> {
    norm_path
        .strip_prefix("content/collections/")
        .and_then(|rest| rest.split('/').next())
        .filter(|col| !col.is_empty())
}

fn is_asset_related_log_by_action(log: &AuditLog) -> bool {
    if log.action == "mcp.tool.update_asset_meta"
        || log.action == "mcp.tool.list_assets"
        || log.action.starts_with("cp.ai.assets.")
        || matches!(
            log.action.as_str(),
            "cp.ai.proposals.alt_approved"
                | "ai.alt_text.staged"
                | "ai.tool.update_asset_meta"
                | "ai.image.generated"
                | "ai.audio.generated"
                | "ai.transcription.generated"
                | "ai.proposal.approved_all"
        )
        || log.action.contains("asset")
        || log.action.contains("alt_text")
    {
        return true;
    }
    if log.action == "cp.ai.proposals.rejected"
        && log
            .diff_summary
            .as_deref()
            .is_some_and(|s| s.contains("alt_text"))
    {
        return true;
    }
    false
}

fn is_asset_related_log_by_path(norm_target: Option<&str>, asset_root: &str) -> bool {
    if let Some(target) = norm_target
        && (target.starts_with("assets/")
            || target.starts_with("storage/app/public/assets/")
            || target.starts_with("stoke://assets/")
            || (!asset_root.is_empty() && target.starts_with(&format!("{asset_root}/"))))
    {
        return true;
    }
    false
}

fn yaml_leaf_handle(rest: &str) -> Option<&str> {
    let leaf = rest.rsplit('/').next().unwrap_or("");
    let handle = leaf
        .strip_suffix(".yaml")
        .or_else(|| leaf.strip_suffix(".yml"))
        .unwrap_or(leaf)
        .trim();
    (!handle.is_empty()).then_some(handle)
}

#[derive(Debug, Default, db::FromRow)]
struct ActivityMetricsRow {
    total_calls: i64,
    mcp_count: i64,
    builtin_ai_count: i64,
    total_calls_today: i64,
    failed_count: i64,
    awaiting_approval_count: i64,
}

fn user_can_view_activity_log(
    user: &User,
    roles: &[Role],
    log: &AuditLog,
    graph: &stoke_core::store::ContentGraph,
    can_view_assets: bool,
    asset_root: &str,
) -> bool {
    let norm_target = log
        .target_path
        .as_deref()
        .map(|p| {
            let replaced = p.trim().replace('\\', "/");
            let mut slice = replaced.as_str();
            loop {
                if let Some(rest) = slice.strip_prefix("./") {
                    slice = rest;
                } else if let Some(rest) = slice.strip_prefix('/') {
                    slice = rest;
                } else {
                    break;
                }
            }
            slice.to_owned()
        })
        .filter(|s| !s.is_empty());

    // Only parse structured JSON metadata from trusted built-in AI rows, NEVER untrusted MCP
    // `diff_summary` / `commit_message` strings.
    let is_trusted_builtin_ai = log.actor_type == "ai_sdk"
        || log.action.starts_with("ai.")
        || log.action.starts_with("cp.ai.");
    let parsed_json: Option<Value> = if is_trusted_builtin_ai {
        log.diff_summary
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .filter(|v| v.is_object())
    } else {
        None
    };

    // 1. Durable AI Studio task & workflow rows: strictly scoped to the viewer's own actor_id.
    let is_task_row = log.action.starts_with("ai.task.")
        || log.action.starts_with("cp.ai.tasks.")
        || log.action.starts_with("cp.ai.workflow.")
        || norm_target
            .as_deref()
            .is_some_and(|p| p.starts_with("ai_task:") || p.starts_with("workflow:"))
        || parsed_json
            .as_ref()
            .is_some_and(|v| v.get("task_id").is_some());
    if is_task_row {
        return actor_matches_user(log.actor_id.as_deref(), user.id);
    }

    // 2. Narration rows touch both a collection entry and an audio asset.
    if log.action == "cp.ai.entries.narrate"
        || norm_target
            .as_deref()
            .is_some_and(|p| p.starts_with("audio/narrations/"))
    {
        if !can_view_assets {
            return false;
        }
        if let Some(col) = norm_target
            .as_deref()
            .and_then(|p| p.strip_prefix("audio/narrations/"))
            .and_then(|rest| rest.split('/').next())
            .filter(|c| !c.is_empty())
        {
            return user_can_view_collection(user, roles, col);
        }
        return actor_matches_user(log.actor_id.as_deref(), user.id);
    }

    // 3. Action-based asset classification MUST run before collection/entry heuristics so
    //    `mcp.tool.update_asset_meta` and other asset actions always fail closed on
    //    `can_view_assets`, regardless of target path or commit message contents.
    if log.action == "mcp.tool.update_asset_meta" || is_asset_related_log_by_action(log) {
        return can_view_assets;
    }

    // 3b. Fail-closed Forms & Submissions MCP activity RBAC (`T11.9`):
    //     Submission reads/triage require `submissions.*` scoped to the form handle;
    //     form definition tools require `forms.view` or `forms.manage`.
    if matches!(
        log.action.as_str(),
        "mcp.tool.query_submissions"
            | "mcp.tool.get_submission"
            | "mcp.tool.triage_submission"
            | "mcp.tool.summarize_form_submissions"
    ) || norm_target
        .as_deref()
        .is_some_and(|p| p.starts_with("form_submissions/"))
    {
        let form_handle = norm_target
            .as_deref()
            .and_then(|p| p.strip_prefix("form_submissions/"))
            .and_then(|rest| rest.split('/').next())
            .filter(|h| !h.is_empty());
        return roles_allow_any(
            user,
            roles,
            &[
                "submissions.view",
                "submissions.manage",
                "submissions.export",
                "submissions.delete",
            ],
            form_handle,
        );
    }

    if matches!(
        log.action.as_str(),
        "mcp.tool.list_forms"
            | "mcp.tool.get_form"
            | "mcp.tool.upsert_form"
            | "mcp.tool.delete_form"
    ) || norm_target
        .as_deref()
        .is_some_and(|p| {
            p == "content/forms"
                || p.starts_with("content/forms/")
                || p.starts_with("stoke://forms/")
        })
    {
        let form_handle = norm_target.as_deref().and_then(|p| {
            if let Some(rest) = p.strip_prefix("content/forms/") {
                yaml_leaf_handle(rest)
            } else if let Some(rest) = p.strip_prefix("stoke://forms/") {
                rest.split('/').next().filter(|h| !h.is_empty())
            } else {
                None
            }
        });
        return roles_allow_any(user, roles, &["forms.view", "forms.manage"], form_handle);
    }

    // 4. Collection / entry paths & trusted built-in AI JSON collection metadata.
    if let Some(col) = norm_target.as_deref().and_then(extract_collection_from_path) {
        return user_can_view_collection(user, roles, col);
    }
    if let Some(col) = parsed_json
        .as_ref()
        .and_then(|v| v.get("collection").and_then(Value::as_str))
        .filter(|c| !c.is_empty())
    {
        return user_can_view_collection(user, roles, col);
    }
    if let Some(target) = norm_target.as_deref()
        && let Some(entry) = graph.entries_by_id.get(target)
    {
        return user_can_view_collection(user, roles, &entry.collection);
    }
    if log.action == "cp.ai.proposals.rejected"
        && log
            .diff_summary
            .as_deref()
            .is_some_and(|s| s.contains("seo_metadata"))
    {
        return actor_matches_user(log.actor_id.as_deref(), user.id);
    }

    // 5. Asset target paths (e.g., `stoke://assets/...`, `assets/...`, `<asset_root>/...`).
    if is_asset_related_log_by_path(norm_target.as_deref(), asset_root) {
        return can_view_assets;
    }

    // 5. Other path-scoped CMS resources (globals, taxonomies, navigations, trees, schemas, config).
    if let Some(target) = norm_target.as_deref() {
        if let Some(rest) = target.strip_prefix("content/globals/") {
            let Some(handle) = yaml_leaf_handle(rest) else {
                return false;
            };
            return roles_allow_any(
                user,
                roles,
                &["globals.view", "globals.edit", "globals.manage"],
                Some(handle),
            );
        }
        if let Some(rest) = target.strip_prefix("content/taxonomies/") {
            let first = rest.split('/').next().unwrap_or("");
            let Some(tax) = yaml_leaf_handle(first) else {
                return false;
            };
            return roles_allow_any(
                user,
                roles,
                &["taxonomies.view", "taxonomies.edit", "taxonomies.manage"],
                Some(tax),
            );
        }
        if let Some(rest) = target
            .strip_prefix("content/trees/navigations/")
            .or_else(|| target.strip_prefix("content/navigations/"))
        {
            let Some(handle) = yaml_leaf_handle(rest) else {
                return false;
            };
            return roles_allow_any(
                user,
                roles,
                &["navigations.view", "navigations.edit", "navigations.manage"],
                Some(handle),
            );
        }
        if let Some(rest) = target.strip_prefix("content/trees/collections/") {
            let Some(col) = yaml_leaf_handle(rest) else {
                return false;
            };
            return user_can_view_collection(user, roles, col);
        }
        if target.starts_with("blueprints/")
            || target.starts_with("fieldsets/")
            || target.starts_with("blocks/")
        {
            return roles_allow_permission(user, roles, "blueprints.manage", None);
        }
        if target.starts_with("config/") {
            return roles_allow_permission(user, roles, "settings.manage", None);
        }
    }

    // 6. Unattributed global AI SDK telemetry (`ai:invocation:*`) or unscoped rows without a
    //    verified resource path: visible only when directly attributed to the viewer themselves.
    actor_matches_user(log.actor_id.as_deref(), user.id)
}

async fn load_ai_inbox_snapshot(
    state: &AppState,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
) -> AiInboxSnapshot {
    load_ai_inbox_snapshot_with_cells(state, user, roles, cp_prefix, None, None).await
}

async fn load_ai_inbox_snapshot_with_cells(
    state: &AppState,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
    workflows_cell: Option<&OnceCell<Vec<AiActiveWorkflowDto>>>,
    proposals_cell: Option<&OnceCell<(Vec<AiAltTextProposalDto>, Vec<AiSeoProposalDto>)>>,
) -> AiInboxSnapshot {
    let now = Utc::now();
    let today = now.date_naive();
    let graph = state.content_store.load();
    let draft_only_policy = resolve_live_draft_only_policy(state).await;
    let can_manage_tokens = roles_allow_any(user, roles, MCP_TOKENS_MANAGE_PERMISSIONS, None);
    let has_global_reviews = user_has_global_review_access(user, roles);
    let has_global_activity = user_has_global_activity_access(user, roles);
    let can_view_assets = user_can_view_assets(user, roles);
    let asset_root = state
        .content_store
        .config()
        .storage
        .asset_root
        .trim_matches('/')
        .replace('\\', "/");

    // Fetch bounded MCP + Built-in AI audit logs directly in SQL so both sources appear in the
    // unified Activity stream (`frame:yldnzt3nrn`). Global admins get full-history SQL counts;
    // scoped viewers receive strictly RBAC-filtered activity rows and matching scoped metrics.
    let mcp_only_filter =
        AuditLog::actor_type.eq("mcp_agent") | AuditLog::action.starts_with("mcp.");
    let builtin_ai_filter = AuditLog::actor_type.eq("ai_sdk")
        | AuditLog::action.starts_with("ai.")
        | AuditLog::action.starts_with("cp.ai.");
    let combined_log_filter = mcp_only_filter.clone() | builtin_ai_filter.clone();

    let (
        mut total_calls,
        mut mcp_count,
        mut builtin_ai_count,
        mut total_calls_today,
        mut failed_count,
        awaiting_approval_count,
        mcp_logs,
    ) = if has_global_activity {
        let today_start_ts = chrono_to_jiff(
            today
                .and_hms_opt(0, 0, 0)
                .expect("00:00:00 is always valid")
                .and_utc(),
        )
        .unwrap_or_else(|_| laravel::now().timestamp());
        let metrics = db::query!(
            "SELECT \
                COUNT(*) AS total_calls, \
                CAST(COALESCE(SUM(CASE WHEN actor_type = 'mcp_agent' OR action LIKE 'mcp.%' THEN 1 ELSE 0 END), 0) AS BIGINT) AS mcp_count, \
                CAST(COALESCE(SUM(CASE WHEN actor_type = 'ai_sdk' OR action LIKE 'ai.%' OR action LIKE 'cp.ai.%' THEN 1 ELSE 0 END), 0) AS BIGINT) AS builtin_ai_count, \
                CAST(COALESCE(SUM(CASE WHEN created_at >= {today_start_ts} THEN 1 ELSE 0 END), 0) AS BIGINT) AS total_calls_today, \
                CAST(COALESCE(SUM(CASE WHEN outcome <> 'ok' AND outcome <> 'awaiting_approval' THEN 1 ELSE 0 END), 0) AS BIGINT) AS failed_count, \
                CAST(COALESCE(SUM(CASE WHEN outcome = 'awaiting_approval' THEN 1 ELSE 0 END), 0) AS BIGINT) AS awaiting_approval_count \
             FROM audit_logs \
             WHERE actor_type = 'mcp_agent' \
                OR action LIKE 'mcp.%' \
                OR actor_type = 'ai_sdk' \
                OR action LIKE 'ai.%' \
                OR action LIKE 'cp.ai.%'"
        )
        .select_as::<ActivityMetricsRow>()
        .await
        .ok()
        .and_then(|rows| rows.into_iter().next())
        .unwrap_or_default();
        let logs: Vec<AuditLog> = AuditLog::query()
            .filter(combined_log_filter)
            .order_by(AuditLog::id.desc())
            .limit(MAX_ACTIVITY_ROWS as u64)
            .get()
            .await
            .unwrap_or_default();
        (
            usize::try_from(metrics.total_calls).unwrap_or(0),
            usize::try_from(metrics.mcp_count).unwrap_or(0),
            usize::try_from(metrics.builtin_ai_count).unwrap_or(0),
            usize::try_from(metrics.total_calls_today).unwrap_or(0),
            usize::try_from(metrics.failed_count).unwrap_or(0),
            usize::try_from(metrics.awaiting_approval_count).unwrap_or(0),
            logs,
        )
    } else {
        let candidate_logs: Vec<AuditLog> = AuditLog::query()
            .filter(combined_log_filter)
            .order_by(AuditLog::id.desc())
            .limit((MAX_ACTIVITY_ROWS * 4) as u64)
            .get()
            .await
            .unwrap_or_default();
        let filtered: Vec<AuditLog> = candidate_logs
            .into_iter()
            .filter(|log| {
                user_can_view_activity_log(user, roles, log, &graph, can_view_assets, &asset_root)
            })
            .take(MAX_ACTIVITY_ROWS)
            .collect();
        (0, 0, 0, 0, 0, 0, filtered)
    };

    // Fetch pending (`in_review`) and recent decided editorial reviews directly in SQL with
    // eager-loaded `author` and `reviewer` relations, strictly scoped by collection RBAC unless
    // the caller holds global review/admin authority.
    let has_all_collections_view = has_global_reviews
        || roles_allow_any(
            user,
            roles,
            &[
                "entries.view",
                "entries.edit",
                "entries.publish",
                "entries.create",
            ],
            None,
        );

    let visible_collections: Vec<String> = if has_all_collections_view {
        Vec::new()
    } else {
        let mut set: HashSet<String> = graph
            .collections
            .keys()
            .filter(|col| user_can_view_collection(user, roles, col))
            .cloned()
            .collect();
        for role in roles {
            for granted in role.permissions_iter() {
                if let Some((_, scope)) = granted.trim().split_once(':') {
                    let s = scope.trim();
                    if !s.is_empty() && s != "*" && user_can_view_collection(user, roles, s) {
                        set.insert(s.to_owned());
                    }
                }
            }
        }
        set.into_iter().collect()
    };

    let (mut pending_reviews, held_count, mut decided_reviews) =
        if !has_all_collections_view && visible_collections.is_empty() {
            (Vec::new(), 0usize, Vec::new())
        } else {
            let mut pending_q = EditorialReview::query()
                .filter(EditorialReview::status.eq("in_review"))
                .with(EditorialReview::author)
                .with(EditorialReview::reviewer);
            if !has_all_collections_view {
                pending_q =
                    pending_q.filter(EditorialReview::collection.is_in(visible_collections.clone()));
            }
            let pending: Vec<EditorialReview> = pending_q
                .order_by(EditorialReview::id.desc())
                .limit(MAX_PENDING_REVIEWS as u64)
                .get()
                .await
                .unwrap_or_default();

            let held = if pending.len() >= MAX_PENDING_REVIEWS {
                let mut count_q =
                    EditorialReview::query().filter(EditorialReview::status.eq("in_review"));
                if !has_all_collections_view {
                    count_q = count_q
                        .filter(EditorialReview::collection.is_in(visible_collections.clone()));
                }
                usize::try_from(count_q.count().await.unwrap_or(pending.len() as u64))
                    .unwrap_or(pending.len())
            } else {
                pending.len()
            };

            let mut decided_q = EditorialReview::query()
                .filter(EditorialReview::status.ne("in_review"))
                .with(EditorialReview::author)
                .with(EditorialReview::reviewer);
            if !has_all_collections_view {
                decided_q =
                    decided_q.filter(EditorialReview::collection.is_in(visible_collections));
            }
            let decided: Vec<EditorialReview> = decided_q
                .order_by(EditorialReview::id.desc())
                .limit(MAX_DECIDED_REVIEWS as u64)
                .get()
                .await
                .unwrap_or_default();

            (pending, held, decided)
        };

    // Defense-in-depth RBAC filter on reviews before exposing any titles, notes, or diffs.
    if !has_global_reviews {
        pending_reviews.retain(|rev| user_can_view_collection(user, roles, &rev.collection));
        decided_reviews.retain(|rev| user_can_view_collection(user, roles, &rev.collection));
    }
    let held_count = if has_all_collections_view {
        held_count
    } else if pending_reviews.len() < MAX_PENDING_REVIEWS {
        pending_reviews.len()
    } else {
        held_count
    };

    // Build lookup from normalized entry source_path / entry_id -> newest visible in_review ID.
    let mut held_review_by_path: HashMap<String, i64> = HashMap::new();
    let mut held_review_by_entry_id: HashMap<String, i64> = HashMap::new();
    for rev in &pending_reviews {
        held_review_by_entry_id
            .entry(rev.entry_id.clone())
            .or_insert(rev.id);
        if let Some(entry) = graph.entries_by_id.get(&rev.entry_id) {
            let norm = entry.source_path.to_string_lossy().replace('\\', "/");
            held_review_by_path.entry(norm).or_insert(rev.id);
        }
    }

    // Keep pending drafts at the top followed by recent decided reviews.
    let mut selected_reviews: Vec<EditorialReview> =
        Vec::with_capacity(pending_reviews.len() + decided_reviews.len());
    selected_reviews.extend(pending_reviews);
    selected_reviews.extend(decided_reviews);

    // Resolve ONLY the `mcp_tokens` and `users` rows actually referenced by the bounded visible
    // audit logs or reviews (single batched query each, zero N+1).
    let mut referenced_token_ids: HashSet<i64> = HashSet::new();
    let mut referenced_user_ids: HashSet<i64> = HashSet::new();
    for log in &mcp_logs {
        if let Some(raw) = log.actor_id.as_deref() {
            if let Some(id) = parse_mcp_token_actor_id(raw) {
                referenced_token_ids.insert(id);
            } else if let Some(uid) = parse_user_actor_id(raw) {
                referenced_user_ids.insert(uid);
            }
        }
    }
    for rev in &selected_reviews {
        if let Some(raw) = extract_raw_actor_from_notes(rev.notes.as_deref()) {
            if let Some(id) = parse_mcp_token_actor_id(raw) {
                referenced_token_ids.insert(id);
            } else if let Some(uid) = parse_user_actor_id(raw) {
                referenced_user_ids.insert(uid);
            }
        }
    }
    let token_names: HashMap<String, String> = if referenced_token_ids.is_empty() {
        HashMap::new()
    } else {
        let ids: Vec<i64> = referenced_token_ids.into_iter().collect();
        McpToken::query()
            .filter(McpToken::id.is_in(ids))
            .get()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|t| (format!("mcp_token:{}", t.id), t.name))
            .collect()
    };
    let user_names: HashMap<i64, String> = if referenced_user_ids.is_empty() {
        HashMap::new()
    } else {
        let ids: Vec<i64> = referenced_user_ids.into_iter().collect();
        User::query()
            .filter(User::id.is_in(ids))
            .get()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|u| (u.id, u.name))
            .collect()
    };

    // Map normalized target_path -> latest MCP actor label (logs are already ordered `id DESC`).
    let mut latest_mcp_actor_by_path: HashMap<String, String> = HashMap::new();
    for log in &mcp_logs {
        if let Some(ref target) = log.target_path {
            let norm = target.trim().trim_start_matches('/').replace('\\', "/");
            if !norm.is_empty() && !latest_mcp_actor_by_path.contains_key(&norm) {
                let label =
                    resolve_audit_actor_label(log.actor_id.as_deref(), &token_names, &user_names);
                latest_mcp_actor_by_path.insert(norm, label);
            }
        }
    }

    // Batch-preload all referenced baseline revisions in a single `WHERE id IN (...)` query.
    let base_rev_ids: Vec<i64> = selected_reviews
        .iter()
        .filter_map(|rev| rev.base_revision_id)
        .collect::<HashSet<i64>>()
        .into_iter()
        .collect();
    let base_revisions: HashMap<i64, Revision> = if base_rev_ids.is_empty() {
        HashMap::new()
    } else {
        Revision::query()
            .filter(Revision::id.is_in(base_rev_ids))
            .get()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|row| (row.id, row))
            .collect()
    };

    let mut review_dtos = Vec::with_capacity(selected_reviews.len());
    for rev in &selected_reviews {
        let entry_opt = graph.entries_by_id.get(&rev.entry_id);
        let col_cfg = graph.collections.get(&rev.collection);
        let collection_title = col_cfg
            .map(|c| c.title.clone())
            .unwrap_or_else(|| rev.collection.clone());

        let (entry_title, entry_slug, entry_uri, entry_exists, after_data, after_body, bp_fields, entry_path) =
            if let Some(entry) = entry_opt {
                let bp = col_cfg.map(|col| {
                    resolve_blueprint_for_collection(&graph, col, Some(&entry.blueprint))
                });
                let resolved_fields = bp
                    .as_ref()
                    .map(|b| {
                        let dto = resolve_blueprint_dto(&graph, b);
                        dto.sections
                            .into_iter()
                            .flat_map(|s| s.fields)
                            .map(|f| AiDiffFieldDefDto {
                                handle: f.handle,
                                display: f.display,
                                field_type: f.field_type,
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

                (
                    entry_display_title(entry),
                    entry.slug.clone(),
                    entry.uri.clone(),
                    true,
                    field_map_to_json_value(&entry.data),
                    entry.body_markdown.clone().unwrap_or_default(),
                    resolved_fields,
                    Some(entry.source_path.to_string_lossy().replace('\\', "/")),
                )
            } else {
                (
                    rev.entry_id.clone(),
                    rev.entry_id.clone(),
                    None,
                    false,
                    Value::Object(Map::new()),
                    String::new(),
                    Vec::new(),
                    None,
                )
            };

        let (before_data, before_body_markdown) = if let Some(base_rev_id) = rev.base_revision_id
            && let Some(base_rev) = base_revisions.get(&base_rev_id)
            && let Ok(parsed) = parse_entry_snapshot(&base_rev.yaml_snapshot)
        {
            (
                field_map_to_json_value(&parsed.data),
                parsed.body_markdown.unwrap_or_default(),
            )
        } else {
            (Value::Object(Map::new()), String::new())
        };

        let notes_lower = rev
            .notes
            .as_deref()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let path_mcp_actor = entry_path
            .as_deref()
            .and_then(|p| latest_mcp_actor_by_path.get(p))
            .cloned();
        let is_ai_authored = rev.author_id.is_none()
            || notes_lower.contains("mcp")
            || notes_lower.contains("draft policy")
            || path_mcp_actor.is_some();

        let actor_label = if let Some(mcp_name) = path_mcp_actor {
            mcp_name
        } else if let Some(aid) = rev.author_id {
            rev.author
                .try_loaded()
                .and_then(|u| u.as_ref())
                .map(|u| u.name.clone())
                .unwrap_or_else(|| format!("User #{aid}"))
        } else if let Some(extracted) =
            extract_actor_from_notes(rev.notes.as_deref(), &token_names, &user_names)
        {
            extracted
        } else {
            "MCP Agent".to_owned()
        };

        let created_dt = jiff_to_chrono(rev.created_at).unwrap_or(now);
        let decided_at = rev
            .decided_at
            .and_then(|ts| jiff_to_chrono(ts).ok())
            .map(|dt| dt.to_rfc3339());

        let can_decide =
            rev.status == "in_review" && user_can_decide_ai_review(user, roles, rev);

        let (policy_banner_title, policy_banner_body) = if is_ai_authored {
            (
                "Downgraded to In Review by Draft-Only Policy".to_owned(),
                format!(
                    "{actor_label} asked to publish this entry. Draft-only policy or token scopes held it in review so an editor can approve or discard it."
                ),
            )
        } else {
            (
                "Submitted for Editorial Review".to_owned(),
                rev.notes
                    .clone()
                    .unwrap_or_else(|| format!("{actor_label} requested editorial review before publishing.")),
            )
        };

        review_dtos.push(AiReviewItemDto {
            id: rev.id,
            entry_id: rev.entry_id.clone(),
            collection: rev.collection.clone(),
            collection_title,
            site: rev.site.clone(),
            status: rev.status.clone(),
            entry_title,
            entry_slug,
            entry_uri,
            entry_exists,
            is_new_entry: rev.base_revision_id.is_none() && rev.base_etag.is_none(),
            is_ai_authored,
            actor_label,
            notes: rev.notes.clone(),
            feedback: rev.feedback.clone(),
            created_at: created_dt.to_rfc3339(),
            created_time_label: format_time_hms(created_dt),
            created_relative: format_relative_time(created_dt, now),
            decided_at,
            before_data,
            before_body_markdown,
            after_data,
            after_body_markdown: after_body,
            blueprint_fields: bp_fields,
            can_approve: can_decide && entry_exists,
            can_reject: can_decide,
            edit_url: format!(
                "{cp_prefix}/collections/{}/entries/{}",
                rev.collection, rev.entry_id
            ),
            approve_url: format!("{cp_prefix}/ai/reviews/{}/approve", rev.id),
            reject_url: format!("{cp_prefix}/ai/reviews/{}/reject", rev.id),
            policy_banner_title,
            policy_banner_body,
        });
    }

    // Project MCP & built-in AI activity timeline rows. For global admins, summary counts use
    // full-history SQL aggregates (including full-history `awaiting_approval` count) so all
    // counters share one consistent window; for scoped viewers, summary counts mirror the viewer's
    // filtered visible rows strictly.
    let mut scoped_passed_count = 0usize;

    let mut activity = Vec::with_capacity(mcp_logs.len().min(MAX_ACTIVITY_ROWS));
    for log in mcp_logs.iter().take(MAX_ACTIVITY_ROWS) {
        let created_dt = jiff_to_chrono(log.created_at).unwrap_or(now);
        let is_builtin_ai = log.actor_type == "ai_sdk"
            || log.action.starts_with("ai.")
            || log.action.starts_with("cp.ai.");
        let source = if is_builtin_ai {
            "builtin_ai".to_owned()
        } else {
            "mcp".to_owned()
        };

        let parsed_json: Option<Value> = if is_builtin_ai {
            log.diff_summary
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .filter(|v| v.is_object())
        } else {
            None
        };

        let actor_label = if is_builtin_ai {
            parsed_json
                .as_ref()
                .and_then(|v| v.get("requested_by").and_then(Value::as_str))
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    resolve_audit_actor_label(log.actor_id.as_deref(), &token_names, &user_names)
                })
        } else {
            resolve_audit_actor_label(log.actor_id.as_deref(), &token_names, &user_names)
        };

        let raw_transport = log
            .transport
            .as_deref()
            .unwrap_or(if is_builtin_ai { "laravel_ai" } else { "stdio" });
        let transport_badge = if is_builtin_ai {
            actor_label.clone()
        } else if raw_transport == "streamable_http" {
            format!("HTTP PAT: {actor_label}")
        } else {
            raw_transport.to_owned()
        };

        let norm_target = log
            .target_path
            .as_deref()
            .map(|p| p.trim().trim_start_matches('/').replace('\\', "/"))
            .filter(|s| !s.is_empty());

        let diff_summary_str = log.diff_summary.as_deref().unwrap_or("");
        let mentions_in_review = diff_summary_str.contains("InReview")
            || diff_summary_str.contains("in_review")
            || log.outcome == "awaiting_approval";

        let linked_review_id = norm_target
            .as_deref()
            .and_then(|p| held_review_by_path.get(p).copied())
            .or_else(|| {
                if mentions_in_review {
                    held_review_by_entry_id
                        .iter()
                        .find(|(eid, _)| diff_summary_str.contains(eid.as_str()))
                        .map(|(_, rid)| *rid)
                } else {
                    None
                }
            });

        let (status_kind, status_label) = if log.outcome == "awaiting_approval" {
            ("held".to_owned(), "Awaiting approval".to_owned())
        } else if log.outcome != "ok" {
            ("failed".to_owned(), "Failed".to_owned())
        } else if linked_review_id.is_some() && mentions_in_review {
            ("held".to_owned(), "Held in review".to_owned())
        } else if is_builtin_ai {
            ("passed".to_owned(), "Completed".to_owned())
        } else {
            ("passed".to_owned(), "Passed".to_owned())
        };

        if !has_global_activity {
            total_calls += 1;
            if created_dt.date_naive() == today {
                total_calls_today += 1;
            }
            if is_builtin_ai {
                builtin_ai_count += 1;
            } else {
                mcp_count += 1;
            }
            match status_kind.as_str() {
                "failed" => failed_count += 1,
                "passed" => scoped_passed_count += 1,
                _ => {}
            }
        }

        let model = parsed_json
            .as_ref()
            .and_then(|v| v.get("model").and_then(Value::as_str))
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let total_tokens = parsed_json
            .as_ref()
            .and_then(|v| v.get("total_tokens").and_then(Value::as_u64));
        let usage_label = format_ai_usage_label(model.as_deref(), total_tokens);

        let tool_name = if is_builtin_ai {
            humanize_builtin_ai_action(&log.action, parsed_json.as_ref())
        } else {
            clean_tool_name(&log.action)
        };

        let subtitle = if is_builtin_ai {
            build_builtin_ai_subtitle(&log.action, norm_target.as_deref(), parsed_json.as_ref())
        } else {
            norm_target
                .clone()
                .or_else(|| {
                    log.diff_summary
                        .clone()
                        .filter(|s| !s.trim().is_empty() && !s.trim().starts_with('{'))
                })
                .unwrap_or_else(|| tool_name.clone())
        };

        let summary_text = log
            .diff_summary
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| norm_target.clone())
            .unwrap_or_else(|| tool_name.clone());

        activity.push(McpActivityRowDto {
            id: log.id,
            source,
            tool_name,
            raw_action: log.action.clone(),
            actor_id: log.actor_id.clone(),
            actor_label,
            transport: raw_transport.to_owned(),
            transport_badge,
            target_path: norm_target,
            summary: summary_text,
            subtitle,
            outcome: log.outcome.clone(),
            status_kind,
            status_label,
            duration_ms: log.duration_ms,
            model,
            total_tokens,
            usage_label,
            created_at: created_dt.to_rfc3339(),
            created_time_label: format_time_hms(created_dt),
            created_day_group: format_day_group(created_dt, now),
            created_relative: format_relative_time(created_dt, now),
            linked_review_id: if mentions_in_review {
                linked_review_id
            } else {
                None
            },
        });
    }

    let workflows = match workflows_cell {
        Some(cell) => cell
            .get_or_init(|| async { load_active_ai_workflows(&graph, user, roles, cp_prefix, now).await })
            .await
            .clone(),
        None => load_active_ai_workflows(&graph, user, roles, cp_prefix, now).await,
    };
    let (alt_text_proposals, seo_proposals) = match proposals_cell {
        Some(cell) => cell
            .get_or_init(|| async {
                load_pending_ai_proposals(state, &graph, user, roles, cp_prefix, now).await
            })
            .await
            .clone(),
        None => load_pending_ai_proposals(state, &graph, user, roles, cp_prefix, now).await,
    };

    let active_workflows_count = workflows
        .iter()
        .filter(|w| matches!(w.status.as_str(), "pending" | "running" | "waiting"))
        .count();
    let alt_text_proposals_count = alt_text_proposals.len();
    let seo_proposals_count = seo_proposals.len();

    let passed_count = if has_global_activity {
        total_calls
            .saturating_sub(failed_count)
            .saturating_sub(awaiting_approval_count)
    } else {
        scoped_passed_count
    };

    AiInboxSnapshot {
        activity,
        reviews: review_dtos,
        workflows,
        alt_text_proposals,
        seo_proposals,
        summary: AiInboxSummaryDto {
            total_calls_today,
            total_calls,
            mcp_count,
            builtin_ai_count,
            held_count,
            failed_count,
            passed_count,
            alt_text_proposals_count,
            seo_proposals_count,
            active_workflows_count,
            draft_only_policy,
            can_manage_tokens,
        },
    }
}

fn format_ai_usage_label(model: Option<&str>, total_tokens: Option<u64>) -> Option<String> {
    let tok_label = total_tokens.filter(|&t| t > 0).map(|t| {
        if t >= 1_000 {
            #[allow(clippy::cast_precision_loss)]
            let k = t as f64 / 1_000.0;
            format!("{k:.1}k tokens")
        } else {
            format!("{t} tokens")
        }
    });
    match (model, tok_label) {
        (Some(m), Some(tok)) => Some(format!("{m} · {tok}")),
        (Some(m), None) => Some(m.to_owned()),
        (None, Some(tok)) => Some(tok),
        (None, None) => None,
    }
}

fn humanize_builtin_ai_action(raw: &str, json_summary: Option<&Value>) -> String {
    match raw {
        "cp.ai.assets.alt_text_bulk"
        | "ai.alt_text.staged"
        | "ai.alt_text.bulk"
        | "ai.alt_text.queued" => "Bulk alt text".to_owned(),
        "cp.ai.assets.alt_text" => "Asset alt text".to_owned(),
        "cp.ai.entries.translate" | "cp.ai.entries.translate_bulk" | "ai.translate.queued" => {
            "Draft missing locales".to_owned()
        }
        "ai.seo.proposed" | "ai.seo.bulk" | "ai.seo.queued" | "cp.ai.entries.seo_bulk" => {
            "Fill SEO metadata".to_owned()
        }
        "ai.classified" => "Editorial readiness check".to_owned(),
        "ai.transcription.generated" | "cp.ai.assets.transcribe" => {
            "Audio transcription".to_owned()
        }
        "ai.image.generated" | "cp.ai.assets.generate" => "Generate image".to_owned(),
        "ai.audio.generated" | "cp.ai.entries.narrate" => "Article narration".to_owned(),
        "ai.embeddings.generated" => "Index embeddings".to_owned(),
        "ai.tool.approval_requested" => "AI Studio edit".to_owned(),
        "ai.agent.prompted" => match json_summary
            .and_then(|v| v.get("agent").and_then(Value::as_str))
        {
            Some("SeoAssistantAgent") => "Fill SEO metadata".to_owned(),
            Some("TranslatorAgent") => "Draft missing locales".to_owned(),
            Some("AssetAltTextAgent") => "Asset alt text".to_owned(),
            Some("StokeEditorialAgent") => "AI Studio".to_owned(),
            Some(other) => other.to_owned(),
            None => "AI agent".to_owned(),
        },
        other => other
            .strip_prefix("cp.ai.")
            .or_else(|| other.strip_prefix("ai."))
            .unwrap_or(other)
            .replace('.', " "),
    }
}

fn build_builtin_ai_subtitle(
    raw: &str,
    target_path: Option<&str>,
    json_summary: Option<&Value>,
) -> String {
    if let Some(obj) = json_summary {
        if let Some(folder) = obj.get("folder").and_then(Value::as_str) {
            let count = obj
                .get("staged")
                .or_else(|| obj.get("total_items"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            return format!(
                "{folder} · {count} {}",
                if count == 1 { "image" } else { "images" }
            );
        }
        if let Some(col) = obj.get("collection").and_then(Value::as_str)
            && let Some(count) = obj
                .get("staged")
                .or_else(|| obj.get("total_items"))
                .or_else(|| obj.get("queued"))
                .and_then(Value::as_u64)
        {
            return format!(
                "{col} · {count} {}",
                if count == 1 { "entry" } else { "entries" }
            );
        }
        if let Some(count) = obj.get("input_count").and_then(Value::as_u64) {
            return format!("{count} embeddings");
        }
        if let Some(secs) = obj.get("audio_seconds").and_then(Value::as_f64)
            && secs > 0.0
        {
            return format!("{:.0}s audio", secs);
        }
        if let Some(tools) = obj.get("pending_tools").and_then(Value::as_array) {
            let names: Vec<&str> = tools
                .iter()
                .filter_map(|t| t.get("tool").and_then(Value::as_str))
                .collect();
            if !names.is_empty() {
                return format!("Awaiting approval: {}", names.join(", "));
            }
        }
    }
    if let Some(path) = target_path
        && !path.starts_with("ai:invocation:")
    {
        return path.to_owned();
    }
    raw.strip_prefix("cp.ai.")
        .or_else(|| raw.strip_prefix("ai."))
        .unwrap_or(raw)
        .to_owned()
}

#[derive(Debug, Default)]
struct LiveBatchStepProgress {
    processed: u64,
    succeeded: u64,
    failed: u64,
    total_tokens: u64,
    model: Option<String>,
}

async fn load_live_batch_step_progress(
    run_id: &str,
    step_prefix: &str,
    is_alt_batch: bool,
) -> Option<LiveBatchStepProgress> {
    #[derive(db::FromRow)]
    struct StepRow {
        name: String,
        status: String,
        output: Option<String>,
    }

    let rows: Vec<StepRow> = db::table("workflow_steps")
        .select(["name", "status", "output"])
        .filter(db::col("run_id").eq(run_id))
        .filter(db::col("kind").eq("step"))
        .order_by("id")
        .get()
        .await
        .ok()?;
    if rows.is_empty() {
        return None;
    }

    let mut progress = LiveBatchStepProgress::default();
    for row in rows {
        if !row.name.starts_with(step_prefix) {
            continue;
        }
        if row.status == "failed" {
            progress.processed += 1;
            progress.failed += 1;
            continue;
        }
        if row.status != "completed" {
            continue;
        }
        let Some(ref raw) = row.output else {
            continue;
        };
        if is_alt_batch {
            match serde_json::from_str::<BulkAltStepResult>(raw) {
                Ok(BulkAltStepResult::Staged { model, tokens, .. }) => {
                    progress.processed += 1;
                    progress.succeeded += 1;
                    progress.total_tokens = progress.total_tokens.saturating_add(tokens);
                    if !model.trim().is_empty() {
                        progress.model = Some(model);
                    }
                }
                Ok(BulkAltStepResult::Failed { .. }) => {
                    progress.processed += 1;
                    progress.failed += 1;
                }
                Ok(BulkAltStepResult::BudgetExhausted) | Err(_) => {}
            }
        } else {
            match serde_json::from_str::<BulkSeoStepResult>(raw) {
                Ok(BulkSeoStepResult::Staged { model, tokens, .. }) => {
                    progress.processed += 1;
                    progress.succeeded += 1;
                    progress.total_tokens = progress.total_tokens.saturating_add(tokens);
                    if !model.trim().is_empty() {
                        progress.model = Some(model);
                    }
                }
                Ok(BulkSeoStepResult::Failed { .. }) => {
                    progress.processed += 1;
                    progress.failed += 1;
                }
                Ok(BulkSeoStepResult::BudgetExhausted) | Err(_) => {}
            }
        }
    }

    (progress.processed > 0).then_some(progress)
}

async fn load_active_ai_workflows(
    graph: &stoke_core::store::ContentGraph,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
    now: DateTime<Utc>,
) -> Vec<AiActiveWorkflowDto> {
    let is_ai_admin = user.is_super_admin
        || roles_allow_any(user, roles, AI_TASK_ADMIN_PERMISSIONS, None);
    let can_view_assets = user_can_view_assets(user, roles);
    let can_edit_assets = roles_allow_any(user, roles, &["assets.edit", "assets.manage"], None);

    let owner_attr = user.id.to_string();
    let active_statuses = [
        WorkflowRunStatus::Waiting,
        WorkflowRunStatus::Running,
        WorkflowRunStatus::Pending,
    ];
    let terminal_statuses = [
        WorkflowRunStatus::Completed,
        WorkflowRunStatus::Failed,
        WorkflowRunStatus::Cancelled,
    ];

    let viewable_collections: Vec<&str> = if is_ai_admin {
        Vec::new()
    } else {
        graph
            .collections
            .keys()
            .map(String::as_str)
            .filter(|col| user_can_view_collection(user, roles, col))
            .collect()
    };
    let all_collections_visible =
        is_ai_admin || viewable_collections.len() == graph.collections.len();

    let mut active_filters: Vec<WorkflowRunFilter> = Vec::new();
    let mut recent_filters: Vec<WorkflowRunFilter> = Vec::new();

    // 1. Editorial task runs (scoped by `owner_user_id` for non-admins).
    for status in active_statuses {
        let mut f = WorkflowRunFilter::new()
            .workflow(AI_EDITORIAL_TASK_WORKFLOW_NAME)
            .status(status)
            .limit(8);
        if !is_ai_admin {
            f = f.attribute("owner_user_id", owner_attr.as_str());
        }
        active_filters.push(f);
    }
    for status in terminal_statuses {
        let mut f = WorkflowRunFilter::new()
            .workflow(AI_EDITORIAL_TASK_WORKFLOW_NAME)
            .status(status)
            .limit(8);
        if !is_ai_admin {
            f = f.attribute("owner_user_id", owner_attr.as_str());
        }
        recent_filters.push(f);
    }

    // 2. Bulk alt-text runs (only queried when the viewer can see assets).
    if is_ai_admin || can_view_assets {
        for status in active_statuses {
            active_filters.push(
                WorkflowRunFilter::new()
                    .workflow(AI_BULK_ALT_TEXT_WORKFLOW_NAME)
                    .status(status)
                    .limit(8),
            );
        }
        for status in terminal_statuses {
            recent_filters.push(
                WorkflowRunFilter::new()
                    .workflow(AI_BULK_ALT_TEXT_WORKFLOW_NAME)
                    .status(status)
                    .limit(8),
            );
        }
    }

    // 3. Collection-scoped AI workflows (`stoke.ai_translate`, `stoke.ai_bulk_seo`):
    //    push permitted `collection` attributes into SQL when the user has a narrow collection
    //    scope (<= 4 collections) or widen the window so unauthorized collections never crowd out
    //    permitted runs.
    if is_ai_admin || !viewable_collections.is_empty() {
        for wf_name in ["stoke.ai_translate", AI_BULK_SEO_WORKFLOW_NAME] {
            if !all_collections_visible && viewable_collections.len() <= 4 {
                for &col in &viewable_collections {
                    for status in active_statuses {
                        active_filters.push(
                            WorkflowRunFilter::new()
                                .workflow(wf_name)
                                .status(status)
                                .attribute("collection", col)
                                .limit(8),
                        );
                    }
                    for status in terminal_statuses {
                        recent_filters.push(
                            WorkflowRunFilter::new()
                                .workflow(wf_name)
                                .status(status)
                                .attribute("collection", col)
                                .limit(8),
                        );
                    }
                }
            } else {
                let per_status_limit = if all_collections_visible { 8 } else { 50 };
                for status in active_statuses {
                    active_filters.push(
                        WorkflowRunFilter::new()
                            .workflow(wf_name)
                            .status(status)
                            .limit(per_status_limit),
                    );
                }
                for status in terminal_statuses {
                    recent_filters.push(
                        WorkflowRunFilter::new()
                            .workflow(wf_name)
                            .status(status)
                            .limit(per_status_limit),
                    );
                }
            }
        }
    }

    // Execute active and recent workflow queries concurrently within the calling task so
    // `laravel::context::Context` stays active while avoiding 24 sequential round-trips.
    let (active_batches, recent_batches) = futures_util::future::join(
        join_all(active_filters.into_iter().map(WorkflowController::list_runs)),
        join_all(recent_filters.into_iter().map(WorkflowController::list_runs)),
    )
    .await;

    let mut active_runs = Vec::new();
    for runs in active_batches.into_iter().flatten() {
        active_runs.extend(runs);
    }
    let mut recent_runs = Vec::new();
    for runs in recent_batches.into_iter().flatten() {
        recent_runs.extend(runs);
    }

    active_runs.sort_by_key(|a| std::cmp::Reverse(a.created_at));
    recent_runs.sort_by_key(|a| std::cmp::Reverse(a.created_at));

    let mut seen_run_ids: HashSet<String> = HashSet::new();
    let mut combined = Vec::with_capacity(active_runs.len() + recent_runs.len());
    for run in active_runs.into_iter().chain(recent_runs) {
        if seen_run_ids.insert(run.id.clone()) {
            combined.push(run);
        }
    }

    let mut out = Vec::new();
    for run in combined {
        let is_active = matches!(
            run.status,
            WorkflowRunStatus::Pending | WorkflowRunStatus::Running | WorkflowRunStatus::Waiting
        );
        // Only show active workflows plus recently finished workflows from the last 24h.
        if !is_active && (now - run.created_at) > Duration::hours(24) {
            continue;
        }

        let owner_id = run
            .attributes
            .get("owner_user_id")
            .and_then(|raw| raw.parse::<i64>().ok());
        let is_owner = owner_id == Some(user.id);
        let col_attr = run
            .attributes
            .get("collection")
            .map(String::as_str)
            .filter(|s| !s.is_empty());

        match run.workflow.as_str() {
            AI_EDITORIAL_TASK_WORKFLOW_NAME => {
                if !is_owner && !is_ai_admin {
                    continue;
                }
            }
            AI_BULK_ALT_TEXT_WORKFLOW_NAME => {
                if !is_ai_admin && !can_view_assets {
                    continue;
                }
            }
            _ => {
                let can_view_col =
                    col_attr.is_some_and(|c| user_can_view_collection(user, roles, c));
                if !is_ai_admin && !can_view_col {
                    continue;
                }
            }
        }

        let task_id = run.attributes.get("task_id").cloned();
        let mut pending_approvals = Vec::new();
        let mut awaiting_approval = false;

        if run.workflow == AI_EDITORIAL_TASK_WORKFLOW_NAME
            && run.status == WorkflowRunStatus::Waiting
            && let Ok(run_id) = run.id.parse::<RunId>()
            && let Ok(Some(info)) = WorkflowController::find(run_id).await
            && info.waiting_for().next().is_some()
        {
            awaiting_approval = true;
            if let Some(round_str) = info.attributes().get("approval_round") {
                let step = approval_pause_step_name(round_str.parse().unwrap_or_default());
                pending_approvals = WorkflowController::step_output(run_id, &step)
                    .await
                    .ok()
                    .flatten()
                    .unwrap_or_default();
            }
        }

        let mut processed_items = run
            .attributes
            .get("processed_items")
            .and_then(|raw| raw.parse::<u64>().ok());
        let total_items = run
            .attributes
            .get("total_items")
            .and_then(|raw| raw.parse::<u64>().ok());
        let mut succeeded_items = run
            .attributes
            .get("succeeded_items")
            .and_then(|raw| raw.parse::<u64>().ok());
        let mut failed_items = run
            .attributes
            .get("failed_items")
            .and_then(|raw| raw.parse::<u64>().ok());
        let mut total_tokens = run
            .attributes
            .get("total_tokens")
            .and_then(|raw| raw.parse::<u64>().ok());
        let mut model = run
            .attributes
            .get("model")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());

        if run.status == WorkflowRunStatus::Running
            && matches!(
                run.workflow.as_str(),
                AI_BULK_ALT_TEXT_WORKFLOW_NAME | AI_BULK_SEO_WORKFLOW_NAME
            )
        {
            let is_alt = run.workflow == AI_BULK_ALT_TEXT_WORKFLOW_NAME;
            let prefix = if is_alt { "alt_item_" } else { "seo_item_" };
            if let Some(live) = load_live_batch_step_progress(&run.id, prefix, is_alt).await
                && live.processed > processed_items.unwrap_or(0)
            {
                processed_items = Some(live.processed);
                succeeded_items = Some(live.succeeded);
                failed_items = Some(live.failed);
                total_tokens = Some(live.total_tokens);
                if live.model.is_some() {
                    model = live.model;
                }
            }
        }

        let (kind, title, subtitle, can_cancel) = match run.workflow.as_str() {
            AI_EDITORIAL_TASK_WORKFLOW_NAME => {
                let site = run
                    .attributes
                    .get("site")
                    .map(String::as_str)
                    .unwrap_or("default");
                let task_label = task_id
                    .as_deref()
                    .map(|id| id.chars().take(10).collect::<String>())
                    .unwrap_or_else(|| run.id.chars().take(10).collect());
                let sub = if awaiting_approval {
                    format!(
                        "{} tool {} awaiting approval",
                        pending_approvals.len(),
                        if pending_approvals.len() == 1 {
                            "call"
                        } else {
                            "calls"
                        },
                    )
                } else {
                    format!("site: {site}")
                };
                (
                    "editorial_task".to_owned(),
                    format!("AI Studio task · {task_label}"),
                    sub,
                    is_active && (is_owner || is_ai_admin),
                )
            }
            AI_BULK_ALT_TEXT_WORKFLOW_NAME => {
                let folder = run
                    .attributes
                    .get("folder")
                    .map(String::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("assets");
                let processed = processed_items.unwrap_or(0);
                let total = total_items.unwrap_or(0);
                let succeeded = succeeded_items.unwrap_or(0);
                let failed = failed_items.unwrap_or(0);
                let attr_status = run
                    .attributes
                    .get("status")
                    .map(String::as_str)
                    .unwrap_or("");
                let sub = if attr_status == "budget_exhausted" {
                    format!("{processed}/{total} · daily token budget reached")
                } else if is_active {
                    if processed == 0 && total > 0 {
                        format!(
                            "{total} {} queued",
                            if total == 1 { "image" } else { "images" }
                        )
                    } else {
                        format!("{processed}/{total} images processed")
                    }
                } else if failed > 0 && succeeded > 0 {
                    format!("{succeeded} staged · {failed} failed")
                } else if failed > 0 {
                    format!("{failed} failed")
                } else {
                    format!(
                        "{succeeded} {} awaiting approval",
                        if succeeded == 1 {
                            "proposal"
                        } else {
                            "proposals"
                        }
                    )
                };
                (
                    "bulk_alt_text".to_owned(),
                    format!("Bulk alt text · {folder}"),
                    sub,
                    is_active && (is_ai_admin || can_edit_assets),
                )
            }
            AI_BULK_SEO_WORKFLOW_NAME => {
                let col_handle = col_attr.unwrap_or("entries");
                let col_title = graph
                    .collections
                    .get(col_handle)
                    .map(|c| c.title.as_str())
                    .unwrap_or(col_handle);
                let processed = processed_items.unwrap_or(0);
                let total = total_items.unwrap_or(0);
                let succeeded = succeeded_items.unwrap_or(0);
                let failed = failed_items.unwrap_or(0);
                let attr_status = run
                    .attributes
                    .get("status")
                    .map(String::as_str)
                    .unwrap_or("");
                let sub = if attr_status == "budget_exhausted" {
                    format!("{processed}/{total} · daily token budget reached")
                } else if is_active {
                    if processed == 0 && total > 0 {
                        format!(
                            "{total} {} queued",
                            if total == 1 { "entry" } else { "entries" }
                        )
                    } else {
                        format!("{processed}/{total} entries processed")
                    }
                } else if failed > 0 && succeeded > 0 {
                    format!("{succeeded} staged · {failed} failed")
                } else if failed > 0 {
                    format!("{failed} failed")
                } else {
                    format!(
                        "{succeeded} {} awaiting approval",
                        if succeeded == 1 {
                            "proposal"
                        } else {
                            "proposals"
                        }
                    )
                };
                let can_edit_col = col_attr.is_some_and(|c| {
                    roles_allow_permission(user, roles, "entries.edit", Some(c))
                });
                (
                    "bulk_seo".to_owned(),
                    format!("Bulk SEO metadata · {col_title}"),
                    sub,
                    is_active && (is_ai_admin || can_edit_col),
                )
            }
            _ => {
                let col = col_attr.unwrap_or("entry");
                let target = run
                    .attributes
                    .get("target_site")
                    .map(String::as_str)
                    .unwrap_or("locale");
                let sub = if run.status == WorkflowRunStatus::Completed {
                    "Draft awaiting review".to_owned()
                } else {
                    format!("{col} -> {}", target.to_ascii_uppercase())
                };
                let can_edit_col = col_attr.is_some_and(|c| {
                    roles_allow_permission(user, roles, "entries.edit", Some(c))
                });
                (
                    "translate".to_owned(),
                    format!(
                        "Draft missing locales · {col} ({})",
                        target.to_ascii_uppercase()
                    ),
                    sub,
                    is_active && (is_ai_admin || (is_owner && can_edit_col)),
                )
            }
        };

        let decide_url = task_id
            .as_deref()
            .map(|tid| format!("{cp_prefix}/api/ai/tasks/{tid}/decide"));

        let surfaced_status = if run.status == WorkflowRunStatus::Completed
            && matches!(
                run.attributes.get("status").map(String::as_str),
                Some("failed" | "budget_exhausted")
            )
        {
            "failed"
        } else {
            run.status.as_str()
        };

        out.push(AiActiveWorkflowDto {
            run_id: run.id.clone(),
            workflow: run.workflow,
            kind,
            task_id,
            title,
            subtitle,
            status: surfaced_status.to_owned(),
            awaiting_approval,
            pending_approvals,
            can_approve: awaiting_approval && is_owner,
            can_reject: awaiting_approval && (is_owner || is_ai_admin),
            can_cancel,
            decide_url,
            cancel_url: format!("{cp_prefix}/ai/workflows/{}/cancel", run.id),
            created_relative: format_relative_time(run.created_at, now),
            processed_items,
            total_items,
            succeeded_items,
            failed_items,
            model,
            total_tokens,
        });

        if out.len() >= 8 {
            break;
        }
    }

    out
}

pub(crate) fn extract_entry_seo_str(
    data: &indexmap::IndexMap<String, FieldValue>,
    keys: &[&str],
) -> Option<String> {
    for &key in keys {
        if let Some(FieldValue::String(s)) = data.get(key)
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_owned());
        }
        if let Some(FieldValue::Map(seo_obj)) = data.get("seo")
            && let Some(FieldValue::String(s)) = seo_obj.get(key)
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_owned());
        }
    }
    None
}

fn parse_mcp_token_actor_id(actor_id: &str) -> Option<i64> {
    actor_id
        .trim()
        .strip_prefix("mcp_token:")
        .and_then(|rest| rest.trim().parse::<i64>().ok())
}

fn resolve_audit_actor_label(
    actor_id: Option<&str>,
    token_names: &HashMap<String, String>,
    user_names: &HashMap<i64, String>,
) -> String {
    match actor_id {
        Some("local_stdio") => "stdio".to_owned(),
        Some(raw) => {
            if let Some(name) = token_names.get(raw) {
                return name.clone();
            }
            if let Some(uid) = parse_user_actor_id(raw)
                && let Some(name) = user_names.get(&uid)
            {
                return name.clone();
            }
            raw.to_owned()
        }
        None => "MCP Agent".to_owned(),
    }
}

fn extract_raw_actor_from_notes(notes: Option<&str>) -> Option<&str> {
    let text = notes?;
    let marker = "(actor: ";
    let start = text.find(marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find(')')?;
    let raw = rest[..end].trim();
    (!raw.is_empty()).then_some(raw)
}

fn extract_actor_from_notes(
    notes: Option<&str>,
    token_names: &HashMap<String, String>,
    user_names: &HashMap<i64, String>,
) -> Option<String> {
    let raw = extract_raw_actor_from_notes(notes)?;
    Some(resolve_audit_actor_label(Some(raw), token_names, user_names))
}

// =============================================================================
// HTTP Handlers — AI / MCP Inbox (`T5.7`)
// =============================================================================

/// `GET /cp/ai-inbox` — Real-time MCP Activity Log & Draft Approval Inbox (`frame:1f1inwko08`).
///
/// Wires Inertia `.live()` props (`activity`, `reviews`, `summary`) to both `McpActionLogged` and
/// `EditorialReviewUpdated` on `private-cp.ai.inbox`, sharing a single per-request `OnceCell` so
/// live reloads execute the SQL snapshot query once per request.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();
    let roles = load_user_roles(&user).await;
    let tokens_url = format!("{cp_prefix}/settings/tokens");

    let approve_all_alt_url = format!("{cp_prefix}/ai/proposals/approve-all");

    if wants_json_api(&request) {
        let snapshot = load_ai_inbox_snapshot(&state, &user, &roles, &cp_prefix).await;
        return Ok(json_no_store_strict(
            StatusCode::OK,
            json!({
                "activity": snapshot.activity,
                "reviews": snapshot.reviews,
                "workflows": snapshot.workflows,
                "altTextProposals": snapshot.alt_text_proposals,
                "seoProposals": snapshot.seo_proposals,
                "summary": snapshot.summary,
                "tokensUrl": tokens_url,
                "approveAllAltUrl": approve_all_alt_url,
            }),
        ));
    }

    // Keep `workflows` and `proposals` in their own per-request `OnceCell`s so lightweight batch
    // progress partial reloads (`only: ['workflows', 'altTextProposals', 'seoProposals', ...]`)
    // never execute full `audit_logs` / `editorial_reviews` / diff queries, while full renders
    // share the same cached results without duplicate work.
    let workflows_cell: Arc<OnceCell<Vec<AiActiveWorkflowDto>>> = Arc::new(OnceCell::new());
    let proposals_cell: Arc<OnceCell<(Vec<AiAltTextProposalDto>, Vec<AiSeoProposalDto>)>> =
        Arc::new(OnceCell::new());
    let snapshot_cell: Arc<OnceCell<AiInboxSnapshot>> = Arc::new(OnceCell::new());
    let state_arc = Arc::new((*state).clone());
    let user_arc = Arc::new(user);
    let roles_arc = Arc::new(roles);
    let cp_prefix_arc = Arc::new(cp_prefix);

    let cell_a = Arc::clone(&snapshot_cell);
    let wf_a = Arc::clone(&workflows_cell);
    let prop_a = Arc::clone(&proposals_cell);
    let s_a = Arc::clone(&state_arc);
    let u_a = Arc::clone(&user_arc);
    let r_a = Arc::clone(&roles_arc);
    let p_a = Arc::clone(&cp_prefix_arc);
    let activity_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<McpActivityRowDto> {
            let snap = cell_a
                .get_or_init(|| async move {
                    load_ai_inbox_snapshot_with_cells(
                        &s_a,
                        &u_a,
                        &r_a,
                        &p_a,
                        Some(&wf_a),
                        Some(&prop_a),
                    )
                    .await
                })
                .await;
            snap.activity.clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let cell_r = Arc::clone(&snapshot_cell);
    let wf_r = Arc::clone(&workflows_cell);
    let prop_r = Arc::clone(&proposals_cell);
    let s_r = Arc::clone(&state_arc);
    let u_r = Arc::clone(&user_arc);
    let r_r = Arc::clone(&roles_arc);
    let p_r = Arc::clone(&cp_prefix_arc);
    let reviews_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<AiReviewItemDto> {
            let snap = cell_r
                .get_or_init(|| async move {
                    load_ai_inbox_snapshot_with_cells(
                        &s_r,
                        &u_r,
                        &r_r,
                        &p_r,
                        Some(&wf_r),
                        Some(&prop_r),
                    )
                    .await
                })
                .await;
            snap.reviews.clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let wf_w = Arc::clone(&workflows_cell);
    let s_w = Arc::clone(&state_arc);
    let u_w = Arc::clone(&user_arc);
    let r_w = Arc::clone(&roles_arc);
    let p_w = Arc::clone(&cp_prefix_arc);
    let workflows_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<AiActiveWorkflowDto> {
            wf_w.get_or_init(|| async move {
                let graph = s_w.content_store.load();
                load_active_ai_workflows(&graph, &u_w, &r_w, &p_w, Utc::now()).await
            })
            .await
            .clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let prop_alt = Arc::clone(&proposals_cell);
    let s_alt = Arc::clone(&state_arc);
    let u_alt = Arc::clone(&user_arc);
    let r_alt = Arc::clone(&roles_arc);
    let p_alt = Arc::clone(&cp_prefix_arc);
    let alt_proposals_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<AiAltTextProposalDto> {
            prop_alt
                .get_or_init(|| async move {
                    let graph = s_alt.content_store.load();
                    load_pending_ai_proposals(&s_alt, &graph, &u_alt, &r_alt, &p_alt, Utc::now())
                        .await
                })
                .await
                .0
                .clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let prop_seo = Arc::clone(&proposals_cell);
    let s_seo = Arc::clone(&state_arc);
    let u_seo = Arc::clone(&user_arc);
    let r_seo = Arc::clone(&roles_arc);
    let p_seo = Arc::clone(&cp_prefix_arc);
    let seo_proposals_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<AiSeoProposalDto> {
            prop_seo
                .get_or_init(|| async move {
                    let graph = s_seo.content_store.load();
                    load_pending_ai_proposals(&s_seo, &graph, &u_seo, &r_seo, &p_seo, Utc::now())
                        .await
                })
                .await
                .1
                .clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let cell_s = Arc::clone(&snapshot_cell);
    let wf_s = Arc::clone(&workflows_cell);
    let prop_s = Arc::clone(&proposals_cell);
    let s_s = Arc::clone(&state_arc);
    let u_s = Arc::clone(&user_arc);
    let r_s = Arc::clone(&roles_arc);
    let p_s = Arc::clone(&cp_prefix_arc);
    let summary_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> AiInboxSummaryDto {
            let snap = cell_s
                .get_or_init(|| async move {
                    load_ai_inbox_snapshot_with_cells(
                        &s_s,
                        &u_s,
                        &r_s,
                        &p_s,
                        Some(&wf_s),
                        Some(&prop_s),
                    )
                    .await
                })
                .await;
            snap.summary.clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let mut resp = render_cp(
        "AiInbox/Index",
        props! {
            activity => activity_prop,
            reviews => reviews_prop,
            workflows => workflows_prop,
            altTextProposals => alt_proposals_prop,
            seoProposals => seo_proposals_prop,
            summary => summary_prop,
            tokensUrl => tokens_url,
            approveAllAltUrl => approve_all_alt_url,
        },
    )
    .into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store, max-age=0"),
    );
    resp.headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    Ok(resp)
}

/// `POST /cp/ai/reviews/{id}/approve` — Atomically approve an AI/editorial draft review and publish
/// the entry to disk, invalidating HTML caches, firing webhooks, and broadcasting updates.
pub async fn approve_review(
    Params(review_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    let Some(review) = EditorialReview::find(review_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("Editorial review #{review_id} not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !user_has_global_review_access(&user, &roles)
        && !user_can_view_collection(&user, &roles, &review.collection)
    {
        return Ok(not_found_response(
            &request,
            &format!("Editorial review #{review_id} not found."),
        ));
    }
    if !user_can_decide_ai_review(&user, &roles, &review) {
        return Ok(forbidden_response(
            &user,
            &request,
            &cp_prefix,
            "reviews.approve",
            Some(&review.collection),
            "AI / MCP Inbox",
            "approve and publish AI-authored drafts",
            Some("ai-inbox"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: ReviewActionPayload = parse_optional_json_payload(&request)?;
    let feedback = payload
        .feedback
        .or(payload.reason)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if let Some(ref fb) = feedback
        && fb.chars().count() > MAX_REASON_CHARS
    {
        return handle_validation_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_feedback",
            vec![FieldError::new(
                "feedback",
                format!("Review note must be at most {MAX_REASON_CHARS} characters."),
            )],
        );
    }

    if review.status != "in_review" {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "review_already_decided",
                "status": review.status,
                "message": "This draft review has already been decided.",
            }),
        ));
    }

    // Verify target entry still exists and passes Blueprint validation BEFORE claiming the review
    // so validation errors return `422` cleanly without committing `editorial_reviews.status = 'approved'`.
    {
        let graph = state.content_store.load();
        let Some(existing) = graph
            .entries_by_id
            .get(&review.entry_id)
            .filter(|e| e.collection == review.collection && e.site == review.site)
        else {
            return Ok(not_found_response(
                &request,
                &format!(
                    "Entry '{}' referenced by review #{review_id} no longer exists on disk.",
                    review.entry_id
                ),
            ));
        };

        if existing.status != EntryStatus::Published {
            let collection_title = graph
                .collections
                .get(&existing.collection)
                .map_or(existing.collection.as_str(), |c| c.title.as_str());
            let validate_input = UpsertEntryInput {
                id: Some(existing.id.clone()),
                collection: existing.collection.clone(),
                blueprint: Some(existing.blueprint.clone()),
                site: Some(existing.site.clone()),
                origin_id: existing.origin_id.clone(),
                slug: existing.slug.clone(),
                status: EntryStatus::Published,
                published_at: existing.published_at.or_else(|| Some(Utc::now())),
                updated_at: None,
                updated_by: Some(user.name.clone()),
                data: existing.data.clone(),
                body_markdown: existing.body_markdown.clone(),
                expected_etag: None,
                coercion_options: CoercionOptions::default(),
            };
            match state.content_store.validate_entry_input(&validate_input) {
                Ok(diagnostics) if !diagnostics.is_empty() => {
                    let errs = map_store_error_to_field_errors(
                        &StoreError::ValidationFailed { diagnostics },
                        collection_title,
                        &existing.slug,
                    )
                    .unwrap_or_else(|| {
                        vec![FieldError::new(
                            "data",
                            "Entry failed blueprint validation.",
                        )]
                    });
                    return handle_validation_error(
                        &request,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "validation_failed",
                        errs,
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    if let Some(errs) =
                        map_store_error_to_field_errors(&err, collection_title, &existing.slug)
                    {
                        return handle_validation_error(
                            &request,
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "validation_failed",
                            errs,
                        );
                    }
                    return Err(io::Error::other(err.to_string()).into());
                }
            }
        }
    }

    // Atomically transition `in_review -> approved` inside a `BEGIN IMMEDIATE` transaction
    // observed via `db::observe_transaction`; workflow resume, disk publish, cache invalidations,
    // and Reverb broadcasts run strictly after `TransactionOutcome::Committed`.
    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let reviewer_id = user.id;
    let feedback_for_tx = feedback.clone();
    let decision = ReviewDecision::Approved {
        reviewer_id: user.id,
        feedback: feedback.clone(),
    };

    let (claim_result, tx_outcome): (Result<(), String>, Option<db::TransactionOutcome>) =
        execute_observed_transaction(async move |_tx| {
            let feedback_ref = feedback_for_tx.as_deref();
            let claim = db::query!(
                "UPDATE editorial_reviews SET status = 'approved', reviewer_id = {reviewer_id}, feedback = {feedback_ref}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {review_id} AND status = 'in_review'"
            )
            .update()
            .await?;

            if claim == 0 {
                let current_status = EditorialReview::find(review_id)
                    .await?
                    .map_or_else(|| "unknown".to_owned(), |r| r.status);
                return Ok(Err(current_status));
            }

            Ok(Ok(()))
        })
        .await?;

    let committed = tx_outcome == Some(db::TransactionOutcome::Committed);

    if let Err(current_status) = claim_result {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "review_already_decided",
                "status": current_status,
                "message": "This draft review has already been decided.",
            }),
        ));
    }

    if !committed {
        return Err(io::Error::other("editorial review approval transaction did not commit").into());
    }

    // Resume durable `EditorialApprovalWorkflow` strictly after commit if one is suspended on
    // this review token; log failures explicitly while still running the idempotent apply below.
    if let Err(err) =
        WorkflowController::resume_typed(review_token::<ReviewDecision>(review_id), decision.clone())
            .await
    {
        tracing::warn!(
            target: "stoke::ai_inbox",
            review_id,
            error = %err,
            "failed to resume editorial approval workflow after AI inbox approval"
        );
    }

    // Apply synchronously and idempotently strictly after commit so public route is immediately
    // 200 OK even without an external queue worker running (also handles MCP reviews without a
    // workflow run).
    let outcome = Box::pin(apply_review_decision_idempotent(
        &state,
        review_id,
        Some(decision),
    ))
    .await?;

    let updated_entry = state
        .content_store
        .load()
        .entries_by_id
        .get(&review.entry_id)
        .cloned();
    let title = updated_entry
        .as_deref()
        .map(entry_display_title)
        .unwrap_or_else(|| review.entry_id.clone());
    let msg = format!("Approved and published \"{title}\".");

    if wants_json_api(&request) {
        return Ok(json_no_store_strict(
            StatusCode::OK,
            json!({
                "ok": true,
                "reviewId": review_id,
                "entryId": review.entry_id,
                "status": "approved",
                "outcome": outcome,
                "uri": updated_entry.as_ref().and_then(|e| e.uri.clone()),
                "message": msg,
            }),
        ));
    }

    inertia.flash("success", msg);
    Ok(Redirect::to(format!("{cp_prefix}/ai-inbox")).into_response())
}

/// `POST /cp/ai/reviews/{id}/reject` — Reject an AI/editorial draft review.
///
/// - If the review modified an existing entry (`base_revision_id` present), atomically restores
///   the prior baseline snapshot and broadcasts `EntrySaved` + `EditorialReviewUpdated`.
/// - If the review referenced a pre-existing entry (`base_etag` present) without a revertable
///   baseline revision snapshot (`base_revision_id` absent), marks the review rejected while
///   keeping the entry file intact on disk and recording an audit note.
/// - If the review created a brand-new AI draft (both `base_revision_id` and `base_etag` absent),
///   checks backlinks (returning `409 Conflict` unless `force: true`), deletes the entry cleanly
///   from disk and operational tables, and broadcasts `EditorialReviewUpdated`. An entry that has
///   since been published or scheduled is no longer a draft to discard, so only the review is closed.
pub async fn reject_review(
    Params(review_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    let Some(review) = EditorialReview::find(review_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("Editorial review #{review_id} not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !user_has_global_review_access(&user, &roles)
        && !user_can_view_collection(&user, &roles, &review.collection)
    {
        return Ok(not_found_response(
            &request,
            &format!("Editorial review #{review_id} not found."),
        ));
    }
    if !user_can_decide_ai_review(&user, &roles, &review) {
        return Ok(forbidden_response(
            &user,
            &request,
            &cp_prefix,
            "reviews.approve",
            Some(&review.collection),
            "AI / MCP Inbox",
            "reject or discard AI-authored drafts",
            Some("ai-inbox"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: ReviewActionPayload = parse_optional_json_payload(&request)?;
    let reason = payload
        .reason
        .or(payload.feedback)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if let Some(ref r) = reason
        && r.chars().count() > MAX_REASON_CHARS
    {
        return handle_validation_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_reason",
            vec![FieldError::new(
                "reason",
                format!("Rejection reason must be at most {MAX_REASON_CHARS} characters."),
            )],
        );
    }

    if review.status != "in_review" {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "review_already_decided",
                "status": review.status,
                "message": "This draft review has already been decided.",
            }),
        ));
    }

    // Pre-check backlinks BEFORE mutating review status ONLY when discarding a brand-new AI draft
    // (both `base_revision_id` and `base_etag` are `None`). Reviews with `base_etag.is_some()` and
    // `base_revision_id.is_none()` represent pre-existing entries without a saved SQL snapshot and
    // must NEVER be deleted from disk on reject.
    let graph = state.content_store.load();
    let existing_entry = graph.entries_by_id.get(&review.entry_id).cloned();
    let is_brand_new_draft = review.base_revision_id.is_none() && review.base_etag.is_none();
    let went_live = review.base_revision_id.is_none()
        && existing_entry.as_deref().is_some_and(|entry| is_live(entry.status));
    let will_discard_new_entry = is_brand_new_draft && existing_entry.is_some() && !went_live;

    if will_discard_new_entry {
        let backlinks = collect_backlinks_for_targets(
            &graph,
            std::slice::from_ref(&review.entry_id),
            &cp_prefix,
        );
        if !backlinks.is_empty() && !payload.force {
            return Ok(json_no_store_strict(
                StatusCode::CONFLICT,
                json!({
                    "ok": false,
                    "error": "backlinks_exist",
                    "backlinks": backlinks,
                    "message": format!(
                        "Cannot discard this draft because {} other item(s) link to it. Pass force: true to discard anyway.",
                        backlinks.len()
                    ),
                }),
            ));
        }
    }

    // Keep the `BEGIN IMMEDIATE` transaction strictly SQL-only: claim `editorial_reviews`, load
    // the baseline revision snapshot (if any), and delete any active `entry_schedules` row.
    // Flat-file `upsert_entry` (revert) / `delete_entry` (discard), autosave/localization/audit
    // cleanup, workflow cancellations, cache invalidations, auto-commit, and Reverb broadcasts run
    // strictly after `TransactionOutcome::Committed` so disk I/O never runs inside an open DB tx.
    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let title = existing_entry
        .as_deref()
        .map(entry_display_title)
        .unwrap_or_else(|| review.entry_id.clone());

    struct RejectPostCommit {
        state: AppState,
        user: User,
        review_id: i64,
        review_entry_id: String,
        review_collection: String,
        review_site: String,
        review_base_revision_id: Option<i64>,
        review_base_etag: Option<String>,
        review_workflow_run_id: Option<String>,
        reason: Option<String>,
        title: String,
        base_rev_snapshot: Option<String>,
        superseded_schedule_run_id: Option<String>,
        result_slot: Arc<Mutex<Option<Result<&'static str, String>>>>,
    }

    let result_slot: Arc<Mutex<Option<Result<&'static str, String>>>> = Arc::new(Mutex::new(None));
    let tx_state = (*state).clone();
    let tx_user = user.clone();
    let tx_review = review.clone();
    let tx_reason = reason.clone();
    let tx_title = title.clone();
    let slot_for_post = Arc::clone(&result_slot);

    let claimed: bool = run_observed_transaction(
        async move |_tx| {
            let reviewer_id = tx_user.id;
            let reason_ref = tx_reason.as_deref();
            let claim = db::query!(
                "UPDATE editorial_reviews SET status = 'rejected', reviewer_id = {reviewer_id}, feedback = {reason_ref}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {review_id} AND status = 'in_review'"
            )
            .update()
            .await?;

            if claim == 0 {
                return Ok((false, None));
            }

            let base_rev_snapshot = if let Some(base_rev_id) = tx_review.base_revision_id {
                Revision::find(base_rev_id).await?.map(|rev| rev.yaml_snapshot)
            } else {
                None
            };

            let superseded_schedule_run_id = if went_live {
                None
            } else {
                delete_active_schedule_in_tx(&tx_review.entry_id, &tx_review.site)
                    .await?
                    .flatten()
            };

            let post = RejectPostCommit {
                state: tx_state,
                user: tx_user,
                review_id,
                review_entry_id: tx_review.entry_id,
                review_collection: tx_review.collection,
                review_site: tx_review.site,
                review_base_revision_id: tx_review.base_revision_id,
                review_base_etag: tx_review.base_etag,
                review_workflow_run_id: tx_review.workflow_run_id,
                reason: tx_reason,
                title: tx_title,
                base_rev_snapshot,
                superseded_schedule_run_id,
                result_slot: slot_for_post,
            };
            Ok((true, Some(post)))
        },
        |maybe_post| async move {
            let Some(post) = maybe_post else {
                return;
            };

            let _ = WorkflowController::cancel_by_id_str(
                post.review_workflow_run_id.as_deref(),
                "rejected_in_ai_inbox",
            )
            .await;
            let _ = WorkflowController::cancel_by_id_str(
                post.superseded_schedule_run_id.as_deref(),
                "ai_rejected",
            )
            .await;

            let current_entry = post
                .state
                .content_store
                .load()
                .entries_by_id
                .get(&post.review_entry_id)
                .filter(|entry| {
                    entry.collection == post.review_collection && entry.site == post.review_site
                })
                .cloned();

            let mut action_taken: &'static str = "rejected";

            if let Some(base_rev_id) = post.review_base_revision_id {
                let mut reverted = false;
                if let Some(current_entry) = current_entry
                    && let Some(ref yaml_snapshot) = post.base_rev_snapshot
                    && let Ok(parsed) = parse_entry_snapshot(yaml_snapshot)
                {
                    let before_hash = current_entry.content_hash.clone();
                    match post
                        .state
                        .content_store
                        .upsert_entry(UpsertEntryInput {
                            id: Some(current_entry.id.clone()),
                            collection: current_entry.collection.clone(),
                            blueprint: parsed
                                .blueprint
                                .clone()
                                .or_else(|| Some(current_entry.blueprint.clone())),
                            site: Some(current_entry.site.clone()),
                            origin_id: parsed.origin_id.clone(),
                            slug: parsed
                                .slug
                                .clone()
                                .unwrap_or_else(|| current_entry.slug.clone()),
                            status: parsed.status.unwrap_or(current_entry.status),
                            published_at: parsed.published_at,
                            updated_at: None,
                            updated_by: Some(post.user.name.clone()),
                            data: parsed.data,
                            body_markdown: parsed.body_markdown,
                            expected_etag: None,
                            coercion_options: CoercionOptions::default(),
                        })
                        .await
                    {
                        Ok(restored) => {
                            reverted = true;
                            action_taken = "reverted";
                            let restored_title = entry_display_title(&restored);
                            let rel = restored.source_path.to_string_lossy().replace('\\', "/");
                            record_entry_revision_best_effort(
                                &post.state,
                                &restored,
                                Some(post.user.id),
                                Some(format!(
                                    "Reverted AI draft review #{} to baseline revision #{base_rev_id}",
                                    post.review_id
                                )),
                            )
                            .await;
                            record_cp_audit(
                                &post.user,
                                "cp.ai_inbox.review_rejected",
                                Some(rel.clone()),
                                Some(format!(
                                    "Rejected review #{} and reverted '{restored_title}' to baseline{}",
                                    post.review_id,
                                    post.reason
                                        .as_deref()
                                        .map(|r| format!(": {r}"))
                                        .unwrap_or_default()
                                )),
                                Some(before_hash),
                                Some(restored.content_hash.clone()),
                            )
                            .await;

                            post.state
                                .html_cache
                                .invalidate_tag(&format!("entry:{}", restored.id));
                            post.state
                                .html_cache
                                .invalidate_tag(&format!("collection:{}", restored.collection));
                            if let Ok(mut guard) = post.state.sitemap_cache.write() {
                                guard.clear();
                            }
                            post.state
                                .auto_commit_if_enabled(
                                    &[rel],
                                    &restored.collection,
                                    "reject-revert",
                                    &restored.slug,
                                    &stoke_git::GitAuthor::new(&post.user.name, &post.user.email),
                                )
                                .await;
                            broadcast_entry_saved(&restored, &restored_title).await;
                        }
                        Err(err) => {
                            tracing::warn!(
                                target: "stoke::ai_inbox",
                                review_id = post.review_id,
                                base_rev_id,
                                error = %err,
                                "failed to revert AI draft review to baseline revision"
                            );
                        }
                    }
                }
                if !reverted {
                    record_cp_audit(
                        &post.user,
                        "cp.ai_inbox.review_rejected",
                        None,
                        Some(format!(
                            "Rejected review #{} (baseline revision #{base_rev_id} could not be restored)",
                            post.review_id
                        )),
                        None,
                        None,
                    )
                    .await;
                }
            } else if post.review_base_etag.is_some() {
                // Pre-existing entry (`base_etag` recorded) without a saved baseline revision
                // snapshot (e.g., human `submit_for_review` on a Git-tracked entry or crash-
                // recovered review without a SQL snapshot): NEVER delete from disk — mark the
                // review rejected, keep the file intact, and record an audit note.
                let target_path = current_entry
                    .as_ref()
                    .map(|entry| entry.source_path.to_string_lossy().replace('\\', "/"));
                let summary = if current_entry.is_some() {
                    format!(
                        "Rejected review #{} and kept '{}' intact (no revertable baseline revision snapshot existed){}",
                        post.review_id,
                        post.title,
                        post.reason
                            .as_deref()
                            .map(|r| format!(": {r}"))
                            .unwrap_or_default()
                    )
                } else {
                    format!(
                        "Rejected review #{} (no revertable baseline revision snapshot existed; entry absent){}",
                        post.review_id,
                        post.reason
                            .as_deref()
                            .map(|r| format!(": {r}"))
                            .unwrap_or_default()
                    )
                };
                record_cp_audit(
                    &post.user,
                    "cp.ai_inbox.review_rejected",
                    target_path,
                    Some(summary),
                    None,
                    None,
                )
                .await;
            } else if let Some(current_entry) =
                current_entry.as_ref().filter(|entry| is_live(entry.status))
            {
                record_cp_audit(
                    &post.user,
                    "cp.ai_inbox.review_rejected",
                    Some(current_entry.source_path.to_string_lossy().replace('\\', "/")),
                    Some(format!(
                        "Rejected review #{} and kept '{}', which is already live",
                        post.review_id, post.title
                    )),
                    None,
                    None,
                )
                .await;
            } else if let Some(current_entry) = current_entry {
                // Brand-new AI draft with no prior saved baseline -> discard cleanly from disk.
                let before_hash = current_entry.content_hash.clone();
                let rel = current_entry.source_path.to_string_lossy().replace('\\', "/");
                if let Err(err) = post
                    .state
                    .content_store
                    .delete_entry(&current_entry.id, None)
                    .await
                {
                    *post
                        .result_slot
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) =
                        Some(Err(format!("failed to discard AI draft: {err}")));
                    broadcast_review_updated(
                        post.review_id,
                        &post.review_entry_id,
                        &post.review_collection,
                        &post.review_site,
                        "rejected",
                        Some(post.user.id),
                    )
                    .await;
                    return;
                }

                action_taken = "discarded";
                delete_all_autosaves_for_entry(&current_entry.id).await;
                cleanup_entry_workflows_on_delete(&current_entry.id, &current_entry.site).await;
                delete_localization_states_for_entry(&current_entry.id).await;
                {
                    let entry_id_key = current_entry.id.clone();
                    let now_ts =
                        chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
                    let _ = db::transaction(async move |_tx| {
                        db::query!(
                            "UPDATE ai_proposals SET status = 'rejected', decided_at = {now_ts}, updated_at = {now_ts} WHERE kind = 'seo_metadata' AND status = 'pending' AND target_key = {entry_id_key}"
                        )
                        .update()
                        .await
                    })
                    .await;
                }
                record_cp_audit(
                    &post.user,
                    "cp.ai_inbox.review_rejected",
                    Some(rel.clone()),
                    Some(format!(
                        "Rejected and discarded AI draft '{}' (review #{}){}",
                        post.title,
                        post.review_id,
                        post.reason
                            .as_deref()
                            .map(|r| format!(": {r}"))
                            .unwrap_or_default()
                    )),
                    Some(before_hash),
                    None,
                )
                .await;

                post.state
                    .html_cache
                    .invalidate_tag(&format!("entry:{}", current_entry.id));
                post.state
                    .html_cache
                    .invalidate_tag(&format!("collection:{}", current_entry.collection));
                if let Ok(mut guard) = post.state.sitemap_cache.write() {
                    guard.clear();
                }
                post.state
                    .auto_commit_if_enabled(
                        &[rel],
                        &current_entry.collection,
                        "reject-discard",
                        &current_entry.slug,
                        &stoke_git::GitAuthor::new(&post.user.name, &post.user.email),
                    )
                    .await;
            } else {
                record_cp_audit(
                    &post.user,
                    "cp.ai_inbox.review_rejected",
                    None,
                    Some(format!(
                        "Marked review #{} rejected (entry absent)",
                        post.review_id
                    )),
                    None,
                    None,
                )
                .await;
            }

            broadcast_review_updated(
                post.review_id,
                &post.review_entry_id,
                &post.review_collection,
                &post.review_site,
                "rejected",
                Some(post.user.id),
            )
            .await;

            *post
                .result_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(Ok(action_taken));
        },
    )
    .await?;

    if !claimed {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "review_already_decided",
                "message": "This draft review has already been decided.",
            }),
        ));
    }

    let post_outcome = result_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let action_taken = match post_outcome {
        Some(Ok(action)) => action,
        Some(Err(err_msg)) => return Err(io::Error::other(err_msg).into()),
        None => "rejected",
    };

    let msg = match action_taken {
        "discarded" => format!("Rejected and discarded \"{title}\"."),
        "reverted" => format!("Rejected draft and reverted \"{title}\" to its previous version."),
        _ => format!("Rejected review for \"{title}\"."),
    };

    if wants_json_api(&request) {
        return Ok(json_no_store_strict(
            StatusCode::OK,
            json!({
                "ok": true,
                "reviewId": review_id,
                "entryId": review.entry_id,
                "status": "rejected",
                "action": action_taken,
                "message": msg,
            }),
        ));
    }

    inertia.flash("success", msg);
    Ok(Redirect::to(format!("{cp_prefix}/ai-inbox")).into_response())
}

// =============================================================================
// HTTP Handlers — MCP Token Manager (`frame:g9a0kmamko`, `2k6d5bpipq`, `0ng9zwo0tn`)
// =============================================================================

fn project_token_row(tok: &McpToken, now: DateTime<Utc>, cp_prefix: &str) -> McpTokenRowDto {
    let is_revoked = tok.revoked_at.is_some();
    let expires_dt = tok.expires_at.and_then(|ts| jiff_to_chrono(ts).ok());
    let is_expired = !is_revoked && expires_dt.is_some_and(|exp| exp <= now);
    let status = if is_revoked {
        "revoked"
    } else if is_expired {
        "expired"
    } else {
        "active"
    };

    let last_used_dt = tok.last_used_at.and_then(|ts| jiff_to_chrono(ts).ok());
    let last_used_label = last_used_dt
        .map(|dt| format_table_timestamp(dt, now))
        .unwrap_or_else(|| "Never".to_owned());
    let created_dt = jiff_to_chrono(tok.created_at).unwrap_or(now);

    McpTokenRowDto {
        id: tok.id,
        name: tok.name.clone(),
        token_prefix: tok.token_prefix.clone(),
        scopes: tok.scope_list(),
        draft_only: tok.draft_only,
        rate_limit_rpm: tok.rate_limit_rpm,
        last_used_at: last_used_dt.map(|dt| dt.to_rfc3339()),
        last_used_label,
        expires_at: expires_dt.map(|dt| dt.to_rfc3339()),
        expires_label: format_token_expiry(expires_dt, is_revoked),
        revoked_at: tok
            .revoked_at
            .and_then(|ts| jiff_to_chrono(ts).ok())
            .map(|dt| dt.to_rfc3339()),
        status: status.to_owned(),
        created_at: created_dt.to_rfc3339(),
        revoke_url: format!("{cp_prefix}/settings/tokens/{}", tok.id),
    }
}

/// `GET /cp/settings/tokens` — MCP Personal Access Token Manager (`frame:g9a0kmamko`).
///
/// Strictly omits `token_hash` and plaintext tokens from all responses and enforces
/// `Cache-Control: private, no-store` on API responses.
pub async fn tokens_index(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();
    let now = Utc::now();

    let mut raw_tokens = McpToken::query().get().await.unwrap_or_default();
    // Active tokens first (newest first), then expired/revoked (newest first).
    raw_tokens.sort_by(|a, b| {
        let a_active = a.is_active();
        let b_active = b.is_active();
        b_active.cmp(&a_active).then_with(|| b.id.cmp(&a.id))
    });

    let tokens: Vec<McpTokenRowDto> = raw_tokens
        .iter()
        .map(|t| project_token_row(t, now, &cp_prefix))
        .collect();

    let active_count = tokens.iter().filter(|t| t.status == "active").count();
    let revoked_count = tokens.iter().filter(|t| t.status == "revoked").count();
    let draft_only_policy = resolve_live_draft_only_policy(&state).await;
    let mcp_endpoint_url = resolve_mcp_endpoint_url(&state, Some(&request));
    let mcp_http_path = config.mcp.http_path.clone();
    let default_rate_limit_rpm = config.mcp.rate_limit_rpm;
    let snippets = build_client_snippets(&mcp_endpoint_url, "<YOUR_STOKE_PAT>", &config.brand.name);
    let create_url = format!("{cp_prefix}/settings/tokens");
    let policy_url = format!("{cp_prefix}/settings/tokens/policy");
    let settings_url = format!("{cp_prefix}/settings");

    if wants_json_api(&request) {
        return Ok(json_no_store_strict(
            StatusCode::OK,
            json!({
                "tokens": tokens,
                "activeCount": active_count,
                "revokedCount": revoked_count,
                "draftOnlyPolicy": draft_only_policy,
                "mcpEndpointUrl": mcp_endpoint_url,
                "mcpHttpPath": mcp_http_path,
                "defaultRateLimitRpm": default_rate_limit_rpm,
                "snippets": snippets,
                "createUrl": create_url,
                "policyUrl": policy_url,
                "settingsUrl": settings_url,
            }),
        ));
    }

    let mut resp = render_cp(
        "Settings/Tokens",
        props! {
            tokens,
            activeCount => active_count,
            revokedCount => revoked_count,
            draftOnlyPolicy => draft_only_policy,
            mcpEndpointUrl => mcp_endpoint_url,
            mcpHttpPath => mcp_http_path,
            defaultRateLimitRpm => default_rate_limit_rpm,
            snippets,
            createUrl => create_url,
            policyUrl => policy_url,
            settingsUrl => settings_url,
        },
    )
    .into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store, max-age=0"),
    );
    resp.headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    Ok(resp)
}

/// `POST /cp/settings/tokens` — Mint a new MCP Personal Access Token (`frame:2k6d5bpipq` -> `frame:0ng9zwo0tn`).
///
/// Persists ONLY the SHA-256 hash and 16-char display prefix in `mcp_tokens`. Returns the full
/// plaintext secret strictly ONCE in this `201 Created` response with `Cache-Control: private, no-store`.
pub async fn tokens_store(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    validated: ValidatedTokenCreate,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();
    let ValidatedTokenCreate {
        clean_name,
        canonical_scopes,
        draft_only,
        rate_limit_rpm,
        expires_dt,
        now,
        request,
    } = validated;

    let site_draft_only = resolve_live_draft_only_policy(&state).await;
    let effective_draft_only = draft_only || site_draft_only;

    // Privilege-escalation guard: because `/mcp` Bearer PATs authorize solely by their granted
    // `McpScope` list across the entire site, non-super-admins may only mint scopes backed by
    // corresponding unscoped Control Panel permissions.
    if !user.is_super_admin {
        let roles = load_user_roles(&user).await;
        let has_unscoped = |perms: &[&str]| {
            crate::http::handlers::cp::entries::roles_allow_any(&user, &roles, perms, None)
        };

        // `mcp:submissions` grants mutating `triage_submission` and destructive
        // `delete_form(delete_submissions: true)` — require both `submissions.manage` and
        // `submissions.delete` (never read-only `submissions.view`).
        if canonical_scopes.iter().any(|s| s == "mcp:submissions")
            && !(has_unscoped(&["submissions.manage"]) && has_unscoped(&["submissions.delete"]))
        {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "submissions.delete",
                None,
                "Submissions",
                "mint MCP tokens with mcp:submissions access",
                Some("settings"),
            )
            .await);
        }

        if canonical_scopes.iter().any(|s| s == "mcp:publish")
            && !has_unscoped(&["entries.publish"])
        {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "entries.publish",
                None,
                "MCP Tokens",
                "mint MCP tokens with mcp:publish access",
                Some("settings"),
            )
            .await);
        }

        // `mcp:schema` includes `scaffold_template` (writing arbitrary live MiniJinja templates
        // under `templates/`), which no non-super-admin CP permission grants. Require super-admin
        // to mint `mcp:schema` tokens so delegated admins cannot escalate into template authoring.
        if canonical_scopes.iter().any(|s| s == "mcp:schema") && !user.is_super_admin {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "super_admin",
                None,
                "MCP Tokens",
                "mint MCP tokens with mcp:schema access",
                Some("settings"),
            )
            .await);
        }

        if canonical_scopes.iter().any(|s| s == "mcp:write")
            && !(has_unscoped(&["entries.edit"])
                && has_unscoped(&["entries.create"])
                && has_unscoped(&["entries.delete"])
                && has_unscoped(&["assets.edit", "assets.manage"])
                && has_unscoped(&["globals.edit", "globals.manage"])
                && has_unscoped(&["navigations.edit", "navigations.manage"])
                && has_unscoped(&["taxonomies.edit", "taxonomies.manage"]))
        {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "entries.edit",
                None,
                "MCP Tokens",
                "mint MCP tokens with mcp:write access",
                Some("settings"),
            )
            .await);
        }

        if canonical_scopes.iter().any(|s| s == "mcp:read")
            && !(has_unscoped(&["entries.view", "entries.edit"])
                && has_unscoped(&["assets.view", "assets.edit", "assets.upload", "assets.manage"])
                && has_unscoped(&["globals.view", "globals.edit", "globals.manage"])
                && has_unscoped(&["navigations.view", "navigations.edit", "navigations.manage"])
                && has_unscoped(&["forms.view", "forms.manage"]))
        {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "entries.view",
                None,
                "MCP Tokens",
                "mint MCP tokens with mcp:read access",
                Some("settings"),
            )
            .await);
        }
    }

    let generated = generate_pat().map_err(io::Error::other)?;
    let expires_ts = match expires_dt {
        Some(dt) => Some(chrono_to_jiff(dt)?),
        None => None,
    };

    let created = create!(McpToken {
        user_id: Some(user.id),
        name: clean_name,
        token_hash: generated.token_hash,
        token_prefix: generated.token_prefix,
        scopes: json!(canonical_scopes),
        draft_only: effective_draft_only,
        rate_limit_rpm: rate_limit_rpm,
        expires_at: expires_ts,
    })
    .await?;

    // Audit log strictly records non-secret metadata (NEVER plaintext token or hash!).
    record_cp_audit(
        &user,
        "cp.mcp_tokens.created",
        None,
        Some(format!(
            "Created MCP token '{}' ({}...) scopes=[{}] draft_only={}",
            created.name,
            created.token_prefix,
            canonical_scopes.join(", "),
            created.draft_only
        )),
        None,
        None,
    )
    .await;

    let record = project_token_row(&created, now, &cp_prefix);
    let endpoint_url = resolve_mcp_endpoint_url(&state, Some(&request));
    let snippets = build_client_snippets(&endpoint_url, &generated.plaintext, &config.brand.name);

    Ok(json_no_store_strict(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "token": generated.plaintext,
            "record": record,
            "snippets": snippets,
            "message": format!("Created MCP token '{}'. Copy it now — it will not be shown again.", created.name),
        }),
    ))
}

/// `DELETE /cp/settings/tokens/{id}` — Immediately revoke an MCP Personal Access Token.
pub async fn tokens_destroy(
    Params(token_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    let Some(mut token) = McpToken::find(token_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("MCP token #{token_id} not found."),
        ));
    };

    let now = Utc::now();
    let now_ts = chrono_to_jiff(now).unwrap_or_else(|_| laravel::now().timestamp());
    let was_already_revoked = token.revoked_at.is_some();

    if !was_already_revoked {
        update!(token {
            revoked_at: Some(now_ts),
        })
        .await?;

        record_cp_audit(
            &user,
            "cp.mcp_tokens.revoked",
            None,
            Some(format!(
                "Revoked MCP token '{}' ({}...)",
                token.name, token.token_prefix
            )),
            None,
            None,
        )
        .await;
    }

    let msg = format!("Revoked MCP token '{}'.", token.name);

    if wants_json_api(&request) {
        return Ok(json_no_store_strict(
            StatusCode::OK,
            json!({
                "ok": true,
                "id": token.id,
                "alreadyRevoked": was_already_revoked,
                "revokedAt": now.to_rfc3339(),
                "message": msg,
            }),
        ));
    }

    inertia.flash("success", msg);
    Ok(Redirect::to(format!("{cp_prefix}/settings/tokens")).into_response())
}

/// `PUT /cp/settings/tokens/policy` — Toggle site-wide `mcp.draft_only_policy` atomically in
/// `config/stoke.yaml` and update live [`McpAuthState`] + [`StokeMcpServer`] policy immediately.
pub async fn tokens_update_policy(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let payload: UpdatePolicyPayload = read_json_payload(&mut request).await?;
    let requested_policy = payload.draft_only_policy;

    // Disabling site-wide `draft_only_policy` unlocks direct live publishing for MCP agents and
    // requires super-admin or both `settings.manage` and unscoped `entries.publish`.
    if !requested_policy && !user.is_super_admin {
        let roles = load_user_roles(&user).await;
        let can_disable = crate::http::handlers::cp::entries::roles_allow_any(
            &user,
            &roles,
            &["settings.manage"],
            None,
        ) && crate::http::handlers::cp::entries::roles_allow_any(
            &user,
            &roles,
            &["entries.publish"],
            None,
        );
        if !can_disable {
            let cp_prefix = state
                .content_store
                .config()
                .brand
                .cp_prefix
                .trim_end_matches('/')
                .to_owned();
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "entries.publish",
                None,
                "MCP Draft-Only Policy",
                "disable the site-wide draft-only agent policy",
                Some("settings"),
            )
            .await);
        }
    }

    let (effective, _digest, _generation) = match state
        .content_store
        .update_config(|cfg| {
            cfg.mcp.draft_only_policy = requested_policy;
            Ok(())
        })
        .await
    {
        Ok(res) => res,
        Err(StoreError::Config(err)) => {
            return handle_validation_error(
                &request,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_config",
                vec![FieldError::new("draftOnlyPolicy", err.to_string())],
            );
        }
        Err(err) => {
            return Err(
                io::Error::other(format!("Failed to update config/stoke.yaml: {err}")).into(),
            );
        }
    };

    // Flip live atomic policy flag from the effective reloaded config so Streamable HTTP `/mcp`
    // requests always stay in sync with `config/stoke.yaml` (and active env overrides).
    let effective_policy = effective.mcp.draft_only_policy;
    if let Ok(rt) = laravel::resolve::<McpHttpRuntime>().await {
        rt.auth_state().set_draft_only_policy(effective_policy);
    }

    let msg = if effective_policy {
        "Draft-only agent policy enabled. Published MCP writes will be held in review."
    } else {
        "Draft-only agent policy disabled. Tokens with mcp:publish can publish directly."
    };

    record_cp_audit(
        &user,
        "cp.mcp_tokens.policy_updated",
        Some("config/stoke.yaml".to_owned()),
        Some(msg.to_owned()),
        None,
        None,
    )
    .await;

    state
        .auto_commit_if_enabled(
            &["config/stoke.yaml".to_owned()],
            "config",
            "update",
            "mcp-draft-policy",
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    Ok(json_no_store_strict(
        StatusCode::OK,
        json!({
            "ok": true,
            "draftOnlyPolicy": effective_policy,
            "message": msg,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::{build_client_snippets, mcp_remote_server_key};

    #[test]
    fn mcp_remote_server_key_slugifies_and_avoids_double_prefix() {
        assert_eq!(
            mcp_remote_server_key("Fieldnotes Journal"),
            "stoke-fieldnotes-journal"
        );
        assert_eq!(mcp_remote_server_key("Stoke"), "stoke");
        assert_eq!(mcp_remote_server_key("  STOKE  "), "stoke");
        assert_eq!(mcp_remote_server_key(""), "stoke");
        assert_eq!(mcp_remote_server_key("!!!"), "stoke");
        assert_eq!(mcp_remote_server_key("Stoke Docs"), "stoke-docs");
        assert_eq!(mcp_remote_server_key("Stoke -- CMS"), "stoke-cms");
        assert_eq!(mcp_remote_server_key("My_Site 2026!"), "stoke-my-site-2026");

        let snippets =
            build_client_snippets("https://fieldnotes.dev/mcp", "<PAT>", "Fieldnotes Journal");
        let claude: serde_json::Value =
            serde_json::from_str(&snippets.claude_code).expect("claude snippet JSON");
        let cursor: serde_json::Value =
            serde_json::from_str(&snippets.cursor).expect("cursor snippet JSON");
        let stdio: serde_json::Value =
            serde_json::from_str(&snippets.stdio).expect("stdio snippet JSON");
        assert!(claude["mcpServers"]["stoke-fieldnotes-journal"].is_object());
        assert!(cursor["mcpServers"]["stoke-fieldnotes-journal"].is_object());
        assert!(stdio["mcpServers"]["stoke"].is_object());
    }
}
