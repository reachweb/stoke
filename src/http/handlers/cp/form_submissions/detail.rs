//! Submission Detail handler (`GET /cp/forms/{handle}/submissions/{id}`, `F11`).

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use laravel::routing::Params;
use serde_json::{Map, Value, json};
use stoke_core::schema::{Blueprint, FieldType};
use stoke_core::store::ContentGraph;

use crate::http::handlers::cp::entries::{
    entry_display_title, forbidden_response, format_relative_time, json_no_store, load_user_roles,
    not_found_response,
};
use crate::http::handlers::cp::form_submissions::{
    SubmissionAnswerDto, SubmissionAttachmentCardDto, SubmissionDeliveryRowDto,
    SubmissionDetailResponseDto, SubmissionNoteRowDto, author_initials, format_bytes_label,
    format_json_cell, mime_kind_label,
};
use crate::http::handlers::cp::forms::{user_can_manage_submissions, user_can_view_submissions};
use crate::models::User;
use crate::services::form_submissions::FormSubmissionService;
use crate::state::AppState;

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
                    format!(
                        "Accepted · {}",
                        submitted_at.format("%b %e, %H:%M").to_string().trim()
                    )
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
                can_retry: can_manage && d.status == "failed",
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
