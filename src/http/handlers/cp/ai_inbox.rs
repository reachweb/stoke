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
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::fs::{SafePath, atomic_write_string};
use stoke_core::schema::{CoercionOptions, EntryStatus};
use stoke_core::store::{StoreError, UpsertEntryInput, parse_entry_snapshot};
use stoke_mcp::McpScope;
use tokio::sync::OnceCell;

use crate::compat::inertia::{FieldError, live_on_private_pair, render_cp, to_invalid_input};
use crate::compat::workflow::{WorkflowController, chrono_to_jiff, jiff_to_chrono, review_token};
use crate::events::{EditorialReviewUpdated, McpActionLogged};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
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
use crate::http::handlers::cp::workflows::{execute_observed_transaction, run_observed_transaction};
use crate::http::middleware::mcp_auth::generate_pat;
use crate::models::{AuditLog, EditorialReview, McpToken, Revision, Role, User};
use crate::services::mcp_sinks::McpHttpRuntime;
use crate::state::AppState;
use crate::workflows::{
    ReviewDecision, apply_review_decision_idempotent, broadcast_review_updated,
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
    pub tool_name: String,
    pub raw_action: String,
    pub actor_id: Option<String>,
    pub actor_label: String,
    pub transport: String,
    pub transport_badge: String,
    pub target_path: Option<String>,
    pub summary: String,
    pub outcome: String,
    pub status_kind: String,
    pub status_label: String,
    pub duration_ms: Option<i64>,
    pub created_at: String,
    pub created_time_label: String,
    pub created_day_group: String,
    pub created_relative: String,
    pub linked_review_id: Option<i64>,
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
    pub held_count: usize,
    pub failed_count: usize,
    pub passed_count: usize,
    pub draft_only_policy: bool,
    pub can_manage_tokens: bool,
}

#[derive(Debug, Clone)]
struct AiInboxSnapshot {
    activity: Vec<McpActivityRowDto>,
    reviews: Vec<AiReviewItemDto>,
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
                                "Invalid scope '{}'. Allowed scopes: mcp:read, mcp:schema, mcp:write, mcp:publish.",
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
        let order = ["mcp:read", "mcp:schema", "mcp:write", "mcp:publish"];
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

fn build_client_snippets(endpoint_url: &str, token_placeholder: &str) -> McpClientSnippetsDto {
    let claude_code = serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "stoke": {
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
            "stoke": {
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

fn parse_optional_json_payload<T: for<'de> Deserialize<'de> + Default>(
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

fn json_no_store_strict(status: StatusCode, body: Value) -> Response {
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

async fn load_ai_inbox_snapshot(
    state: &AppState,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
) -> AiInboxSnapshot {
    let now = Utc::now();
    let today = now.date_naive();
    let graph = state.content_store.load();
    let draft_only_policy = resolve_live_draft_only_policy(state).await;
    let can_manage_tokens = roles_allow_any(user, roles, MCP_TOKENS_MANAGE_PERMISSIONS, None);

    // Fetch bounded MCP audit logs directly in SQL (pushing filter, sort, and limit into the DB)
    // alongside full-history SQL COUNT(*) aggregates so summary counters stay consistent with
    // `total_calls` even once audit history exceeds `MAX_ACTIVITY_ROWS`.
    let mcp_log_filter =
        AuditLog::actor_type.eq("mcp_agent") | AuditLog::action.starts_with("mcp.");
    let total_calls = usize::try_from(
        AuditLog::query()
            .filter(mcp_log_filter.clone())
            .count()
            .await
            .unwrap_or(0),
    )
    .unwrap_or(0);
    let today_start_ts = chrono_to_jiff(
        today
            .and_hms_opt(0, 0, 0)
            .expect("00:00:00 is always valid")
            .and_utc(),
    )
    .unwrap_or_else(|_| laravel::now().timestamp());
    let total_calls_today = usize::try_from(
        AuditLog::query()
            .filter(mcp_log_filter.clone())
            .filter(AuditLog::created_at.ge(today_start_ts))
            .count()
            .await
            .unwrap_or(0),
    )
    .unwrap_or(0);
    let failed_count = usize::try_from(
        AuditLog::query()
            .filter(mcp_log_filter.clone())
            .filter(AuditLog::outcome.ne("ok"))
            .count()
            .await
            .unwrap_or(0),
    )
    .unwrap_or(0);
    let mcp_logs: Vec<AuditLog> = AuditLog::query()
        .filter(mcp_log_filter)
        .order_by(AuditLog::id.desc())
        .limit(MAX_ACTIVITY_ROWS as u64)
        .get()
        .await
        .unwrap_or_default();

    // Fetch pending (`in_review`) and recent decided editorial reviews directly in SQL with
    // eager-loaded `author` and `reviewer` relations (zero full-table scans on reviews or users).
    let pending_reviews: Vec<EditorialReview> = EditorialReview::query()
        .filter(EditorialReview::status.eq("in_review"))
        .with(EditorialReview::author)
        .with(EditorialReview::reviewer)
        .order_by(EditorialReview::id.desc())
        .limit(MAX_PENDING_REVIEWS as u64)
        .get()
        .await
        .unwrap_or_default();
    let held_count = if pending_reviews.len() >= MAX_PENDING_REVIEWS {
        usize::try_from(
            EditorialReview::query()
                .filter(EditorialReview::status.eq("in_review"))
                .count()
                .await
                .unwrap_or(pending_reviews.len() as u64),
        )
        .unwrap_or(pending_reviews.len())
    } else {
        pending_reviews.len()
    };

    let decided_reviews: Vec<EditorialReview> = EditorialReview::query()
        .filter(EditorialReview::status.ne("in_review"))
        .with(EditorialReview::author)
        .with(EditorialReview::reviewer)
        .order_by(EditorialReview::id.desc())
        .limit(MAX_DECIDED_REVIEWS as u64)
        .get()
        .await
        .unwrap_or_default();

    // Build lookup from normalized entry source_path / entry_id -> newest in_review review ID.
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

    // Resolve ONLY the `mcp_tokens` rows actually referenced by the bounded audit logs or reviews.
    let mut referenced_token_ids: HashSet<i64> = HashSet::new();
    for log in &mcp_logs {
        if let Some(id) = log.actor_id.as_deref().and_then(parse_mcp_token_actor_id) {
            referenced_token_ids.insert(id);
        }
    }
    for rev in &selected_reviews {
        if let Some(id) = extract_raw_actor_from_notes(rev.notes.as_deref())
            .and_then(parse_mcp_token_actor_id)
        {
            referenced_token_ids.insert(id);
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

    // Map normalized target_path -> latest MCP actor label (logs are already ordered `id DESC`).
    let mut latest_mcp_actor_by_path: HashMap<String, String> = HashMap::new();
    for log in &mcp_logs {
        if let Some(ref target) = log.target_path {
            let norm = target.trim().trim_start_matches('/').replace('\\', "/");
            if !norm.is_empty() && !latest_mcp_actor_by_path.contains_key(&norm) {
                let label = resolve_audit_actor_label(log.actor_id.as_deref(), &token_names);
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
        } else if let Some(extracted) = extract_actor_from_notes(rev.notes.as_deref(), &token_names)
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
            is_new_entry: rev.base_revision_id.is_none(),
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

    // Project MCP activity timeline rows (summary counts are computed from full-history SQL
    // aggregates above so `total_calls`, `total_calls_today`, `failed_count`, and `passed_count`
    // remain consistent even when audit history exceeds `MAX_ACTIVITY_ROWS`).
    let mut held_in_activity = 0usize;

    let mut activity = Vec::with_capacity(mcp_logs.len().min(MAX_ACTIVITY_ROWS));
    for log in mcp_logs.iter().take(MAX_ACTIVITY_ROWS) {
        let created_dt = jiff_to_chrono(log.created_at).unwrap_or(now);

        let actor_label = resolve_audit_actor_label(log.actor_id.as_deref(), &token_names);
        let raw_transport = log.transport.as_deref().unwrap_or("stdio");
        let transport_badge = if raw_transport == "streamable_http" {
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
            || diff_summary_str.contains("in_review");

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

        let (status_kind, status_label) = if log.outcome != "ok" {
            ("failed".to_owned(), "Failed".to_owned())
        } else if linked_review_id.is_some() && mentions_in_review {
            held_in_activity += 1;
            ("held".to_owned(), "Held in review".to_owned())
        } else {
            ("passed".to_owned(), "Passed".to_owned())
        };

        let summary_text = log
            .diff_summary
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| norm_target.clone())
            .unwrap_or_else(|| clean_tool_name(&log.action));

        activity.push(McpActivityRowDto {
            id: log.id,
            tool_name: clean_tool_name(&log.action),
            raw_action: log.action.clone(),
            actor_id: log.actor_id.clone(),
            actor_label,
            transport: raw_transport.to_owned(),
            transport_badge,
            target_path: norm_target,
            summary: summary_text,
            outcome: log.outcome.clone(),
            status_kind,
            status_label,
            duration_ms: log.duration_ms,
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

    let passed_count = total_calls
        .saturating_sub(failed_count)
        .saturating_sub(held_in_activity);

    AiInboxSnapshot {
        activity,
        reviews: review_dtos,
        summary: AiInboxSummaryDto {
            total_calls_today,
            total_calls,
            held_count,
            failed_count,
            passed_count,
            draft_only_policy,
            can_manage_tokens,
        },
    }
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
) -> String {
    match actor_id {
        Some("local_stdio") => "stdio".to_owned(),
        Some(raw) => token_names
            .get(raw)
            .cloned()
            .unwrap_or_else(|| raw.to_owned()),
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
) -> Option<String> {
    let raw = extract_raw_actor_from_notes(notes)?;
    Some(resolve_audit_actor_label(Some(raw), token_names))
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

    if wants_json_api(&request) {
        let snapshot = load_ai_inbox_snapshot(&state, &user, &roles, &cp_prefix).await;
        return Ok(json_no_store_strict(
            StatusCode::OK,
            json!({
                "activity": snapshot.activity,
                "reviews": snapshot.reviews,
                "summary": snapshot.summary,
                "tokensUrl": tokens_url,
            }),
        ));
    }

    let snapshot_cell: Arc<OnceCell<AiInboxSnapshot>> = Arc::new(OnceCell::new());
    let state_arc = Arc::new((*state).clone());
    let user_arc = Arc::new(user);
    let roles_arc = Arc::new(roles);
    let cp_prefix_arc = Arc::new(cp_prefix);

    let cell_a = Arc::clone(&snapshot_cell);
    let s_a = Arc::clone(&state_arc);
    let u_a = Arc::clone(&user_arc);
    let r_a = Arc::clone(&roles_arc);
    let p_a = Arc::clone(&cp_prefix_arc);
    let activity_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<McpActivityRowDto> {
            let snap = cell_a
                .get_or_init(|| async move { load_ai_inbox_snapshot(&s_a, &u_a, &r_a, &p_a).await })
                .await;
            snap.activity.clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let cell_r = Arc::clone(&snapshot_cell);
    let s_r = Arc::clone(&state_arc);
    let u_r = Arc::clone(&user_arc);
    let r_r = Arc::clone(&roles_arc);
    let p_r = Arc::clone(&cp_prefix_arc);
    let reviews_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> Vec<AiReviewItemDto> {
            let snap = cell_r
                .get_or_init(|| async move { load_ai_inbox_snapshot(&s_r, &u_r, &r_r, &p_r).await })
                .await;
            snap.reviews.clone()
        }),
        "cp.ai.inbox",
        Some(500),
    )?;

    let cell_s = Arc::clone(&snapshot_cell);
    let s_s = Arc::clone(&state_arc);
    let u_s = Arc::clone(&user_arc);
    let r_s = Arc::clone(&roles_arc);
    let p_s = Arc::clone(&cp_prefix_arc);
    let summary_prop = live_on_private_pair::<McpActionLogged, EditorialReviewUpdated>(
        inertia::lazy(async move || -> AiInboxSummaryDto {
            let snap = cell_s
                .get_or_init(|| async move { load_ai_inbox_snapshot(&s_s, &u_s, &r_s, &p_s).await })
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
            summary => summary_prop,
            tokensUrl => tokens_url,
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
/// - If the review created a brand-new AI draft (`base_revision_id` absent), checks backlinks
///   (returning `409 Conflict` unless `force: true`), deletes the entry cleanly from disk and
///   operational tables, and broadcasts `EditorialReviewUpdated`. An entry that has since been
///   published or scheduled is no longer a draft to discard, so only the review is closed.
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

    // Pre-check backlinks BEFORE mutating review status when discarding a brand-new AI draft.
    let graph = state.content_store.load();
    let existing_entry = graph.entries_by_id.get(&review.entry_id).cloned();
    let went_live = review.base_revision_id.is_none()
        && existing_entry.as_deref().is_some_and(|entry| is_live(entry.status));
    let will_discard_new_entry =
        review.base_revision_id.is_none() && existing_entry.is_some() && !went_live;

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
                delete_localization_states_for_entry(&current_entry.id).await;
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
    let snippets = build_client_snippets(&mcp_endpoint_url, "<YOUR_STOKE_PAT>");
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
    let snippets = build_client_snippets(&endpoint_url, &generated.plaintext);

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
    let mut updated = (*state.content_store.config()).clone();
    updated.mcp.draft_only_policy = payload.draft_only_policy;

    if let Err(err) = updated.validate() {
        return handle_validation_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_config",
            vec![FieldError::new("draftOnlyPolicy", err.to_string())],
        );
    }

    let mut yaml =
        serde_saphyr::to_string_with_options(&updated, frontmatter_serializer_options())
            .map_err(|err| io::Error::other(format!("Failed to serialize config/stoke.yaml: {err}")))?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }

    let safe_path = SafePath::resolve(state.root(), "config/stoke.yaml")
        .map_err(|err| io::Error::other(format!("Unsafe config path: {err}")))?;
    let abs_path = safe_path.as_path().to_path_buf();
    let yaml_for_write = yaml;
    tokio::task::spawn_blocking(move || atomic_write_string(&abs_path, &yaml_for_write))
        .await
        .map_err(|err| io::Error::other(format!("Config write worker failed: {err}")))?
        .map_err(|err| io::Error::other(format!("Failed to write config/stoke.yaml: {err}")))?;

    state
        .content_store
        .reload_full()
        .await
        .map_err(|err| io::Error::other(format!("Failed to reload config: {err}")))?;

    // Flip live atomic policy flag so active Streamable HTTP `/mcp` requests see it immediately.
    if let Ok(rt) = laravel::resolve::<McpHttpRuntime>().await {
        rt.auth_state()
            .set_draft_only_policy(payload.draft_only_policy);
    }

    let msg = if payload.draft_only_policy {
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
            "draftOnlyPolicy": payload.draft_only_policy,
            "message": msg,
        }),
    ))
}
