//! Unified JSON API error contract, `Response::error()` + `errors::public_message()` middleware,
//! and structured `5xx` backtrace frame reporter (`R7.1` Wave 3).
//!
//! Guarantees that `/mcp`, `/api/v1/content/*`, and Control Panel JSON endpoints:
//! 1. Construct responses exclusively through `laravel::http::Response` + `Json` +
//!    `Response::with_body(...)` (never hand-crafted raw `axum::http::Response::builder` frames).
//! 2. Sanitize server-side (`5xx`) failures through [`laravel::errors::public_message`] so raw
//!    internal filesystem paths, Git stderr, SQL errors, or `err.to_string()` strings never leak
//!    to HTTP clients when `APP_DEBUG=false`.
//! 3. Preserve non-body protocol headers (`Retry-After`, `WWW-Authenticate`, `Allow`,
//!    `X-RateLimit-*`, `X-CSRF-Error`) when reformatting error responses via [`Response::with_body`].

use laravel::errors::{self, Frame};
use laravel::http::header::{
    CACHE_CONTROL, HeaderValue, WWW_AUTHENTICATE, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::middleware::TokenMismatch;
use laravel::http::{Json, Middleware, Next, Request, Response, StatusCode};
use laravel::rate_limit::TooManyAttempts;
use laravel::validation::InvalidInput;
use serde_json::{Map, Value, json};

/// Target JSON error envelope shape for [`JsonErrorEnvelope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiErrorFormat {
    /// Standard Stoke REST / Content API / CP JSON envelope:
    /// `{ "error": "<snake_case_code>", "message": "<safe message>" }`.
    Api,
    /// Streamable HTTP MCP transport envelope (`R3.1` §4):
    /// `{ "error": { "code": "<UPPER_SNAKE_CODE>", "message": "<safe message>" } }`.
    Mcp,
}

/// Marker extension attached to responses already formatted by [`format_handled_error`] so
/// layered error handlers (`errors.respond` + [`JsonErrorEnvelope`]) never serialize an error
/// envelope twice.
#[derive(Debug, Clone, Copy)]
struct EnvelopeFormatted;

/// Scope controlling when [`JsonErrorEnvelope`] rewrites rendered [`Response::error`] responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EnvelopeScope {
    /// Always rewrites handled errors on `/mcp` into the MCP JSON envelope.
    Mcp,
    /// Rewrites handled errors on `/api/*` (except `422 InvalidInput`) into the API JSON envelope.
    Api,
    /// Rewrites handled errors on non-Inertia CP JSON requests (except `422 InvalidInput` and
    /// `503 DATABASE_NOT_MIGRATED`) into the API JSON envelope with `private, no-store`.
    CpJson,
}

/// Middleware that intercepts handled framework/handler errors via [`Response::error()`],
/// computes a client-safe message via [`laravel::errors::public_message`], and rewrites the
/// response body via [`Response::with_body`] while preserving status and non-body headers.
#[derive(Debug, Clone, Copy)]
pub struct JsonErrorEnvelope {
    scope: EnvelopeScope,
}

impl JsonErrorEnvelope {
    /// Envelope middleware for the Streamable HTTP `/mcp` route group.
    #[must_use]
    pub const fn mcp() -> Self {
        Self {
            scope: EnvelopeScope::Mcp,
        }
    }

    /// Envelope middleware for stateless `/api/*` routes.
    #[must_use]
    pub const fn api() -> Self {
        Self {
            scope: EnvelopeScope::Api,
        }
    }

    /// Envelope middleware for non-Inertia Control Panel JSON API requests.
    #[must_use]
    pub const fn cp() -> Self {
        Self {
            scope: EnvelopeScope::CpJson,
        }
    }
}

impl Middleware for JsonErrorEnvelope {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let is_inertia = request.header("x-inertia").is_some();
        let expects_json = request.wants_json() || request.expects_json();

        let response = next.run(request).await;
        if response.extensions().get::<EnvelopeFormatted>().is_some() {
            return Ok(response);
        }
        let Some(error) = response.error().cloned() else {
            return Ok(response);
        };

        match self.scope {
            EnvelopeScope::Mcp => Ok(format_handled_error(
                response,
                &error,
                ApiErrorFormat::Mcp,
                false,
            )),
            EnvelopeScope::Api => {
                if error.is::<InvalidInput>() {
                    return Ok(response);
                }
                Ok(format_handled_error(
                    response,
                    &error,
                    ApiErrorFormat::Api,
                    false,
                ))
            }
            EnvelopeScope::CpJson => {
                if is_inertia
                    || !expects_json
                    || error.is::<InvalidInput>()
                    || crate::app::is_missing_operational_table_error(&error)
                {
                    return Ok(response);
                }
                Ok(format_handled_error(
                    response,
                    &error,
                    ApiErrorFormat::Api,
                    true,
                ))
            }
        }
    }
}

/// Rewrites an error-handler-rendered [`Response`] into the requested JSON envelope using
/// [`errors::public_message`] and [`Response::with_body`], preserving all non-body headers
/// (`Retry-After`, `WWW-Authenticate`, `Allow`, `X-CSRF-Error`, `X-RateLimit-*`).
pub fn format_handled_error(
    response: Response,
    error: &laravel::Error,
    format: ApiErrorFormat,
    private_cache: bool,
) -> Response {
    if response.extensions().get::<EnvelopeFormatted>().is_some() {
        return response;
    }

    let status = response.status();
    let message = errors::public_message(error);
    let payload = match format {
        ApiErrorFormat::Api => json!({
            "error": api_error_code_for(status, error),
            "message": message,
        }),
        ApiErrorFormat::Mcp => json!({
            "error": {
                "code": mcp_error_code_for(status, error),
                "message": message,
            }
        }),
    };

    let mut rewritten = response.with_body(Json(payload));
    rewritten.extensions_mut().insert(EnvelopeFormatted);
    let cache_value = if private_cache {
        HeaderValue::from_static("private, no-store")
    } else {
        HeaderValue::from_static("no-store")
    };
    rewritten.headers_mut().insert(CACHE_CONTROL, cache_value);
    rewritten
        .headers_mut()
        .entry(X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    rewritten
}

/// Builds a standardized JSON error response for `/api/v1/content/*` and stateless API endpoints.
pub fn api_error_response(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
) -> Response {
    Response::new((
        status,
        Json(json!({
            "error": code,
            "message": message.into(),
        })),
    ))
    .with_header(CACHE_CONTROL, "no-store")
    .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
}

/// Builds a standardized private, non-cacheable JSON error response for Control Panel endpoints.
pub fn cp_json_error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    Response::new((
        status,
        Json(json!({
            "error": code,
            "message": message.into(),
        })),
    ))
    .with_header(CACHE_CONTROL, "private, no-store")
    .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
}

/// Builds a standardized Control Panel JSON error response enriched with extra structured fields
/// (e.g., `errors`, `ok`, `backlinks`, `latest`, `permission`).
pub fn cp_json_error_with(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    extra: Map<String, Value>,
) -> Response {
    let mut payload = extra;
    payload.insert("error".to_owned(), Value::String(code.to_owned()));
    payload.insert("message".to_owned(), Value::String(message.into()));

    Response::new((status, Json(Value::Object(payload))))
        .with_header(CACHE_CONTROL, "private, no-store")
        .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
}

/// Builds a standardized Streamable HTTP MCP JSON error response (`R3.1` §4) using
/// `laravel::http::Response` + `Json` (never raw `axum::http::Response::builder`).
pub fn mcp_json_error(
    status: StatusCode,
    code: &str,
    message: impl Into<String>,
    www_authenticate: Option<&str>,
) -> Response {
    let mut response = Response::new((
        status,
        Json(json!({
            "error": {
                "code": code,
                "message": message.into(),
            }
        })),
    ))
    .with_header(CACHE_CONTROL, "no-store")
    .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff");

    if let Some(auth_hdr) = www_authenticate {
        response = response.with_header(WWW_AUTHENTICATE, auth_hdr);
    }

    response
}

/// Reports a `5xx` failure via [`laravel::report`] (capturing backtrace frames in structured
/// server logs) and returns its client-safe [`errors::public_message`] (`"Server Error"` when
/// `APP_DEBUG=false`).
pub fn report_and_public_message<E>(err: E) -> String
where
    E: Into<laravel::Error>,
{
    let error: laravel::Error = err.into();
    let message = errors::public_message(&error);
    laravel::report(error);
    message
}

/// User-facing startup configuration error returned from [`ServiceProvider::boot`] when
/// `config/stoke.yaml` (or related startup config) cannot be loaded.
///
/// Handled cleanly by `Application::run` via `Console::error` on `stderr` without printing a
/// server stack trace in [`log_reported_server_error`].
#[derive(Debug)]
pub struct StartupConfigError(pub String);

impl std::fmt::Display for StartupConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StartupConfigError {}

/// Structured `5xx` error reporter registered with `errors.report_all(...)` alongside
/// `errors.capture_backtraces(true)` in `src/app.rs`.
///
/// - During running HTTP servers/workers (and non-CLI integration tests), resolves structured
///   [`Frame`]s lazily and logs up to 12 meaningful in-app frames via `tracing::error!` for
///   operational debugging without ever exposing stack traces to HTTP clients.
/// - During one-off CLI commands and CLI startup/boot failures, suppresses noisy server-error
///   tracing dumps by default (so the user sees only the clean CLI error) and records structured
///   diagnostics (and stack frames with `-vv`/`-vvv`) when `-v` / `--verbose` is passed.
pub fn log_reported_server_error(error: &laravel::Error) {
    let has_context = laravel::context::Context::current().is_some();
    let has_host = has_context && laravel::foundation::host().is_some();

    if crate::console::should_log_structured_server_error(has_context, has_host) {
        if error.is::<StartupConfigError>() {
            return;
        }
        let frames = error.frames();
        let selected_frames = select_diagnostic_frames(&frames);

        tracing::error!(
            target: "stoke::errors",
            error_type = error.type_name(),
            status = error.status().as_u16(),
            error = %error,
            total_frames = frames.len(),
            frames = ?selected_frames,
            "Unhandled server error"
        );
        return;
    }

    let verbosity = crate::console::cli_process_verbosity();
    if verbosity < laravel::console::Verbosity::Verbose {
        if !error.is::<StartupConfigError>()
            && verbosity >= laravel::console::Verbosity::Normal
        {
            crate::console::mark_cli_unhandled_error_reported();
        }
        return;
    }

    let include_frames = verbosity >= laravel::console::Verbosity::VeryVerbose;
    crate::console::record_cli_error_details(format_cli_verbose_error_details(
        error,
        include_frames,
    ));
}

fn is_meaningful_frame(frame: &Frame) -> bool {
    if frame.file.is_some() {
        return true;
    }
    matches!(
        frame.function.as_deref(),
        Some(func) if !func.is_empty() && func != "__mh_execute_header" && func != "<unknown>"
    )
}

pub(crate) fn select_diagnostic_frames(frames: &[Frame]) -> Vec<String> {
    let app_frames: Vec<String> = frames
        .iter()
        .filter(|frame| frame.in_app && is_meaningful_frame(frame))
        .take(12)
        .map(format_frame)
        .collect();
    if !app_frames.is_empty() {
        return app_frames;
    }
    frames
        .iter()
        .filter(|frame| is_meaningful_frame(frame))
        .take(8)
        .map(format_frame)
        .collect()
}

pub(crate) fn format_cli_verbose_error_details(
    error: &laravel::Error,
    include_frames: bool,
) -> String {
    use std::fmt::Write as _;

    let mut out = String::from("Details:\n");
    let _ = writeln!(out, "  type: {}", error.type_name());
    if let Some(location) = error.location() {
        let _ = writeln!(out, "  location: {}:{}", location.file(), location.line());
    }

    let causes: Vec<String> = error.chain().map(ToString::to_string).collect();
    if causes.len() > 1 {
        out.push_str("  causes:\n");
        for (idx, cause) in causes.iter().enumerate() {
            let _ = writeln!(out, "    {}. {cause}", idx + 1);
        }
    }

    if include_frames {
        let frames = error.frames();
        let selected = select_diagnostic_frames(&frames);
        out.push_str("  backtrace:\n");
        if selected.is_empty() {
            let _ = writeln!(
                out,
                "    (unavailable — {} raw frames in stripped binary)",
                frames.len()
            );
        } else {
            for frame in &selected {
                let _ = writeln!(out, "    at {frame}");
            }
        }
    }

    out.trim_end_matches('\n').to_owned()
}

fn format_frame(frame: &Frame) -> String {
    let func = frame.function.as_deref().unwrap_or("<unknown>");
    match (frame.file.as_deref(), frame.line) {
        (Some(file), Some(line)) => format!("{func} ({file}:{line})"),
        (Some(file), None) => format!("{func} ({file})"),
        _ => func.to_owned(),
    }
}

/// Maps a handled HTTP status + [`laravel::Error`] to a canonical snake_case API error code.
#[must_use]
pub fn api_error_code_for(status: StatusCode, error: &laravel::Error) -> &'static str {
    if error.is::<TooManyAttempts>() {
        return "too_many_requests";
    }
    if error.is::<TokenMismatch>() {
        return "csrf_token_mismatch";
    }
    if error.is::<InvalidInput>() {
        return "validation_failed";
    }
    if let Some(ai_err) = error.downcast_ref::<crate::compat::ai::AiUnavailable>() {
        return ai_err.error_code();
    }
    match status {
        StatusCode::BAD_REQUEST => "bad_request",
        StatusCode::UNAUTHORIZED => "unauthenticated",
        StatusCode::FORBIDDEN => "forbidden",
        StatusCode::NOT_FOUND => "not_found",
        StatusCode::METHOD_NOT_ALLOWED => "method_not_allowed",
        StatusCode::CONFLICT => "conflict",
        StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
        StatusCode::UNPROCESSABLE_ENTITY => "unprocessable_entity",
        StatusCode::TOO_MANY_REQUESTS => "too_many_requests",
        StatusCode::SERVICE_UNAVAILABLE => "service_unavailable",
        s if s.is_server_error() => "internal_error",
        _ => "request_error",
    }
}

/// Maps a handled HTTP status + [`laravel::Error`] to a canonical UPPER_SNAKE MCP error code.
#[must_use]
pub fn mcp_error_code_for(status: StatusCode, error: &laravel::Error) -> &'static str {
    if error.is::<TooManyAttempts>() {
        return "RATE_LIMITED";
    }
    match status {
        StatusCode::BAD_REQUEST => "BAD_REQUEST",
        StatusCode::UNAUTHORIZED => "UNAUTHENTICATED",
        StatusCode::FORBIDDEN => "FORBIDDEN",
        StatusCode::NOT_FOUND => "NOT_FOUND",
        StatusCode::METHOD_NOT_ALLOWED => "METHOD_NOT_ALLOWED",
        StatusCode::CONFLICT => "CONFLICT",
        StatusCode::PAYLOAD_TOO_LARGE => "PAYLOAD_TOO_LARGE",
        StatusCode::UNPROCESSABLE_ENTITY => "VALIDATION_FAILED",
        StatusCode::TOO_MANY_REQUESTS => "RATE_LIMITED",
        StatusCode::SERVICE_UNAVAILABLE => "SERVICE_UNAVAILABLE",
        s if s.is_server_error() => "INTERNAL_ERROR",
        _ => "REQUEST_ERROR",
    }
}

#[cfg(test)]
mod tests {
    use laravel::Application;
    use laravel::http::header::{ALLOW, RETRY_AFTER};
    use laravel::testing::prelude::*;

    use super::*;

    #[tokio::test]
    async fn format_handled_error_sanitizes_5xx_outside_debug_and_preserves_headers() {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("APP_DEBUG", "false")
            .create();

        app.scope(async || {
            let internal = laravel::Error::from(std::io::Error::other(
                "secret /var/lib/stoke/db.sqlite permission denied",
            ));
            let base = Response::new("raw error")
                .with_status(StatusCode::INTERNAL_SERVER_ERROR)
                .with_header(ALLOW, "GET, HEAD");
            let formatted = format_handled_error(base, &internal, ApiErrorFormat::Api, true);

            assert_eq!(formatted.status(), StatusCode::INTERNAL_SERVER_ERROR);
            assert_eq!(
                formatted.headers().get(ALLOW).and_then(|v| v.to_str().ok()),
                Some("GET, HEAD")
            );
            assert_eq!(
                formatted
                    .headers()
                    .get(CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("private, no-store")
            );

            let bytes = laravel::axum::body::to_bytes(formatted.into_http().into_body(), 64 * 1024)
                .await
                .expect("read body");
            let body: Value = serde_json::from_slice(&bytes).expect("valid json");
            assert_eq!(body["error"], "internal_error");
            assert_eq!(body["message"], "Server Error");
            assert!(!body.to_string().contains("/var/lib/stoke"));
            assert!(!body.to_string().contains("permission denied"));

            let mcp_base = Response::new("too many")
                .with_status(StatusCode::TOO_MANY_REQUESTS)
                .with_header(RETRY_AFTER, "42");
            let rate_err = laravel::abort_with(429, "Rate limit exceeded.");
            let mcp_formatted =
                format_handled_error(mcp_base, &rate_err, ApiErrorFormat::Mcp, false);
            assert_eq!(mcp_formatted.status(), StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(
                mcp_formatted
                    .headers()
                    .get(RETRY_AFTER)
                    .and_then(|v| v.to_str().ok()),
                Some("42")
            );
            let mcp_bytes =
                laravel::axum::body::to_bytes(mcp_formatted.into_http().into_body(), 64 * 1024)
                    .await
                    .expect("read mcp body");
            let mcp_body: Value = serde_json::from_slice(&mcp_bytes).expect("valid mcp json");
            assert_eq!(mcp_body["error"]["code"], "RATE_LIMITED");
            assert_eq!(mcp_body["error"]["message"], "Rate limit exceeded.");
        })
        .await;
    }

    #[tokio::test]
    async fn json_error_envelope_middleware_intercepts_response_error_end_to_end() {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("APP_DEBUG", "false")
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route
                        .get("/test-mcp-fail", async || -> laravel::Result<&'static str> {
                            Err(std::io::Error::other("internal /etc/secret failure").into())
                        })
                        .middleware(JsonErrorEnvelope::mcp());
                });
                routing.api(|route| {
                    route
                        .get("/test-api-fail", async || -> laravel::Result<&'static str> {
                            Err(std::io::Error::other("raw postgres dsn leak").into())
                        })
                        .middleware(JsonErrorEnvelope::api());
                });
            })
            .create();

        let mcp_resp = app.get("/test-mcp-fail").await;
        mcp_resp.assert_status(500);
        let mcp_json: Value = mcp_resp.json();
        assert_eq!(mcp_json["error"]["code"], "INTERNAL_ERROR");
        assert_eq!(mcp_json["error"]["message"], "Server Error");
        assert!(!mcp_resp.text().contains("/etc/secret"));

        let api_resp = app.get("/api/test-api-fail").await;
        api_resp.assert_status(500);
        let api_json: Value = api_resp.json();
        assert_eq!(api_json["error"], "internal_error");
        assert_eq!(api_json["message"], "Server Error");
        assert!(!api_resp.text().contains("postgres"));
    }

    #[tokio::test]
    async fn format_handled_error_overwrites_cache_control_and_is_idempotent() {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_env("APP_DEBUG", "false")
            .create();

        app.scope(async || {
            let err = laravel::abort_with(404, "Missing item");
            let cached_base = Response::new("stale")
                .with_status(StatusCode::NOT_FOUND)
                .with_header(CACHE_CONTROL, "public, max-age=3600");

            let once = format_handled_error(cached_base, &err, ApiErrorFormat::Api, false);
            assert_eq!(
                once.headers()
                    .get(CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-store"),
                "error responses must overwrite any inherited cacheable Cache-Control header"
            );

            // Second pass with a different format/cache mode MUST short-circuit via EnvelopeFormatted.
            let twice = format_handled_error(once, &err, ApiErrorFormat::Mcp, true);
            assert_eq!(
                twice
                    .headers()
                    .get(CACHE_CONTROL)
                    .and_then(|v| v.to_str().ok()),
                Some("no-store")
            );
            let bytes = laravel::axum::body::to_bytes(twice.into_http().into_body(), 64 * 1024)
                .await
                .expect("read body");
            let body: Value = serde_json::from_slice(&bytes).expect("valid json");
            assert_eq!(
                body["error"], "not_found",
                "already-formatted response must not be serialized a second time"
            );
            assert_eq!(body["message"], "Missing item");
        })
        .await;
    }

    #[test]
    fn cli_verbose_error_details_format_type_causes_and_suppress_stripped_header_noise() {
        let err = laravel::Error::from(std::io::Error::other("root failure"))
            .context("outer operation failed");

        let without_frames = format_cli_verbose_error_details(&err, false);
        assert!(without_frames.contains("Details:"));
        assert!(without_frames.contains("type:"));
        assert!(without_frames.contains("causes:"));
        assert!(without_frames.contains("outer operation failed"));
        assert!(without_frames.contains("root failure"));
        assert!(!without_frames.contains("backtrace:"));

        let with_frames = format_cli_verbose_error_details(&err, true);
        assert!(with_frames.contains("backtrace:"));
        assert!(!with_frames.contains("__mh_execute_header"));
    }
}
