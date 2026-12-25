//! Durable long-running editorial AI task workflow (`R8.1` Wave 5).
//!
//! [`AiEditorialTaskWorkflow`] pairs live streaming over `private-cp.ai.task.{task_id}` with
//! `laravel::workflow`'s durable `run.wait_for::<Decisions>(token).timeout(7.days())` suspension and
//! `agent.resume_approvals(paused.messages, decisions)` resumption across process restarts:
//! 1. Executes `StokeEditorialAgent` inside a durable step, streaming AI events best-effort to
//!    `private-cp.ai.task.{task_id}` (authorized strictly to the owning user or AI/super admins via
//!    [`load_authorized_task_run`]). A broadcast that fails or exceeds Reverb's request limit never
//!    fails the task.
//! 2. Whenever `response.is_awaiting_approval()`, records an operational `AuditLog`, journals the
//!    full pending approval list, publishes the pending call IDs on workflow attributes, and
//!    suspends durably via `run.wait_for::<Decisions>`. Task pauses deliberately do **not** create
//!    `editorial_reviews` rows: the AI Inbox treats those as saved drafts, so rejecting one would
//!    discard or revert the entry instead of answering the tool call.
//! 3. Upon receiving [`Decisions`] via `POST /cp/api/ai/tasks/{task_id}/decide` (or
//!    [`WorkflowController::resume_typed`]), reloads live `User` + `Role` permissions from SQL so
//!    revoked roles take effect immediately, resumes the agent via `agent.resume_approvals(...)`
//!    streaming to the same private channel, and completes with [`AiEditorialTaskOutcome`].
//!
//! An agent turn is a multi-step loop with side effects, so a turn interrupted by a worker restart
//! is never replayed: the run ends with status `"interrupted"` (see [`run_agent_turn`]).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use laravel::ai::{
    Agent as _, ApprovalMismatch, Decisions, Event, FinishReason, PendingApproval,
    Response as AiResponse, StoppedBy, Stream as AiStream, Usage,
};
use laravel::broadcast;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::model::create;
use laravel::queue::Queueable;
use laravel::time::ToSpan;
use laravel::workflow::{Run, RunId, Token, fatal, workflow};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::ai::agents::StokeEditorialAgent;
use crate::ai::ensure_daily_budget_available;
use crate::ai::tools::EditorSession;
use crate::compat::ai::{AiCapability, ensure_ai_capability};
use crate::compat::workflow::{WorkflowController, WorkflowRunFilter, WorkflowRunSummary};
use crate::models::{AuditLog, Role, User};
use crate::state::AppState;

/// Registered durable workflow name for [`AiEditorialTaskWorkflow`].
pub const AI_EDITORIAL_TASK_WORKFLOW_NAME: &str = "stoke.ai_editorial_task";

/// Admin permissions allowed to subscribe to, inspect, or reject another user's durable AI
/// editorial task (`private-cp.ai.task.{task_id}`, `GET /cp/api/ai/tasks/{task_id}`,
/// `POST /cp/api/ai/tasks/{task_id}/decide`). Tool calls run with the task owner's permissions, so
/// only the owner may approve or edit them.
pub const AI_TASK_ADMIN_PERMISSIONS: &[&str] = &["ai.manage", "settings.manage"];

/// Workflow attribute holding the comma-separated pending tool call IDs. Longer lists continue in
/// `pending_call_ids.1`, `pending_call_ids.2`, and so on.
const PENDING_CALL_IDS_ATTR: &str = "pending_call_ids";

/// Maximum byte length per `pending_call_ids` attribute so a value never exceeds the
/// `VARCHAR(255)` column limit on PostgreSQL.
const MAX_PENDING_CALL_IDS_ATTR_BYTES: usize = 240;

/// Largest JSON-encoded event payload broadcast in full. Reverb's default
/// `REVERB_MAX_REQUEST_SIZE` (and Pusher's event limit) is 10,000 bytes including the envelope.
const MAX_TASK_EVENT_BYTES: usize = 9_000;

/// How long one task event broadcast may take before it is skipped.
const TASK_BROADCAST_TIMEOUT: Duration = Duration::from_secs(5);

/// Consecutive failed broadcasts after which a turn stops trying to stream.
const MAX_TASK_BROADCAST_FAILURES: u32 = 3;

/// Maximum approval pause/resume cycles allowed within a single editorial task run.
const MAX_APPROVAL_ROUNDS: usize = 8;

/// Maximum length of a dot-free AI task identifier (kept well below Reverb's 164-char channel cap
/// when prefixed with `private-cp.ai.task.`).
pub const MAX_AI_TASK_ID_LEN: usize = 80;

/// Validates that `task_id` is a safe dot-free identifier (`[A-Za-z0-9_-]{1,80}`).
#[must_use]
pub fn is_valid_ai_task_id(task_id: &str) -> bool {
    !task_id.is_empty()
        && task_id.len() <= MAX_AI_TASK_ID_LEN
        && task_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Returns the Reverb private channel name (without `private-` prefix) for `task_id`.
#[must_use]
pub fn ai_editorial_task_channel_name(task_id: &str) -> String {
    format!("cp.ai.task.{task_id}")
}

/// Constructs the primary typed workflow resume [`Token<Decisions>`] for `task_id` (round 0).
#[must_use]
pub fn ai_editorial_task_token(task_id: &str) -> Token<Decisions> {
    Token::new(format!("stoke.ai_editorial_task.{task_id}"))
}

/// Constructs the typed workflow resume [`Token<Decisions>`] for `task_id` at approval `round`.
#[must_use]
pub fn ai_editorial_task_round_token(task_id: &str, round: usize) -> Token<Decisions> {
    if round == 0 {
        ai_editorial_task_token(task_id)
    } else {
        Token::new(format!("stoke.ai_editorial_task.{task_id}.round.{round}"))
    }
}

/// Looks up a durable [`AiEditorialTaskWorkflow`] run by `task_id` and authorizes `user` as either
/// the owning user (`owner_user_id == user.id`), a super-admin, or an administrator holding a
/// permission in [`AI_TASK_ADMIN_PERMISSIONS`].
///
/// Used as the single fail-closed source of truth by both Reverb channel auth
/// (`private-cp.ai.task.{task_id}`) and CP HTTP handlers (`/cp/api/ai/tasks/{task_id}*`).
pub async fn load_authorized_task_run(
    task_id: &str,
    user: &User,
) -> laravel::Result<Option<(RunId, WorkflowRunSummary)>> {
    if !is_valid_ai_task_id(task_id) {
        return Ok(None);
    }
    let runs = WorkflowController::list_runs(
        WorkflowRunFilter::new()
            .workflow(AI_EDITORIAL_TASK_WORKFLOW_NAME)
            .attribute("task_id", task_id)
            .limit(1),
    )
    .await?;
    let Some(summary) = runs.into_iter().next() else {
        return Ok(None);
    };
    let Some(owner_id) = summary
        .attributes
        .get("owner_user_id")
        .and_then(|raw| raw.parse::<i64>().ok())
    else {
        return Ok(None);
    };

    let authorized = if owner_id == user.id || user.is_super_admin {
        true
    } else {
        let roles = try_load_user_roles(user).await?;
        roles.iter().any(|role| {
            role.permissions_iter().any(|granted| {
                AI_TASK_ADMIN_PERMISSIONS
                    .iter()
                    .any(|perm| User::permission_matches(granted, perm, None))
            })
        })
    };
    if !authorized {
        return Ok(None);
    }

    let Ok(run_id) = summary.id.parse::<RunId>() else {
        return Ok(None);
    };
    Ok(Some((run_id, summary)))
}

async fn try_load_user_roles(user: &User) -> laravel::Result<Vec<Role>> {
    if user.is_super_admin {
        return Ok(Vec::new());
    }
    if let Some(loaded) = user.roles.try_loaded() {
        return Ok(loaded.to_vec());
    }
    user.roles().get().await
}

/// Deterministic serializable completion outcome returned by [`AiEditorialTaskWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiEditorialTaskOutcome {
    /// Unique task identifier matching `cp.ai.task.{task_id}`.
    pub task_id: String,
    /// Terminal task status: `"completed"`, `"max_steps"`, `"budget_exhausted"`, `"interrupted"`,
    /// `"timed_out"`, or `"max_approval_rounds"`. Only `"completed"` means the agent finished.
    pub status: String,
    /// Final assistant text reply (empty when timed out while awaiting approval).
    pub output: String,
    /// Provider name that produced the final step.
    pub provider: String,
    /// Model ID that produced the final step.
    pub model: String,
    /// Number of generation steps executed on the final turn.
    pub steps: usize,
    /// Number of human approval pause/resume cycles completed.
    pub approval_rounds: usize,
    /// Cumulative token usage across all turns of the task.
    pub usage: Usage,
}

impl AiEditorialTaskOutcome {
    fn from_response(
        task_id: &str,
        status: &str,
        response: &AiResponse<String>,
        approval_rounds: usize,
        total_usage: Usage,
    ) -> Self {
        Self {
            task_id: task_id.to_owned(),
            status: status.to_owned(),
            output: response.output.clone(),
            provider: response.provider.clone(),
            model: response.model.clone(),
            steps: response.steps.len(),
            approval_rounds,
            usage: total_usage,
        }
    }

    /// Outcome for a turn that a worker restart cut off, so its response is unknown.
    fn interrupted(task_id: &str, approval_rounds: usize, total_usage: Usage) -> Self {
        Self {
            task_id: task_id.to_owned(),
            status: "interrupted".to_owned(),
            output: "The task was interrupted by a server restart. Some of its changes may already be saved, so check the affected entries before starting it again.".to_owned(),
            provider: String::new(),
            model: String::new(),
            steps: 0,
            approval_rounds,
            usage: total_usage,
        }
    }
}

/// Journaled result of one agent turn.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AgentTurn {
    Finished(Box<AiResponse<String>>),
    /// An earlier worker started this turn and never recorded its result.
    Interrupted,
}

/// Runs one agent turn at most once.
///
/// A step is journaled only when it finishes, so without a marker a worker restart mid-turn would
/// run the whole agent loop again and repeat its writes. The `{step_name}_started` step records
/// which advance began the turn. If the turn has no result and the marker came from another
/// advance, the turn was cut off and is reported as [`AgentTurn::Interrupted`].
async fn run_agent_turn<'r>(
    run: &'r Run,
    step_name: &str,
    turn: impl Future<Output = laravel::Result<AiResponse<String>>> + Send + 'r,
) -> laravel::Result<AgentTurn> {
    let attempt = ulid::Ulid::generate().to_string();
    let marker = attempt.clone();
    let started_by: String = run
        .step(format!("{step_name}_started"), async move { Ok(marker) })
        .await?;

    run.step(step_name, async move {
        if started_by != attempt {
            return Ok(AgentTurn::Interrupted);
        }
        turn.await
            .map(|response| AgentTurn::Finished(Box::new(response)))
    })
    .tries(1)
    .await
}

/// Maps why the agent loop stopped to a terminal task status, so a run cut short by a step or
/// token limit is never reported as completed.
fn terminal_status(response: &AiResponse<String>) -> &'static str {
    // Stop conditions are also evaluated after a final answer. Hitting a limit on the step that
    // finished the work is still a completed task.
    let finished = response.steps.last().is_some_and(|step| {
        step.tool_calls.is_empty() && step.finish_reason != FinishReason::Continue
    });
    match response.stopped_by {
        StoppedBy::Middleware => "budget_exhausted",
        StoppedBy::MaxSteps if !finished => "max_steps",
        StoppedBy::StopCondition if !finished => "budget_exhausted",
        _ => "completed",
    }
}

/// Durable long-running editorial agent workflow streaming over Reverb and suspending cleanly on
/// human tool-approval gates.
#[derive(Debug, Clone, Queueable)]
pub struct AiEditorialTaskWorkflow {
    /// Dot-free ULID task identifier (`cp.ai.task.{task_id}`).
    pub task_id: String,
    /// Owning authenticated Control Panel `users.id`.
    pub user_id: i64,
    /// Active multi-site handle scoped to the task.
    pub active_site: String,
    /// Editorial prompt/instructions submitted by the user.
    pub prompt: String,
}

#[workflow(name = "stoke.ai_editorial_task")]
impl AiEditorialTaskWorkflow {
    async fn handle(
        self,
        run: &Run,
        state: Inject<AppState>,
    ) -> laravel::Result<AiEditorialTaskOutcome> {
        if !is_valid_ai_task_id(&self.task_id) {
            return Err(fatal(laravel::Error::msg(format!(
                "invalid AI editorial task ID '{}'",
                self.task_id
            ))));
        }

        run.set_attribute("task_id", &self.task_id);
        run.set_attribute("owner_user_id", self.user_id.to_string());
        run.set_attribute("site", &self.active_site);
        run.set_attribute("status", "running");

        let mut total_usage = Usage::default();
        let mut approval_rounds: usize = 0;

        let first_turn = run_agent_turn(run, "agent_run_0", async {
            let agent = build_live_editorial_agent(&state, self.user_id, &self.active_site).await?;
            stream_to_task_channel(agent.prompt(&self.prompt).stream(), &self.task_id)
                .await
                .map_err(map_agent_step_error)
        })
        .await;
        let mut current = match first_turn {
            Ok(AgentTurn::Finished(response)) => *response,
            Ok(AgentTurn::Interrupted) => {
                finish_task_attributes(run, "interrupted");
                return Ok(AiEditorialTaskOutcome::interrupted(
                    &self.task_id,
                    approval_rounds,
                    total_usage,
                ));
            }
            Err(err) => {
                finish_task_attributes(run, "failed");
                return Err(err);
            }
        };
        total_usage = total_usage.merge(&current.usage);

        while current.is_awaiting_approval() {
            if approval_rounds >= MAX_APPROVAL_ROUNDS {
                finish_task_attributes(run, "max_approval_rounds");
                return Ok(AiEditorialTaskOutcome::from_response(
                    &self.task_id,
                    "max_approval_rounds",
                    &current,
                    approval_rounds,
                    total_usage,
                ));
            }

            run.set_attribute("status", "awaiting_approval");
            run.set_attribute("approval_round", approval_rounds.to_string());
            set_pending_call_ids(run, &current.pending_approvals);

            let _: Vec<PendingApproval> = run
                .step(approval_pause_step_name(approval_rounds), async {
                    record_task_approval_pause(
                        &self.task_id,
                        self.user_id,
                        approval_rounds,
                        &current.pending_approvals,
                    )
                    .await?;
                    Ok(current.pending_approvals.clone())
                })
                .tries(2)
                .await?;

            let token = ai_editorial_task_round_token(&self.task_id, approval_rounds);
            let maybe_decisions: Option<Decisions> =
                run.wait_for(token).timeout(7.days()).await?;

            let Some(decisions) = maybe_decisions else {
                finish_task_attributes(run, "timed_out");
                return Ok(AiEditorialTaskOutcome::from_response(
                    &self.task_id,
                    "timed_out",
                    &current,
                    approval_rounds,
                    total_usage,
                ));
            };

            run.set_attribute("status", "running");
            set_pending_call_ids(run, &[]);

            let paused_messages = current.messages.clone();
            let resumed_turn =
                run_agent_turn(run, &format!("agent_resume_{approval_rounds}"), async {
                    let agent =
                        build_live_editorial_agent(&state, self.user_id, &self.active_site).await?;
                    stream_to_task_channel(
                        agent.resume_approvals(paused_messages, decisions).stream(),
                        &self.task_id,
                    )
                    .await
                    .map_err(map_agent_step_error)
                })
                .await;
            approval_rounds += 1;
            current = match resumed_turn {
                Ok(AgentTurn::Finished(response)) => *response,
                Ok(AgentTurn::Interrupted) => {
                    finish_task_attributes(run, "interrupted");
                    return Ok(AiEditorialTaskOutcome::interrupted(
                        &self.task_id,
                        approval_rounds,
                        total_usage,
                    ));
                }
                Err(err) => {
                    finish_task_attributes(run, "failed");
                    return Err(err);
                }
            };

            total_usage = total_usage.merge(&current.usage);
        }

        let status = terminal_status(&current);
        finish_task_attributes(run, status);

        Ok(AiEditorialTaskOutcome::from_response(
            &self.task_id,
            status,
            &current,
            approval_rounds,
            total_usage,
        ))
    }
}

fn finish_task_attributes(run: &Run, status: &str) {
    run.set_attribute("status", status);
    set_pending_call_ids(run, &[]);
}

/// Name of the journaled step whose output is the full pending approval list for `round`.
#[must_use]
pub fn approval_pause_step_name(round: usize) -> String {
    format!("record_approval_pause_{round}")
}

fn pending_call_ids_attr_name(part: usize) -> String {
    if part == 0 {
        PENDING_CALL_IDS_ATTR.to_owned()
    } else {
        format!("{PENDING_CALL_IDS_ATTR}.{part}")
    }
}

/// Publishes every pending tool call ID on the run, splitting the list across as many attributes
/// as it needs and blanking parts left over from an earlier, longer list.
fn set_pending_call_ids(run: &Run, pending: &[PendingApproval]) {
    let ids: Vec<&str> = pending.iter().map(|item| item.id.as_str()).collect();
    let chunks = split_attr_value(&ids.join(","));
    let stale_parts = run
        .attributes()
        .keys()
        .filter(|name| name.starts_with(PENDING_CALL_IDS_ATTR))
        .count();
    for part in 0..chunks.len().max(stale_parts).max(1) {
        run.set_attribute(
            pending_call_ids_attr_name(part),
            chunks.get(part).cloned().unwrap_or_default(),
        );
    }
}

/// Reassembles the full pending tool call ID list written by [`set_pending_call_ids`].
#[must_use]
pub fn pending_call_ids_from_attributes(
    attributes: &std::collections::BTreeMap<String, String>,
) -> Vec<String> {
    let mut joined = String::new();
    let mut part = 0;
    while let Some(chunk) = attributes.get(&pending_call_ids_attr_name(part)) {
        joined.push_str(chunk);
        part += 1;
    }
    joined
        .split(',')
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect()
}

fn split_attr_value(value: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut chunk = String::new();
    for ch in value.chars() {
        if chunk.len() + ch.len_utf8() > MAX_PENDING_CALL_IDS_ATTR_BYTES {
            chunks.push(std::mem::take(&mut chunk));
        }
        chunk.push(ch);
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    chunks
}

/// Consumes `stream` to its final response, broadcasting each event to the task's private channel.
///
/// Broadcasting is best-effort: only a generation error fails the turn, because tool calls may
/// already have changed content by the time an event cannot be delivered.
async fn stream_to_task_channel(
    mut stream: AiStream<String>,
    task_id: &str,
) -> laravel::Result<AiResponse<String>> {
    let channel = ai_editorial_task_channel_name(task_id);
    let mut failures = 0;
    let mut final_response = None;

    while let Some(event) = stream.next().await {
        let event = event?;
        if failures < MAX_TASK_BROADCAST_FAILURES
            && let Some(payload) = task_event_payload(&event)
        {
            let send = async { broadcast::private(&channel).send_now(event.event_name(), payload).await };
            let error = match tokio::time::timeout(TASK_BROADCAST_TIMEOUT, send).await {
                Ok(Ok(_)) => None,
                Ok(Err(err)) => Some(err.to_string()),
                Err(_) => Some("timed out".to_owned()),
            };
            if let Some(error) = error {
                failures += 1;
                tracing::warn!(
                    target: "stoke::workflows",
                    task_id,
                    event = event.event_name(),
                    error,
                    giving_up = failures >= MAX_TASK_BROADCAST_FAILURES,
                    "failed to broadcast AI task event; the task continues"
                );
            } else {
                failures = 0;
            }
        }
        if let Event::Finished(response) = event {
            final_response = Some(response);
        }
    }

    final_response
        .ok_or_else(|| laravel::Error::msg("AI task stream ended without a finished event"))
}

/// Serializes `event` for broadcasting, replacing an oversized payload with a summary marked
/// `"truncated": true`. Subscribers load the details from `GET /cp/api/ai/tasks/{task_id}`.
fn task_event_payload(event: &Event<String>) -> Option<Value> {
    let full = serde_json::to_value(event).ok()?;
    if fits_task_broadcast(&full) {
        return Some(full);
    }

    let summarize = |pending: &[PendingApproval]| -> Vec<Value> {
        pending
            .iter()
            .map(|item| json!({ "id": item.id, "tool": item.tool, "reason": item.reason }))
            .collect()
    };
    let mut summary = match event {
        Event::ToolCall(call) => json!({ "id": call.id, "name": call.name }),
        Event::ToolResult {
            result,
            preliminary,
        } => json!({
            "result": {
                "id": result.id,
                "name": result.name,
                "failed": result.failed,
                "denied": result.denied,
            },
            "preliminary": preliminary,
        }),
        Event::ToolApprovalRequest { pending_approvals } => {
            json!({ "pending_approvals": summarize(pending_approvals) })
        }
        Event::StepFinish(step) => json!({
            "number": step.number,
            "finish_reason": step.finish_reason,
            "usage": step.usage,
        }),
        Event::Finished(response) => json!({
            "invocation_id": response.invocation_id,
            "stopped_by": response.stopped_by,
            "finish_reason": response.finish_reason,
            "usage": response.usage,
            "pending_approvals": summarize(&response.pending_approvals),
        }),
        _ => json!({}),
    };
    summary["type"] = full["type"].clone();
    summary["truncated"] = json!(true);
    if fits_task_broadcast(&summary) {
        return Some(summary);
    }
    Some(json!({ "type": full["type"], "truncated": true }))
}

/// Whether `payload` fits in one broadcast request, where it travels as a JSON-encoded string.
fn fits_task_broadcast(payload: &Value) -> bool {
    serde_json::to_string(&payload.to_string())
        .is_ok_and(|encoded| encoded.len() <= MAX_TASK_EVENT_BYTES)
}

async fn load_live_editor_session(
    state: &AppState,
    user_id: i64,
    active_site: &str,
) -> laravel::Result<EditorSession> {
    let user = User::find(user_id).await?.ok_or_else(|| {
        fatal(laravel::Error::msg(format!(
            "AI editorial task owner user {user_id} no longer exists"
        )))
    })?;
    let roles = try_load_user_roles(&user).await?;

    let live_config = state.content_store.config();
    Ok(EditorSession {
        user_id: user.id,
        is_super_admin: user.is_super_admin,
        roles,
        active_site: active_site.to_owned(),
        draft_only_policy: live_config.ai.draft_only_policy,
    })
}

/// Reloads the task owner's live [`User`] record and RBAC [`Role`]s from SQL, checks AI
/// capability & workspace token budget, and builds a fresh [`StokeEditorialAgent`].
///
/// Reloading roles on every step/resume guarantees that revoked permissions or deleted users
/// fail closed immediately even when a task sat suspended for days.
async fn build_live_editorial_agent(
    state: &AppState,
    user_id: i64,
    active_site: &str,
) -> laravel::Result<StokeEditorialAgent> {
    let session = load_live_editor_session(state, user_id, active_site).await?;

    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    let live_config = state.content_store.config();
    ensure_ai_capability(&live_config, ai_cfg, AiCapability::Text)
        .map_err(|err| fatal(err.into_laravel_error()))?;
    ensure_daily_budget_available(&live_config.ai)
        .await
        .map_err(fatal)?;

    Ok(StokeEditorialAgent::for_editor(
        Arc::new(state.clone()),
        session,
    ))
}

fn map_agent_step_error(err: laravel::Error) -> laravel::Error {
    if err.is::<ApprovalMismatch>() || err.status().is_client_error() {
        return fatal(err);
    }
    err
}

/// Records the approval pause as an operational `AuditLog` row.
async fn record_task_approval_pause(
    task_id: &str,
    user_id: i64,
    round: usize,
    pending_approvals: &[PendingApproval],
) -> laravel::Result<()> {
    let summary_json = json!({
        "task_id": task_id,
        "approval_round": round,
        "pending_approvals": pending_approvals.iter().map(|p| json!({
            "id": p.id,
            "tool": p.tool,
            "reason": p.reason,
        })).collect::<Vec<_>>(),
    })
    .to_string();
    let target_path = format!("ai_task:{task_id}");
    let actor_id = format!("user:{user_id}");

    // `audit_logs` has no unique key, so the transaction keeps the lost-connection retry from
    // inserting the row twice.
    db::transaction(async move |_tx| {
        let _ = create!(AuditLog {
            actor_type: "ai_sdk",
            actor_id: Some(actor_id),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.task.awaiting_approval",
            target_path: Some(target_path),
            outcome: "ok",
            diff_summary: Some(summary_json),
            before_hash: None,
            after_hash: None,
        })
        .await?;
        Ok::<_, laravel::Error>(())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(id: String) -> PendingApproval {
        PendingApproval {
            id,
            tool: "delete_entry".to_owned(),
            arguments: json!({ "body": "x".repeat(20_000) }),
            reason: Some("Needs approval.".to_owned()),
        }
    }

    #[test]
    fn long_pending_call_id_lists_survive_the_attribute_limit() {
        let ids: Vec<String> = (0..25).map(|i| format!("call_{i:030}")).collect();
        let chunks = split_attr_value(&ids.join(","));
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.len() <= MAX_PENDING_CALL_IDS_ATTR_BYTES)
        );

        let mut attributes: std::collections::BTreeMap<String, String> = chunks
            .into_iter()
            .enumerate()
            .map(|(part, chunk)| (pending_call_ids_attr_name(part), chunk))
            .collect();
        assert_eq!(pending_call_ids_from_attributes(&attributes), ids);

        for value in attributes.values_mut() {
            value.clear();
        }
        assert!(pending_call_ids_from_attributes(&attributes).is_empty());
    }

    #[test]
    fn oversized_task_events_are_summarized_to_fit_a_broadcast() {
        let small = Event::<String>::TextDelta {
            id: "t1".to_owned(),
            delta: "Hello".to_owned(),
        };
        assert_eq!(
            task_event_payload(&small),
            serde_json::to_value(&small).ok(),
            "events within the limit are sent unchanged"
        );

        let large = Event::<String>::ToolApprovalRequest {
            pending_approvals: vec![pending("call_1".to_owned())],
        };
        let payload = task_event_payload(&large).expect("summary payload");
        assert!(fits_task_broadcast(&payload));
        assert_eq!(payload["type"], "tool_approval_request");
        assert_eq!(payload["truncated"], json!(true));
        assert_eq!(payload["pending_approvals"][0]["id"], "call_1");
        assert!(payload["pending_approvals"][0].get("arguments").is_none());
    }
}
