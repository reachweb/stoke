//! Control Panel AI Studio conversation, multi-protocol streaming, approval resumption, and
//! durable AI editorial task endpoints (`R8.1` Wave 5).
//!
//! Mounted inside `cp_routes` under `routing.web(...)` + `CpAuthenticate` (enforcing authenticated
//! CP sessions, CSRF verification, and `Cache-Control: private, no-store`):
//!
//! - `GET    /cp/api/ai/conversations` — Paginated list of stored conversations owned by the
//!   authenticated user (`agent_conversations`), using batched SQL aggregation (zero N+1).
//! - `GET    /cp/api/ai/conversations/{id}` — Bounded chronological messages (`?limit=&before_id=`)
//!   + pending `awaiting_approval` tool calls (owner-only `404` across users).
//! - `DELETE /cp/api/ai/conversations/{id}` — Lock-guarded, ownership-verified delete (`404`
//!   across users, `409 conversation_busy` while a turn is actively streaming).
//! - `POST   /cp/api/ai/chat` — Streams [`StokeEditorialAgent`] replies over SSE supporting
//!   `?protocol=default|vercel|ag_ui` via `.stream()`, `.vercel()`, and `.ag_ui()`.
//! - `POST   /cp/api/ai/conversations/{id}/approvals` — Resumes paused tool calls via
//!   `.for_user(&user).resume(id).approvals(decisions).stream()`, returning `409 Conflict`
//!   (`approval_mismatch`) on stale, missing, or unknown tool call IDs.
//! - `POST   /cp/api/ai/tasks` — Starts a durable [`AiEditorialTaskWorkflow`] streaming to
//!   `private-cp.ai.task.{task_id}`.
//! - `GET    /cp/api/ai/tasks/{task_id}` — Owner/admin status inspection (`404` across users).
//! - `POST   /cp/api/ai/tasks/{task_id}/decide` — Owner/admin approval resumption for a paused
//!   [`AiEditorialTaskWorkflow`] (`409 approval_mismatch` on invalid/non-waiting state, enforcing
//!   daily token budget before resuming).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel::ai::{
    Agent as _, Decision, Decisions, Message, Participant as _, PendingApproval, Role as AiRole,
    ToolCall,
};
use laravel::auth::Authenticated;
use laravel::cache::{self, Lock};
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::context::Context;
use laravel::db;
use laravel::http::header::{CACHE_CONTROL, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use laravel::session::Session;
use laravel::time::{Timestamp, ToSpan};
use laravel::workflow::{Started, Token};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::ai::agents::{EDITORIAL_MAX_CONVERSATION_MESSAGES, StokeEditorialAgent};
use crate::ai::ensure_daily_budget_available;
use crate::ai::tools::EditorSession;
use crate::compat::ai::{AiCapability, ensure_ai_capability};
use crate::compat::workflow::{WorkflowController, jiff_to_chrono};
use crate::http::errors::cp_json_error;
use crate::http::handlers::cp::ai_shared::{
    ai_json_response, enforce_ai_rate_limit, read_required_json,
};
use crate::http::handlers::cp::entries::{load_user_roles, record_cp_audit};
use crate::http::handlers::cp::shared::ACTIVE_SITE_SESSION_KEY;
use crate::models::User;
use crate::state::AppState;
use crate::workflows::{
    AiEditorialTaskOutcome, AiEditorialTaskWorkflow, ai_editorial_task_channel_name,
    load_authorized_task_run,
};

/// Maximum message/prompt length accepted by `/cp/api/ai/chat` and `/cp/api/ai/tasks`.
const MAX_PROMPT_CHARS: usize = 32_000;
/// Default page size for `GET /cp/api/ai/conversations`.
const DEFAULT_CONVERSATIONS_PER_PAGE: u64 = 20;
/// Maximum page size for `GET /cp/api/ai/conversations`.
const MAX_CONVERSATIONS_PER_PAGE: u64 = 50;
/// Default number of messages returned by `GET /cp/api/ai/conversations/{id}`.
const DEFAULT_SHOW_MESSAGES_LIMIT: u64 = 100;
/// Maximum number of messages returned by `GET /cp/api/ai/conversations/{id}`.
const MAX_SHOW_MESSAGES_LIMIT: u64 = 200;
/// Shared-cache mutex TTL for active AI Studio streaming turns (long enough for multi-step
/// editorial tool loops and sub-agents; released immediately on finish, abort, or drop).
const CONVERSATION_LOCK_TTL_SECS: i64 = 300;
/// Short bounded retry budget when acquiring a conversation lock so a just-dropped stream's
/// async release task (including over Redis/DB cache backends) can flush cleanly.
const CONVERSATION_LOCK_RETRY_ATTEMPTS: usize = 3;
const CONVERSATION_LOCK_RETRY_DELAY: Duration = Duration::from_millis(15);

// ============================================================================
// Wire Types & Database Row Projections
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamProtocol {
    Default,
    Vercel,
    AgUi,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatRequestPayload {
    message: String,
    #[serde(default, alias = "conversation_id")]
    conversation_id: Option<String>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ApprovalsRequestPayload {
    #[serde(default, alias = "by_id", alias = "decisions")]
    by_id: BTreeMap<String, Decision>,
    #[serde(default)]
    fallback: Option<Decision>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartTaskRequestPayload {
    prompt: String,
    #[serde(default)]
    site: Option<String>,
}

#[derive(Debug, db::FromRow)]
struct ConversationRecordRow {
    id: String,
    participant_type: String,
    participant_id: String,
    title: String,
    meta: Option<String>,
    created_at: Timestamp,
    updated_at: Timestamp,
}

#[derive(Debug, db::FromRow)]
struct ConversationMessageRow {
    id: i64,
    agent: String,
    role: String,
    status: String,
    content: String,
    payload: String,
    usage: Option<String>,
    meta: Option<String>,
    created_at: Timestamp,
}

#[derive(Debug, db::FromRow)]
struct MessagePayloadRow {
    payload: String,
}

#[derive(Debug, db::FromRow)]
struct ConversationMessageCountRow {
    conversation_id: String,
    message_count: i64,
}

#[derive(Debug, db::FromRow)]
struct ConversationLastAssistantRow {
    conversation_id: String,
    last_assistant_id: i64,
}

#[derive(Debug, db::FromRow)]
struct MessageIdConvPayloadRow {
    id: i64,
    conversation_id: String,
    payload: String,
}

// ============================================================================
// Conversation Management Handlers
// ============================================================================

/// `GET /cp/api/ai/conversations` — Paginated list of `agent_conversations` owned by the
/// authenticated Control Panel user, using batched SQL aggregation to eliminate N+1 queries.
pub async fn list_conversations(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<Response> {
    let (page, per_page) = parse_pagination(&request);
    let (participant_type, participant_id) = (&user).participant_identity();

    let total = db::table("agent_conversations")
        .filter(db::col("participant_type").eq(participant_type.as_str()))
        .filter(db::col("participant_id").eq(participant_id.as_str()))
        .count()
        .await?;

    let offset = page.saturating_sub(1).saturating_mul(per_page);
    let rows: Vec<ConversationRecordRow> = db::table("agent_conversations")
        .select([
            "id",
            "participant_type",
            "participant_id",
            "title",
            "meta",
            "created_at",
            "updated_at",
        ])
        .filter(db::col("participant_type").eq(participant_type.as_str()))
        .filter(db::col("participant_id").eq(participant_id.as_str()))
        .order_by(db::col("updated_at").desc())
        .order_by(db::col("id").desc())
        .limit(per_page)
        .offset(offset)
        .get()
        .await?;

    let conv_ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let (message_counts, pending_counts) = batch_load_conversation_stats(&conv_ids).await?;

    let mut conversations = Vec::with_capacity(rows.len());
    for row in rows {
        let message_count = message_counts.get(&row.id).copied().unwrap_or(0);
        let pending_count = pending_counts.get(&row.id).copied().unwrap_or(0);
        conversations.push(json!({
            "id": row.id,
            "title": row.title,
            "meta": parse_optional_json_str(row.meta.as_deref()),
            "messageCount": message_count,
            "awaitingApproval": pending_count > 0,
            "pendingApprovalCount": pending_count,
            "createdAt": format_timestamp_rfc3339(row.created_at),
            "updatedAt": format_timestamp_rfc3339(row.updated_at),
        }));
    }

    let total_pages = if total == 0 {
        1
    } else {
        total.div_ceil(per_page)
    };

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "conversations": conversations,
            "pagination": {
                "page": page,
                "perPage": per_page,
                "total": total,
                "totalPages": total_pages,
                "hasPrev": page > 1,
                "hasNext": page < total_pages,
            },
        }),
    ))
}

/// `GET /cp/api/ai/conversations/{id}` — Returns conversation metadata, bounded chronological
/// messages (`?limit=&before_id=`), and any pending `awaiting_approval` tool calls. Returns
/// `404 Not Found` if missing or owned by another user.
pub async fn show_conversation(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let Some(conv) = load_owned_conversation(&id, &user).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Conversation not found.",
        ));
    };

    let limit = extract_query_param(&request, "limit")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_SHOW_MESSAGES_LIMIT)
        .clamp(1, MAX_SHOW_MESSAGES_LIMIT);
    let before_id = extract_query_param(&request, "before_id")
        .or_else(|| extract_query_param(&request, "beforeId"))
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&v| v > 0);

    let mut msg_query = db::table("agent_conversation_messages")
        .select([
            "id",
            "agent",
            "role",
            "status",
            "content",
            "payload",
            "usage",
            "meta",
            "created_at",
        ])
        .filter(db::col("conversation_id").eq(conv.id.as_str()));
    if let Some(cursor) = before_id {
        msg_query = msg_query.filter(db::col("id").lt(cursor));
    }

    let mut msg_rows: Vec<ConversationMessageRow> = msg_query
        .order_by(db::col("id").desc())
        .limit(limit.saturating_add(1))
        .get()
        .await?;

    let limit_usize = usize::try_from(limit).unwrap_or(DEFAULT_SHOW_MESSAGES_LIMIT as usize);
    let has_more = msg_rows.len() > limit_usize;
    if has_more {
        msg_rows.truncate(limit_usize);
    }
    msg_rows.reverse();

    let next_before_id = if has_more {
        msg_rows.first().map(|r| r.id)
    } else {
        None
    };

    let mut parsed_messages: Vec<Message> = Vec::with_capacity(msg_rows.len());
    let mut wire_messages: Vec<Value> = Vec::with_capacity(msg_rows.len());

    for row in msg_rows {
        let parsed: Option<Message> = serde_json::from_str(&row.payload).ok();
        if let Some(ref msg) = parsed {
            parsed_messages.push(msg.clone());
        }
        let payload_json = parsed
            .as_ref()
            .and_then(|m| serde_json::to_value(m).ok())
            .unwrap_or_else(|| json!(null));
        wire_messages.push(json!({
            "id": row.id,
            "agent": row.agent,
            "role": row.role,
            "status": row.status,
            "content": row.content,
            "payload": payload_json,
            "usage": parse_optional_json_str(row.usage.as_deref()),
            "meta": parse_optional_json_str(row.meta.as_deref()),
            "createdAt": format_timestamp_rfc3339(row.created_at),
        }));
    }

    // When paginating older history (`before_id.is_some()`), still read pending approvals from the
    // live tail of the conversation so `awaitingApproval` stays accurate.
    let unanswered = if before_id.is_none() && !has_more {
        extract_unanswered_tool_calls(&parsed_messages)
    } else {
        load_pending_tool_calls_for_conversation(&conv.id).await?
    };

    let pending_approvals = if unanswered.is_empty() {
        Vec::new()
    } else {
        let active_site = resolve_active_site(&state, &session, None)
            .unwrap_or_else(|_| default_site_handle(&state));
        let editor_session = build_editor_session(&user, active_site, &state).await;
        let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), editor_session);
        unanswered
            .into_iter()
            .map(|call| {
                let reason = agent.approval_reason_for_call(&call);
                PendingApproval {
                    id: call.id,
                    tool: call.name,
                    arguments: call.arguments,
                    reason,
                }
            })
            .collect()
    };

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "conversation": {
                "id": conv.id,
                "title": conv.title,
                "meta": parse_optional_json_str(conv.meta.as_deref()),
                "awaitingApproval": !pending_approvals.is_empty(),
                "createdAt": format_timestamp_rfc3339(conv.created_at),
                "updatedAt": format_timestamp_rfc3339(conv.updated_at),
            },
            "messages": wire_messages,
            "pendingApprovals": pending_approvals,
            "pagination": {
                "limit": limit,
                "hasMore": has_more,
                "nextBeforeId": next_before_id,
            },
        }),
    ))
}

/// `DELETE /cp/api/ai/conversations/{id}` — Lock-guarded, ownership-verified deletion of a stored
/// conversation and all its messages (`404 Not Found` across users, `409 conversation_busy` while
/// an SSE stream holds the conversation lock).
pub async fn delete_conversation(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
) -> laravel::Result<Response> {
    let Some(conv) = load_owned_conversation(&id, &user).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Conversation not found.",
        ));
    };

    let Some(conv_lock) = acquire_conversation_lock(&conv.id).await? else {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "conversation_busy",
            "Cannot delete this conversation while an AI Studio turn or approval is in progress.",
        ));
    };

    let conv_id = conv.id.clone();
    let (participant_type, participant_id) = (&user).participant_identity();

    let deleted_result = db::transaction(async move |_tx| {
        db::table("agent_conversation_messages")
            .filter(db::col("conversation_id").eq(conv_id.as_str()))
            .delete()
            .await?;

        let count = db::table("agent_conversations")
            .filter(db::col("id").eq(conv_id.as_str()))
            .filter(db::col("participant_type").eq(participant_type.as_str()))
            .filter(db::col("participant_id").eq(participant_id.as_str()))
            .delete()
            .await?;

        Ok::<_, laravel::Error>(count)
    })
    .await;

    conv_lock.release_now().await;
    let deleted = deleted_result?;

    if deleted == 0 {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Conversation not found.",
        ));
    }

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "deleted": true,
            "id": conv.id,
        }),
    ))
}

// ============================================================================
// Streaming Chat & Approval Resumption Handlers
// ============================================================================

/// `POST /cp/api/ai/chat` — Streams [`StokeEditorialAgent`] replies over SSE supporting
/// `?protocol=default|vercel|ag_ui` via `.stream()`, `.vercel()`, and `.ag_ui()`.
pub async fn chat(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&state.config.ai).await {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.chat", state.config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let query_protocol = extract_query_param(&request, "protocol");
    let payload: ChatRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let protocol =
        match resolve_stream_protocol(query_protocol.as_deref(), payload.protocol.as_deref()) {
            Ok(p) => p,
            Err(resp) => return Ok(resp),
        };

    let message = payload.message.trim();
    if message.is_empty() {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
            "Message must not be empty.",
        ));
    }
    if message.chars().count() > MAX_PROMPT_CHARS {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
            format!("Message cannot exceed {MAX_PROMPT_CHARS} characters."),
        ));
    }

    let conversation_id = payload
        .conversation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut conv_lock: Option<ConversationStreamLock> = None;
    if let Some(ref cid) = conversation_id {
        if load_owned_conversation(cid, &user).await?.is_none() {
            return Ok(cp_json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                "Conversation not found.",
            ));
        }
        let guard = match acquire_conversation_lock(cid).await? {
            Some(lock) => lock,
            None => {
                return Ok(cp_json_error(
                    StatusCode::CONFLICT,
                    "conversation_busy",
                    "Another AI Studio turn or approval is already in progress for this conversation.",
                ));
            }
        };
        let pending = load_pending_tool_calls_for_conversation(cid).await?;
        if !pending.is_empty() {
            guard.release_now().await;
            return Ok(cp_json_error(
                StatusCode::CONFLICT,
                "approval_required",
                "This conversation has pending tool approvals. Resolve them before sending a new message.",
            ));
        }
        conv_lock = Some(guard);
    }

    let active_site = match resolve_active_site(&state, &session, payload.site.as_deref()) {
        Ok(site) => site,
        Err(resp) => {
            if let Some(guard) = conv_lock {
                guard.release_now().await;
            }
            return Ok(resp);
        }
    };

    let editor_session = build_editor_session(&user, active_site, &state).await;
    let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), editor_session);

    let pending = agent
        .for_user(&user)
        .conversation(conversation_id.as_deref())
        .prompt(message.to_owned());

    let stream = attach_optional_lock(pending.stream(), conv_lock);
    Ok(into_sse_response(stream, protocol))
}

/// `POST /cp/api/ai/conversations/{id}/approvals` — Resumes paused tool calls in a stored
/// conversation via `.for_user(&user).resume(id).approvals(decisions).stream()`, surfacing
/// `409 Conflict` (`approval_mismatch`) cleanly on stale, unknown, or missing tool call IDs.
pub async fn resume_approvals(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&state.config.ai).await {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.approvals", state.config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let Some(conv) = load_owned_conversation(&id, &user).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Conversation not found.",
        ));
    };

    let query_protocol = extract_query_param(&request, "protocol");
    let payload: ApprovalsRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let protocol =
        match resolve_stream_protocol(query_protocol.as_deref(), payload.protocol.as_deref()) {
            Ok(p) => p,
            Err(resp) => return Ok(resp),
        };

    let decisions = match normalize_decisions(payload.by_id, payload.fallback) {
        Ok(d) => d,
        Err(resp) => return Ok(resp),
    };

    let Some(conv_lock) = acquire_conversation_lock(&conv.id).await? else {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "conversation_busy",
            "An approval or chat turn is already in progress for this conversation.",
        ));
    };

    // Validate decisions against pending unanswered tool calls BEFORE opening the SSE stream so
    // stale, unknown, or incomplete call IDs return a genuine HTTP 409 ApprovalMismatch response.
    let pending_calls = load_pending_tool_calls_for_conversation(&conv.id).await?;
    let pending_ids: Vec<&str> = pending_calls.iter().map(|c| c.id.as_str()).collect();
    if let Err(msg) = validate_decisions_against_pending(&pending_ids, &decisions) {
        conv_lock.release_now().await;
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            msg,
        ));
    }

    let active_site = match resolve_active_site(&state, &session, payload.site.as_deref()) {
        Ok(site) => site,
        Err(resp) => {
            conv_lock.release_now().await;
            return Ok(resp);
        }
    };

    let editor_session = build_editor_session(&user, active_site, &state).await;
    let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), editor_session);

    let pending = agent.for_user(&user).resume(&conv.id).approvals(decisions);

    let stream = attach_optional_lock(pending.stream(), Some(conv_lock));
    Ok(into_sse_response(stream, protocol))
}

// ============================================================================
// Durable Editorial AI Task Workflow Handlers
// ============================================================================

/// `POST /cp/api/ai/tasks` — Starts a durable [`AiEditorialTaskWorkflow`] streaming over
/// `private-cp.ai.task.{task_id}`.
pub async fn start_task(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&state.config.ai).await {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.tasks", state.config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let payload: StartTaskRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let prompt = payload.prompt.trim();
    if prompt.is_empty() {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
            "Task `prompt` must not be empty.",
        ));
    }
    if prompt.chars().count() > MAX_PROMPT_CHARS {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
            format!("Task `prompt` cannot exceed {MAX_PROMPT_CHARS} characters."),
        ));
    }

    let active_site = match resolve_active_site(&state, &session, payload.site.as_deref()) {
        Ok(site) => site,
        Err(resp) => return Ok(resp),
    };

    // Always mint a fresh server-side ULID task ID so no caller can collide with or hijack
    // another user's task channel or workflow unique key.
    let task_id = ulid::Ulid::generate().to_string();
    let channel = ai_editorial_task_channel_name(&task_id);
    let private_channel = format!("private-{channel}");

    let started = AiEditorialTaskWorkflow {
        task_id: task_id.clone(),
        user_id: user.id,
        active_site: active_site.clone(),
        prompt: prompt.to_owned(),
    }
    .start()
    .unique(format!("stoke.ai_editorial_task.{task_id}"))
    .attribute("task_id", &task_id)
    .attribute("owner_user_id", user.id.to_string())
    .attribute("site", &active_site)
    .attribute("status", "queued")
    .await?;

    let run_id = match started {
        Started::New(id) | Started::Existing(id) | Started::Pending(id) => id,
        other => other.id(),
    };

    record_cp_audit(
        &user,
        "cp.ai.tasks.start",
        Some(format!("ai_task:{task_id}")),
        Some(format!(
            "Started durable AI editorial task '{task_id}' (run={run_id}, site={active_site})"
        )),
        None,
        None,
    )
    .await;

    Ok(ai_json_response(
        StatusCode::ACCEPTED,
        json!({
            "ok": true,
            "taskId": task_id,
            "workflowRunId": run_id.to_string(),
            "channel": channel,
            "privateChannel": private_channel,
            "site": active_site,
            "status": "queued",
        }),
    ))
}

/// `GET /cp/api/ai/tasks/{task_id}` — Inspects status, pending wait state, and terminal output
/// for a durable [`AiEditorialTaskWorkflow`] (strictly owner or AI/super admin; `404` otherwise).
pub async fn show_task(
    Params(task_id): Params<String>,
    Authenticated(user): Authenticated<User>,
) -> laravel::Result<Response> {
    let Some((run_id, run_summary)) = load_authorized_task_run(&task_id, &user).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "AI editorial task not found.",
        ));
    };

    let Some(info) = WorkflowController::find(run_id).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "AI editorial task not found.",
        ));
    };

    let waiting_tokens: Vec<String> = info.waiting_for().map(str::to_owned).collect();
    let pending_call_ids: Vec<String> = info
        .attributes()
        .get("pending_call_ids")
        .map(|csv| {
            csv.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let outcome: Option<AiEditorialTaskOutcome> = info.output().ok().flatten();

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "taskId": task_id,
            "workflowRunId": run_summary.id,
            "workflowStatus": run_summary.status.as_str(),
            "taskStatus": info.attributes().get("status").cloned(),
            "channel": ai_editorial_task_channel_name(&task_id),
            "awaitingApproval": !waiting_tokens.is_empty(),
            "pendingCallIds": pending_call_ids,
            "outcome": outcome,
            "error": info.error(),
        }),
    ))
}

/// `POST /cp/api/ai/tasks/{task_id}/decide` — Submits human [`Decisions`] to resume a suspended
/// [`AiEditorialTaskWorkflow`], enforcing daily token budget, owner/admin authorization (`404`
/// across users), and `409 Conflict` (`approval_mismatch`) on non-waiting or mismatched call IDs.
pub async fn decide_task(
    Params(task_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&state.config.ai).await {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.task_decide", state.config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let Some((run_id, _summary)) = load_authorized_task_run(&task_id, &user).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "AI editorial task not found.",
        ));
    };

    let payload: ApprovalsRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let decisions = match normalize_decisions(payload.by_id, payload.fallback) {
        Ok(d) => d,
        Err(resp) => return Ok(resp),
    };

    let Some(info) = WorkflowController::find(run_id).await? else {
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "AI editorial task not found.",
        ));
    };

    let Some(active_token) = info.waiting_for().next().map(str::to_owned) else {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            "This AI editorial task is not currently awaiting approval.",
        ));
    };

    // Validate submitted decisions against recorded pending call IDs (when present on attributes).
    let pending_call_ids: Vec<String> = info
        .attributes()
        .get("pending_call_ids")
        .map(|csv| {
            csv.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let pending_truncated = info
        .attributes()
        .get("pending_call_ids_truncated")
        .is_some_and(|v| v == "true");

    if !pending_call_ids.is_empty() && !pending_truncated {
        let refs: Vec<&str> = pending_call_ids.iter().map(String::as_str).collect();
        if let Err(msg) = validate_decisions_against_pending(&refs, &decisions) {
            return Ok(cp_json_error(
                StatusCode::CONFLICT,
                "approval_mismatch",
                msg,
            ));
        }
    } else if decisions.by_id.is_empty() && decisions.fallback.is_none() {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            "Provide at least one approval decision or a fallback decision.",
        ));
    }

    let delivered =
        WorkflowController::resume_typed(Token::<Decisions>::new(active_token), decisions).await?;
    if !delivered {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            "The pending approval wait for this AI editorial task was already resolved or cancelled.",
        ));
    }

    record_cp_audit(
        &user,
        "cp.ai.tasks.decide",
        Some(format!("ai_task:{task_id}")),
        Some(format!(
            "Submitted approval decisions for AI editorial task '{task_id}' (run={run_id})"
        )),
        None,
        None,
    )
    .await;

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "taskId": task_id,
            "workflowRunId": run_id.to_string(),
            "resumed": true,
        }),
    ))
}

// ============================================================================
// Internal Helpers
// ============================================================================

fn into_sse_response(stream: laravel::ai::Stream<String>, protocol: StreamProtocol) -> Response {
    let response = match protocol {
        StreamProtocol::Default => stream.into_response(),
        StreamProtocol::Vercel => stream.vercel().into_response(),
        StreamProtocol::AgUi => stream.ag_ui().into_response(),
    };
    response
        .with_header(CACHE_CONTROL, "private, no-store, no-cache")
        .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
}

/// Shared handle encapsulating one-shot asynchronous release of a conversation cache lock across
/// normal finish, stream abort, and `Drop` paths.
#[derive(Clone)]
struct LockReleaseHandle {
    lock: Arc<Lock>,
    released: Arc<AtomicBool>,
    context: Option<Context>,
}

impl LockReleaseHandle {
    async fn release_now(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            let _ = self.lock.release().await;
        }
    }

    fn spawn_release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            let lock = Arc::clone(&self.lock);
            let ctx = self.context.clone();
            tokio::spawn(async move {
                let release = async move {
                    let _ = lock.release().await;
                };
                if let Some(ctx) = ctx {
                    ctx.scope(release).await;
                } else {
                    release.await;
                }
            });
        }
    }
}

/// Shared-cache mutex guard preventing concurrent turns, deletions, or double-approval execution
/// races on the same stored conversation.
///
/// Implements [`Drop`] so even when an SSE adapter drops `on_finish` without invoking it (such as
/// AG-UI `ToolApprovalRequest` interrupts, mid-stream provider errors, or client disconnects), the
/// cache lock is still guaranteed to be released immediately.
struct ConversationStreamLock {
    handle: LockReleaseHandle,
}

impl ConversationStreamLock {
    async fn release_now(self) {
        self.handle.release_now().await;
    }

    fn release_handle(&self) -> LockReleaseHandle {
        self.handle.clone()
    }
}

impl Drop for ConversationStreamLock {
    fn drop(&mut self) {
        self.handle.spawn_release();
    }
}

async fn acquire_conversation_lock(
    conversation_id: &str,
) -> laravel::Result<Option<ConversationStreamLock>> {
    let lock = cache::lock(
        &format!("ai:conv:busy:{conversation_id}"),
        CONVERSATION_LOCK_TTL_SECS.seconds(),
    )?;
    let mut acquired = lock.acquire().await?;
    if !acquired {
        // Yield once and retry briefly with bounded backoff so a just-completed stream's
        // Drop-spawned release task (including over Redis/DB cache backends) flushes before
        // rejecting genuine concurrent requests with 409 Conflict.
        tokio::task::yield_now().await;
        acquired = lock.acquire().await?;
        for _ in 0..CONVERSATION_LOCK_RETRY_ATTEMPTS {
            if acquired {
                break;
            }
            tokio::time::sleep(CONVERSATION_LOCK_RETRY_DELAY).await;
            acquired = lock.acquire().await?;
        }
    }
    if !acquired {
        return Ok(None);
    }
    Ok(Some(ConversationStreamLock {
        handle: LockReleaseHandle {
            lock: Arc::new(lock),
            released: Arc::new(AtomicBool::new(false)),
            context: Context::current(),
        },
    }))
}

fn attach_optional_lock(
    stream: laravel::ai::Stream<String>,
    guard: Option<ConversationStreamLock>,
) -> laravel::ai::Stream<String> {
    let Some(guard) = guard else {
        return stream;
    };
    let abort_handle = guard.release_handle();

    stream
        .on_finish(move |_resp| async move {
            guard.release_now().await;
            Ok(())
        })
        .on_abort(move || {
            abort_handle.spawn_release();
        })
}

fn resolve_stream_protocol(
    query_param: Option<&str>,
    body_param: Option<&str>,
) -> Result<StreamProtocol, Response> {
    let raw = query_param
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| body_param.map(str::trim).filter(|s| !s.is_empty()));
    match raw.map(str::to_ascii_lowercase).as_deref() {
        None | Some("default") | Some("laravel") | Some("sse") => Ok(StreamProtocol::Default),
        Some("vercel") => Ok(StreamProtocol::Vercel),
        Some("ag_ui") | Some("ag-ui") => Ok(StreamProtocol::AgUi),
        Some(other) => Err(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_protocol",
            format!(
                "Unsupported stream protocol '{other}'. Expected 'default', 'vercel', or 'ag_ui'."
            ),
        )),
    }
}

fn extract_query_param(request: &Request, key: &str) -> Option<String> {
    let raw = request.uri().query()?;
    url::form_urlencoded::parse(raw.as_bytes())
        .find(|(k, _)| k.as_ref() == key)
        .map(|(_, v)| v.into_owned())
}

fn parse_pagination(request: &Request) -> (u64, u64) {
    let page = extract_query_param(request, "page")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = extract_query_param(request, "per_page")
        .or_else(|| extract_query_param(request, "perPage"))
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_CONVERSATIONS_PER_PAGE)
        .clamp(1, MAX_CONVERSATIONS_PER_PAGE);
    (page, per_page)
}

fn format_timestamp_rfc3339(ts: Timestamp) -> String {
    jiff_to_chrono(ts)
        .map(|dt| dt.to_rfc3339())
        .unwrap_or_else(|_| ts.to_string())
}

fn parse_optional_json_str(raw: Option<&str>) -> Value {
    raw.and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or(Value::Null)
}

async fn load_owned_conversation(
    id: &str,
    user: &User,
) -> laravel::Result<Option<ConversationRecordRow>> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return Ok(None);
    }
    let (participant_type, participant_id) = user.participant_identity();
    let row: Option<ConversationRecordRow> = db::table("agent_conversations")
        .select([
            "id",
            "participant_type",
            "participant_id",
            "title",
            "meta",
            "created_at",
            "updated_at",
        ])
        .filter(db::col("id").eq(trimmed))
        .first()
        .await?;

    Ok(row.filter(|r| {
        r.participant_type == participant_type && r.participant_id == participant_id
    }))
}

/// Computes message counts and pending approval counts for a page of conversations in O(1) SQL
/// queries (3 queries when no latest assistant message has tool calls; at most 4 queries when
/// pending tool calls exist).
async fn batch_load_conversation_stats(
    conv_ids: &[&str],
) -> laravel::Result<(HashMap<String, u64>, HashMap<String, usize>)> {
    if conv_ids.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }

    let count_rows: Vec<ConversationMessageCountRow> = db::table("agent_conversation_messages")
        .select((
            db::col("conversation_id"),
            db::col("id").count().alias("message_count"),
        ))
        .filter(db::col("conversation_id").is_in(conv_ids.iter().copied()))
        .group_by([db::col("conversation_id")])
        .get()
        .await?;

    let mut message_counts = HashMap::with_capacity(count_rows.len());
    for row in count_rows {
        message_counts.insert(
            row.conversation_id,
            u64::try_from(row.message_count).unwrap_or(0),
        );
    }

    let last_assistant_rows: Vec<ConversationLastAssistantRow> =
        db::table("agent_conversation_messages")
            .select((
                db::col("conversation_id"),
                db::col("id").max().alias("last_assistant_id"),
            ))
            .filter(db::col("conversation_id").is_in(conv_ids.iter().copied()))
            .filter(db::col("role").eq("assistant"))
            .group_by([db::col("conversation_id")])
            .get()
            .await?;

    if last_assistant_rows.is_empty() {
        return Ok((message_counts, HashMap::new()));
    }

    let mut last_assistant_by_conv: HashMap<String, i64> =
        HashMap::with_capacity(last_assistant_rows.len());
    let mut last_assistant_ids: Vec<i64> = Vec::with_capacity(last_assistant_rows.len());
    for row in last_assistant_rows {
        last_assistant_by_conv.insert(row.conversation_id, row.last_assistant_id);
        last_assistant_ids.push(row.last_assistant_id);
    }

    let assistant_msgs: Vec<MessageIdConvPayloadRow> = db::table("agent_conversation_messages")
        .select(["id", "conversation_id", "payload"])
        .filter(db::col("id").is_in(last_assistant_ids))
        .get()
        .await?;

    let mut tool_calls_by_conv: HashMap<String, Vec<String>> = HashMap::new();
    let mut min_assistant_id_with_calls: Option<i64> = None;

    for row in assistant_msgs {
        if let Ok(msg) = serde_json::from_str::<Message>(&row.payload) {
            let call_ids: Vec<String> = msg.tool_calls().map(|c| c.id.clone()).collect();
            if !call_ids.is_empty() {
                min_assistant_id_with_calls = Some(
                    min_assistant_id_with_calls.map_or(row.id, |prev| prev.min(row.id)),
                );
                tool_calls_by_conv.insert(row.conversation_id, call_ids);
            }
        }
    }

    if tool_calls_by_conv.is_empty() {
        return Ok((message_counts, HashMap::new()));
    }

    let convs_with_calls: Vec<&str> = tool_calls_by_conv.keys().map(String::as_str).collect();
    let min_id = min_assistant_id_with_calls.unwrap_or(0);
    let trailing_tool_msgs: Vec<MessageIdConvPayloadRow> =
        db::table("agent_conversation_messages")
            .select(["id", "conversation_id", "payload"])
            .filter(db::col("conversation_id").is_in(convs_with_calls))
            .filter(db::col("role").eq("tool"))
            .filter(db::col("id").gt(min_id))
            .order_by(db::col("id").asc())
            .get()
            .await?;

    let mut answered_by_conv: HashMap<String, HashSet<String>> = HashMap::new();
    for row in trailing_tool_msgs {
        let Some(&last_asst_id) = last_assistant_by_conv.get(&row.conversation_id) else {
            continue;
        };
        if row.id <= last_asst_id {
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<Message>(&row.payload) {
            let set = answered_by_conv.entry(row.conversation_id).or_default();
            for res in msg.tool_results_iter() {
                set.insert(res.id.clone());
            }
        }
    }

    let mut pending_counts = HashMap::with_capacity(tool_calls_by_conv.len());
    for (conv_id, call_ids) in tool_calls_by_conv {
        let answered = answered_by_conv.get(&conv_id);
        let pending = call_ids
            .iter()
            .filter(|cid| !answered.is_some_and(|set| set.contains(cid.as_str())))
            .count();
        if pending > 0 {
            pending_counts.insert(conv_id, pending);
        }
    }

    Ok((message_counts, pending_counts))
}

async fn load_pending_tool_calls_for_conversation(
    conversation_id: &str,
) -> laravel::Result<Vec<ToolCall>> {
    let mut stored: Vec<MessagePayloadRow> = db::table("agent_conversation_messages")
        .select(["payload"])
        .filter(db::col("conversation_id").eq(conversation_id))
        .order_by(db::col("id").desc())
        .limit(EDITORIAL_MAX_CONVERSATION_MESSAGES as u64)
        .get()
        .await?;
    stored.reverse();

    let mut messages = Vec::with_capacity(stored.len());
    for row in stored {
        if let Ok(msg) = serde_json::from_str::<Message>(&row.payload) {
            messages.push(msg);
        }
    }
    Ok(extract_unanswered_tool_calls(&messages))
}

/// Extracts tool calls from the latest assistant turn that do not yet have a matching tool result
/// message, matching `laravel::ai::loop_runner::resume_from_approvals` identically.
fn extract_unanswered_tool_calls(messages: &[Message]) -> Vec<ToolCall> {
    let mut answered: HashSet<String> = HashSet::new();
    let mut pending_calls: Vec<ToolCall> = Vec::new();

    if let Some(last_assistant_idx) = messages.iter().rposition(|m| m.role == AiRole::Assistant) {
        for msg in &messages[last_assistant_idx + 1..] {
            for res in msg.tool_results_iter() {
                answered.insert(res.id.clone());
            }
        }
        for call in messages[last_assistant_idx].tool_calls() {
            if !answered.contains(&call.id) {
                pending_calls.push(call.clone());
            }
        }
    }

    pending_calls
}

fn normalize_decision(decision: Decision) -> Result<Decision, Response> {
    match decision {
        Decision::Approve => Ok(Decision::Approve),
        Decision::Edit { arguments } => {
            if !arguments.is_object() {
                return Err(cp_json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_payload",
                    "Edited tool approval `arguments` must be a JSON object.",
                ));
            }
            Ok(Decision::Edit { arguments })
        }
        Decision::Reject { reason } => Ok(Decision::Reject {
            reason: reason.and_then(|r| {
                let trimmed = r.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }),
        }),
    }
}

fn normalize_decisions(
    raw_by_id: BTreeMap<String, Decision>,
    raw_fallback: Option<Decision>,
) -> Result<Decisions, Response> {
    let mut by_id = BTreeMap::new();
    for (id, decision) in raw_by_id {
        let trimmed = id.trim();
        if trimmed.is_empty() {
            return Err(cp_json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_payload",
                "Tool call decision IDs must not be empty.",
            ));
        }
        by_id.insert(trimmed.to_owned(), normalize_decision(decision)?);
    }
    let fallback = match raw_fallback {
        Some(d) => Some(normalize_decision(d)?),
        None => None,
    };
    Ok(Decisions { by_id, fallback })
}

fn validate_decisions_against_pending(
    pending_ids: &[&str],
    decisions: &Decisions,
) -> Result<(), String> {
    if pending_ids.is_empty() {
        return Err("There are no tool calls pending approval.".to_owned());
    }
    if decisions.by_id.is_empty() && decisions.fallback.is_none() {
        return Err(
            "Provide at least one approval decision matching the pending tool calls.".to_owned(),
        );
    }
    let pending_set: HashSet<&str> = pending_ids.iter().copied().collect();
    for id in decisions.by_id.keys() {
        if !pending_set.contains(id.as_str()) {
            return Err(format!(
                "Approval decision '{id}' does not match any pending tool call."
            ));
        }
    }
    for &pending_id in pending_ids {
        if decisions.decision_for(pending_id).is_none() {
            return Err(format!(
                "Missing approval decision for pending tool call '{pending_id}'."
            ));
        }
    }
    Ok(())
}

fn default_site_handle(state: &AppState) -> String {
    state
        .config
        .default_site()
        .or_else(|| state.config.sites.first())
        .map(|s| s.handle.clone())
        .unwrap_or_else(|| "default".to_owned())
}

fn resolve_active_site(
    state: &AppState,
    session: &Session,
    requested: Option<&str>,
) -> Result<String, Response> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if state.config.site(raw).is_some() {
            return Ok(raw.to_owned());
        }
        return Err(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_site",
            format!("Unknown site handle '{raw}'."),
        ));
    }

    if let Some(from_session) = session
        .get::<String>(ACTIVE_SITE_SESSION_KEY)
        .filter(|handle| state.config.site(handle).is_some())
    {
        return Ok(from_session);
    }

    Ok(default_site_handle(state))
}

async fn build_editor_session(user: &User, active_site: String, state: &AppState) -> EditorSession {
    let roles = load_user_roles(user).await;
    EditorSession {
        user_id: user.id,
        is_super_admin: user.is_super_admin,
        roles,
        active_site,
        draft_only_policy: state.config.ai.draft_only_policy,
    }
}
