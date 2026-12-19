use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::User;

/// Active scheduled publishing state for a single `(entry_id, site)` (`T5.4`, `R5.1 §2.2`).
///
/// Pairs a deterministic ULID `schedule_nonce` with the active `laravel::workflow` `workflow_run_id`
/// so rescheduled, manually published, or reverted entries guarantee stale sleeping workflow runs
/// exit as idempotent no-ops across restarts.
#[model]
pub struct EntrySchedule {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub schedule_nonce: String,
    pub workflow_run_id: Option<String>,
    pub scheduled_at: Timestamp,
    pub created_by: Option<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to(foreign_key = "created_by")]
    pub creator: BelongsTo<Option<User>>,
}
