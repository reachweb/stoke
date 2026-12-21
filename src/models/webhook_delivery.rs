use laravel::model::model;
use laravel::time::Timestamp;

/// Persistent delivery telemetry row recorded for queued outgoing webhook jobs (`R7.1` Wave 4).
#[model]
pub struct WebhookDelivery {
    pub id: i64,
    pub delivery_id: String,
    pub job_id: Option<String>,
    pub endpoint_id: String,
    pub event: String,
    pub status: String,
    pub http_status: Option<i32>,
    pub attempts: i32,
    pub duration_ms: Option<i64>,
    pub error_message: Option<String>,
    pub dispatched_at: Timestamp,
    pub completed_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}
