use laravel::model::model;
use laravel::time::Timestamp;

/// Operational AI proposal record staged for human approval in AI / MCP Inbox (`R8.1` Wave 6).
///
/// - `kind == "alt_text"`: `target_key` is the normalized asset path; `.meta/*.yaml` stays
///   untouched until approved.
/// - `kind == "seo_metadata"`: `target_key` is the entry ULID (`collection` & `site` populated);
///   the flat-file Markdown entry stays untouched until approved.
#[model]
pub struct AiProposal {
    pub id: i64,
    pub kind: String,
    #[default]
    pub status: String,
    pub target_key: String,
    pub collection: Option<String>,
    pub site: Option<String>,
    pub payload_json: String,
    pub requested_by_user_id: Option<i64>,
    pub decided_by_user_id: Option<i64>,
    pub decided_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
