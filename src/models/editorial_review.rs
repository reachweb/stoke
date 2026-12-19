use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::User;

/// Editorial approval record backing human/agent review workflows for content entries.
#[model]
pub struct EditorialReview {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub workflow_run_id: Option<String>,
    #[default]
    pub status: String,
    pub author_id: Option<i64>,
    pub reviewer_id: Option<i64>,
    pub notes: Option<String>,
    pub feedback: Option<String>,
    pub base_etag: Option<String>,
    pub base_revision_id: Option<i64>,
    pub decided_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub author: BelongsTo<Option<User>>,
    #[belongs_to]
    pub reviewer: BelongsTo<Option<User>>,
}
