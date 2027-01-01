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
//! - `GET    /cp/api/ai/tasks/{task_id}` — Owner/admin status inspection (`404` across users),
//!   including the full pending approval list with arguments.
//! - `POST   /cp/api/ai/tasks/{task_id}/decide` — Approval resumption for a paused
//!   [`AiEditorialTaskWorkflow`] (`409 approval_mismatch` on invalid/non-waiting state, enforcing
//!   daily token budget before resuming). Admins may only reject another user's tool calls
//!   (`403 owner_approval_required`), because the task runs with its owner's permissions.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::IntErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel::ai::{
    Agent as _, Decision, Decisions, Message, MessageStatus, Participant as _, PendingApproval,
    Role as AiRole, ToolCall, ToolOutput, ToolResult,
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
use crate::compat::ai::{AiCapability, ensure_ai_capability, resolve_live_ai_config};
use crate::compat::workflow::{WorkflowController, WorkflowRunSummary, jiff_to_chrono};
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
    approval_pause_step_name, load_authorized_task_run, pending_call_ids_from_attributes,
};

/// Maximum message/prompt length accepted by `/cp/api/ai/chat` and `/cp/api/ai/tasks`.
const MAX_PROMPT_CHARS: usize = 32_000;
/// Maximum page index accepted by `GET /cp/api/ai/conversations` to prevent SQL `OFFSET` overflow.
const MAX_CONVERSATIONS_PAGE: u64 = 100_000;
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
/// Conversation `meta` key recording the site its latest turn ran on.
const CONVERSATION_SITE_META_KEY: &str = "site";
/// Tool result stored for a call whose run was cut off before its result was saved.
const INTERRUPTED_TOOL_CALL_MESSAGE: &str = "This tool call was interrupted before its result was recorded. It may or may not have taken effect. Check the current state before trying again.";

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
struct ConversationIdRow {
    id: String,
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
struct MessageTailRow {
    id: i64,
    status: String,
    payload: String,
}

/// Tool calls from a conversation's latest assistant turn that have no stored result.
#[derive(Debug, Default)]
struct UnansweredToolCalls {
    /// Row ID of the assistant message that made the calls.
    assistant_message_id: i64,
    /// Whether the turn paused for approval. When `false`, the run was cut off mid-turn, and the
    /// calls must not be offered for approval because they may already have executed.
    awaiting_approval: bool,
    calls: Vec<ToolCall>,
}

impl UnansweredToolCalls {
    fn is_pending_approval(&self) -> bool {
        self.awaiting_approval && !self.calls.is_empty()
    }

    fn is_interrupted(&self) -> bool {
        !self.awaiting_approval && !self.calls.is_empty()
    }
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
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

    let (page, per_page) = parse_pagination(&request);
    let (participant_type, participant_id) = (&user).participant_identity();

    let total = db::table("agent_conversations")
        .filter(db::col("participant_type").eq(participant_type.as_str()))
        .filter(db::col("participant_id").eq(participant_id.as_str()))
        .count()
        .await?;

    let offset = page.saturating_sub(1).saturating_mul(per_page);
    let rows: Vec<ConversationRecordRow> = if offset >= total {
        Vec::new()
    } else {
        db::table("agent_conversations")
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
            .await?
    };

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
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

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

    let mut wire_messages: Vec<Value> = Vec::with_capacity(msg_rows.len());

    for row in msg_rows {
        let parsed: Option<Message> = serde_json::from_str(&row.payload).ok();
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

    // Read pending approvals from the live tail of the conversation, not from the returned page, so
    // `awaitingApproval` stays accurate when paginating older history.
    let unanswered = load_unanswered_tool_calls(&conv.id).await?;

    let pending_approvals = if !unanswered.is_pending_approval() {
        Vec::new()
    } else {
        let active_site = conversation_site(&conv)
            .or_else(|| resolve_active_site(&state, &session, None).ok())
            .unwrap_or_else(|| default_site_handle(&state));
        let editor_session = build_editor_session(&user, active_site, &state).await;
        let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), editor_session);
        unanswered
            .calls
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
    state: Inject<AppState>,
) -> laravel::Result<Response> {
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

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
        // Lock the parent `agent_conversations` row FIRST (consistent parent-before-child lock
        // order on PostgreSQL, preventing AB/BA deadlocks with message inserts or pruning).
        let Some(locked) = db::table("agent_conversations")
            .select(["id"])
            .filter(db::col("id").eq(conv_id.as_str()))
            .filter(db::col("participant_type").eq(participant_type.as_str()))
            .filter(db::col("participant_id").eq(participant_id.as_str()))
            .lock_for_update()
            .first::<ConversationIdRow>()
            .await?
        else {
            return Ok::<_, laravel::Error>(0u64);
        };

        db::table("agent_conversation_messages")
            .filter(db::col("conversation_id").eq(locked.id.as_str()))
            .delete()
            .await?;

        let count = db::table("agent_conversations")
            .filter(db::col("id").eq(locked.id.as_str()))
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
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&live_config.ai).await {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.chat", live_config.ai.rate_limit_rpm).await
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

    let (effective_conversation_id, active_site, conv_lock) = if let Some(cid) = conversation_id {
        if load_owned_conversation(&cid, &user).await?.is_none() {
            return Ok(cp_json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                "Conversation not found.",
            ));
        }
        let active_site = match resolve_active_site(&state, &session, payload.site.as_deref()) {
            Ok(site) => site,
            Err(resp) => return Ok(resp),
        };
        let guard = match acquire_conversation_lock(&cid).await? {
            Some(lock) => lock,
            None => {
                return Ok(cp_json_error(
                    StatusCode::CONFLICT,
                    "conversation_busy",
                    "Another AI Studio turn or approval is already in progress for this conversation.",
                ));
            }
        };
        // Re-verify ownership under the lock to close the TOCTOU window if the conversation was
        // deleted concurrently while waiting for lock acquisition.
        if load_owned_conversation(&cid, &user).await?.is_none() {
            guard.release_now().await;
            return Ok(cp_json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                "Conversation not found.",
            ));
        }
        let unanswered = load_unanswered_tool_calls(&cid).await?;
        if unanswered.is_pending_approval() {
            guard.release_now().await;
            return Ok(cp_json_error(
                StatusCode::CONFLICT,
                "approval_required",
                "This conversation has pending tool approvals. Resolve them before sending a new message.",
            ));
        }
        if unanswered.is_interrupted() {
            record_interrupted_tool_calls(&cid, unanswered.calls).await?;
        }
        (cid, active_site, guard)
    } else {
        let active_site = match resolve_active_site(&state, &session, payload.site.as_deref()) {
            Ok(site) => site,
            Err(resp) => return Ok(resp),
        };
        let new_id = ulid::Ulid::generate().to_string();
        let (participant_type, participant_id) = (&user).participant_identity();
        let Some(mut guard) = acquire_conversation_lock(&new_id).await? else {
            return Ok(cp_json_error(
                StatusCode::CONFLICT,
                "conversation_busy",
                "Another AI Studio turn or approval is already in progress for this conversation.",
            ));
        };
        let title = derive_conversation_title(message);
        let site_meta_str = json!({ CONVERSATION_SITE_META_KEY: active_site }).to_string();
        let now_ts = laravel::now().timestamp();
        let id_for_tx = new_id.clone();
        let ptype_for_tx = participant_type.clone();
        let pid_for_tx = participant_id.clone();
        if let Err(err) = db::transaction(async move |_tx| {
            db::table("agent_conversations")
                .insert(db::values! {
                    id: id_for_tx.as_str(),
                    participant_type: ptype_for_tx.as_str(),
                    participant_id: pid_for_tx.as_str(),
                    title: title.as_str(),
                    meta: site_meta_str.as_str(),
                    created_at: now_ts,
                    updated_at: now_ts,
                })
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        {
            guard.release_now().await;
            return Err(err);
        }
        guard.arm_empty_cleanup(new_id.clone(), participant_type, participant_id);
        (new_id, active_site, guard)
    };

    let site_meta = json!({ CONVERSATION_SITE_META_KEY: active_site });
    let editor_session = build_editor_session(&user, active_site, &state).await;
    let lock_guard = Arc::new(conv_lock);
    let stream_guard = Arc::clone(&lock_guard) as Arc<dyn std::any::Any + Send + Sync>;
    let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), editor_session)
        .with_stream_guard(stream_guard);

    let pending = agent
        .for_user(&user)
        .conversation(Some(effective_conversation_id.as_str()))
        .meta(site_meta)
        .prompt(message.to_owned());

    let stream = attach_optional_lock(pending.stream(), Some(lock_guard));
    Ok(into_sse_response(stream, protocol))
}

/// `POST /cp/api/ai/conversations/{id}/approvals` — Resumes paused tool calls in a stored
/// conversation via `.for_user(&user).resume(id).approvals(decisions).stream()`, surfacing
/// `409 Conflict` (`approval_mismatch`) cleanly on stale, unknown, or missing tool call IDs.
///
/// The calls run on the site the conversation was using when they were proposed, whatever site is
/// active in the Control Panel now. Naming a different `site` returns `409 site_mismatch`.
pub async fn resume_approvals(
    Params(id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.approvals", live_config.ai.rate_limit_rpm).await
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
    let unanswered = load_unanswered_tool_calls(&conv.id).await?;
    let pending_ids: Vec<&str> = if unanswered.is_pending_approval() {
        unanswered.calls.iter().map(|c| c.id.as_str()).collect()
    } else {
        Vec::new()
    };
    if let Err(msg) = validate_decisions_against_pending(&pending_ids, &decisions) {
        conv_lock.release_now().await;
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            msg,
        ));
    }

    // Bare reject-all (`Decision::Reject { reason: None }` for every pending call) terminates
    // without calling an LLM, so it must remain usable even when the daily token budget is spent.
    if !is_bare_reject_all(&pending_ids, &decisions)
        && let Err(err) = ensure_daily_budget_available(&live_config.ai).await
    {
        conv_lock.release_now().await;
        return Ok(err.into_cp_response());
    }

    // Reload under the lock: verify the conversation wasn't deleted concurrently and pick up any
    // site changes from an earlier turn.
    let Some(locked_conv) = load_owned_conversation(&conv.id, &user).await? else {
        conv_lock.release_now().await;
        return Ok(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Conversation not found.",
        ));
    };
    let proposed_site = conversation_site(&locked_conv);
    let requested_site = payload
        .site
        .as_deref()
        .map(str::trim)
        .filter(|site| !site.is_empty());
    if let (Some(proposed), Some(requested)) = (proposed_site.as_deref(), requested_site)
        && proposed != requested
    {
        let message = format!(
            "These tool calls were proposed for site '{proposed}' and can't be approved for '{requested}'."
        );
        conv_lock.release_now().await;
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "site_mismatch",
            message,
        ));
    }
    let active_site = match resolve_active_site(
        &state,
        &session,
        proposed_site.as_deref().or(requested_site),
    ) {
        Ok(site) => site,
        Err(resp) => {
            conv_lock.release_now().await;
            return Ok(resp);
        }
    };

    // Claim the approval before running anything. If the run is cut off, the calls then count as
    // interrupted instead of pending, so approving again can't repeat a write.
    if !claim_pending_approval(unanswered.assistant_message_id).await? {
        conv_lock.release_now().await;
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            "These tool calls were already decided.",
        ));
    }

    let site_meta = json!({ CONVERSATION_SITE_META_KEY: active_site });
    let editor_session = build_editor_session(&user, active_site, &state).await;
    let lock_guard = Arc::new(conv_lock);
    let stream_guard = Arc::clone(&lock_guard) as Arc<dyn std::any::Any + Send + Sync>;
    let agent = StokeEditorialAgent::for_editor(Arc::new((*state).clone()), editor_session)
        .with_stream_guard(stream_guard);

    let pending = agent
        .for_user(&user)
        .resume(&conv.id)
        .meta(site_meta)
        .approvals(decisions);

    let stream = attach_optional_lock(pending.stream(), Some(lock_guard));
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
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&live_config.ai).await {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.tasks", live_config.ai.rate_limit_rpm).await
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
    state: Inject<AppState>,
) -> laravel::Result<Response> {
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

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
    let pending_call_ids = pending_call_ids_from_attributes(info.attributes());
    // Streamed approval events omit large arguments, so the full list comes from the journal.
    let pending_approvals: Vec<PendingApproval> = match info.attributes().get("approval_round") {
        Some(round) if !waiting_tokens.is_empty() => {
            let step = approval_pause_step_name(round.parse().unwrap_or_default());
            WorkflowController::step_output(run_id, &step)
                .await?
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let outcome: Option<AiEditorialTaskOutcome> = info.output().ok().flatten();
    let safe_error = sanitize_task_error(info.error());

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
            "pendingApprovals": pending_approvals,
            "canApprove": is_task_owner(&run_summary, &user),
            "outcome": outcome,
            "error": safe_error,
        }),
    ))
}

/// `POST /cp/api/ai/tasks/{task_id}/decide` — Submits human [`Decisions`] to resume a suspended
/// [`AiEditorialTaskWorkflow`], enforcing daily token budget (except bare reject-all),
/// owner/admin authorization (`404` across users), atomic concurrent-decision deduplication, and
/// `409 Conflict` (`approval_mismatch`) on non-waiting or mismatched call IDs.
///
/// Tool calls execute with the task owner's permissions, so anyone else may only reject them. Their
/// reasons go to the audit log and never to the model, where the text could steer the owner's agent;
/// rejecting every call without a reason ends the task.
pub async fn decide_task(
    Params(task_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    if let Err(resp) = ensure_ai_studio_access(&user, &state).await {
        return Ok(resp);
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "studio.task_decide", live_config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let Some((run_id, run_summary)) = load_authorized_task_run(&task_id, &user).await? else {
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

    let mut decisions = match normalize_decisions(payload.by_id, payload.fallback) {
        Ok(d) => d,
        Err(resp) => return Ok(resp),
    };

    let mut admin_reasons = Vec::new();
    if !is_task_owner(&run_summary, &user) {
        for decision in decisions.by_id.values_mut().chain(&mut decisions.fallback) {
            let Decision::Reject { reason } = decision else {
                return Ok(cp_json_error(
                    StatusCode::FORBIDDEN,
                    "owner_approval_required",
                    "Only the person who started this task can approve or edit its tool calls. You can reject them.",
                ));
            };
            admin_reasons.extend(reason.take());
        }
    }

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

    let pending_call_ids = pending_call_ids_from_attributes(info.attributes());
    let refs: Vec<&str> = pending_call_ids.iter().map(String::as_str).collect();
    if let Err(msg) = validate_decisions_against_pending(&refs, &decisions) {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            msg,
        ));
    }

    // Bare reject-all (`Decision::Reject { reason: None }` for every pending call, including
    // admin rejections whose audit reasons were stripped above) terminates without invoking an
    // LLM, so allow it even when the daily workspace token budget is exhausted.
    if !is_bare_reject_all(&refs, &decisions)
        && let Err(err) = ensure_daily_budget_available(&live_config.ai).await
    {
        return Ok(err.into_cp_response());
    }

    // Atomically claim `(task_id, active_token)` before resuming the workflow so racing duplicate
    // decisions cannot double-resume or double-audit the same approval round.
    let claim_key = format!("ai:task:decide:{task_id}:{active_token}");
    if !cache::add(&claim_key, "1", 7.days()).await? {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "approval_mismatch",
            "The pending approval wait for this AI editorial task was already resolved or cancelled.",
        ));
    }

    let delivered =
        match WorkflowController::resume_typed(Token::<Decisions>::new(active_token), decisions)
            .await
        {
            Ok(true) => true,
            Ok(false) => {
                let _ = cache::forget(&claim_key).await;
                false
            }
            Err(err) => {
                let _ = cache::forget(&claim_key).await;
                return Err(err);
            }
        };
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
        Some(if admin_reasons.is_empty() {
            format!("Submitted approval decisions for AI editorial task '{task_id}' (run={run_id})")
        } else {
            format!(
                "Rejected tool calls of AI editorial task '{task_id}' (run={run_id}): {}",
                admin_reasons.join("; ")
            )
        }),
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

fn derive_conversation_title(message: &str) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let prefix: String = chars.by_ref().take(80).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else if prefix.is_empty() {
        "New conversation".to_owned()
    } else {
        prefix
    }
}

fn into_sse_response(stream: laravel::ai::Stream<String>, protocol: StreamProtocol) -> Response {
    let response = match protocol {
        StreamProtocol::Default => stream.into_response(),
        StreamProtocol::Vercel => stream.vercel().into_response(),
        StreamProtocol::AgUi => stream.ag_ui().into_response(),
    };
    response
        .with_header(CACHE_CONTROL, "private, no-store, no-cache")
        .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .with_header("x-accel-buffering", "no")
}

/// Optional cleanup metadata for newly pre-created Turn-1 conversations so aborted/failed streams
/// that never persisted a message leave zero orphan rows behind.
#[derive(Clone)]
struct EmptyConversationCleanup {
    conversation_id: String,
    participant_type: String,
    participant_id: String,
    disarmed: Arc<AtomicBool>,
}

/// Shared handle encapsulating one-shot asynchronous release of a conversation cache lock across
/// normal finish, stream abort, and `Drop` paths.
#[derive(Clone)]
struct LockReleaseHandle {
    lock: Arc<Lock>,
    released: Arc<AtomicBool>,
    context: Option<Context>,
    empty_cleanup: Option<EmptyConversationCleanup>,
}

impl LockReleaseHandle {
    async fn cleanup_empty_if_needed(&self) {
        let Some(ref cleanup) = self.empty_cleanup else {
            return;
        };
        if cleanup.disarmed.load(Ordering::Acquire) {
            return;
        }
        let conv_id = cleanup.conversation_id.clone();
        let participant_type = cleanup.participant_type.clone();
        let participant_id = cleanup.participant_id.clone();
        let _ = db::transaction(async move |_tx| {
            let conv_id_ref = conv_id.as_str();
            let participant_type_ref = participant_type.as_str();
            let participant_id_ref = participant_id.as_str();
            db::query!(
                "DELETE FROM agent_conversations \
                 WHERE id = {conv_id_ref} \
                   AND participant_type = {participant_type_ref} \
                   AND participant_id = {participant_id_ref} \
                   AND NOT EXISTS ( \
                       SELECT 1 FROM agent_conversation_messages WHERE conversation_id = {conv_id_ref} \
                   )"
            )
            .delete()
            .await
        })
        .await;
    }

    async fn release_now(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            self.cleanup_empty_if_needed().await;
            let _ = self.lock.release().await;
        }
    }

    fn spawn_release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            let this = self.clone();
            tokio::spawn(async move {
                let ctx = this.context.clone();
                let release = async move {
                    this.cleanup_empty_if_needed().await;
                    let _ = this.lock.release().await;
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
    fn arm_empty_cleanup(
        &mut self,
        conversation_id: String,
        participant_type: String,
        participant_id: String,
    ) {
        self.handle.empty_cleanup = Some(EmptyConversationCleanup {
            conversation_id,
            participant_type,
            participant_id,
            disarmed: Arc::new(AtomicBool::new(false)),
        });
    }

    fn disarm_empty_cleanup(&self) {
        if let Some(ref cleanup) = self.handle.empty_cleanup {
            cleanup.disarmed.store(true, Ordering::Release);
        }
    }

    async fn release_now(self) {
        self.handle.release_now().await;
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
            empty_cleanup: None,
        },
    }))
}

fn attach_optional_lock(
    stream: laravel::ai::Stream<String>,
    guard: Option<Arc<ConversationStreamLock>>,
) -> laravel::ai::Stream<String> {
    let Some(guard) = guard else {
        return stream;
    };

    // On normal completion `on_finish` disarms empty-conversation cleanup and releases the cache
    // lock immediately. On stream failure `on_error` (`laravel-rust v0.6.0`) logs the redacted
    // failure and releases the lock + cleans up any empty Turn-1 row inline before the error frame
    // reaches the client. On client disconnect / abort, the lock stays held by
    // `StokeEditorialAgent`'s `stream_guard` until `execute_loop` finishes unwinding and drops the
    // final `Arc<ConversationStreamLock>`.
    let error_guard = Arc::clone(&guard);
    stream
        .on_finish(move |_resp| async move {
            guard.disarm_empty_cleanup();
            guard.handle.release_now().await;
            Ok(())
        })
        .on_error(move |err| async move {
            tracing::warn!(
                target: "stoke::ai::studio",
                error = %crate::services::ai_audit::sanitize_error(&err.to_string()),
                "AI Studio stream failed; releasing conversation lock"
            );
            error_guard.handle.release_now().await;
            Ok(())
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
        .and_then(|v| match v.trim().parse::<u64>() {
            Ok(n) => Some(n),
            Err(err) if *err.kind() == IntErrorKind::PosOverflow => Some(MAX_CONVERSATIONS_PAGE),
            Err(_) => None,
        })
        .unwrap_or(1)
        .clamp(1, MAX_CONVERSATIONS_PAGE);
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

    Ok(
        row.filter(|r| {
            r.participant_type == participant_type && r.participant_id == participant_id
        }),
    )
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
        .filter(db::col("status").eq(MessageStatus::AwaitingApproval.as_str()))
        .get()
        .await?;

    let mut tool_calls_by_conv: HashMap<String, Vec<String>> = HashMap::new();

    for row in assistant_msgs {
        if let Ok(msg) = serde_json::from_str::<Message>(&row.payload) {
            let call_ids: Vec<String> = msg.tool_calls().map(|c| c.id.clone()).collect();
            if !call_ids.is_empty() {
                tool_calls_by_conv.insert(row.conversation_id, call_ids);
            }
        }
    }

    if tool_calls_by_conv.is_empty() {
        return Ok((message_counts, HashMap::new()));
    }

    // Scope trailing tool messages per `(conversation_id, last_assistant_id)` in SQL so older
    // tool messages from other conversations on the same page are never fetched and discarded.
    let mut pair_filter = None;
    for conv_id in tool_calls_by_conv.keys() {
        let Some(&last_asst_id) = last_assistant_by_conv.get(conv_id) else {
            continue;
        };
        let cond = db::col("conversation_id").eq(conv_id.as_str()) & db::col("id").gt(last_asst_id);
        pair_filter = Some(match pair_filter {
            Some(acc) => acc | cond,
            None => cond,
        });
    }
    let Some(pair_filter) = pair_filter else {
        return Ok((message_counts, HashMap::new()));
    };

    let trailing_tool_msgs: Vec<MessageIdConvPayloadRow> = db::table("agent_conversation_messages")
        .select(["id", "conversation_id", "payload"])
        .filter(db::col("role").eq("tool"))
        .filter(pair_filter)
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

/// Loads the tool calls of the latest assistant turn that have no stored result, matching
/// `laravel::ai::loop_runner::resume_from_approvals`, and whether that turn paused for approval.
async fn load_unanswered_tool_calls(conversation_id: &str) -> laravel::Result<UnansweredToolCalls> {
    let newest_first: Vec<MessageTailRow> = db::table("agent_conversation_messages")
        .select(["id", "status", "payload"])
        .filter(db::col("conversation_id").eq(conversation_id))
        .order_by(db::col("id").desc())
        .limit(EDITORIAL_MAX_CONVERSATION_MESSAGES as u64)
        .get()
        .await?;

    let mut answered: HashSet<String> = HashSet::new();
    for row in newest_first {
        let Ok(message) = serde_json::from_str::<Message>(&row.payload) else {
            continue;
        };
        if message.role == AiRole::Assistant {
            return Ok(UnansweredToolCalls {
                assistant_message_id: row.id,
                awaiting_approval: row.status == MessageStatus::AwaitingApproval.as_str(),
                calls: message
                    .tool_calls()
                    .filter(|call| !answered.contains(&call.id))
                    .cloned()
                    .collect(),
            });
        }
        answered.extend(message.tool_results_iter().map(|result| result.id.clone()));
    }
    Ok(UnansweredToolCalls::default())
}

/// Marks a paused assistant turn as no longer awaiting approval, returning `false` when another
/// request already did. Wrapped in `db::transaction(...)` so `laravel-rust v0.5.0`'s automatic
/// lost-connection retry cannot re-run the `UPDATE` after commit and falsely return `0` rows.
async fn claim_pending_approval(assistant_message_id: i64) -> laravel::Result<bool> {
    let claimed = db::transaction(async move |_tx| {
        db::table("agent_conversation_messages")
            .filter(db::col("id").eq(assistant_message_id))
            .filter(db::col("status").eq(MessageStatus::AwaitingApproval.as_str()))
            .update(db::values! { status: MessageStatus::Completed.as_str() })
            .await
    })
    .await?;
    Ok(claimed > 0)
}

/// Stores failed results for tool calls whose run was cut off, so the conversation can continue and
/// the model knows to check before repeating them.
async fn record_interrupted_tool_calls(
    conversation_id: &str,
    calls: Vec<ToolCall>,
) -> laravel::Result<()> {
    let results = calls
        .into_iter()
        .map(|call| ToolResult {
            id: call.id,
            name: call.name,
            arguments: call.arguments,
            output: ToolOutput::text(INTERRUPTED_TOOL_CALL_MESSAGE),
            result_id: call.result_id,
            failed: true,
            denied: false,
        })
        .collect();
    let message = Message::tool_results(results);
    let payload = serde_json::to_string(&message)?;

    // The caller holds the conversation lock. The transaction keeps the lost-connection retry from
    // inserting the message twice.
    let conversation_id = conversation_id.to_owned();
    db::transaction(async move |_tx| {
        db::table("agent_conversation_messages")
            .insert(db::values! {
                conversation_id: conversation_id.as_str(),
                agent: "StokeEditorialAgent",
                role: "tool",
                status: MessageStatus::Completed.as_str(),
                content: message.text(),
                payload: payload.as_str(),
                created_at: laravel::now().timestamp(),
            })
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
}

/// Site the conversation's latest turn ran on, as recorded in its `meta`.
fn conversation_site(conv: &ConversationRecordRow) -> Option<String> {
    parse_optional_json_str(conv.meta.as_deref())
        .get(CONVERSATION_SITE_META_KEY)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn is_task_owner(run: &WorkflowRunSummary, user: &User) -> bool {
    run.attributes
        .get("owner_user_id")
        .is_some_and(|owner| *owner == user.id.to_string())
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

// Sites come from `content_store.config()`, which `PUT /cp/settings` reloads. `state.config` is fixed
// at boot, so a site added since then would be missing from it.
fn default_site_handle(state: &AppState) -> String {
    let config = state.content_store.config();
    config
        .default_site()
        .or_else(|| config.sites.first())
        .map(|s| s.handle.clone())
        .unwrap_or_else(|| "default".to_owned())
}

fn resolve_active_site(
    state: &AppState,
    session: &Session,
    requested: Option<&str>,
) -> Result<String, Response> {
    let config = state.content_store.config();
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if config.site(raw).is_some() {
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
        .filter(|handle| config.site(handle).is_some())
    {
        return Ok(from_session);
    }

    Ok(default_site_handle(state))
}

/// Returns `true` when every pending tool call resolves to a bare rejection (`Decision::Reject {
/// reason: None }`), meaning resuming terminates without invoking an LLM or spending token budget.
fn is_bare_reject_all(pending_ids: &[&str], decisions: &Decisions) -> bool {
    !pending_ids.is_empty()
        && pending_ids.iter().all(|id| {
            matches!(
                decisions.decision_for(id),
                Some(Decision::Reject { reason: None })
            )
        })
}

fn is_safe_user_facing_task_error(sanitized: &str) -> bool {
    let lower = sanitized.to_ascii_lowercase();
    let looks_internal = lower.contains("sql")
        || lower.contains("sqlite")
        || lower.contains("postgres")
        || lower.contains("database")
        || lower.contains("relation \"")
        || lower.contains("no such table")
        || lower.contains("constraint failed")
        || lower.contains("redis")
        || lower.contains("cache")
        || lower.contains("deadlock")
        || lower.contains("connection refused")
        || lower.contains("connection reset")
        || lower.contains("panicked at")
        || lower.contains("backtrace")
        || lower.contains("os error")
        || lower.contains("permission denied")
        || lower.contains("/var/")
        || lower.contains("/tmp/")
        || lower.contains("/etc/")
        || lower.contains("stack trace");
    if looks_internal {
        return false;
    }

    lower.contains("ai is disabled")
        || lower.contains("ai capability")
        || lower.contains("ai is not configured")
        || lower.contains("not configured")
        || lower.contains("invalid stoke ai configuration")
        || lower.contains("token budget")
        || lower.contains("rate limit")
        || lower.contains("approval")
        || lower.contains("invalid ai editorial task id")
        || lower.contains("no longer exists")
        || lower.contains("timed out")
        || lower.contains("cancelled")
        || lower.contains("canceled")
        || lower.contains("interrupted")
}

fn sanitize_task_error(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    let sanitized = crate::services::ai_audit::sanitize_error(raw);
    let app_debug = laravel::config()
        .section::<laravel::config::app::App>()
        .debug;
    if app_debug || is_safe_user_facing_task_error(&sanitized) {
        Some(sanitized)
    } else {
        Some("The editorial task failed due to an internal error.".to_owned())
    }
}

async fn ensure_ai_studio_access(user: &User, state: &AppState) -> Result<(), Response> {
    let roles = load_user_roles(user).await;
    let live_config = state.content_store.config();
    let probe_session = EditorSession {
        user_id: user.id,
        is_super_admin: user.is_super_admin,
        roles,
        active_site: default_site_handle(state),
        draft_only_policy: live_config.ai.draft_only_policy,
    };
    let graph = state.content_store.load();
    let allowed = probe_session.has_any_content_view_access(&graph)
        || probe_session.can_view_assets()
        || probe_session.can_any(
            &["ai.view", "ai.manage", "blueprints.manage", "settings.manage"],
            None,
        );
    if !allowed {
        return Err(cp_json_error(
            StatusCode::FORBIDDEN,
            "forbidden",
            "You do not have permission to use AI Studio.",
        ));
    }
    Ok(())
}

async fn build_editor_session(user: &User, active_site: String, state: &AppState) -> EditorSession {
    let roles = load_user_roles(user).await;
    let live_config = state.content_store.config();
    EditorSession {
        user_id: user.id,
        is_super_admin: user.is_super_admin,
        roles,
        active_site,
        draft_only_policy: live_config.ai.draft_only_policy,
    }
}
