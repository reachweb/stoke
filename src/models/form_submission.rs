use laravel::model::model;
use laravel::time::Timestamp;

/// Operational visitor form submission stored strictly in SQL (zero PII in Git flat files).
#[model]
pub struct FormSubmission {
    pub id: i64,
    pub submission_id: String,
    pub form_handle: String,
    #[default]
    pub site: String,
    pub entry_id: Option<String>,
    pub origin_uri: Option<String>,
    #[default]
    pub status: String,
    pub spam_reasons_json: Option<String>,
    pub data_json: String,
    #[default]
    pub search_text: String,
    pub ip_hash_or_addr: Option<String>,
    pub user_agent: Option<String>,
    pub user_id: Option<i64>,
    pub connect_dispatched_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
