//! Durable editorial workflows powered by `laravel::workflow` (`T5.4`, `R5.1 §2`, `R8.1` Waves 3 & 5, `T10.3`, `T10.4`).
//!
//! - [`ScheduledPublishWorkflow`]: durable `run.sleep_until(...)` + SQL `schedule_nonce` guarded
//!   atomic publish step (100% idempotent against cancellation/reschedule races and restarts).
//! - [`EditorialApprovalWorkflow`]: durable `run.wait_for(review_token(review_id))` approval and
//!   request-changes state machine linked to `editorial_reviews`.
//! - [`AiTranslateEntryWorkflow`]: durable two-step Blueprint-aware multi-site translation
//!   workflow (`translate_fields` -> `write_localized_draft`).
//! - [`AiEditorialTaskWorkflow`]: durable long-running editorial agent workflow streaming over
//!   `private-cp.ai.task.{task_id}` and suspending cleanly on `run.wait_for::<Decisions>`.
//! - [`AiBulkAltTextWorkflow`]: durable per-item raster alt-text batch staging proposals into
//!   `ai_proposals` (`kind = "alt_text"`).
//! - [`AiBulkSeoMetaWorkflow`]: durable per-item SEO metadata batch staging proposals into
//!   `ai_proposals` (`kind = "seo_metadata"`).

pub mod ai_bulk_alt_text;
pub mod ai_bulk_seo;
pub mod ai_editorial_task;
pub mod ai_translate;
pub mod editorial_approval;
pub mod scheduled_publish;

pub use ai_bulk_alt_text::{
    AI_BULK_ALT_TEXT_WORKFLOW_NAME, AiBulkAltTextOutcome, AiBulkAltTextWorkflow,
    BulkAltStepResult, MAX_BULK_ALT_TEXT_BATCH,
};
pub use ai_bulk_seo::{
    AI_BULK_SEO_WORKFLOW_NAME, AiBulkSeoMetaOutcome, AiBulkSeoMetaWorkflow, BulkSeoStepResult,
    MAX_BULK_SEO_BATCH,
};
pub use ai_editorial_task::{
    AI_EDITORIAL_TASK_WORKFLOW_NAME, AI_TASK_ADMIN_PERMISSIONS, AiEditorialTaskOutcome,
    AiEditorialTaskWorkflow, ai_editorial_task_channel_name, ai_editorial_task_round_token,
    ai_editorial_task_token, approval_pause_step_name, is_valid_ai_task_id,
    load_authorized_task_run, pending_call_ids_from_attributes,
};
pub use ai_translate::{AiTranslateEntryWorkflow, AiTranslateOutcome, persist_translated_draft};
pub use editorial_approval::{
    EditorialApprovalOutcome, EditorialApprovalWorkflow, ReviewDecision,
    apply_review_decision_idempotent, broadcast_review_updated,
};
pub use scheduled_publish::{
    ScheduledPublishOutcome, ScheduledPublishWorkflow, cancel_active_schedule_for_entry,
    delete_active_schedule_in_tx,
};

/// Maximum character length allowed by PostgreSQL `VARCHAR(255)` columns in
/// `workflow_run_attributes.value`.
pub(crate) const WORKFLOW_ATTR_MAX_CHARS: usize = 255;

/// UTF-8-safe truncation helper for workflow run attribute values (`workflow_run_attributes`).
#[must_use]
pub(crate) fn truncate_workflow_attr(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// Shared progress accumulator and attribute/audit helper for durable bulk AI batch workflows
/// (`AiBulkAltTextWorkflow`, `AiBulkSeoMetaWorkflow`).
#[derive(Debug, Default)]
pub(crate) struct BatchProgressTracker {
    pub processed_items: usize,
    pub succeeded_items: usize,
    pub failed_items: usize,
    pub total_tokens: u64,
    pub last_model: Option<String>,
    pub proposal_ids: Vec<i64>,
    pub stopped_budget: bool,
}

impl BatchProgressTracker {
    /// Initializes standard progress attributes on `run` at workflow start.
    pub(crate) fn init_run_attributes(
        run: &laravel::workflow::Run,
        owner_user_id: i64,
        total_items: usize,
    ) {
        run.set_attribute("owner_user_id", owner_user_id.to_string());
        run.set_attribute("total_items", total_items.to_string());
        run.set_attribute("processed_items", "0");
        run.set_attribute("succeeded_items", "0");
        run.set_attribute("failed_items", "0");
        run.set_attribute("total_tokens", "0");
        run.set_attribute("status", "running");
    }

    pub(crate) fn record_staged(&mut self, proposal_id: i64, model: String, tokens: u64) {
        self.processed_items += 1;
        self.succeeded_items += 1;
        self.total_tokens = self.total_tokens.saturating_add(tokens);
        if !model.trim().is_empty() {
            self.last_model = Some(model);
        }
        self.proposal_ids.push(proposal_id);
    }

    pub(crate) fn record_failed(&mut self) {
        self.processed_items += 1;
        self.failed_items += 1;
    }

    pub(crate) fn record_budget_exhausted(&mut self) {
        self.stopped_budget = true;
    }

    /// Flushes current progress counters onto `run`'s attributes.
    pub(crate) fn sync_run_attributes(&self, run: &laravel::workflow::Run) {
        run.set_attribute("processed_items", self.processed_items.to_string());
        run.set_attribute("succeeded_items", self.succeeded_items.to_string());
        run.set_attribute("failed_items", self.failed_items.to_string());
        run.set_attribute("total_tokens", self.total_tokens.to_string());
        if let Some(ref model) = self.last_model {
            run.set_attribute(
                "model",
                truncate_workflow_attr(model, WORKFLOW_ATTR_MAX_CHARS),
            );
        }
    }

    /// Derives the canonical terminal batch status string.
    #[must_use]
    pub(crate) const fn final_status(&self) -> &'static str {
        if self.stopped_budget {
            if self.succeeded_items > 0 {
                "partial"
            } else {
                "budget_exhausted"
            }
        } else if self.failed_items > 0 && self.succeeded_items > 0 {
            "partial"
        } else if self.failed_items > 0 && self.succeeded_items == 0 {
            "failed"
        } else {
            "completed"
        }
    }

    /// Derives the audit log `outcome` label matching this batch's result.
    #[must_use]
    pub(crate) const fn audit_outcome(&self) -> &'static str {
        if self.succeeded_items > 0 {
            "awaiting_approval"
        } else if self.failed_items > 0 || self.stopped_budget {
            "error"
        } else {
            "ok"
        }
    }

    /// Returns a human-readable early-stop reason when daily token budget was exhausted.
    #[must_use]
    pub(crate) fn stopped_reason(&self) -> Option<String> {
        self.stopped_budget
            .then(|| "Daily AI token budget exhausted; stopped remaining items.".to_owned())
    }
}

/// Persists a terminal batch workflow summary row in `audit_logs` inside a durable workflow step.
pub(crate) async fn record_batch_audit_summary(
    run: &laravel::workflow::Run,
    requested_by_user_id: i64,
    action: &'static str,
    target_path: String,
    audit_summary: String,
    audit_outcome: &'static str,
) {
    let actor_id_tx = format!("user:{requested_by_user_id}");
    let _ = run
        .step("record_audit_summary", async move {
            laravel::db::transaction(async move |_tx| {
                laravel::model::create!(crate::models::AuditLog {
                    actor_type: "ai_sdk",
                    actor_id: Some(actor_id_tx),
                    transport: Some("laravel_ai".to_owned()),
                    action: action,
                    target_path: Some(target_path),
                    diff_summary: Some(audit_summary),
                    before_hash: None::<String>,
                    after_hash: None::<String>,
                    outcome: audit_outcome,
                    duration_ms: None::<i64>,
                })
                .await
            })
            .await
            .map_err(|err| {
                laravel::Error::msg(crate::services::ai_audit::sanitize_error(&err.to_string()))
            })?;
            Ok::<(), laravel::Error>(())
        })
        .tries(2)
        .await;
}

#[cfg(test)]
mod tests {
    use super::{WORKFLOW_ATTR_MAX_CHARS, truncate_workflow_attr};

    #[test]
    fn truncate_workflow_attr_clamps_multibyte_utf8_without_splitting_codepoints() {
        let short = "heroes/2026";
        assert_eq!(truncate_workflow_attr(short, WORKFLOW_ATTR_MAX_CHARS), short);

        let long_utf8 = "é".repeat(300);
        let clamped = truncate_workflow_attr(&long_utf8, WORKFLOW_ATTR_MAX_CHARS);
        assert_eq!(clamped.chars().count(), WORKFLOW_ATTR_MAX_CHARS);
        assert_eq!(clamped, "é".repeat(WORKFLOW_ATTR_MAX_CHARS));
    }
}
