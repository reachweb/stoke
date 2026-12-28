use laravel::model::model;
use laravel::time::Timestamp;

/// Queued flat-file mutation record preserving human/MCP author attribution across debounced
/// background [`crate::services::git_automation::GitSyncJob`] batch windows (`T9.3`).
#[model]
pub struct GitPendingMutation {
    pub id: i64,
    pub batch_id: Option<String>,
    pub path: String,
    pub collection: String,
    pub action: String,
    pub slug: String,
    pub author_name: String,
    pub author_email: String,
    #[default]
    pub actor_type: String,
    pub created_at: Timestamp,
}
