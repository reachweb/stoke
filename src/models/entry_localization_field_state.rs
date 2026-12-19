use laravel::model::model;
use laravel::time::Timestamp;

/// Operational per-field localization drift tracking (`T5.8`).
///
/// Tracks when a `localizable: true` field on an origin entry changes after a linked localization
/// exists, storing the origin's previous and current values in SQL so flat-file Markdown/YAML
/// entries stay 100% free of operational metadata and translators can inspect exact origin diffs
/// without overwriting their translation.
#[model]
pub struct EntryLocalizationFieldState {
    pub id: i64,
    pub entry_id: String,
    pub origin_entry_id: String,
    pub collection: String,
    pub site: String,
    pub field_handle: String,
    #[default]
    pub is_outdated: bool,
    pub origin_previous_json: Option<String>,
    pub origin_current_json: Option<String>,
    pub origin_updated_at: Timestamp,
    pub origin_updated_by: Option<String>,
    pub acknowledged_at: Option<Timestamp>,
    pub acknowledged_by: Option<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
