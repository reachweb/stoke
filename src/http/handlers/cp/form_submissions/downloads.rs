//! Authenticated private form attachment download handler (`F11`).
//!
//! Enforces `submissions.view`, IDOR ownership check, `SafePath`, safe `Content-Type` allowlist,
//! unconditional RFC 6266 + RFC 5987 `Content-Disposition: attachment`, `nosniff`, `no-store`,
//! and `Content-Security-Policy: default-src 'none'; sandbox`.

use std::fmt::Write as _;

use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderValue,
    X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;

use crate::http::handlers::cp::entries::{
    forbidden_response, json_no_store, load_user_roles, not_found_response,
};
use crate::http::handlers::cp::forms::user_can_view_submissions;
use crate::models::{FormSubmission, FormSubmissionFile, User};
use crate::services::form_uploads::{FormUploadError, HARD_MAX_FORM_UPLOAD_BYTES};
use crate::state::AppState;

/// Returns a safe static `Content-Type` from a strict non-executable allowlist; any active or
/// unrecognized MIME type (e.g. `text/html`, `image/svg+xml`, `application/javascript`) is forced
/// to `application/octet-stream`.
fn safe_download_content_type(raw_mime: &str) -> HeaderValue {
    let base = raw_mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "application/pdf" => HeaderValue::from_static("application/pdf"),
        "image/png" => HeaderValue::from_static("image/png"),
        "image/jpeg" => HeaderValue::from_static("image/jpeg"),
        "image/webp" => HeaderValue::from_static("image/webp"),
        "image/gif" => HeaderValue::from_static("image/gif"),
        "text/plain" => HeaderValue::from_static("text/plain; charset=utf-8"),
        "text/csv" => HeaderValue::from_static("text/csv; charset=utf-8"),
        "application/json" => HeaderValue::from_static("application/json"),
        "application/zip" => HeaderValue::from_static("application/zip"),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            HeaderValue::from_static(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            )
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => {
            HeaderValue::from_static(
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            )
        }
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            HeaderValue::from_static(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            )
        }
        _ => HeaderValue::from_static("application/octet-stream"),
    }
}

/// Builds an unconditional RFC 6266 + RFC 5987 `Content-Disposition: attachment` header value.
///
/// Always emits an ASCII-safe `filename="..."` fallback alongside `filename*=UTF-8''...` so
/// non-ASCII UTF-8 filenames (e.g. `résumé.pdf`, `履歴書.pdf`) NEVER fail `HeaderValue::from_str`
/// and drop the `attachment` disposition!
pub(crate) fn build_attachment_content_disposition(raw_name: &str) -> HeaderValue {
    let utf8_clean: String = raw_name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\\' | '/' | ';'))
        .take(180)
        .collect();
    let effective_utf8 = if utf8_clean.trim().is_empty() || utf8_clean.trim().starts_with('.') {
        "attachment.bin"
    } else {
        utf8_clean.trim()
    };

    let ascii_fallback: String = effective_utf8
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    let ascii_trimmed = ascii_fallback.trim().trim_matches('.');
    let safe_ascii = if ascii_trimmed.is_empty()
        || ascii_trimmed.chars().all(|c| c == '_' || c == ' ')
    {
        "attachment.bin"
    } else {
        ascii_trimmed
    };

    let mut encoded = String::with_capacity(effective_utf8.len() * 2);
    for byte in effective_utf8.as_bytes() {
        let is_attr_char = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'!' | b'#'
                    | b'$'
                    | b'&'
                    | b'+'
                    | b'-'
                    | b'.'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'|'
                    | b'~'
            );
        if is_attr_char {
            encoded.push(*byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }

    let header = format!("attachment; filename=\"{safe_ascii}\"; filename*=UTF-8''{encoded}");
    HeaderValue::from_str(&header)
        .unwrap_or_else(|_| HeaderValue::from_static("attachment; filename=\"attachment.bin\""))
}

/// `GET /cp/forms/{handle}/submissions/{id}/files/{file_id}` — Authenticated private download (`F11`).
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

    let max_read = state
        .config
        .media
        .max_upload_bytes
        .max(HARD_MAX_FORM_UPLOAD_BYTES);
    let bytes = match state.form_uploads.read_upload_bytes(&file, max_read).await {
        Ok(b) => b,
        Err(FormUploadError::Io(ref err)) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(not_found_response(
                &request,
                "Attachment file is no longer available on disk.",
            ));
        }
        Err(FormUploadError::PrivateStorageUnavailable(msg)) => {
            tracing::error!(
                file_id = %file.file_id,
                error = %msg,
                "private form upload storage unavailable during attachment download"
            );
            return Ok(json_no_store(
                StatusCode::SERVICE_UNAVAILABLE,
                serde_json::json!({
                    "error": "private_upload_storage_unavailable",
                    "message": "Private form attachment storage is unavailable.",
                }),
            ));
        }
        Err(FormUploadError::FileTooLarge { max_bytes, .. }) => {
            return Ok(json_no_store(
                StatusCode::PAYLOAD_TOO_LARGE,
                serde_json::json!({
                    "error": "attachment_too_large",
                    "message": format!("Attachment exceeds maximum download ceiling ({max_bytes} bytes)."),
                }),
            ));
        }
        Err(err) => {
            tracing::error!(
                file_id = %file.file_id,
                error = %err,
                "failed reading private form upload attachment from storage"
            );
            return Ok(json_no_store(
                StatusCode::BAD_GATEWAY,
                serde_json::json!({
                    "error": "attachment_storage_error",
                    "message": "Failed to read attachment from private storage.",
                }),
            ));
        }
    };

    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(CONTENT_TYPE, safe_download_content_type(&file.mime_type));
    headers.insert(
        CONTENT_DISPOSITION,
        build_attachment_content_disposition(&file.original_name),
    );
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
