//! Control Panel Submissions Inbox (`.live()`), Spam Quarantine & Rescue Flow,
//! Submission Detail Slideout, Private Attachment Downloads & CSV/JSON Exports
//! (`T11.8`, Paraframe `F9`–`F12`).
//!
//! Endpoints (mounted under `/cp` inside `cp_routes_with_upload_limit`):
//! - `GET    /cp/forms/{handle}/submissions`                      — Live Inbox (`Forms/Submissions`)
//! - `GET    /cp/forms/{handle}/submissions/{id}`                 — Detail JSON for 560px slideout
//! - `PUT    /cp/forms/{handle}/submissions/{id}/status`          — Update status (`unread|read|replied|archived|spam`)
//! - `POST   /cp/forms/{handle}/submissions/bulk`                 — Bulk status / delete actions
//! - `POST   /cp/forms/{handle}/submissions/{id}/rescue`          — Rescue spam (`Not spam`) + retroactive Connect
//! - `DELETE /cp/forms/{handle}/submissions/spam`                 — Empty spam (`submissions.delete`)
//! - `DELETE /cp/forms/{handle}/submissions/{id}`                 — Permanently delete one submission
//! - `POST   /cp/forms/{handle}/submissions/{id}/notes`           — Add internal editorial note
//! - `POST   /cp/forms/{handle}/deliveries/{delivery_id}/retry`   — Retry/resend a Connect delivery
//! - `GET    /cp/forms/{handle}/submissions/{id}/files/{file_id}` — Authenticated private attachment download
//! - `GET    /cp/forms/{handle}/submissions/export.csv`           — Formula-safe CSV export
//! - `GET    /cp/forms/{handle}/submissions/export.json`          — JSON export

mod detail;
mod downloads;
mod exports;
mod inbox;
mod mutations;

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};
use laravel::event;
use serde::Serialize;
use serde_json::Value;
use stoke_core::models::FormConfig;
use stoke_core::schema::{FieldDefinition, FieldType};
use stoke_core::store::ContentGraph;

use crate::events::form::{FormInboxUpdated, FormSubmitted};
use crate::http::handlers::cp::entries::{
    entry_display_title, format_relative_time, format_table_timestamp,
};
use crate::services::form_submissions::{FormSubmissionCounts, SubmissionListItem};

pub use detail::show;
pub use downloads::download_file;
pub use exports::{export_csv, export_json};
pub use inbox::index;
pub use mutations::{add_note, bulk, destroy, empty_spam, rescue, retry_delivery, update_status};

// =============================================================================
// Shared Wire DTOs (`F9`–`F12`)
// =============================================================================

/// Dynamic column definition derived from the form Blueprint (first 4 displayable fields).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionColumnDto {
    pub handle: String,
    pub label: String,
    pub field_type: String,
    /// Visual hint: `"primary"`, `"mono"`, `"chip"`, `"truncate"`, or `"text"`.
    pub display_kind: String,
}

/// Entry-scope filter option for entry-scoped forms (`All entries` dropdown in F9).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryScopeOptionDto {
    pub id: String,
    pub title: String,
    pub collection: String,
}

/// Formatted inbox row item serialized to `Forms/Submissions.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionRowDto {
    pub submission_id: String,
    pub status: String,
    pub is_unread: bool,
    pub site: String,
    pub entry_id: Option<String>,
    pub entry_title: Option<String>,
    pub origin_uri: Option<String>,
    pub file_count: usize,
    pub spam_reason_labels: Vec<String>,
    pub cells: HashMap<String, String>,
    pub created_at: String,
    pub created_relative: String,
    pub created_table: String,
}

/// Ordered formatted answer displayed in the 560px Submission Detail slideout (`F11`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionAnswerDto {
    pub handle: String,
    pub label: String,
    pub field_type: String,
    pub display_mode: Option<String>,
    pub max_scale: Option<i64>,
    pub raw_value: Value,
    pub display_value: String,
}

/// Safe attachment card metadata in the Detail slideout (`F11`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionAttachmentCardDto {
    pub file_id: String,
    pub field_handle: String,
    pub original_name: String,
    pub mime_type: String,
    pub kind_label: String,
    pub size_bytes: i64,
    pub size_label: String,
    pub storage_mode: String,
    pub deleted: bool,
    pub download_url: String,
}

/// Delivery receipt item in the Detail slideout (`F11`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionDeliveryRowDto {
    pub delivery_id: String,
    pub channel: String,
    pub rule_id: String,
    pub rule_name: String,
    pub target_summary: String,
    pub status: String,
    pub attempts: i32,
    pub http_status: Option<i32>,
    pub error_message: Option<String>,
    pub relative_time: String,
    pub can_retry: bool,
}

/// Internal note item in the Detail slideout (`F11`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionNoteRowDto {
    pub id: i64,
    pub author_name: String,
    pub author_initials: String,
    pub body: String,
    pub created_at: String,
    pub relative_time: String,
}

/// Complete detail payload returned by `GET /cp/forms/{handle}/submissions/{id}` (`F11`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionDetailResponseDto {
    pub submission_id: String,
    pub form_handle: String,
    pub status: String,
    pub spam_reason_labels: Vec<String>,
    pub answers: Vec<SubmissionAnswerDto>,
    pub attachments: Vec<SubmissionAttachmentCardDto>,
    pub context: Value,
    pub deliveries: Vec<SubmissionDeliveryRowDto>,
    pub notes: Vec<SubmissionNoteRowDto>,
    pub prev_submission_id: Option<String>,
    pub next_submission_id: Option<String>,
}

/// Paginated live inbox payload attached as Inertia `.live()` prop.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionsInboxPayloadDto {
    pub items: Vec<SubmissionRowDto>,
    pub total: u64,
    pub page: usize,
    pub per_page: usize,
    pub total_pages: usize,
    pub counts: FormSubmissionCounts,
}

// =============================================================================
// Shared Helpers
// =============================================================================

pub(crate) fn resolve_blueprint_columns(
    graph: &ContentGraph,
    form: &FormConfig,
) -> (Vec<SubmissionColumnDto>, Vec<FieldDefinition>) {
    let Some(bp) = graph.blueprint_for_form(form) else {
        return (Vec::new(), Vec::new());
    };
    let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
        return (Vec::new(), Vec::new());
    };
    let all_fields: Vec<FieldDefinition> = resolved.into_iter().map(|rf| rf.field).collect();

    let mut cols = Vec::new();
    for field in &all_fields {
        if cols.len() >= 4 {
            break;
        }
        // Skip hidden (`input_type == "hidden"` or legacy `hidden: true`), consent toggles, and files.
        let is_hidden = field
            .config
            .get("input_type")
            .and_then(Value::as_str)
            == Some("hidden")
            || field
                .config
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        if field.field_type == FieldType::File || field.field_type == FieldType::Toggle || is_hidden
        {
            continue;
        }
        let display_kind = if cols.is_empty() {
            "primary"
        } else if field.config.get("input_type").and_then(Value::as_str) == Some("email")
            || field.handle.contains("email")
            || field.config.get("input_type").and_then(Value::as_str) == Some("tel")
        {
            "mono"
        } else if matches!(field.field_type, FieldType::Select | FieldType::Checkboxes) {
            "chip"
        } else if field.field_type == FieldType::Textarea {
            "truncate"
        } else {
            "text"
        };

        cols.push(SubmissionColumnDto {
            handle: field.handle.clone(),
            label: if field.display.trim().is_empty() {
                field.handle.clone()
            } else {
                field.display.clone()
            },
            field_type: field.field_type.as_str().to_owned(),
            display_kind: display_kind.to_owned(),
        });
    }

    (cols, all_fields)
}

pub(crate) fn format_json_cell(val: Option<&Value>) -> String {
    match val {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(b)) => if *b { "Yes".to_owned() } else { "No".to_owned() },
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| match v {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                Value::Bool(b) => Some(b.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(", "),
        Some(Value::Object(obj)) => obj
            .values()
            .filter_map(|v| v.as_str())
            .collect::<Vec<_>>()
            .join(" · "),
    }
}

pub(crate) fn format_bytes_label(bytes: i64) -> String {
    let b = bytes.max(0) as u64;
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{} KB", (b + 512) / 1024)
    } else {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    }
}

pub(crate) fn mime_kind_label(mime: &str) -> String {
    let m = mime.to_ascii_lowercase();
    if m == "application/pdf" {
        "PDF".to_owned()
    } else if m.starts_with("image/") {
        m.trim_start_matches("image/").to_ascii_uppercase()
    } else if m.contains("csv") {
        "CSV".to_owned()
    } else if m.contains("zip") {
        "ZIP".to_owned()
    } else if m.contains("word") || m.contains("docx") {
        "DOCX".to_owned()
    } else if m.starts_with("text/") {
        "TXT".to_owned()
    } else {
        "FILE".to_owned()
    }
}

pub(crate) fn author_initials(name: &str) -> String {
    let parts: Vec<&str> = name.split_whitespace().take(2).collect();
    let initials: String = parts
        .iter()
        .filter_map(|p| p.chars().next())
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if initials.is_empty() {
        "ED".to_owned()
    } else {
        initials
    }
}

pub(crate) fn parse_date_range(
    range_param: Option<&str>,
    now: DateTime<Utc>,
) -> (String, Option<DateTime<Utc>>) {
    match range_param.map(str::trim).unwrap_or("90d") {
        "7d" => ("7d".to_owned(), Some(now - Duration::days(7))),
        "30d" => ("30d".to_owned(), Some(now - Duration::days(30))),
        "all" => ("all".to_owned(), None),
        _ => ("90d".to_owned(), Some(now - Duration::days(90))),
    }
}

pub(crate) fn build_submission_rows(
    items: Vec<SubmissionListItem>,
    columns: &[SubmissionColumnDto],
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> Vec<SubmissionRowDto> {
    items
        .into_iter()
        .map(|item| {
            let mut cells = HashMap::new();
            for col in columns {
                cells.insert(col.handle.clone(), format_json_cell(item.data.get(&col.handle)));
            }
            let entry_title = item
                .entry_id
                .as_deref()
                .and_then(|eid| graph.entries_by_id.get(eid))
                .map(|e| entry_display_title(e));
            let spam_reason_labels = item.spam_reasons.iter().map(|r| r.pill_label()).collect();
            SubmissionRowDto {
                is_unread: item.status == "unread",
                submission_id: item.submission_id,
                status: item.status,
                site: item.site,
                entry_id: item.entry_id,
                entry_title,
                origin_uri: item.origin_uri,
                file_count: item.file_count,
                spam_reason_labels,
                cells,
                created_at: item.created_at.to_rfc3339(),
                created_relative: format_relative_time(item.created_at, now),
                created_table: format_table_timestamp(item.created_at, now),
            }
        })
        .collect()
}

/// Broadcasts both the form-specific `FormSubmitted` channel event (so co-editors viewing
/// `cp.forms.{handle}` live-refresh their inbox) and the global `FormInboxUpdated` event (so the
/// Studio Rail unread counter updates). Zero visitor PII is emitted.
pub(crate) async fn broadcast_inbox_change(handle: &str, submission_id: &str, status: &str) {
    let ts = Utc::now().to_rfc3339();
    let is_spam = status == "spam";
    let _ = event::dispatch(FormSubmitted {
        handle: handle.to_owned(),
        submission_id: submission_id.to_owned(),
        status: status.to_owned(),
        is_spam,
        created_at: ts.clone(),
    })
    .await;
    let _ = event::dispatch(FormInboxUpdated {
        handle: handle.to_owned(),
        is_spam,
        updated_at: ts,
    })
    .await;
}
