//! Durable long-running editorial AI task workflow (`R8.1` Wave 5).
//!
//! [`AiEditorialTaskWorkflow`] pairs `laravel::ai`'s `.broadcast(Channel::private("cp.ai.task.{task_id}"))`
//! live streaming with `laravel::workflow`'s durable `run.wait_for::<Decisions>(token).timeout(7.days())`
//! suspension and `agent.resume_approvals(paused.messages, decisions)` resumption across process
//! restarts:
//! 1. Executes `StokeEditorialAgent` inside a durable step, streaming every AI event immediately
//!    to `private-cp.ai.task.{task_id}` (authorized strictly to the owning user or AI/super admins
//!    via [`load_authorized_task_run`]).
//! 2. Whenever `response.is_awaiting_approval()`, records an operational `AuditLog` (and an
//!    `EditorialReview` row per authorized pending entry mutation) inside a transaction, publishes
//!    pending call metadata on workflow attributes, and suspends durably via `run.wait_for::<Decisions>`.
//! 3. Upon receiving [`Decisions`] via `POST /cp/api/ai/tasks/{task_id}/decide` (or
//!    [`WorkflowController::resume_typed`]), reloads live `User` + `Role` permissions from SQL so
//!    revoked roles take effect immediately, finalizes each pending `EditorialReview` using its
//!    exact per-call decision, resumes the agent via `agent.resume_approvals(...)` streaming to
//!    the same private channel, and completes with [`AiEditorialTaskOutcome`].

use std::sync::Arc;

use laravel::ai::{
    Agent as _, ApprovalMismatch, Decision, Decisions, PendingApproval, Response as AiResponse,
    Usage,
};
use laravel::broadcast::Channel;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::model::{create, update};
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
use crate::models::{AuditLog, EditorialReview, Role, User};
use crate::state::AppState;
use crate::workflows::broadcast_review_updated;

/// Registered durable workflow name for [`AiEditorialTaskWorkflow`].
pub const AI_EDITORIAL_TASK_WORKFLOW_NAME: &str = "stoke.ai_editorial_task";

/// Admin permissions allowed to subscribe to, inspect, or decide another user's durable AI
/// editorial task (`private-cp.ai.task.{task_id}`, `GET /cp/api/ai/tasks/{task_id}`,
/// `POST /cp/api/ai/tasks/{task_id}/decide`).
pub const AI_TASK_ADMIN_PERMISSIONS: &[&str] = &["ai.manage", "settings.manage"];

/// Maximum byte length for the `pending_call_ids` workflow attribute so it never exceeds
/// `VARCHAR(255)` column limits on PostgreSQL.
const MAX_PENDING_CALL_IDS_ATTR_BYTES: usize = 240;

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
    /// Terminal task status (`"completed"`, `"timed_out"`, or `"max_approval_rounds"`).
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
    /// Any `editorial_reviews.id` rows recorded while paused for approval.
    pub review_ids: Vec<i64>,
    /// Cumulative token usage across all turns of the task.
    pub usage: Usage,
}

impl AiEditorialTaskOutcome {
    fn from_response(
        task_id: &str,
        status: &str,
        response: &AiResponse<String>,
        approval_rounds: usize,
        review_ids: Vec<i64>,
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
            review_ids,
            usage: total_usage,
        }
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

        let initial_response: AiResponse<String> = match run
            .step("agent_run_0", async {
                let agent =
                    build_live_editorial_agent(&state, self.user_id, &self.active_site).await?;
                let channel = Channel::private(ai_editorial_task_channel_name(&self.task_id))?;
                agent
                    .prompt(&self.prompt)
                    .broadcast(channel)
                    .await
                    .map_err(map_agent_step_error)
            })
            .tries(1)
            .await
        {
            Ok(resp) => resp,
            Err(err) => {
                mark_task_failed(run);
                return Err(err);
            }
        };

        let mut total_usage = initial_response.usage.clone();
        let mut current = initial_response;
        let mut approval_rounds: usize = 0;
        let mut review_ids: Vec<i64> = Vec::new();

        while current.is_awaiting_approval() {
            if approval_rounds >= MAX_APPROVAL_ROUNDS {
                run.set_attribute("status", "max_approval_rounds");
                run.set_attribute("pending_call_ids", "");
                run.set_attribute("pending_call_ids_truncated", "false");
                return Ok(AiEditorialTaskOutcome::from_response(
                    &self.task_id,
                    "max_approval_rounds",
                    &current,
                    approval_rounds,
                    review_ids,
                    total_usage,
                ));
            }

            let (pending_ids_csv, truncated) =
                format_pending_call_ids_attr(&current.pending_approvals);
            run.set_attribute("status", "awaiting_approval");
            run.set_attribute("approval_round", approval_rounds.to_string());
            run.set_attribute("pending_call_ids", pending_ids_csv);
            run.set_attribute(
                "pending_call_ids_truncated",
                if truncated { "true" } else { "false" },
            );

            let pause_step_name = format!("record_approval_pause_{approval_rounds}");
            let recorded_reviews: Vec<(String, i64)> = run
                .step(pause_step_name, async {
                    record_task_approval_pause(
                        &state,
                        &self.task_id,
                        self.user_id,
                        &self.active_site,
                        approval_rounds,
                        &current.pending_approvals,
                    )
                    .await
                })
                .tries(2)
                .await?;
            for (_, rid) in &recorded_reviews {
                review_ids.push(*rid);
            }
            if let Some((_, first_rid)) = recorded_reviews.first() {
                run.set_attribute("review_id", first_rid.to_string());
            }

            let token = ai_editorial_task_round_token(&self.task_id, approval_rounds);
            let maybe_decisions: Option<Decisions> =
                run.wait_for(token).timeout(7.days()).await?;

            let Some(decisions) = maybe_decisions else {
                for (idx, (_, rid)) in recorded_reviews.iter().enumerate() {
                    let finalize_step = format!("finalize_approval_review_{approval_rounds}_{idx}");
                    if let Err(err) = run
                        .step(finalize_step, async {
                            finalize_task_approval_review(
                                *rid,
                                "cancelled",
                                Some("Timed out after 7 days awaiting approval.".to_owned()),
                            )
                            .await
                        })
                        .tries(2)
                        .await
                    {
                        tracing::warn!(
                            target: "stoke::workflows",
                            task_id = %self.task_id,
                            review_id = *rid,
                            error = %err,
                            "failed to finalize timed-out AI task EditorialReview"
                        );
                    }
                }
                run.set_attribute("status", "timed_out");
                run.set_attribute("pending_call_ids", "");
                run.set_attribute("pending_call_ids_truncated", "false");
                return Ok(AiEditorialTaskOutcome::from_response(
                    &self.task_id,
                    "timed_out",
                    &current,
                    approval_rounds,
                    review_ids,
                    total_usage,
                ));
            };

            for (idx, (call_id, rid)) in recorded_reviews.iter().enumerate() {
                let target_status = match decisions.decision_for(call_id) {
                    Some(Decision::Reject { .. }) => "changes_requested",
                    _ => "approved",
                };
                let finalize_step = format!("finalize_approval_review_{approval_rounds}_{idx}");
                if let Err(err) = run
                    .step(finalize_step, async {
                        finalize_task_approval_review(*rid, target_status, None).await
                    })
                    .tries(2)
                    .await
                {
                    tracing::warn!(
                        target: "stoke::workflows",
                        task_id = %self.task_id,
                        review_id = *rid,
                        call_id = %call_id,
                        target_status,
                        error = %err,
                        "failed to finalize resolved AI task EditorialReview"
                    );
                }
            }

            run.set_attribute("status", "running");
            run.set_attribute("pending_call_ids", "");
            run.set_attribute("pending_call_ids_truncated", "false");

            let paused_messages = current.messages.clone();
            let resume_step_name = format!("agent_resume_{approval_rounds}");
            current = match run
                .step(resume_step_name, async {
                    let agent =
                        build_live_editorial_agent(&state, self.user_id, &self.active_site).await?;
                    let channel = Channel::private(ai_editorial_task_channel_name(&self.task_id))?;
                    agent
                        .resume_approvals(paused_messages, decisions)
                        .broadcast(channel)
                        .await
                        .map_err(map_agent_step_error)
                })
                .tries(1)
                .await
            {
                Ok(resp) => resp,
                Err(err) => {
                    mark_task_failed(run);
                    return Err(err);
                }
            };

            total_usage = total_usage.merge(&current.usage);
            approval_rounds += 1;
        }

        run.set_attribute("status", "completed");
        run.set_attribute("pending_call_ids", "");
        run.set_attribute("pending_call_ids_truncated", "false");

        Ok(AiEditorialTaskOutcome::from_response(
            &self.task_id,
            "completed",
            &current,
            approval_rounds,
            review_ids,
            total_usage,
        ))
    }
}

fn mark_task_failed(run: &Run) {
    run.set_attribute("status", "failed");
    run.set_attribute("pending_call_ids", "");
    run.set_attribute("pending_call_ids_truncated", "false");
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

    Ok(EditorSession {
        user_id: user.id,
        is_super_admin: user.is_super_admin,
        roles,
        active_site: active_site.to_owned(),
        draft_only_policy: state.config.ai.draft_only_policy,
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
    ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text)
        .map_err(|err| fatal(err.into_laravel_error()))?;
    ensure_daily_budget_available(&state.config.ai)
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

/// Persists an operational `AuditLog` and an `EditorialReview` row for every authorized pending
/// entry mutation inside a single `db::transaction(...)` so `v0.5.0` lost-connection auto-retry
/// never creates duplicate rows.
async fn record_task_approval_pause(
    state: &AppState,
    task_id: &str,
    user_id: i64,
    active_site: &str,
    round: usize,
    pending_approvals: &[PendingApproval],
) -> laravel::Result<Vec<(String, i64)>> {
    let session = load_live_editor_session(state, user_id, active_site).await?;
    let entry_targets =
        extract_entry_targets_for_review(state, &session, active_site, pending_approvals);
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

    let task_id_owned = task_id.to_owned();
    let actor_id = format!("user:{user_id}");

    let created_reviews = db::transaction(async move |_tx| {
        let mut reviews_meta: Vec<(String, i64, String, String, String)> =
            Vec::with_capacity(entry_targets.len());

        for (call_id, entry_id, collection, site, note) in entry_targets {
            let review = create!(EditorialReview {
                entry_id: entry_id.clone(),
                collection: collection.clone(),
                site: site.clone(),
                status: "in_review",
                author_id: Some(user_id),
                notes: Some(note),
            })
            .await?;
            reviews_meta.push((call_id, review.id, entry_id, collection, site));
        }

        let _ = create!(AuditLog {
            actor_type: "ai_sdk",
            actor_id: Some(actor_id),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.task.awaiting_approval",
            target_path: Some(format!("ai_task:{task_id_owned}")),
            outcome: "ok",
            diff_summary: Some(summary_json),
            before_hash: None,
            after_hash: None,
        })
        .await?;

        Ok::<_, laravel::Error>(reviews_meta)
    })
    .await?;

    let mut pairs = Vec::with_capacity(created_reviews.len());
    for (call_id, review_id, entry_id, collection, site) in created_reviews {
        broadcast_review_updated(review_id, &entry_id, &collection, &site, "in_review", None).await;
        pairs.push((call_id, review_id));
    }

    Ok(pairs)
}

/// Extracts `(call_id, entry_id, collection, site, note)` for every pending entry-mutating tool
/// call that `session` is actually authorized to execute, preventing unauthorized or prompt-injected
/// calls from creating `EditorialReview` rows or broadcasting restricted collection metadata.
fn extract_entry_targets_for_review(
    state: &AppState,
    session: &EditorSession,
    active_site: &str,
    pending_approvals: &[PendingApproval],
) -> Vec<(String, String, String, String, String)> {
    let graph = state.content_store.load();
    let mut targets = Vec::new();

    for pending in pending_approvals {
        match pending.tool.as_str() {
            "delete_entry" => {
                if let Some(id) = pending
                    .arguments
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && let Some(entry) = graph.entry(id)
                    && session.can_delete_collection(&entry.collection)
                {
                    let note = pending.reason.clone().unwrap_or_else(|| {
                        format!("AI task approval required for delete_entry('{id}').")
                    });
                    targets.push((
                        pending.id.clone(),
                        entry.id.clone(),
                        entry.collection.clone(),
                        entry.site.clone(),
                        note,
                    ));
                }
            }
            "upsert_entry_draft" => {
                let col = pending
                    .arguments
                    .get("collection")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let id = pending
                    .arguments
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let slug = pending
                    .arguments
                    .get("slug")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let site = pending
                    .arguments
                    .get("site")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(active_site);

                let resolved = id.and_then(|eid| graph.entry(eid)).or_else(|| {
                    let (collection, slug_str) = (col?, slug?);
                    graph.entries_by_id.values().find(|e| {
                        e.collection == collection && e.site == site && e.slug == slug_str
                    })
                });

                if let Some(entry) = resolved
                    && session.can_edit_collection(&entry.collection)
                {
                    let note = pending.reason.clone().unwrap_or_else(|| {
                        format!(
                            "AI task approval required for upsert_entry_draft('{}').",
                            entry.id
                        )
                    });
                    targets.push((
                        pending.id.clone(),
                        entry.id.clone(),
                        entry.collection.clone(),
                        entry.site.clone(),
                        note,
                    ));
                }
            }
            _ => {}
        }
    }

    targets
}

fn format_pending_call_ids_attr(pending: &[PendingApproval]) -> (String, bool) {
    let mut out = String::new();
    let mut truncated = false;
    for item in pending {
        let sep_len = usize::from(!out.is_empty());
        if out.len() + sep_len + item.id.len() > MAX_PENDING_CALL_IDS_ATTR_BYTES {
            truncated = true;
            break;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push_str(&item.id);
    }
    (out, truncated)
}

async fn finalize_task_approval_review(
    review_id: i64,
    target_status: &'static str,
    feedback: Option<String>,
) -> laravel::Result<()> {
    let now_ts = laravel::now().timestamp();
    let updated_meta = db::transaction(async move |_tx| {
        let Some(mut review) = EditorialReview::find(review_id).await? else {
            return Ok::<_, laravel::Error>(None);
        };
        if review.status != "in_review" {
            return Ok(None);
        }
        let meta = (
            review.id,
            review.entry_id.clone(),
            review.collection.clone(),
            review.site.clone(),
        );
        update!(review {
            status: target_status,
            feedback: feedback,
            decided_at: Some(now_ts),
        })
        .await?;
        Ok(Some(meta))
    })
    .await?;

    if let Some((id, entry_id, collection, site)) = updated_meta {
        broadcast_review_updated(id, &entry_id, &collection, &site, target_status, None).await;
    }

    Ok(())
}
