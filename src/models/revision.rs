use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::User;

/// Immutable content entry revision snapshot stored for history and rollback.
#[model]
pub struct Revision {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub content_hash: String,
    pub yaml_snapshot: String,
    pub author_id: Option<i64>,
    pub message: Option<String>,
    pub created_at: Timestamp,

    #[belongs_to]
    pub author: BelongsTo<Option<User>>,
}
