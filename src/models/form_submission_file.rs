use laravel::model::model;
use laravel::time::Timestamp;

/// Private or ephemeral visitor upload attached to a form submission (`T11.2`).
#[model]
pub struct FormSubmissionFile {
    pub id: i64,
    pub file_id: String,
    pub submission_id: Option<i64>,
    pub form_handle: String,
    pub field_handle: String,
    pub original_name: String,
    pub stored_path: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub sha256: String,
    #[default]
    pub storage_mode: String,
    pub ephemeral_expires_at: Option<Timestamp>,
    pub deleted_at: Option<Timestamp>,
    pub created_at: Timestamp,
}
