//! Shared HTTP helpers for Control Panel AI action and AI Studio JSON endpoints.

use laravel::http::header::{CACHE_CONTROL, RETRY_AFTER, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{Json, Request, Response, StatusCode};
use laravel::rate_limit::TooManyAttempts;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::compat::ai::check_ai_user_rate_limit;
use crate::http::errors::cp_json_error;

/// Shared per-user rate-limit bucket for bulk AI workflow dispatches and retries (`entry_seo_bulk`,
/// `entry_translate_bulk`, `asset_alt_text_bulk`, and bulk workflow retries in `retry_run`).
pub(crate) const AI_BULK_RATE_LIMIT_ACTION: &str = "ai.bulk";

/// Scales workspace `ai.rate_limit_rpm` down strictly by the 50-item bulk batch ceiling so
/// bulk dispatches cannot amplify the configured per-user RPM budget.
#[must_use]
pub(crate) fn bulk_ai_rate_limit_rpm(base_rpm: u32) -> u32 {
    (base_rpm / 50).max(1)
}

/// Builds a private, non-cacheable JSON response with `nosniff` protection for CP AI endpoints.
pub(crate) fn ai_json_response(status: StatusCode, payload: Value) -> Response {
    Response::new((status, Json(payload)))
        .with_header(CACHE_CONTROL, "private, no-store")
        .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
}

/// Enforces the shared-store per-user AI RPM rate limit, mapping exhaustion to `429 Too Many
/// Requests` with `Retry-After` and failing closed (`500`) on backing store errors.
pub(crate) async fn enforce_ai_rate_limit(
    user_id: i64,
    action: &str,
    rpm: u32,
) -> Result<(), Response> {
    match check_ai_user_rate_limit(user_id, action, rpm).await {
        Ok(_) => Ok(()),
        Err(err) => {
            if let Some(too_many) = err.downcast_ref::<TooManyAttempts>() {
                let retry_after_secs = too_many.retry_after().as_secs().max(1);
                let resp = cp_json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_requests",
                    format!(
                        "AI rate limit exceeded for '{action}'. Retry after {retry_after_secs}s."
                    ),
                )
                .with_header(RETRY_AFTER, retry_after_secs.to_string());
                Err(resp)
            } else {
                tracing::error!(
                    target: "stoke::ai::rate_limit",
                    user_id,
                    action,
                    error = %err,
                    "AI rate-limit store error"
                );
                Err(cp_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "rate_limit_error",
                    "Unable to verify AI rate limits.",
                ))
            }
        }
    }
}

async fn load_request_body_or_error(request: &mut Request) -> Result<(), Response> {
    if let Err(err) = request.load_input().await {
        let status = err.status();
        let (code, message) = if status == StatusCode::PAYLOAD_TOO_LARGE {
            (
                "payload_too_large",
                "Request body exceeds the maximum allowed size.",
            )
        } else {
            ("invalid_payload", "Failed to read request body.")
        };
        return Err(cp_json_error(status, code, message));
    }
    Ok(())
}

/// Deserializes an optional JSON request body, returning `T::default()` for empty/whitespace bodies.
pub(crate) async fn read_optional_json<T: DeserializeOwned + Default>(
    request: &mut Request,
) -> Result<T, Response> {
    load_request_body_or_error(request).await?;
    let Some(bytes) = request.content() else {
        return Ok(T::default());
    };
    if bytes.is_empty() || bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(bytes).map_err(|err| {
        cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_payload",
            format!("Invalid JSON payload: {err}"),
        )
    })
}

/// Deserializes a required JSON request body, rejecting empty or malformed payloads with `422`.
pub(crate) async fn read_required_json<T: DeserializeOwned>(
    request: &mut Request,
) -> Result<T, Response> {
    load_request_body_or_error(request).await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if bytes.is_empty() {
        return Err(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_payload",
            "Request body must be a JSON object.",
        ));
    }
    serde_json::from_slice(bytes).map_err(|err| {
        cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_payload",
            format!("Invalid JSON payload: {err}"),
        )
    })
}
