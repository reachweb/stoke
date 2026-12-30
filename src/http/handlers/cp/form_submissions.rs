//! Control Panel Submissions Inbox (`.live()`), Spam Quarantine & Rescue Flow,
//! Submission Detail Slideout, Private Attachment Downloads & CSV/JSON Exports
//! (`T11.8`, Paraframe `F9`–`F12`).
//!
//! Endpoints (mounted under `/cp` inside `cp_routes_with_upload_limit`):
//! - `GET    /cp/forms/{handle}/submissions`                              — Live Inbox (`Forms/Submissions`)
//! - `GET    /cp/forms/{handle}/submissions/{id}`                         — Detail JSON for 560px slideout
//! - `PUT    /cp/forms/{handle}/submissions/{id}/status`                  — Update status (`unread|read|replied|archived|spam`)
//! - `POST   /cp/forms/{handle}/submissions/bulk`                         — Bulk status / delete actions
//! - `POST   /cp/forms/{handle}/submissions/{id}/rescue`                  — Rescue spam (`Not spam`) + retroactive Connect
//! - `DELETE /cp/forms/{handle}/submissions/spam`                         — Empty spam (`submissions.delete`)
//! - `DELETE /cp/forms/{handle}/submissions/{id}`                         — Permanently delete one submission
//! - `POST   /cp/forms/{handle}/submissions/{id}/notes`                   — Add internal editorial note
//! - `POST   /cp/forms/{handle}/deliveries/{delivery_id}/retry`           — Retry/resend a Connect delivery
//! - `GET    /cp/forms/{handle}/submissions/{id}/files/{file_id}`         — Authenticated private attachment download
//! - `GET    /cp/forms/{handle}/submissions/export.csv`                   — Formula-safe CSV export
//! - `GET    /cp/forms/{handle}/submissions/export.json`                  — JSON export

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, Utc};
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::event;
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue,
    X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::inertia::{self, props};
use laravel::routing::Params;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::models::FormConfig;
use stoke_core::schema::{Blueprint, FieldDefinition, FieldType};
use stoke_core::store::ContentGraph;

use crate::compat::inertia::{FieldError, live_on_private, render_cp, to_invalid_input};
use crate::compat::workflow::jiff_to_chrono;
use crate::events::form::{FormInboxUpdated, FormSubmitted};
use crate::http::handlers::cp::entries::{
    entry_display_title, forbidden_response, format_relative_time, format_table_timestamp,
    json_no_store, load_user_roles, not_found_response, parse_query_map, read_json_payload,
    record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::forms::{
    build_workspace_header, user_can_delete_submissions, user_can_export_submissions,
    user_can_manage_submissions, user_can_view_submissions,
};
use crate::models::{FormSubmission, FormSubmissionFile, User};
use crate::services::form_connect::FormConnectService;
use crate::services::form_submissions::{
    FormSubmissionCounts, FormSubmissionError, FormSubmissionService, SubmissionListItem,
    SubmissionQueryParams,
};
use crate::services::form_uploads::FormUploadService;
use crate::state::AppState;

const MAX_NOTE_CHARS: usize = 4_000;
const DEFAULT_PER_PAGE: usize = 25;

// =============================================================================
// Wire DTOs (`F9`–`F12`)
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
// Request Payloads
// =============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateStatusPayload {
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkSubmissionsPayload {
    action: String,
    ids: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RescueSpamPayload {
    #[serde(default = "default_true")]
    dispatch_notifications: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddNotePayload {
    body: String,
}

// =============================================================================
// Helpers
// =============================================================================

fn resolve_blueprint_columns(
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
        // Skip hidden, consent toggle, and file fields from summary table columns.
        if field.field_type == FieldType::File
            || field.field_type == FieldType::Toggle
            || field
                .config
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false)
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

fn format_json_cell(val: Option<&Value>) -> String {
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

fn format_bytes_label(bytes: i64) -> String {
    let b = bytes.max(0) as u64;
    if b < 1024 {
        format!("{b} B")
    } else if b < 1024 * 1024 {
        format!("{} KB", (b + 512) / 1024)
    } else {
        format!("{:.1} MB", b as f64 / (1024.0 * 1024.0))
    }
}

fn mime_kind_label(mime: &str) -> String {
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

fn author_initials(name: &str) -> String {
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

fn parse_date_range(range_param: Option<&str>, now: DateTime<Utc>) -> (String, Option<DateTime<Utc>>) {
    match range_param.map(str::trim).unwrap_or("90d") {
        "7d" => ("7d".to_owned(), Some(now - Duration::days(7))),
        "30d" => ("30d".to_owned(), Some(now - Duration::days(30))),
        "all" => ("all".to_owned(), None),
        _ => ("90d".to_owned(), Some(now - Duration::days(90))),
    }
}

fn build_submission_rows(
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

fn build_ordered_answers(
    bp: Option<&Blueprint>,
    graph: &ContentGraph,
    data: &Map<String, Value>,
    submitted_at: DateTime<Utc>,
) -> Vec<SubmissionAnswerDto> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Some(blueprint) = bp
        && let Ok(resolved) = blueprint.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for rf in resolved {
            let field = rf.field;
            seen.insert(field.handle.clone());
            // Files are shown in the dedicated Attachments section.
            if field.field_type == FieldType::File {
                continue;
            }
            let Some(val) = data.get(&field.handle) else {
                continue;
            };
            let display_mode = field
                .config
                .get("display")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let max_scale = field.config.get("max").and_then(Value::as_i64);
            let display_value = if field.field_type == FieldType::Toggle {
                if val.as_bool() == Some(true) {
                    format!("Accepted · {}", submitted_at.format("%b %e, %H:%M").to_string().trim())
                } else {
                    "Not accepted".to_owned()
                }
            } else {
                format_json_cell(Some(val))
            };
            out.push(SubmissionAnswerDto {
                handle: field.handle.clone(),
                label: if field.display.trim().is_empty() {
                    field.handle
                } else {
                    field.display
                },
                field_type: field.field_type.as_str().to_owned(),
                display_mode,
                max_scale,
                raw_value: val.clone(),
                display_value,
            });
        }
    }

    for (k, v) in data {
        if !seen.contains(k) {
            out.push(SubmissionAnswerDto {
                handle: k.clone(),
                label: k.clone(),
                field_type: "text".to_owned(),
                display_mode: None,
                max_scale: None,
                raw_value: v.clone(),
                display_value: format_json_cell(Some(v)),
            });
        }
    }
    out
}

fn sanitize_download_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '/' | ';'))
        .take(180)
        .collect();
    if cleaned.trim().is_empty() {
        "attachment.bin".to_owned()
    } else {
        cleaned
    }
}

async fn collect_entry_scope_options(
    graph: &ContentGraph,
    form: &FormConfig,
) -> Vec<EntryScopeOptionDto> {
    if !form.entry_scoped {
        return Vec::new();
    }
    let rows = FormSubmission::query()
        .filter(FormSubmission::form_handle.eq(form.handle.as_str()))
        .get()
        .await
        .unwrap_or_default();
    let mut seen = HashSet::new();
    let mut opts = Vec::new();
    for row in rows {
        if let Some(eid) = row.entry_id
            && seen.insert(eid.clone())
        {
            let (title, collection) = graph
                .entries_by_id
                .get(&eid)
                .map(|e| (entry_display_title(e), e.collection.clone()))
                .unwrap_or_else(|| (eid.clone(), String::new()));
            opts.push(EntryScopeOptionDto {
                id: eid,
                title,
                collection,
            });
        }
    }
    opts.sort_by(|a, b| a.title.cmp(&b.title));
    opts
}

async fn broadcast_inbox_change(handle: &str) {
    let _ = event::dispatch(FormInboxUpdated {
        handle: handle.to_owned(),
        is_spam: false,
        updated_at: Utc::now().to_rfc3339(),
    })
    .await;
}

// =============================================================================
// Handlers (`T11.8`)
// =============================================================================

/// `GET /cp/forms/{handle}/submissions` — Live Submissions Inbox (`Forms/Submissions`, F9/F10/F12).
///
/// Binds the `inbox` prop to Reverb private channel `cp.forms.{handle}` on [`FormSubmitted`] so
/// new visitor submissions appear in real time without manual refresh.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.view",
            Some(&handle),
            "Submissions",
            "view submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let q = parse_query_map(&request);
    let now = Utc::now();
    let tab = match q.get("tab").map(String::as_str).unwrap_or("all") {
        "unread" => "unread",
        "spam" => "spam",
        "archived" => "archived",
        _ => "all",
    }
    .to_owned();
    let search = q
        .get("q")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let entry_id = q
        .get("entry_id")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let (range_key, from_dt) = parse_date_range(q.get("range").map(String::as_str), now);
    let page = q
        .get("page")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = q
        .get("per_page")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(10, 100);

    let status_filter = match tab.as_str() {
        "unread" => Some("unread".to_owned()),
        "spam" => Some("spam".to_owned()),
        "archived" => Some("archived".to_owned()),
        _ => Some("inbox".to_owned()), // `All` excludes quarantined spam!
    };

    let (columns, _) = resolve_blueprint_columns(&graph, &form);
    let workspace = build_workspace_header(&graph, &form, &user, &roles, now).await;
    let entry_options = collect_entry_scope_options(&graph, &form).await;
    let spam_retention_days = form.privacy.spam_retention_days;

    let query_params = SubmissionQueryParams {
        form_handle: form.handle.clone(),
        status: status_filter,
        entry_id: entry_id.clone(),
        search: search.clone(),
        from: from_dt,
        to: None,
        page,
        per_page,
        ids: None,
    };

    let build_inbox = {
        let graph_c = std::sync::Arc::clone(&graph);
        let cols_c = columns.clone();
        let params_c = query_params.clone();
        move || {
            let graph_inner = std::sync::Arc::clone(&graph_c);
            let cols_inner = cols_c.clone();
            let params_inner = params_c.clone();
            async move {
                let result = FormSubmissionService::query_submissions(params_inner)
                    .await
                    .map_err(|e| std::io::Error::other(e.to_string()))?;
                let now_live = Utc::now();
                let total_pages =
                    usize::try_from(result.total.div_ceil(result.per_page as u64)).unwrap_or(1).max(1);
                let rows = build_submission_rows(result.items, &cols_inner, &graph_inner, now_live);
                Ok::<SubmissionsInboxPayloadDto, laravel::Error>(SubmissionsInboxPayloadDto {
                    items: rows,
                    total: result.total,
                    page: result.page,
                    per_page: result.per_page,
                    total_pages,
                    counts: result.counts,
                })
            }
        }
    };

    if wants_json_api(&request) {
        let inbox = build_inbox().await?;
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "workspace": workspace,
                "columns": columns,
                "inbox": inbox,
                "filters": {
                    "tab": tab,
                    "q": search.unwrap_or_default(),
                    "entryId": entry_id.unwrap_or_default(),
                    "range": range_key,
                },
                "entryOptions": entry_options,
                "spamRetentionDays": spam_retention_days,
            }),
        ));
    }

    let live_channel = format!("cp.forms.{}", form.handle);
    let inbox_prop = live_on_private::<FormSubmitted>(
        inertia::defer(build_inbox),
        &live_channel,
    )?;

    let filters = json!({
        "tab": tab,
        "q": search.unwrap_or_default(),
        "entryId": entry_id.unwrap_or_default(),
        "range": range_key,
    });

    Ok(render_cp(
        "Forms/Submissions",
        props! {
            workspace,
            columns,
            inbox => inbox_prop,
            filters,
            entryOptions => entry_options,
            spamRetentionDays => spam_retention_days,
            liveChannel => live_channel,
        },
    )
    .into_response())
}

/// `GET /cp/forms/{handle}/submissions/{id}` — Full submission detail JSON for 560px slideout (`F11`).
pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params((handle, submission_id)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.view",
            Some(&handle),
            "Submissions",
            "view submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let Some(detail) = FormSubmissionService::get_submission_detail(&handle, &submission_id)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?
    else {
        return Ok(not_found_response(&request, "Submission not found."));
    };

    let now = Utc::now();
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let blueprint = graph.blueprint_for_form(&form).map(|b| &**b);
    let answers = build_ordered_answers(
        blueprint,
        &graph,
        &detail.submission.data,
        detail.submission.created_at,
    );

    let attachments: Vec<SubmissionAttachmentCardDto> = detail
        .files
        .into_iter()
        .map(|f| SubmissionAttachmentCardDto {
            download_url: format!(
                "{cp_prefix}/forms/{handle}/submissions/{submission_id}/files/{}",
                f.file_id
            ),
            kind_label: mime_kind_label(&f.mime_type),
            size_label: format_bytes_label(f.size_bytes),
            file_id: f.file_id,
            field_handle: f.field_handle,
            original_name: f.original_name,
            mime_type: f.mime_type,
            size_bytes: f.size_bytes,
            storage_mode: f.storage_mode,
            deleted: f.deleted,
        })
        .collect();

    let can_manage = user_can_manage_submissions(&user, &roles, &handle);
    let deliveries: Vec<SubmissionDeliveryRowDto> = detail
        .deliveries
        .into_iter()
        .map(|d| {
            let ts = d.completed_at.unwrap_or(d.dispatched_at);
            SubmissionDeliveryRowDto {
                can_retry: can_manage && d.status != "pending",
                delivery_id: d.delivery_id,
                channel: d.channel,
                rule_id: d.rule_id,
                rule_name: d.rule_name,
                target_summary: d.target_summary,
                status: d.status,
                attempts: d.attempts,
                http_status: d.http_status,
                error_message: d.error_message,
                relative_time: format_relative_time(ts, now),
            }
        })
        .collect();

    let notes: Vec<SubmissionNoteRowDto> = detail
        .notes
        .into_iter()
        .map(|n| SubmissionNoteRowDto {
            id: n.id,
            author_initials: author_initials(&n.author_name),
            author_name: n.author_name,
            body: n.body,
            created_at: n.created_at.to_rfc3339(),
            relative_time: format_relative_time(n.created_at, now),
        })
        .collect();

    let site_name = graph
        .config
        .sites
        .iter()
        .find(|s| s.handle == detail.submission.site)
        .map(|s| s.name.clone())
        .unwrap_or_else(|| detail.submission.site.clone());
    let entry_title = detail
        .submission
        .entry_id
        .as_deref()
        .and_then(|eid| graph.entries_by_id.get(eid))
        .map(|e| entry_display_title(e));

    let resp = SubmissionDetailResponseDto {
        submission_id: detail.submission.submission_id,
        form_handle: handle,
        status: detail.submission.status,
        spam_reason_labels: detail
            .submission
            .spam_reasons
            .iter()
            .map(|r| r.pill_label())
            .collect(),
        answers,
        attachments,
        context: json!({
            "site": site_name,
            "siteHandle": detail.submission.site,
            "originUri": detail.submission.origin_uri,
            "entryId": detail.submission.entry_id,
            "entryTitle": entry_title,
            "ipDisplay": detail.submission.ip_hash_or_addr,
            "userAgent": detail.user_agent,
            "submittedAt": detail.submission.created_at.to_rfc3339(),
            "submittedLabel": detail.submission.created_at.format("%b %e, %Y %H:%M").to_string(),
        }),
        deliveries,
        notes,
        prev_submission_id: detail.prev_submission_id,
        next_submission_id: detail.next_submission_id,
    };

    Ok(json_no_store(StatusCode::OK, resp))
}

/// `PUT /cp/forms/{handle}/submissions/{id}/status` — Update submission status.
pub async fn update_status(
    Authenticated(user): Authenticated<User>,
    Params((handle, submission_id)): Params<(String, String)>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.manage",
            Some(&handle),
            "Submissions",
            "manage submissions",
            Some("forms"),
        )
        .await);
    }

    let payload: UpdateStatusPayload = read_json_payload(&mut request).await?;

    let updated = match FormSubmissionService::update_status(&handle, &submission_id, &payload.status)
        .await
    {
        Ok(row) => row,
        Err(FormSubmissionError::NotFound { .. }) => {
            return Ok(not_found_response(&request, "Submission not found."));
        }
        Err(FormSubmissionError::InvalidStatus { status }) => {
            return Err(to_invalid_input(
                &[FieldError::new("status", format!("Invalid status '{status}'."))],
                None,
            )
            .into());
        }
        Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
    };

    record_cp_audit(
        &user,
        "form.submission.status",
        Some(format!("forms/{handle}/submissions/{submission_id}")),
        Some(format!("Changed submission status to '{}'", updated.status)),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle).await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "submissionId": updated.submission_id,
            "status": updated.status,
        }),
    ))
}

/// `POST /cp/forms/{handle}/submissions/bulk` — Bulk status updates or permanent deletion.
pub async fn bulk(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    let payload: BulkSubmissionsPayload = read_json_payload(&mut request).await?;

    if payload.ids.is_empty() {
        return Err(to_invalid_input(
            &[FieldError::new("ids", "Select at least one submission.")],
            None,
        )
        .into());
    }

    let action = payload.action.trim().to_ascii_lowercase();
    if action == "delete" {
        if !user_can_delete_submissions(&user, &roles, &handle) {
            return Ok(forbidden_response(
                &user,
                &request,
                &state.config.brand.cp_prefix,
                "submissions.delete",
                Some(&handle),
                "Submissions",
                "delete submissions",
                Some("forms"),
            )
            .await);
        }
        let deleted =
            FormSubmissionService::bulk_delete(state.root_dir.as_ref(), &handle, &payload.ids)
                .await
                .map_err(|e| std::io::Error::other(e.to_string()))?;

        record_cp_audit(
            &user,
            "form.submission.bulk_delete",
            Some(format!("forms/{handle}/submissions")),
            Some(format!("Deleted {deleted} submission(s)")),
            None,
            None,
        )
        .await;
        broadcast_inbox_change(&handle).await;

        return Ok(json_no_store(
            StatusCode::OK,
            json!({ "ok": true, "affected": deleted }),
        ));
    }

    if !user_can_manage_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.manage",
            Some(&handle),
            "Submissions",
            "manage submissions",
            Some("forms"),
        )
        .await);
    }

    let target_status = match action.as_str() {
        "mark_read" | "read" => "read",
        "mark_unread" | "unread" => "unread",
        "replied" => "replied",
        "archive" | "archived" => "archived",
        "mark_spam" | "spam" => "spam",
        other => {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "action",
                    format!("Unsupported bulk action '{other}'."),
                )],
                None,
            )
            .into());
        }
    };

    let updated =
        FormSubmissionService::bulk_update_status(&handle, &payload.ids, target_status)
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submission.bulk_status",
        Some(format!("forms/{handle}/submissions")),
        Some(format!("Marked {updated} submission(s) as '{target_status}'")),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle).await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({ "ok": true, "affected": updated }),
    ))
}

/// `POST /cp/forms/{handle}/submissions/{id}/rescue` — Rescue quarantined spam (`Not spam`)
/// and retroactively dispatch Connect notifications idempotently (`F10`).
pub async fn rescue(
    Authenticated(user): Authenticated<User>,
    Params((handle, submission_id)): Params<(String, String)>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.manage",
            Some(&handle),
            "Submissions",
            "manage submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let payload: RescueSpamPayload = read_json_payload(&mut request)
        .await
        .unwrap_or_default();

    let (rescued, report) = FormConnectService::rescue_spam_and_dispatch(
        &form,
        &submission_id,
        payload.dispatch_notifications,
    )
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submission.rescue",
        Some(format!("forms/{handle}/submissions/{submission_id}")),
        Some(format!(
            "Rescued spam submission and queued {} Connect delivery(s)",
            report.delivery_ids.len()
        )),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle).await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "submissionId": rescued.submission_id,
            "status": rescued.status,
            "dispatchedDeliveries": report.delivery_ids.len(),
        }),
    ))
}

/// `DELETE /cp/forms/{handle}/submissions/spam` — Empty all quarantined spam submissions (`F10`).
pub async fn empty_spam(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_delete_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.delete",
            Some(&handle),
            "Submissions",
            "delete submissions",
            Some("forms"),
        )
        .await);
    }

    let deleted = FormSubmissionService::empty_spam(state.root_dir.as_ref(), &handle)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submission.empty_spam",
        Some(format!("forms/{handle}/submissions/spam")),
        Some(format!("Emptied {deleted} spam submission(s)")),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle).await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({ "ok": true, "deleted": deleted }),
    ))
}

/// `DELETE /cp/forms/{handle}/submissions/{id}` — Permanently delete one submission & its files.
pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params((handle, submission_id)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_delete_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.delete",
            Some(&handle),
            "Submissions",
            "delete submissions",
            Some("forms"),
        )
        .await);
    }

    let deleted = FormSubmissionService::delete_submission(
        state.root_dir.as_ref(),
        &handle,
        &submission_id,
    )
    .await
    .map_err(|e| std::io::Error::other(e.to_string()))?;

    if !deleted {
        return Ok(not_found_response(&request, "Submission not found."));
    }

    record_cp_audit(
        &user,
        "form.submission.delete",
        Some(format!("forms/{handle}/submissions/{submission_id}")),
        Some("Deleted submission and private attachments".to_owned()),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle).await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({ "ok": true, "deletedId": submission_id }),
    ))
}

/// `POST /cp/forms/{handle}/submissions/{id}/notes` — Append an internal editorial note (`F11`).
pub async fn add_note(
    Authenticated(user): Authenticated<User>,
    Params((handle, submission_id)): Params<(String, String)>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.manage",
            Some(&handle),
            "Submissions",
            "manage submissions",
            Some("forms"),
        )
        .await);
    }

    let payload: AddNotePayload = read_json_payload(&mut request).await?;
    let trimmed = payload.body.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_NOTE_CHARS {
        return Err(to_invalid_input(
            &[FieldError::new(
                "body",
                format!("Note must be between 1 and {MAX_NOTE_CHARS} characters."),
            )],
            None,
        )
        .into());
    }

    let note = match FormSubmissionService::add_note(
        &handle,
        &submission_id,
        Some(user.id),
        &user.name,
        trimmed,
    )
    .await
    {
        Ok(n) => n,
        Err(FormSubmissionError::NotFound { .. }) => {
            return Ok(not_found_response(&request, "Submission not found."));
        }
        Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
    };

    record_cp_audit(
        &user,
        "form.submission.note",
        Some(format!("forms/{handle}/submissions/{submission_id}")),
        Some("Added internal editorial note".to_owned()),
        None,
        None,
    )
    .await;

    let now = Utc::now();
    let created_dt = jiff_to_chrono(note.created_at).unwrap_or(now);
    Ok(json_no_store(
        StatusCode::CREATED,
        json!({
            "ok": true,
            "note": SubmissionNoteRowDto {
                id: note.id,
                author_initials: author_initials(&note.author_name),
                author_name: note.author_name,
                body: note.body,
                created_at: created_dt.to_rfc3339(),
                relative_time: format_relative_time(created_dt, now),
            },
        }),
    ))
}

/// `POST /cp/forms/{handle}/deliveries/{delivery_id}/retry` — Retry a Connect delivery (`F11`).
pub async fn retry_delivery(
    Authenticated(user): Authenticated<User>,
    Params((handle, delivery_id)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.manage",
            Some(&handle),
            "Submissions",
            "retry deliveries",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let retried = match FormConnectService::retry_delivery(&form, &delivery_id).await {
        Ok(d) => d,
        Err(err) => {
            return Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "error": "retry_failed", "message": err.to_string() }),
            ));
        }
    };

    record_cp_audit(
        &user,
        "form.delivery.retry",
        Some(format!("forms/{handle}/deliveries/{delivery_id}")),
        Some(format!(
            "Retried {} delivery '{}'",
            retried.channel, retried.rule_name
        )),
        None,
        None,
    )
    .await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "deliveryId": retried.delivery_id,
            "status": retried.status,
        }),
    ))
}

/// `GET /cp/forms/{handle}/submissions/{id}/files/{file_id}` — Authenticated private download (`F11`).
///
/// Enforces `submissions.view`, verifies `file.form_handle == handle && file.submission_id == Some(sub.id)`
/// (IDOR guard), reads via `SafePath`, and sets `Content-Disposition: attachment`, `nosniff`,
/// `Cache-Control: private, no-store`, and `Content-Security-Policy: default-src 'none'; sandbox`.
pub async fn download_file(
    Authenticated(user): Authenticated<User>,
    Params((handle, submission_id, file_id)): Params<(String, String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.view",
            Some(&handle),
            "Submissions",
            "download attachments",
            Some("forms"),
        )
        .await);
    }

    let Some(sub) = FormSubmission::query()
        .filter(
            FormSubmission::form_handle.eq(handle.as_str())
                & FormSubmission::submission_id.eq(submission_id.as_str()),
        )
        .first()
        .await?
    else {
        return Ok(not_found_response(&request, "Submission not found."));
    };

    let Some(file) = FormSubmissionFile::query()
        .filter(
            FormSubmissionFile::file_id.eq(file_id.as_str())
                & FormSubmissionFile::form_handle.eq(handle.as_str())
                & FormSubmissionFile::submission_id.eq(sub.id),
        )
        .first()
        .await?
    else {
        return Ok(not_found_response(&request, "Attachment not found."));
    };

    if file.deleted_at.is_some() {
        return Ok(not_found_response(
            &request,
            "Attachment has expired and been removed.",
        ));
    }

    let uploads = FormUploadService::new(state.root_dir.as_ref());
    let max_read = state
        .config
        .media
        .max_upload_bytes
        .max(25 * 1024 * 1024);
    let bytes = match uploads.read_upload_bytes(&file, max_read).await {
        Ok(b) => b,
        Err(_) => {
            return Ok(not_found_response(
                &request,
                "Attachment file is no longer available on disk.",
            ));
        }
    };

    let safe_name = sanitize_download_filename(&file.original_name);
    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&file.mime_type) {
        headers.insert(CONTENT_TYPE, ct);
    } else {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    }
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{safe_name}\"")) {
        headers.insert(CONTENT_DISPOSITION, cd);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    Ok(resp)
}

/// `GET /cp/forms/{handle}/submissions/export.csv` — Formula-injection-safe CSV export (`F9`).
pub async fn export_csv(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_export_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.export",
            Some(&handle),
            "Submissions",
            "export submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let params = query_params_from_export_request(&handle, &request);
    let blueprint = graph.blueprint_for_form(&form).map(|b| &**b);
    let csv = FormSubmissionService::export_csv(&form, blueprint, &graph, params)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submissions.export",
        Some(format!("forms/{handle}/submissions/export.csv")),
        Some("Exported form submissions as CSV".to_owned()),
        None,
        None,
    )
    .await;

    let mut resp = (StatusCode::OK, csv).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(cd) =
        HeaderValue::from_str(&format!("attachment; filename=\"{handle}-submissions.csv\""))
    {
        headers.insert(CONTENT_DISPOSITION, cd);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

/// `GET /cp/forms/{handle}/submissions/export.json` — JSON export (`F9`).
pub async fn export_json(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_export_submissions(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "submissions.export",
            Some(&handle),
            "Submissions",
            "export submissions",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let q = parse_query_map(&request);
    let redact_pii = q
        .get("redact_pii")
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"));
    let params = query_params_from_export_request(&handle, &request);
    let json_str = FormSubmissionService::export_json(&form, params, redact_pii)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submissions.export",
        Some(format!("forms/{handle}/submissions/export.json")),
        Some("Exported form submissions as JSON".to_owned()),
        None,
        None,
    )
    .await;

    let mut resp = (StatusCode::OK, json_str).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    if let Ok(cd) =
        HeaderValue::from_str(&format!("attachment; filename=\"{handle}-submissions.json\""))
    {
        headers.insert(CONTENT_DISPOSITION, cd);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    Ok(resp)
}

fn query_params_from_export_request(handle: &str, request: &Request) -> SubmissionQueryParams {
    let q = parse_query_map(request);
    let now = Utc::now();
    let status = match q.get("tab").map(String::as_str).unwrap_or("all") {
        "unread" => Some("unread".to_owned()),
        "spam" => Some("spam".to_owned()),
        "archived" => Some("archived".to_owned()),
        _ => Some("inbox".to_owned()),
    };
    let (_, from_dt) = parse_date_range(q.get("range").map(String::as_str), now);
    let ids = q
        .get("ids")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    SubmissionQueryParams {
        form_handle: handle.to_owned(),
        status,
        entry_id: q
            .get("entry_id")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        search: q
            .get("q")
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        from: from_dt,
        to: None,
        page: 1,
        per_page: 100_000,
        ids,
    }
}
