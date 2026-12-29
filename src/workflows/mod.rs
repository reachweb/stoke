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
