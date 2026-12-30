use laravel::model::model;
use laravel::time::Timestamp;

/// Delivery receipt for a queued form Connect notification (`email`, `slack`, or `webhook`).
#[model]
pub struct FormDelivery {
    pub id: i64,
    pub delivery_id: String,
    pub submission_id: Option<i64>,
    pub form_handle: String,
    pub channel: String,
    pub rule_id: String,
    pub rule_name: String,
    pub target_summary: String,
    #[default]
    pub status: String,
    #[default]
    pub attempts: i32,
    pub http_status: Option<i32>,
    pub provider_message_id: Option<String>,
    pub error_message: Option<String>,
    pub idempotency_key: Option<String>,
    #[default]
    pub dispatched_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
