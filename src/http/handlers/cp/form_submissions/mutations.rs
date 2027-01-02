//! Submission triage, bulk mutation, spam rescue, notes & delivery retry handlers (`T11.8`).

use std::collections::HashSet;
use std::io;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use laravel::routing::Params;
use serde::Deserialize;
use serde_json::json;

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::compat::workflow::jiff_to_chrono;
use crate::http::handlers::cp::entries::{
    forbidden_response, format_relative_time, json_no_store, load_user_roles, not_found_response,
    read_json_payload, record_cp_audit,
};
use crate::http::handlers::cp::form_submissions::{
    SubmissionNoteRowDto, author_initials, broadcast_inbox_change,
};
use crate::http::handlers::cp::forms::{
    read_optional_json_payload, user_can_delete_submissions, user_can_manage_submissions,
};
use crate::models::User;
use crate::services::form_connect::{FormConnectError, FormConnectService};
use crate::services::form_submissions::{FormSubmissionError, FormSubmissionService};
use crate::state::AppState;

const MAX_NOTE_CHARS: usize = 4_000;
const MAX_BULK_SUBMISSION_IDS: usize = 200;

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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RescueSpamPayload {
    #[serde(default = "default_true")]
    dispatch_notifications: bool,
}

impl Default for RescueSpamPayload {
    fn default() -> Self {
        Self {
            dispatch_notifications: true,
        }
    }
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddNotePayload {
    body: String,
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

    let updated =
        match FormSubmissionService::update_status(&handle, &submission_id, &payload.status).await {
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
            Err(err) => return Err(io::Error::other(err.to_string()).into()),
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
    broadcast_inbox_change(&handle, &updated.submission_id, &updated.status).await;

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
///
/// Enforces deduplication and a hard cap of [`MAX_BULK_SUBMISSION_IDS`] (200) IDs per call.
pub async fn bulk(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    let payload: BulkSubmissionsPayload = read_json_payload(&mut request).await?;

    let mut seen = HashSet::with_capacity(payload.ids.len().min(MAX_BULK_SUBMISSION_IDS + 1));
    let mut clean_ids = Vec::with_capacity(payload.ids.len().min(MAX_BULK_SUBMISSION_IDS + 1));
    for raw_id in payload.ids {
        let trimmed = raw_id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            clean_ids.push(trimmed.to_owned());
            if clean_ids.len() > MAX_BULK_SUBMISSION_IDS {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "ids",
                        format!(
                            "Bulk actions support at most {MAX_BULK_SUBMISSION_IDS} submissions per request."
                        ),
                    )],
                    None,
                )
                .into());
            }
        }
    }

    if clean_ids.is_empty() {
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
        let deleted = FormSubmissionService::bulk_delete(
            state.form_uploads.as_ref(),
            &handle,
            &clean_ids,
        )
                .await
                .map_err(|e| io::Error::other(e.to_string()))?;

        record_cp_audit(
            &user,
            "form.submission.bulk_delete",
            Some(format!("forms/{handle}/submissions")),
            Some(format!("Deleted {deleted} submission(s)")),
            None,
            None,
        )
        .await;
        broadcast_inbox_change(&handle, "bulk", "deleted").await;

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

    let updated = FormSubmissionService::bulk_update_status(&handle, &clean_ids, target_status)
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submission.bulk_status",
        Some(format!("forms/{handle}/submissions")),
        Some(format!("Marked {updated} submission(s) as '{target_status}'")),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle, "bulk", target_status).await;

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

    // Default to `dispatch_notifications: true` ONLY on an empty body; reject malformed JSON with 422.
    let payload: RescueSpamPayload = read_optional_json_payload(&mut request).await?;

    let (rescued, report) = match FormConnectService::rescue_spam_and_dispatch(
        &form,
        &submission_id,
        payload.dispatch_notifications,
    )
    .await
    {
        Ok(res) => res,
        Err(FormConnectError::NotFound(_)) => {
            return Ok(not_found_response(&request, "Submission not found."));
        }
        Err(FormConnectError::Conflict(msg)) => {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({ "error": "conflict", "message": msg }),
            ));
        }
        Err(
            err @ (FormConnectError::HeaderInjection { .. }
            | FormConnectError::NoRecipients { .. }
            | FormConnectError::MissingSecretEnv(_)
            | FormConnectError::Template(_)
            | FormConnectError::TargetRejected(_)),
        ) => {
            return Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "error": "rescue_failed", "message": err.to_string() }),
            ));
        }
        Err(err) => {
            tracing::error!(error = %err, form = %handle, submission_id = %submission_id, "rescue_spam_and_dispatch failed");
            return Err(io::Error::other("Failed to rescue submission.").into());
        }
    };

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
    broadcast_inbox_change(&handle, &rescued.submission_id, &rescued.status).await;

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

    let deleted = FormSubmissionService::empty_spam(state.form_uploads.as_ref(), &handle)
        .await
        .map_err(|e| io::Error::other(e.to_string()))?;

    record_cp_audit(
        &user,
        "form.submission.empty_spam",
        Some(format!("forms/{handle}/submissions/spam")),
        Some(format!("Emptied {deleted} spam submission(s)")),
        None,
        None,
    )
    .await;
    broadcast_inbox_change(&handle, "spam", "spam").await;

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
        state.form_uploads.as_ref(),
        &handle,
        &submission_id,
    )
            .await
            .map_err(|e| io::Error::other(e.to_string()))?;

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
    broadcast_inbox_change(&handle, &submission_id, "deleted").await;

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
        Err(err) => return Err(io::Error::other(err.to_string()).into()),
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

/// `POST /cp/forms/{handle}/deliveries/{delivery_id}/retry` — Retry a failed Connect delivery (`F11`).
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
        Err(FormConnectError::NotFound(_)) => {
            return Ok(not_found_response(&request, "Delivery not found."));
        }
        Err(FormConnectError::Conflict(msg)) => {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({ "error": "conflict", "message": msg }),
            ));
        }
        Err(
            err @ (FormConnectError::HeaderInjection { .. }
            | FormConnectError::NoRecipients { .. }
            | FormConnectError::MissingSecretEnv(_)
            | FormConnectError::Template(_)
            | FormConnectError::TargetRejected(_)),
        ) => {
            return Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({ "error": "retry_failed", "message": err.to_string() }),
            ));
        }
        Err(err) => {
            tracing::error!(error = %err, form = %handle, delivery_id = %delivery_id, "retry_delivery failed");
            return Err(io::Error::other("Failed to retry delivery.").into());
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
