//! Durable editorial workflows powered by `laravel::workflow` (`T5.4`, `R5.1 §2`, `R8.1` Wave 3).
//!
//! - [`ScheduledPublishWorkflow`]: durable `run.sleep_until(...)` + SQL `schedule_nonce` guarded
//!   atomic publish step (100% idempotent against cancellation/reschedule races and restarts).
//! - [`EditorialApprovalWorkflow`]: durable `run.wait_for(review_token(review_id))` approval and
//!   request-changes state machine linked to `editorial_reviews`.
//! - [`AiTranslateEntryWorkflow`]: durable two-step Blueprint-aware multi-site translation
//!   workflow (`translate_fields` -> `write_localized_draft`).

pub mod ai_translate;
pub mod editorial_approval;
pub mod scheduled_publish;

pub use ai_translate::{AiTranslateEntryWorkflow, AiTranslateOutcome, persist_translated_draft};
pub use editorial_approval::{
    EditorialApprovalOutcome, EditorialApprovalWorkflow, ReviewDecision,
    apply_review_decision_idempotent, broadcast_review_updated,
};
pub use scheduled_publish::{
    ScheduledPublishOutcome, ScheduledPublishWorkflow, cancel_active_schedule_for_entry,
    delete_active_schedule_in_tx,
};
