use laravel::model::model;
use laravel::time::Timestamp;

/// Append-only audit log recording human, MCP agent, and system mutations.
#[model]
pub struct AuditLog {
    pub id: i64,
    pub actor_type: String,
    pub actor_id: Option<String>,
    pub transport: Option<String>,
    pub action: String,
    pub target_path: Option<String>,
    pub diff_summary: Option<String>,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
    pub outcome: String,
    pub duration_ms: Option<i64>,
    pub created_at: Timestamp,
}
