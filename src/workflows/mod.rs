//! Durable editorial workflows powered by `laravel::workflow` (`T5.4`, `R5.1 §2`, `R8.1` Waves 3 & 5).
//!
//! - [`ScheduledPublishWorkflow`]: durable `run.sleep_until(...)` + SQL `schedule_nonce` guarded
//!   atomic publish step (100% idempotent against cancellation/reschedule races and restarts).
//! - [`EditorialApprovalWorkflow`]: durable `run.wait_for(review_token(review_id))` approval and
//!   request-changes state machine linked to `editorial_reviews`.
//! - [`AiTranslateEntryWorkflow`]: durable two-step Blueprint-aware multi-site translation
//!   workflow (`translate_fields` -> `write_localized_draft`).
//! - [`AiEditorialTaskWorkflow`]: durable long-running editorial agent workflow streaming over
//!   `private-cp.ai.task.{task_id}` and suspending cleanly on `run.wait_for::<Decisions>`.

pub mod ai_editorial_task;
pub mod ai_translate;
pub mod editorial_approval;
pub mod scheduled_publish;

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
