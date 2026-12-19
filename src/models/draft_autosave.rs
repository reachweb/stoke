use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;

use crate::models::User;

/// Provisional per-user entry draft auto-save scratchpad (`T5.5`).
///
/// Stored strictly in operational SQL (unique per `(entry_id, user_id)`) so background 30-second
/// auto-saves never touch flat-file Markdown/YAML on disk or pollute Git diffs.
#[model]
pub struct DraftAutosave {
    pub id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub user_id: i64,
    pub base_etag: Option<String>,
    pub payload_json: String,
    pub content_hash: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
}
