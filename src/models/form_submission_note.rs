use laravel::model::model;
use laravel::time::Timestamp;

/// Internal editorial note attached to a form submission in the Control Panel or via MCP.
#[model]
pub struct FormSubmissionNote {
    pub id: i64,
    pub submission_id: i64,
    pub user_id: Option<i64>,
    pub author_name: String,
    pub body: String,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
