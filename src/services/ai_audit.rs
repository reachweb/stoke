//! AI SDK telemetry, audit logging, daily token budget accounting, and live Reverb inbox
//! broadcasts (`R8.1` Wave 2).
//!
//! Subscribes to `laravel::ai::events::*`, persists structured [`AuditLog`] rows
//! (`actor_type = "ai_sdk"`, `transport = "laravel_ai"`), increments the shared daily token
//! spend counter (`ai:budget:daily:{YYYY-MM-DD}`) immediately on every `StepCompleted` /
//! `StepFailed` (for agent runs) and capability completion event, and broadcasts
//! [`McpActionLogged`] to `private-cp.ai.inbox` so Control Panel admins observe live AI activity
//! alongside MCP calls.
//!
//! Listeners never propagate persistence, cache, or broadcast errors back into AI execution:
//! operational errors are logged via `tracing::warn!`.

use laravel::ai::events::{
    AgentFailedOver, AgentPrompted, AudioGenerated, Classified, EmbeddingsGenerated,
    ImageGenerated, StepCompleted, StepFailed, ToolApprovalRequested, ToolFailed, ToolInvoked,
    TranscriptionGenerated,
};
use laravel::ai::{StoppedBy, Usage};
use laravel::event::{Dispatcher, Event};
use laravel::model::create;
use laravel::workflow::RunId;
use laravel::workflow::events::{RunCancelled, RunCompleted, RunFailed};
use serde_json::{Value, json};

use crate::compat::ai::record_daily_token_usage;
use crate::events::McpActionLogged;
use crate::models::AuditLog;
use crate::workflows::{
    AI_BULK_ALT_TEXT_WORKFLOW_NAME, AI_BULK_SEO_WORKFLOW_NAME, AI_EDITORIAL_TASK_WORKFLOW_NAME,
};

/// Maximum length for sanitized labels (agent names, provider names, IDs) stored in `audit_logs`.
const MAX_AUDIT_LABEL_CHARS: usize = 160;

/// Maximum length for sanitized error descriptions stored in `audit_logs.diff_summary`.
const MAX_AUDIT_ERROR_CHARS: usize = 512;

/// Registers all `laravel::ai::events::*` audit & telemetry listeners and terminal AI workflow
/// completion Reverb broadcasters on `events`.
pub fn register_ai_audit_listeners(events: &mut Dispatcher) {
    events.listen(on_step_completed);
    events.listen(on_step_failed);
    events.listen(on_agent_prompted);
    events.listen(on_tool_invoked);
    events.listen(on_tool_failed);
    events.listen(on_tool_approval_requested);
    events.listen(on_agent_failed_over);
    events.listen(on_image_generated);
    events.listen(on_audio_generated);
    events.listen(on_transcription_generated);
    events.listen(on_embeddings_generated);
    events.listen(on_classified);
    events.listen(on_workflow_run_completed);
    events.listen(on_workflow_run_failed);
    events.listen(on_workflow_run_cancelled);
}

fn is_stoke_ai_workflow(workflow: &str) -> bool {
    matches!(
        workflow,
        AI_BULK_ALT_TEXT_WORKFLOW_NAME
            | AI_BULK_SEO_WORKFLOW_NAME
            | "stoke.ai_translate"
            | AI_EDITORIAL_TASK_WORKFLOW_NAME
    )
}

async fn broadcast_ai_workflow_finished(workflow: &str, run_id: RunId, outcome: &'static str) {
    if !is_stoke_ai_workflow(workflow) {
        return;
    }
    let inbox_event = McpActionLogged {
        actor_type: "ai_sdk".to_owned(),
        actor_id: None,
        transport: Some("laravel_ai".to_owned()),
        action: "ai.workflow.finished".to_owned(),
        target_path: Some(format!("workflow:{run_id}")),
        outcome: outcome.to_owned(),
        duration_ms: None,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    if let Err(err) = laravel::event::dispatch(inbox_event).await {
        tracing::warn!(
            target: "stoke::ai::audit",
            workflow,
            run_id = %run_id,
            outcome,
            error = %err,
            "failed to broadcast AI workflow completion to private-cp.ai.inbox"
        );
    }
}

async fn on_workflow_run_completed(event: Event<RunCompleted>) {
    broadcast_ai_workflow_finished(&event.workflow, event.run_id, "completed").await;
}

async fn on_workflow_run_failed(event: Event<RunFailed>) {
    broadcast_ai_workflow_finished(&event.workflow, event.run_id, "failed").await;
}

async fn on_workflow_run_cancelled(event: Event<RunCancelled>) {
    broadcast_ai_workflow_finished(&event.workflow, event.run_id, "cancelled").await;
}

fn sanitize_label(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(MAX_AUDIT_LABEL_CHARS)
        .collect()
}

pub(crate) fn sanitize_error(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    redact_secrets(&cleaned)
        .chars()
        .take(MAX_AUDIT_ERROR_CHARS)
        .collect()
}

/// Redacts RFC 3986 URL-embedded credentials (`://user:pass@host`), bearer tokens, HTTP
/// credential headers (with or without spaces after `:`), JSON secret fields, sensitive query
/// parameters, and known provider API key prefixes from upstream provider/tool error strings
/// before persisting into `audit_logs.diff_summary`.
pub(crate) fn redact_secrets(input: &str) -> String {
    let pass0 = redact_url_userinfo(input);
    let pass1 = redact_bearer_tokens(&pass0);
    let pass2 = redact_json_secret_fields(&pass1);
    let pass3 = redact_inline_header_secrets(&pass2);
    let pass4 = redact_query_secret_params(&pass3);
    redact_api_key_prefixes(&pass4)
}

fn is_url_authority_delimiter(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '/' | '?' | '#' | '"' | '\'' | ')' | ']' | '}' | ',' | ';' | '<' | '>' | '\\'
        )
}

/// Redacts RFC 3986 URL authority userinfo (`scheme://user:pass@host` / `scheme://token@host`
/// -> `scheme://[redacted]@host`), leaving `@` in paths, query parameters, and standalone email
/// addresses intact.
fn redact_url_userinfo(input: &str) -> String {
    let mut current = input.to_owned();
    let mut search_from = 0usize;

    while search_from < current.len() {
        let Some(rel) = current[search_from..].find("://") else {
            break;
        };
        let scheme_sep = search_from + rel;
        let auth_start = scheme_sep + 3;

        if scheme_sep == 0
            || !matches!(
                current.as_bytes()[scheme_sep - 1],
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'+' | b'-' | b'.'
            )
        {
            search_from = auth_start;
            continue;
        }

        let auth_end = current[auth_start..]
            .find(is_url_authority_delimiter)
            .map_or(current.len(), |offset| auth_start + offset);
        let authority = &current[auth_start..auth_end];

        let Some(at_rel) = authority.rfind('@') else {
            search_from = auth_end;
            continue;
        };

        let userinfo_end = auth_start + at_rel;
        let host_part = &current[userinfo_end + 1..auth_end];
        if at_rel == 0 || host_part.is_empty() {
            search_from = auth_end;
            continue;
        }

        if &current[auth_start..userinfo_end] == "[redacted]" {
            search_from = auth_end;
            continue;
        }

        current.replace_range(auth_start..userinfo_end, "[redacted]");
        search_from = auth_start + "[redacted]".len() + 1;
    }

    current
}

fn is_left_boundary(bytes: &[u8], pos: usize) -> bool {
    pos == 0 || !is_word_byte(bytes[pos - 1])
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn is_secret_value_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '"' | '\'' | ',' | ';' | ')' | '}' | ']' | '\\')
}

fn is_query_value_delimiter(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '&' | '#' | '"' | '\'' | ')' | ',' | ';' | '}' | ']' | '\\')
}

fn is_api_key_body_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Redacts `Bearer <token>` regardless of surrounding quotes or JSON/header punctuation.
fn redact_bearer_tokens(input: &str) -> String {
    let mut current = input.to_owned();
    let mut search_from = 0usize;

    while search_from < current.len() {
        let lower = current[search_from..].to_ascii_lowercase();
        let Some(rel) = lower.find("bearer") else {
            break;
        };
        let pos = search_from + rel;
        let after_kw = pos + "bearer".len();
        if !is_left_boundary(current.as_bytes(), pos) {
            search_from = after_kw;
            continue;
        }

        let rest = &current[after_kw..];
        let ws_len = rest
            .find(|ch: char| !matches!(ch, ' ' | '\t'))
            .unwrap_or(rest.len());
        if ws_len == 0 {
            search_from = after_kw;
            continue;
        }

        let val_start = after_kw + ws_len;
        let val_end = current[val_start..]
            .find(is_secret_value_delimiter)
            .map_or(current.len(), |offset| val_start + offset);
        if val_start == val_end || &current[val_start..val_end] == "[redacted]" {
            search_from = val_end.max(after_kw);
            continue;
        }

        current.replace_range(val_start..val_end, "[redacted]");
        search_from = val_start + "[redacted]".len();
    }

    current
}

/// Redacts quoted JSON string values for known secret keys (`"api_key":"..."`,
/// `"access_token": "..."`, `"secret":"..."`, `"token":"..."`, `"authorization":"..."`, etc.),
/// supporting both raw JSON and JSON-escaped `\"key\":\"value\"` error payloads.
fn redact_json_secret_fields(input: &str) -> String {
    const SECRET_KEYS: &[&str] = &[
        "api_key",
        "apikey",
        "api-key",
        "access_token",
        "refresh_token",
        "id_token",
        "client_secret",
        "secret",
        "token",
        "password",
        "passwd",
        "authorization",
        "x-api-key",
        "x-goog-api-key",
        "xi-api-key",
        "x-auth-token",
    ];

    let mut current = input.to_owned();
    for key in SECRET_KEYS {
        let mut search_from = 0usize;
        while search_from < current.len() {
            let lower = current[search_from..].to_ascii_lowercase();
            let Some(rel) = lower.find(key) else {
                break;
            };
            let pos = search_from + rel;
            let key_end = pos + key.len();

            // Must be opened by `"` (or escaped `\"`).
            if pos == 0 || current.as_bytes()[pos - 1] != b'"' {
                search_from = key_end;
                continue;
            }
            let escaped = pos >= 2 && current.as_bytes()[pos - 2] == b'\\';

            // Must close the key quote with matching `\"` or `"`.
            let after_close_quote = if escaped {
                let Some(rem) = current[key_end..].strip_prefix("\\\"") else {
                    search_from = key_end;
                    continue;
                };
                current.len() - rem.len()
            } else {
                let Some(rem) = current[key_end..].strip_prefix('"') else {
                    search_from = key_end;
                    continue;
                };
                current.len() - rem.len()
            };

            // Skip horizontal whitespace, require `:`, skip horizontal whitespace.
            let mut cursor = after_close_quote;
            while cursor < current.len() && matches!(current.as_bytes()[cursor], b' ' | b'\t') {
                cursor += 1;
            }
            if cursor >= current.len() || current.as_bytes()[cursor] != b':' {
                search_from = after_close_quote;
                continue;
            }
            cursor += 1;
            while cursor < current.len() && matches!(current.as_bytes()[cursor], b' ' | b'\t') {
                cursor += 1;
            }

            // Require opening quote matching the key's escaping mode.
            let val_start = if escaped {
                if current[cursor..].starts_with("\\\"") {
                    cursor + 2
                } else {
                    search_from = cursor;
                    continue;
                }
            } else if current[cursor..].starts_with('"') {
                cursor + 1
            } else {
                search_from = cursor;
                continue;
            };

            let Some(val_end) = find_json_string_end(&current, val_start, escaped) else {
                search_from = val_start;
                continue;
            };

            let existing = &current[val_start..val_end];
            if existing.is_empty()
                || existing == "[redacted]"
                || existing.eq_ignore_ascii_case("bearer [redacted]")
                || existing.eq_ignore_ascii_case("basic [redacted]")
            {
                search_from = val_end;
                continue;
            }

            current.replace_range(val_start..val_end, "[redacted]");
            search_from = val_start + "[redacted]".len();
        }
    }

    current
}

fn find_json_string_end(s: &str, start: usize, escaped_quotes: bool) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        if escaped_quotes {
            if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                return Some(i);
            }
        } else {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Redacts inline HTTP header forms with or without whitespace after `:` (e.g.
/// `x-api-key:lc_live_...`, `x-goog-api-key: ...`, `xi-api-key:sk_...`, `Authorization:Basic ...`).
fn redact_inline_header_secrets(input: &str) -> String {
    const HEADERS: &[&str] = &[
        "x-api-key:",
        "x-goog-api-key:",
        "xi-api-key:",
        "x-auth-token:",
        "api-key:",
        "authorization:",
    ];

    let mut current = input.to_owned();
    for header in HEADERS {
        let is_auth = *header == "authorization:";
        let mut search_from = 0usize;
        while search_from < current.len() {
            let lower = current[search_from..].to_ascii_lowercase();
            let Some(rel) = lower.find(header) else {
                break;
            };
            let pos = search_from + rel;
            let after_colon = pos + header.len();
            if !is_left_boundary(current.as_bytes(), pos) {
                search_from = after_colon;
                continue;
            }

            let mut val_start = after_colon;
            while val_start < current.len() && matches!(current.as_bytes()[val_start], b' ' | b'\t')
            {
                val_start += 1;
            }

            // Preserve `Bearer ` / `Basic ` / `Token ` scheme prefix inside `Authorization:`.
            if is_auth {
                let tail_lower = current[val_start..].to_ascii_lowercase();
                for scheme in ["bearer", "basic", "token"] {
                    if let Some(after_scheme) = tail_lower.strip_prefix(scheme) {
                        let ws_len = after_scheme
                            .find(|ch: char| !matches!(ch, ' ' | '\t'))
                            .unwrap_or(after_scheme.len());
                        if ws_len > 0 {
                            val_start += scheme.len() + ws_len;
                            break;
                        }
                    }
                }
            }

            let val_end = current[val_start..]
                .find(is_secret_value_delimiter)
                .map_or(current.len(), |offset| val_start + offset);
            if val_start == val_end || &current[val_start..val_end] == "[redacted]" {
                search_from = val_end.max(after_colon);
                continue;
            }

            current.replace_range(val_start..val_end, "[redacted]");
            search_from = val_start + "[redacted]".len();
        }
    }

    current
}

/// Redacts sensitive URL query or form parameters (`api_key=`, `access_token=`, `secret=`, etc.).
fn redact_query_secret_params(input: &str) -> String {
    const PARAMS: &[&str] = &[
        "api_key=",
        "apikey=",
        "access_token=",
        "refresh_token=",
        "client_secret=",
        "secret=",
        "password=",
        "passwd=",
        "key=",
        "token=",
    ];

    let mut current = input.to_owned();
    for needle in PARAMS {
        let mut search_from = 0usize;
        while search_from < current.len() {
            let lower = current[search_from..].to_ascii_lowercase();
            let Some(rel) = lower.find(needle) else {
                break;
            };
            let pos = search_from + rel;
            let val_start = pos + needle.len();
            if pos > 0 && is_word_byte(current.as_bytes()[pos - 1]) {
                search_from = val_start;
                continue;
            }

            let val_end = current[val_start..]
                .find(is_query_value_delimiter)
                .map_or(current.len(), |offset| val_start + offset);
            if val_start == val_end || &current[val_start..val_end] == "[redacted]" {
                search_from = val_end.max(val_start);
                continue;
            }

            current.replace_range(val_start..val_end, "[redacted]");
            search_from = val_start + "[redacted]".len();
        }
    }

    current
}

/// Redacts standalone provider API keys (`sk-...`, `sk_...`, `AIza...`, `xai-...`) and Stoke
/// MCP Personal Access Tokens (`stoke_pat_...`) even when embedded inside quotes or punctuation.
fn redact_api_key_prefixes(input: &str) -> String {
    const PREFIXES: &[(&str, usize)] = &[
        ("sk-", 12),
        ("sk_", 12),
        ("AIza", 20),
        ("xai-", 12),
        ("stoke_pat_", 16),
    ];

    let mut current = input.to_owned();
    for &(prefix, min_len) in PREFIXES {
        let mut search_from = 0usize;
        while search_from < current.len() {
            let Some(rel) = current[search_from..].find(prefix) else {
                break;
            };
            let pos = search_from + rel;
            if pos > 0 && is_api_key_body_byte(current.as_bytes()[pos - 1]) {
                search_from = pos + prefix.len();
                continue;
            }

            let mut end = pos + prefix.len();
            while end < current.len() && is_api_key_body_byte(current.as_bytes()[end]) {
                end += 1;
            }
            if end - pos < min_len {
                search_from = end;
                continue;
            }

            current.replace_range(pos..end, "[redacted]");
            search_from = pos + "[redacted]".len();
        }
    }

    current
}

const fn stopped_by_str(stopped_by: StoppedBy) -> &'static str {
    match stopped_by {
        StoppedBy::Model => "model",
        StoppedBy::StopCondition => "stop_condition",
        StoppedBy::MaxSteps => "max_steps",
        StoppedBy::Approval => "approval",
        StoppedBy::ToolWithoutExecute => "tool_without_execute",
        StoppedBy::Middleware => "middleware",
    }
}

const fn outcome_for_stopped_by(stopped_by: StoppedBy) -> &'static str {
    match stopped_by {
        StoppedBy::Model | StoppedBy::StopCondition => "ok",
        StoppedBy::Approval => "awaiting_approval",
        StoppedBy::Middleware => "stopped",
        StoppedBy::MaxSteps => "max_steps",
        StoppedBy::ToolWithoutExecute => "paused",
    }
}

fn append_usage_fields(summary: &mut Value, usage: &Usage, include_extended: bool) {
    if let Some(map) = summary.as_object_mut() {
        map.insert("input_tokens".to_owned(), json!(usage.input_tokens));
        map.insert("output_tokens".to_owned(), json!(usage.output_tokens));
        map.insert("total_tokens".to_owned(), json!(usage.total_tokens()));
        map.insert(
            "cached_tokens".to_owned(),
            json!(usage.cache_read_input_tokens.unwrap_or(0)),
        );
        if include_extended {
            map.insert(
                "cache_write_tokens".to_owned(),
                json!(usage.cache_write_input_tokens.unwrap_or(0)),
            );
            map.insert(
                "reasoning_tokens".to_owned(),
                json!(usage.reasoning_tokens.unwrap_or(0)),
            );
        }
    }
}

async fn increment_budget_best_effort(action: &'static str, tokens: u64) {
    if tokens == 0 {
        return;
    }
    if let Err(err) = record_daily_token_usage(tokens).await {
        tracing::warn!(
            target: "stoke::ai::audit",
            action,
            tokens,
            error = %err,
            "failed to increment daily AI token budget counter"
        );
    }
}

async fn write_ai_audit_and_broadcast(
    actor_id: Option<String>,
    action: &'static str,
    invocation_id: &str,
    summary: Value,
    outcome: &'static str,
    broadcast_inbox: bool,
) {
    let clean_invocation = sanitize_label(invocation_id);
    let target_path =
        (!clean_invocation.is_empty()).then(|| format!("ai:invocation:{clean_invocation}"));
    let diff_summary = serde_json::to_string(&summary).unwrap_or_else(|_| "{}".to_owned());

    let actor_for_db = actor_id.clone();
    let target_for_db = target_path.clone();
    if let Err(err) = laravel::db::transaction(async move |_tx| {
        create!(AuditLog {
            actor_type: "ai_sdk",
            actor_id: actor_for_db,
            transport: Some("laravel_ai".to_owned()),
            action: action,
            target_path: target_for_db,
            diff_summary: Some(diff_summary),
            before_hash: None,
            after_hash: None,
            outcome: outcome,
            duration_ms: None,
        })
        .await
    })
    .await
    {
        tracing::warn!(
            target: "stoke::ai::audit",
            action,
            error = %err,
            "failed to persist AI SDK audit log entry"
        );
    }

    if broadcast_inbox {
        let inbox_event = McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id,
            transport: Some("laravel_ai".to_owned()),
            action: action.to_owned(),
            target_path,
            outcome: outcome.to_owned(),
            duration_ms: None,
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        if let Err(err) = laravel::event::dispatch(inbox_event).await {
            tracing::warn!(
                target: "stoke::ai::audit",
                action,
                error = %err,
                "failed to broadcast AI SDK activity to private-cp.ai.inbox"
            );
        }
    }
}

async fn record_capability_audit(
    action: &'static str,
    invocation_id: &str,
    provider: &str,
    model: &str,
    usage: &Usage,
    extra_fields: Value,
) {
    increment_budget_best_effort(action, usage.total_tokens()).await;

    let clean_provider = sanitize_label(provider);
    let mut summary = json!({
        "invocation_id": sanitize_label(invocation_id),
        "provider": clean_provider,
        "model": sanitize_label(model),
    });
    if let (Some(dst), Some(src)) = (summary.as_object_mut(), extra_fields.as_object()) {
        for (key, value) in src {
            dst.insert(key.clone(), value.clone());
        }
    }
    append_usage_fields(&mut summary, usage, false);

    write_ai_audit_and_broadcast(
        (!clean_provider.is_empty()).then_some(clean_provider),
        action,
        invocation_id,
        summary,
        "ok",
        true,
    )
    .await;
}

/// Increments the shared daily workspace token counter immediately after every model step so
/// concurrent runs observe live spend and multi-step runs that fail on a later step never drop
/// already-billed tokens.
async fn on_step_completed(event: Event<StepCompleted>) {
    increment_budget_best_effort("ai.step.completed", event.usage.total_tokens()).await;
}

/// Captures partial billed token usage on failed model steps (where `AgentPrompted` is never
/// dispatched), persists an `ai.step.failed` audit entry, and broadcasts to `private-cp.ai.inbox`.
async fn on_step_failed(event: Event<StepFailed>) {
    if let Some(usage) = &event.usage {
        increment_budget_best_effort("ai.step.failed", usage.total_tokens()).await;
    }

    let agent = sanitize_label(&event.agent);
    let provider = sanitize_label(&event.provider);
    let model = sanitize_label(&event.model);

    let mut summary = json!({
        "invocation_id": sanitize_label(&event.invocation_id),
        "step_number": event.step_number,
        "agent": agent,
        "provider": provider,
        "model": model,
        "error": sanitize_error(&event.error),
    });
    if let Some(usage) = &event.usage {
        append_usage_fields(&mut summary, usage, false);
    }

    write_ai_audit_and_broadcast(
        (!agent.is_empty()).then_some(agent),
        "ai.step.failed",
        &event.invocation_id,
        summary,
        "error",
        true,
    )
    .await;
}

async fn on_agent_prompted(event: Event<AgentPrompted>) {
    // Per-step usage was already persisted by `on_step_completed` (never double-count here).
    let agent = sanitize_label(&event.agent);
    let provider = sanitize_label(&event.provider);
    let model = sanitize_label(&event.model);
    let stopped_by = stopped_by_str(event.stopped_by);
    let outcome = outcome_for_stopped_by(event.stopped_by);

    let mut summary = json!({
        "invocation_id": sanitize_label(&event.invocation_id),
        "agent": agent,
        "provider": provider,
        "model": model,
        "steps": event.steps,
        "stopped_by": stopped_by,
    });
    append_usage_fields(&mut summary, &event.usage, true);

    write_ai_audit_and_broadcast(
        (!agent.is_empty()).then_some(agent),
        "ai.agent.prompted",
        &event.invocation_id,
        summary,
        outcome,
        true,
    )
    .await;
}

async fn on_tool_invoked(event: Event<ToolInvoked>) {
    let agent = sanitize_label(&event.agent);
    let tool = sanitize_label(&event.tool);
    let outcome = if event.successful { "ok" } else { "error" };

    let summary = json!({
        "invocation_id": sanitize_label(&event.invocation_id),
        "tool_call_id": sanitize_label(&event.tool_call_id),
        "agent": agent,
        "tool": tool,
        "successful": event.successful,
    });

    // Record every tool invocation in `audit_logs`; avoid flooding `private-cp.ai.inbox` on
    // routine successful sub-tool calls (failures and approval pauses broadcast separately).
    write_ai_audit_and_broadcast(
        (!agent.is_empty()).then_some(agent),
        "ai.tool.invoked",
        &event.invocation_id,
        summary,
        outcome,
        false,
    )
    .await;
}

async fn on_tool_failed(event: Event<ToolFailed>) {
    let agent = sanitize_label(&event.agent);
    let tool = sanitize_label(&event.tool);

    let summary = json!({
        "invocation_id": sanitize_label(&event.invocation_id),
        "tool_call_id": sanitize_label(&event.tool_call_id),
        "agent": agent,
        "tool": tool,
        "error": sanitize_error(&event.error),
    });

    write_ai_audit_and_broadcast(
        (!agent.is_empty()).then_some(agent),
        "ai.tool.failed",
        &event.invocation_id,
        summary,
        "error",
        true,
    )
    .await;
}

async fn on_tool_approval_requested(event: Event<ToolApprovalRequested>) {
    let agent = sanitize_label(&event.agent);
    // Persist tool names and call IDs only — never raw tool argument payloads.
    let tools: Vec<Value> = event
        .pending_approvals
        .iter()
        .map(|pending| {
            json!({
                "id": sanitize_label(&pending.id),
                "tool": sanitize_label(&pending.tool),
            })
        })
        .collect();

    let summary = json!({
        "invocation_id": sanitize_label(&event.invocation_id),
        "agent": agent,
        "pending_count": event.pending_approvals.len(),
        "pending_tools": tools,
    });

    write_ai_audit_and_broadcast(
        (!agent.is_empty()).then_some(agent),
        "ai.tool.approval_requested",
        &event.invocation_id,
        summary,
        "awaiting_approval",
        true,
    )
    .await;
}

async fn on_agent_failed_over(event: Event<AgentFailedOver>) {
    let agent = sanitize_label(&event.agent);
    let summary = json!({
        "invocation_id": sanitize_label(&event.invocation_id),
        "agent": agent,
        "from_provider": sanitize_label(&event.from_provider),
        "to_provider": sanitize_label(&event.to_provider),
        "error": sanitize_error(&event.error),
    });

    write_ai_audit_and_broadcast(
        (!agent.is_empty()).then_some(agent),
        "ai.agent.failed_over",
        &event.invocation_id,
        summary,
        "failover",
        true,
    )
    .await;
}

async fn on_image_generated(event: Event<ImageGenerated>) {
    record_capability_audit(
        "ai.image.generated",
        &event.invocation_id,
        &event.provider,
        &event.model,
        &event.usage,
        json!({ "image_count": event.image_count }),
    )
    .await;
}

async fn on_audio_generated(event: Event<AudioGenerated>) {
    record_capability_audit(
        "ai.audio.generated",
        &event.invocation_id,
        &event.provider,
        &event.model,
        &event.usage,
        json!({ "mime_type": sanitize_label(&event.mime_type) }),
    )
    .await;
}

async fn on_transcription_generated(event: Event<TranscriptionGenerated>) {
    record_capability_audit(
        "ai.transcription.generated",
        &event.invocation_id,
        &event.provider,
        &event.model,
        &event.usage,
        json!({ "audio_seconds": event.audio_seconds }),
    )
    .await;
}

async fn on_embeddings_generated(event: Event<EmbeddingsGenerated>) {
    record_capability_audit(
        "ai.embeddings.generated",
        &event.invocation_id,
        &event.provider,
        &event.model,
        &event.usage,
        json!({
            "input_count": event.input_count,
            "dimensions": event.dimensions,
            "cache_hits": event.cache_hits,
            "cache_misses": event.cache_misses,
        }),
    )
    .await;
}

async fn on_classified(event: Event<Classified>) {
    record_capability_audit(
        "ai.classified",
        &event.invocation_id,
        &event.provider,
        &event.model,
        &event.usage,
        json!({ "question_count": event.question_count }),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::{sanitize_error, sanitize_label};

    #[test]
    fn sanitizers_strip_control_chars_redact_secrets_and_bound_lengths() {
        assert_eq!(sanitize_label("  SeoAgent\r\n\0 "), "SeoAgent");
        assert_eq!(sanitize_label(&"x".repeat(400)).chars().count(), 160);
        assert_eq!(sanitize_error("line1\nline2\tfail"), "line1 line2 fail");
        assert_eq!(sanitize_error(&"e".repeat(900)).chars().count(), 512);

        let redacted = sanitize_error(
            "401 Unauthorized: Bearer sk-live-secret-1234567890 at https://api.example/v1?key=AIzaSySecretKey1234567890&foo=bar",
        );
        assert!(!redacted.contains("sk-live-secret-1234567890"), "{redacted}");
        assert!(!redacted.contains("AIzaSySecretKey1234567890"), "{redacted}");
        assert!(redacted.contains("Bearer [redacted]"), "{redacted}");
        assert!(redacted.contains("key=[redacted]&foo=bar"), "{redacted}");
    }

    #[test]
    fn redacts_quoted_bearer_inline_headers_json_fields_elevenlabs_and_query_secrets() {
        // Quoted Bearer inside JSON payload.
        let quoted_bearer = sanitize_error(r#"{"header":"Bearer eyJhbGciOiJIUzI1NiJ9.secret.sig"}"#);
        assert!(!quoted_bearer.contains("eyJhbGciOiJIUzI1NiJ9"), "{quoted_bearer}");
        assert!(quoted_bearer.contains(r#""Bearer [redacted]""#), "{quoted_bearer}");

        // Inline headers without spaces after `:`.
        let inline_headers = sanitize_error(
            "x-api-key:lc_live_secret999 x-goog-api-key:goog_secret_123 xi-api-key:sk_elevenlabs_1234567890 Authorization:Basic dXNlcjpwYXNz",
        );
        assert!(!inline_headers.contains("lc_live_secret999"), "{inline_headers}");
        assert!(!inline_headers.contains("goog_secret_123"), "{inline_headers}");
        assert!(!inline_headers.contains("sk_elevenlabs_1234567890"), "{inline_headers}");
        assert!(!inline_headers.contains("dXNlcjpwYXNz"), "{inline_headers}");
        assert!(inline_headers.contains("x-api-key:[redacted]"), "{inline_headers}");
        assert!(inline_headers.contains("Authorization:Basic [redacted]"), "{inline_headers}");

        // JSON key-value pairs (raw and escaped).
        let json_secrets = sanitize_error(
            r#"{"api_key":"raw_secret_val","access_token": "tok_xyz_987","secret":"shhh","token":"t_123","max_tokens":512}"#,
        );
        assert!(!json_secrets.contains("raw_secret_val"), "{json_secrets}");
        assert!(!json_secrets.contains("tok_xyz_987"), "{json_secrets}");
        assert!(!json_secrets.contains("shhh"), "{json_secrets}");
        assert!(!json_secrets.contains("t_123"), "{json_secrets}");
        assert!(json_secrets.contains(r#""max_tokens":512"#), "{json_secrets}");

        let escaped_json =
            sanitize_error(r#"upstream body: "{\"api_key\":\"nested_secret_42\"}""#);
        assert!(!escaped_json.contains("nested_secret_42"), "{escaped_json}");
        assert!(escaped_json.contains(r#"\"api_key\":\"[redacted]\""#), "{escaped_json}");

        // Standalone ElevenLabs `sk_...` key and query params (`access_token=`, `secret=`).
        let mixed = sanitize_error(
            "failed with \"sk_elevenlabs_9999999999\" on https://api.example/hook?access_token=at_123&secret=my_sec&monkey=ok",
        );
        assert!(!mixed.contains("sk_elevenlabs_9999999999"), "{mixed}");
        assert!(!mixed.contains("at_123"), "{mixed}");
        assert!(!mixed.contains("my_sec"), "{mixed}");
        assert!(mixed.contains("monkey=ok"), "{mixed}");
        assert!(mixed.contains("access_token=[redacted]&secret=[redacted]"), "{mixed}");
    }

    #[test]
    fn redacts_rfc3986_url_embedded_credentials_without_corrupting_emails_or_paths() {
        let pg_err = sanitize_error(
            "connection failed to postgres://admin:s3cr3t_p@ss@db.internal:5432/stoke and redis://:r_pw@127.0.0.1:6379/0",
        );
        assert!(!pg_err.contains("s3cr3t"), "{pg_err}");
        assert!(!pg_err.contains("r_pw"), "{pg_err}");
        assert!(
            pg_err.contains("postgres://[redacted]@db.internal:5432/stoke"),
            "{pg_err}"
        );
        assert!(
            pg_err.contains("redis://[redacted]@127.0.0.1:6379/0"),
            "{pg_err}"
        );

        let http_err = sanitize_error(
            r#"proxy error via "https://bot_user:tok_secret_99@proxy.example.com:8443/v1?api_key=abc123""#,
        );
        assert!(!http_err.contains("bot_user"), "{http_err}");
        assert!(!http_err.contains("tok_secret_99"), "{http_err}");
        assert!(!http_err.contains("abc123"), "{http_err}");
        assert!(
            http_err.contains(r#""https://[redacted]@proxy.example.com:8443/v1?api_key=[redacted]""#),
            "{http_err}"
        );

        // Path `@` handles and standalone emails remain untouched.
        let safe_msg =
            sanitize_error("See https://fieldnotes.dev/@author/post or contact ops@fieldnotes.dev");
        assert_eq!(
            safe_msg,
            "See https://fieldnotes.dev/@author/post or contact ops@fieldnotes.dev"
        );
    }

    #[test]
    fn redacts_stoke_pat_tokens_and_password_fields_and_params() {
        let pat_msg = sanitize_error(
            r#"MCP call rejected for token "stoke_pat_0123456789abcdefABCDEF" on /mcp"#,
        );
        assert!(!pat_msg.contains("stoke_pat_0123456789abcdefABCDEF"), "{pat_msg}");
        assert!(pat_msg.contains(r#""[redacted]""#), "{pat_msg}");

        let json_pw = sanitize_error(
            r#"{"password":"superSecretPw!","passwd":"altSecretPw9","user":"ada"}"#,
        );
        assert!(!json_pw.contains("superSecretPw!"), "{json_pw}");
        assert!(!json_pw.contains("altSecretPw9"), "{json_pw}");
        assert!(json_pw.contains(r#""password":"[redacted]""#), "{json_pw}");
        assert!(json_pw.contains(r#""passwd":"[redacted]""#), "{json_pw}");
        assert!(json_pw.contains(r#""user":"ada""#), "{json_pw}");

        let query_pw = sanitize_error(
            "dsn error: host=db.internal password=pg_secret_pw&passwd=alt_pw_42&user=stoke",
        );
        assert!(!query_pw.contains("pg_secret_pw"), "{query_pw}");
        assert!(!query_pw.contains("alt_pw_42"), "{query_pw}");
        assert!(query_pw.contains("password=[redacted]&passwd=[redacted]&user=stoke"), "{query_pw}");
    }
}
