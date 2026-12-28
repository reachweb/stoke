use laravel::model::model;
use laravel::time::Timestamp;

/// Persistent Git sync/push execution telemetry row backing `/cp/git` Sync activity and
/// `stoke git:status` (`T9.3`, `R9.1 §4.3`).
#[model]
pub struct GitSyncRun {
    pub id: i64,
    pub run_id: String,
    pub job_id: Option<String>,
    pub trigger: String,
    pub mode: String,
    pub status: String,
    pub remote: String,
    pub branch: String,
    pub target_branch: Option<String>,
    pub commit_hash: Option<String>,
    pub commits_pushed: i32,
    pub pr_url: Option<String>,
    pub pr_number: Option<i64>,
    pub conflicted_files: Option<String>,
    pub triggered_by_user_id: Option<i64>,
    pub attempts: i32,
    pub duration_ms: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub dispatched_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
