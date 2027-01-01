use laravel::model::model;
use laravel::time::Timestamp;

/// Queued flat-file mutation record preserving human/MCP author attribution and optional
/// durable payload snapshots across debounced background
/// [`crate::services::git_automation::GitSyncJob`] batch windows (`T9.3`, `T12.7`).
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
    /// Optional stateless sync operation (`"upsert"` | `"delete"`). `None` for legacy rows.
    pub operation: Option<String>,
    /// Optional inline base64 snapshot for stateless HTTPS GitHub API commits (`<= 512 KiB`).
    pub content_base64: Option<String>,
    /// Optional private `StokeDisk` staging key for larger stateless payloads (`512 KiB..=10 MiB`).
    pub content_storage_key: Option<String>,
    /// Optional hex SHA-256 digest verifying payload integrity before GitHub blob upload.
    pub content_sha256: Option<String>,
    pub created_at: Timestamp,
}
