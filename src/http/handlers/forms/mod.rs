//! Stateless public form submission endpoints, Precognition blur validation, Automagic
//! standalone public pages (`/f/{handle}`), token minting (`/forms/{handle}/token`),
//! and embedded progressive script serving (`/vendor/stoke-forms/forms.js`)
//! (`T11.3`, `T11.5`, `R11.1 §3 & §4`).
//!
//! Mounted inside stateless `routing.routes(...)` so public pages and forms incur ZERO session,
//! CSRF-token, or Inertia JS overhead while remaining compatible with `StaticHtmlCacheMiddleware`
//! and `stoke build --static`.

mod automagic;
mod coercion;
mod origin;
mod parser;
mod session;

use std::collections::{BTreeMap, HashMap};
use std::fs;

use chrono::{DateTime, Utc};
use laravel::axum::body::Body;
use laravel::axum::extract::{FromRequest, FromRequestParts};
use laravel::axum::http::Request as RawHttpRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::event;
use laravel::http::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_TYPE, ETAG, HeaderName, HeaderValue, LOCATION, REFERER,
    RETRY_AFTER, SET_COOKIE, USER_AGENT, VARY, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::rate_limit::{self, Limit};
use laravel::routing::Params;
use laravel::time::ToSpan;
use serde_json::{Value as JsonValue, json};
use stoke_core::models::FormRuntimeStatus;
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::ContentGraph;
use stoke_templates::{FormFlashState, SiteRouter};
use ulid::Ulid;

use crate::events::form::{FormInboxUpdated, FormSubmitted};
use crate::http::handlers::http_utils::extract_host;
use crate::services::form_connect::{FormConnectService, FormConnectSnapshot};
use crate::services::form_spam::{
    FORM_FLASH_COOKIE_NAME, FORM_FLASH_TTL_SECS, FORM_TOKEN_TTL_SECS, FormSpamConfig,
    FormSpamGuard, SpamCheckInput, SpamVerdict, VerifiedFormToken, captcha_token_metadata,
    sign_flash_cookie, sign_form_token, verify_form_token,
};
use crate::services::form_submissions::{
    CreateSubmissionInput, FormSubmissionError, FormSubmissionService,
};
use crate::services::form_uploads::{FormUploadError, FormUploadStorageMode};
use crate::services::webhooks::WebhookDispatcher;
use crate::state::AppState;

pub use automagic::{show_automagic, show_automagic_prefixed};
pub use origin::is_https_request;

#[doc(hidden)]
pub fn laravel_cookie_prefix_hex_for_test(cookie_name: &str, key: &[u8]) -> String {
    session::laravel_cookie_prefix_hex(cookie_name, key)
}

use coercion::{
    coerce_and_validate_form_input, collect_visible_file_fields, form_has_any_file_field,
    normalize_validate_only_key,
};
use origin::{
    allowed_captcha_hostnames, encode_location_header, is_safe_configured_redirect_url,
    is_safe_relative_path, sanitize_same_origin_redirect, validate_stateless_origin,
};
use parser::{MAX_NON_MULTIPART_FORM_BYTES, MAX_PRECOGNITION_BODY_BYTES, parse_submission_request};
use session::resolve_authenticated_user_id_readonly;

const HEADER_PRECOGNITION: HeaderName = HeaderName::from_static("precognition");
const HEADER_PRECOGNITION_SUCCESS: HeaderName = HeaderName::from_static("precognition-success");
const HEADER_PRECOGNITION_VALIDATE_ONLY: HeaderName =
    HeaderName::from_static("precognition-validate-only");

/// Maximum Precognition blur-validation requests per IPv6 `/64` per minute per form.
const PRECOGNITION_RATE_LIMIT_PER_MIN: u32 = 60;

// =============================================================================
// Embedded Progressive Script (`GET /vendor/stoke-forms/forms.js`)
// =============================================================================

/// Serves the standalone opt-in progressive form script (`<= 4 KB` gzipped, zero React/Inertia).
pub async fn serve_forms_script() -> Response {
    let disk_path = laravel::config()
        .app
        .public_path("vendor/stoke-forms/forms.js");
    if let Ok(meta) = fs::symlink_metadata(&disk_path)
        && meta.file_type().is_file()
        && let Ok(bytes) = tokio::fs::read(&disk_path).await
    {
        return build_script_response(bytes);
    }

    if let Some(bytes) = crate::embedded_cp::embedded_forms_script() {
        return build_script_response(bytes.to_vec());
    }

    StatusCode::NOT_FOUND.into_response()
}

fn build_script_response(bytes: Vec<u8>) -> Response {
    let etag = format!("\"{}\"", blake3::hash(&bytes).to_hex());
    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600, must-revalidate"),
    );
    if let Ok(val) = HeaderValue::from_str(&etag) {
        headers.insert(ETAG, val);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

// =============================================================================
// Stateless Token Minting (`GET /forms/{handle}/token`)
// =============================================================================

/// Stateless endpoint minting a fresh HMAC-signed `_stoke_form_sig` token and public CAPTCHA
/// configuration (`Cache-Control: private, no-store`).
///
/// Enforces `form.require_login` fail-closed (returning `401 Unauthorized` without setting session
/// cookies when anonymous) and validates `entry_id` against published entries only.
pub async fn mint_token(
    Params(handle): Params<String>,
    state: Inject<AppState>,
    spam_cfg: Inject<FormSpamConfig>,
    request: Request,
) -> Response {
    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle) else {
        return no_store_json(
            StatusCode::NOT_FOUND,
            json!({ "error": "not_found", "message": "Form not found." }),
        );
    };

    if form.require_login && resolve_authenticated_user_id_readonly(&request).await.is_none() {
        return no_store_json(
            StatusCode::UNAUTHORIZED,
            json!({
                "error": "login_required",
                "message": "Sign in is required to access this form."
            }),
        );
    }

    let now = current_utc();
    let requested_entry_id = extract_query_param(request.uri().query(), "entry_id");

    let bound_entry_id = if form.entry_scoped {
        let Some(eid) = requested_entry_id.filter(|s| !s.trim().is_empty()) else {
            return no_store_json(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": "entry_required",
                    "message": "An entry_id query parameter is required for this entry-scoped form."
                }),
            );
        };
        if !is_published_public_entry(&graph, &eid, now) {
            return no_store_json(
                StatusCode::NOT_FOUND,
                json!({ "error": "not_found", "message": "Entry not found." }),
            );
        }
        Some(eid)
    } else {
        None
    };

    let Some(token) = sign_form_token(
        state.signing_key(),
        &form.handle,
        bound_entry_id.as_deref(),
        now,
    ) else {
        return no_store_json(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({ "error": "signing_unavailable", "message": "Form signing key is not configured." }),
        );
    };

    let issued_at = now.timestamp();
    let expires_at = issued_at + FORM_TOKEN_TTL_SECS;
    let captcha = captcha_token_metadata(&spam_cfg, form, state.signing_key(), now);

    no_store_json(
        StatusCode::OK,
        json!({
            "form": form.handle,
            "token": token,
            "issued_at": issued_at,
            "expires_at": expires_at,
            "entry_id": bound_entry_id,
            "captcha": captcha,
        }),
    )
}

// =============================================================================
// Public Submission Endpoints (`POST /forms/{handle}`, `POST /api/v1/forms/{handle}`)
// =============================================================================

/// Custom `FromRequest` extractor that bridges `laravel-rust v0.7.0`'s route-level
/// `.precognitive()` middleware with Stoke's dynamic YAML Blueprint form validation.
pub struct FormSubmissionRequest<const FORCE_JSON: bool> {
    handle: String,
    request: Option<Request>,
}

impl<const FORCE_JSON: bool> FromRequest<()> for FormSubmissionRequest<FORCE_JSON> {
    type Rejection = AxumResponse;

    async fn from_request(req: RawHttpRequest<Body>, _state: &()) -> Result<Self, Self::Rejection> {
        let (mut parts, body) = req.into_parts();
        let Params(handle) = Params::<String>::from_request_parts(&mut parts, &())
            .await
            .map_err(laravel::axum::response::IntoResponse::into_response)?;
        let request = Request::from_http(RawHttpRequest::from_parts(parts, body));

        if !request.is_precognitive() {
            return Ok(Self {
                handle,
                request: Some(request),
            });
        }

        let state = laravel::resolve::<AppState>().await.map_err(|err| {
            tracing::error!(error = %err, "failed to resolve AppState during form Precognition");
            StatusCode::INTERNAL_SERVER_ERROR.into_response().into_http()
        })?;

        run_precognitive_validation(&handle, &state, request)
            .await
            .map_err(Response::into_http)?;

        Ok(Self {
            handle,
            request: None,
        })
    }
}

/// Runs pure validation for `Precognition: true` requests (rate-limited, 64 KiB body cap, ZERO
/// file buffering, DB, cap, or Connect side effects).
async fn run_precognitive_validation(
    handle: &str,
    state: &AppState,
    request: Request,
) -> Result<(), Response> {
    let validate_only: Option<Vec<String>> = request
        .headers()
        .get(HEADER_PRECOGNITION_VALIDATE_ONLY)
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(normalize_validate_only_key)
                .filter(|s| !s.is_empty())
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty());

    let is_https = is_https_request(&request);
    let host = extract_host(&request).to_owned();
    let referer = request
        .headers()
        .get(REFERER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let rate_bucket = request.ip_network();
    let now = current_utc();

    let graph = state.content_store.load();
    let Some(form) = graph.form(handle).cloned() else {
        return Err(error_response(
            true,
            true,
            StatusCode::NOT_FOUND,
            "not_found",
            "Form not found.",
            BTreeMap::new(),
            BTreeMap::new(),
            handle,
            false,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    };

    if let Err(reason) = validate_stateless_origin(&request, &graph, &host) {
        return Err(error_response(
            true,
            true,
            StatusCode::FORBIDDEN,
            "origin_forbidden",
            &reason,
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    }

    // Throttle Precognition requests per IPv6 `/64` to protect against unauthenticated CPU/regex churn.
    let precog_rl_key = format!("stoke:form:precog:{}:{rate_bucket}", form.handle);
    if let Ok(Err(_)) = rate_limit::attempt(
        &precog_rl_key,
        Limit::per(PRECOGNITION_RATE_LIMIT_PER_MIN, 1.minutes()),
    )
    .await
    {
        let mut resp = error_response(
            true,
            true,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many validation requests. Please slow down.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
        resp.headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static("60"));
        return Err(resp);
    }

    if form.require_login && resolve_authenticated_user_id_readonly(&request).await.is_none() {
        return Err(error_response(
            true,
            true,
            StatusCode::UNAUTHORIZED,
            "login_required",
            "Sign in is required to submit this form.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    }

    let Some(blueprint) = graph.blueprint_for_form(&form).cloned() else {
        return Err(error_response(
            true,
            true,
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing_blueprint",
            "Form blueprint is missing.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    };

    // Precognition NEVER buffers uploaded file bytes and enforces a strict 64 KiB body cap.
    let parsed = parse_submission_request(
        request,
        &form,
        MAX_PRECOGNITION_BODY_BYTES,
        None,
        true,
    )
    .await
    .map_err(|(status, msg)| {
        error_response(
            true,
            true,
            status,
            "invalid_payload",
            &msg,
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        )
    })?;

    let (_coerced, mut field_errors, _old_map) =
        coerce_and_validate_form_input(&graph, &blueprint, &parsed, true);

    if let Some(ref only) = validate_only {
        field_errors.retain(|k, _| {
            only.iter()
                .any(|wanted| k == wanted || k.starts_with(&format!("{wanted}.")))
        });
    }

    if field_errors.is_empty() {
        Ok(())
    } else {
        Err(precognition_response(field_errors))
    }
}

/// Stateless public submission handler (`POST /forms/{handle}`).
pub async fn submit_public(
    state: Inject<AppState>,
    spam_cfg: Inject<FormSpamConfig>,
    webhooks: Inject<WebhookDispatcher>,
    input: FormSubmissionRequest<false>,
) -> Response {
    let Some(request) = input.request else {
        return precognition_response(BTreeMap::new());
    };
    handle_submission(&input.handle, &state, &spam_cfg, &webhooks, request, false).await
}

/// Stateless headless JSON form submission handler (`POST /api/v1/forms/{handle}`).
pub async fn submit_api(
    state: Inject<AppState>,
    spam_cfg: Inject<FormSpamConfig>,
    webhooks: Inject<WebhookDispatcher>,
    input: FormSubmissionRequest<true>,
) -> Response {
    let Some(request) = input.request else {
        return precognition_response(BTreeMap::new());
    };
    handle_submission(&input.handle, &state, &spam_cfg, &webhooks, request, true).await
}

async fn handle_submission(
    handle: &str,
    state: &AppState,
    spam_cfg: &FormSpamConfig,
    webhooks: &WebhookDispatcher,
    request: Request,
    force_json: bool,
) -> Response {
    let wants_json = force_json || request_prefers_json(&request);
    let is_https = is_https_request(&request);
    let host = extract_host(&request).to_owned();
    let referer = request
        .headers()
        .get(REFERER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let user_agent = request
        .headers()
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.chars().take(255).collect::<String>());
    let exact_client_ip = Some(request.ip().to_string());
    let rate_limit_bucket = request.ip_network();

    let graph = state.content_store.load();
    let Some(form) = graph.form(handle).cloned() else {
        return error_response(
            wants_json,
            false,
            StatusCode::NOT_FOUND,
            "not_found",
            "Form not found.",
            BTreeMap::new(),
            BTreeMap::new(),
            handle,
            false,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            current_utc(),
        );
    };

    // 1. Stateless Origin / Fetch-Metadata CSRF verification (`R11.1 §3.2`).
    if let Err(reason) = validate_stateless_origin(&request, &graph, &host) {
        return error_response(
            wants_json,
            false,
            StatusCode::FORBIDDEN,
            "origin_forbidden",
            &reason,
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            current_utc(),
        );
    }

    let now = current_utc();

    // 2. Resolve optional authenticated user (read-only; mandatory when `form.require_login`).
    let authenticated_user_id = resolve_authenticated_user_id_readonly(&request).await;
    if form.require_login && authenticated_user_id.is_none() {
        return error_response(
            wants_json,
            false,
            StatusCode::UNAUTHORIZED,
            "login_required",
            "Sign in is required to submit this form.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    // 3. Check open/close schedule BEFORE buffering large multipart bodies or consuming rate limits.
    let schedule_status = form.runtime_status(now, 0);
    if matches!(
        schedule_status,
        FormRuntimeStatus::Scheduled | FormRuntimeStatus::Closed
    ) {
        let closed_msg = match schedule_status {
            FormRuntimeStatus::Scheduled => "This form is not open yet.",
            _ => form
                .automagic
                .closed_message
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("This form is closed."),
        };
        return error_response(
            wants_json,
            false,
            StatusCode::GONE,
            "form_closed",
            closed_msg,
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    // 4. Enforce Layer 3 IPv6 `/64` rate limit BEFORE buffering potentially large multipart uploads!
    if let Err(retry_after_secs) = FormSpamGuard::check_rate_limit(&form, &rate_limit_bucket).await
    {
        let mut resp = error_response(
            wants_json,
            false,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "Too many submissions. Please wait a few minutes and try again.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
        if let Ok(hdr) = HeaderValue::from_str(&retry_after_secs.to_string()) {
            resp.headers_mut().insert(RETRY_AFTER, hdr);
        }
        return resp;
    }

    let Some(blueprint) = graph.blueprint_for_form(&form).cloned() else {
        return error_response(
            wants_json,
            false,
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing_blueprint",
            "Form blueprint is missing.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            form.automagic.enabled,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    };

    // 5. Parse request body with upload ceiling tightened to 2 MiB on forms with zero `File` fields.
    let has_file_fields = form_has_any_file_field(&graph, &blueprint);
    let max_multipart_bytes = if has_file_fields {
        crate::routes::web::effective_upload_limit_bytes(state.config.media.max_upload_bytes)
    } else {
        MAX_NON_MULTIPART_FORM_BYTES
    };
    let allowed_file_handles = if has_file_fields {
        Some(coercion::collect_all_file_field_handles(&graph, &blueprint))
    } else {
        None
    };

    let parsed = match parse_submission_request(
        request,
        &form,
        max_multipart_bytes,
        allowed_file_handles.as_ref(),
        false,
    )
    .await
    {
        Ok(p) => p,
        Err((status, msg)) => {
            return error_response(
                wants_json,
                false,
                status,
                "invalid_payload",
                &msg,
                BTreeMap::new(),
                BTreeMap::new(),
                &form.handle,
                form.automagic.enabled,
                None,
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }
    };

    // 6. Coerce raw submitted fields against Blueprint and collect safe `old` input map.
    let (mut coerced_data, mut field_errors, old_map) =
        coerce_and_validate_form_input(&graph, &blueprint, &parsed, false);

    // 7. Verify `_stoke_form_sig` (mandatory on browser posts, entry-scoped forms, or min_fill > 0).
    let require_token = !force_json || form.entry_scoped || form.spam.min_fill_seconds > 0;
    let verified_token: Option<VerifiedFormToken> = match parsed.token.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            match verify_form_token(state.signing_key(), raw, &form.handle, now) {
                Some(tok) => Some(tok),
                None => {
                    return error_response(
                        wants_json,
                        false,
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "invalid_token",
                        "Your form session expired. Please reload and try again.",
                        BTreeMap::new(),
                        old_map,
                        &form.handle,
                        form.automagic.enabled,
                        parsed.redirect.as_deref(),
                        referer.as_deref(),
                        &host,
                        state.signing_key(),
                        is_https,
                        now,
                    );
                }
            }
        }
        _ if require_token => {
            return error_response(
                wants_json,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
                "missing_token",
                "Missing form verification token. Please reload and try again.",
                BTreeMap::new(),
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }
        _ => None,
    };

    // 8. Entry-scoping integrity check (`R11.1 §3.1`).
    let bound_entry_id = if form.entry_scoped {
        let Some(eid) = verified_token.as_ref().and_then(|t| t.entry_id.clone()) else {
            return error_response(
                wants_json,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
                "entry_scope_required",
                "This form must be submitted from a valid published entry.",
                BTreeMap::new(),
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        };
        if !is_published_public_entry(&graph, &eid, now) {
            return error_response(
                wants_json,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
                "entry_not_found",
                "The entry associated with this form is no longer available.",
                BTreeMap::new(),
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }
        Some(eid)
    } else {
        if verified_token
            .as_ref()
            .and_then(|t| t.entry_id.as_deref())
            .is_some()
        {
            return error_response(
                wants_json,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
                "unexpected_entry_scope",
                "Unexpected entry binding on non-entry-scoped form.",
                BTreeMap::new(),
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }
        None
    };

    // 9. Run remaining FormSpamGuard layers (1, 2, 4, 5; Layer 3 already enforced at step 4).
    let captcha_hosts = allowed_captcha_hostnames(&graph, &host);
    let spam_verdict = FormSpamGuard::evaluate(
        spam_cfg,
        &SpamCheckInput {
            form: &form,
            honeypot_value: parsed.honeypot_value.as_deref(),
            verified_token: verified_token.as_ref(),
            rate_limit_bucket: &rate_limit_bucket,
            exact_client_ip: exact_client_ip.as_deref(),
            data: &coerced_data,
            captcha_response: parsed.captcha_response.as_deref(),
            master_signing_key: state.signing_key(),
            allowed_hostnames: &captcha_hosts,
            now,
            rate_limit_already_checked: true,
        },
    )
    .await;

    let (is_spam, spam_reasons, silent_fake_success) = match spam_verdict {
        SpamVerdict::Clean => (false, Vec::new(), false),
        SpamVerdict::RateLimited { retry_after_secs } => {
            let mut resp = error_response(
                wants_json,
                false,
                StatusCode::TOO_MANY_REQUESTS,
                "rate_limited",
                "Too many submissions. Please wait a few minutes and try again.",
                BTreeMap::new(),
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
            if let Ok(hdr) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(RETRY_AFTER, hdr);
            }
            return resp;
        }
        SpamVerdict::Reject { message, field } => {
            let mut errs = BTreeMap::new();
            if let Some(f) = field {
                errs.insert(f, vec![message.clone()]);
            }
            return error_response(
                wants_json,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
                "spam_rejected",
                &message,
                errs,
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }
        SpamVerdict::Quarantine {
            reasons,
            silent_fake_success,
        } => (true, reasons, silent_fake_success),
    };

    // 10. If not quarantined as spam, fail fast on Blueprint validation errors BEFORE storing
    //     uploads or redeeming the single-use `_stoke_form_sig` nonce.
    if !is_spam && !field_errors.is_empty() {
        return error_response(
            wants_json,
            false,
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation_failed",
            "Please correct the highlighted fields.",
            field_errors,
            old_map,
            &form.handle,
            form.automagic.enabled,
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    // 11. Persist validated private/ephemeral uploads for VISIBLE file fields only (including Group children).
    let mut stored_file_ids: Vec<String> = Vec::new();
    let mut upload_records = Vec::new();
    if !is_spam && !parsed.files.is_empty() {
        let upload_svc = state.form_uploads.as_ref();
        let visible_file_fields = collect_visible_file_fields(&graph, &blueprint, &coerced_data);

        let mut counts_per_field: HashMap<String, usize> = HashMap::new();
        let mut stored_ids_per_field: HashMap<String, Vec<String>> = HashMap::new();
        let mut internal_upload_error = false;
        let mut private_storage_unavailable = false;

        for part in &parsed.files {
            let Some(visible_def) = visible_file_fields.get(&part.field_handle) else {
                continue;
            };
            let max_files = visible_def
                .field
                .config
                .get("max_files")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                .clamp(1, 20) as usize;
            let count = counts_per_field
                .entry(part.field_handle.clone())
                .or_insert(0);
            if *count >= max_files {
                field_errors
                    .entry(visible_def.error_key.clone())
                    .or_default()
                    .push(format!("Upload at most {max_files} file(s)."));
                break;
            }
            *count += 1;

            let mut eff_field = visible_def.field.clone();
            if !form.store {
                eff_field.config.insert(
                    "storage_mode".to_owned(),
                    JsonValue::String(FormUploadStorageMode::EphemeralEmailOnly.as_str().to_owned()),
                );
            }

            match upload_svc
                .store_upload(&form.handle, &eff_field, &part.filename, &part.bytes, None)
                .await
            {
                Ok(stored) => {
                    stored_file_ids.push(stored.record.file_id.clone());
                    stored_ids_per_field
                        .entry(part.field_handle.clone())
                        .or_default()
                        .push(stored.record.file_id.clone());
                    upload_records.push(stored.record);
                }
                Err(
                    err @ (FormUploadError::FileTooLarge { .. }
                    | FormUploadError::EmptyFile { .. }
                    | FormUploadError::DisallowedContent { .. }),
                ) => {
                    field_errors
                        .entry(visible_def.error_key.clone())
                        .or_default()
                        .push(err.to_string());
                    break;
                }
                Err(FormUploadError::PrivateStorageUnavailable(reason)) => {
                    tracing::error!(
                        reason = %reason,
                        form = %form.handle,
                        field = %part.field_handle,
                        "rejecting form upload because no private Object Storage bucket is configured on Laravel Cloud"
                    );
                    private_storage_unavailable = true;
                    break;
                }
                Err(err) => {
                    // Never leak filesystem paths, OS errors, or DB internals to public visitors.
                    tracing::error!(
                        error = %err,
                        form = %form.handle,
                        field = %part.field_handle,
                        "internal storage failure storing public form upload"
                    );
                    internal_upload_error = true;
                    break;
                }
            }
        }

        if private_storage_unavailable || internal_upload_error || !field_errors.is_empty() {
            for rec in &upload_records {
                let _ = upload_svc.rollback_unbound_upload(rec).await;
            }
            let (status, code, msg) = if private_storage_unavailable {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "private_upload_storage_unavailable",
                    "File uploads are temporarily unavailable for this form.",
                )
            } else if internal_upload_error {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "upload_storage_error",
                    "Could not store uploaded file. Please try again.",
                )
            } else {
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "upload_failed",
                    "One or more uploaded files could not be accepted.",
                )
            };
            return error_response(
                wants_json,
                false,
                status,
                code,
                msg,
                field_errors,
                old_map,
                &form.handle,
                form.automagic.enabled,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }

        for (part_key, ids) in stored_ids_per_field {
            if let Some(visible_def) = visible_file_fields.get(&part_key) {
                let val = if visible_def.field.is_multiple() {
                    FieldValue::List(ids.into_iter().map(FieldValue::String).collect())
                } else if let Some(first) = ids.into_iter().next() {
                    FieldValue::String(first)
                } else {
                    continue;
                };
                coercion::insert_file_value_at_path(&mut coerced_data, &visible_def.data_path, val);
            }
        }
    }

    // 11b. Single-use `_stoke_form_sig` nonce replay defense on clean submissions (`P1 #20`):
    //      redeemed AFTER field & upload validation succeeds so legitimate visitors fixing a 422
    //      error do not lose their token, yet before commit so a bot cannot mint one token, wait
    //      `min_fill_seconds` once, and replay it for 24 hours.
    if !is_spam
        && let Some(ref tok) = verified_token
        && !spam_cfg.redeem_form_token_nonce(tok, now).await
    {
        for rec in &upload_records {
            let _ = state.form_uploads.rollback_unbound_upload(rec).await;
        }
        return error_response(
            wants_json,
            false,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_token",
            "This form submission token has already been used. Please reload and try again.",
            BTreeMap::new(),
            old_map,
            &form.handle,
            form.automagic.enabled,
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    let origin_uri =
        sanitize_same_origin_redirect(parsed.redirect.as_deref(), referer.as_deref(), &host);
    // Resolve active site from `origin_uri` (preserving path-prefixed multi-site attribution like `/fr/...`).
    let (site, _) = SiteRouter::resolve_site(&graph, &host, origin_uri.as_deref().unwrap_or("/"));

    // 12. Persist submission (if `form.store == true`) OR pass through (`store: false`).
    let submission_public_id: Option<String>;
    if form.store {
        let create_res = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: site.handle.clone(),
            entry_id: bound_entry_id.clone(),
            origin_uri: origin_uri.clone(),
            is_spam,
            spam_reasons,
            data: coerced_data.clone(),
            client_ip: exact_client_ip.clone(),
            ip_hash_key: state.signing_key(),
            user_agent,
            user_id: authenticated_user_id,
            file_ids: stored_file_ids.clone(),
            mark_connect_dispatched: !is_spam,
        })
        .await;

        let submission = match create_res {
            Ok(sub) => sub,
            Err(FormSubmissionError::LimitReached { .. }) => {
                for rec in &upload_records {
                    let _ = state.form_uploads.rollback_unbound_upload(rec).await;
                }
                let msg = form
                    .limits
                    .limit_reached_message
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("This form has reached its maximum number of responses.");
                return error_response(
                    wants_json,
                    false,
                    StatusCode::GONE,
                    "limit_reached",
                    msg,
                    BTreeMap::new(),
                    old_map,
                    &form.handle,
                    form.automagic.enabled,
                    parsed.redirect.as_deref(),
                    referer.as_deref(),
                    &host,
                    state.signing_key(),
                    is_https,
                    now,
                );
            }
            Err(err) => {
                for rec in &upload_records {
                    let _ = state.form_uploads.rollback_unbound_upload(rec).await;
                }
                tracing::error!(error = %err, form = %form.handle, "failed to store form submission");
                return error_response(
                    wants_json,
                    false,
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "storage_error",
                    "Could not record submission. Please try again.",
                    BTreeMap::new(),
                    old_map,
                    &form.handle,
                    form.automagic.enabled,
                    parsed.redirect.as_deref(),
                    referer.as_deref(),
                    &host,
                    state.signing_key(),
                    is_https,
                    now,
                );
            }
        };

        submission_public_id = Some(submission.submission_id.clone());

        if !is_spam {
            let emails_queued = match FormConnectService::dispatch_for_submission(
                &form,
                &submission,
                &coerced_data,
            )
            .await
            {
                Ok(report) => report.emails_queued,
                Err(err) => {
                    tracing::warn!(error = %err, form = %form.handle, submission_id = %submission.submission_id, "failed dispatching Connect deliveries");
                    0
                }
            };
            // Clean up `ephemeral_email_only` files immediately when zero email rules were queued.
            if emails_queued == 0 && !upload_records.is_empty() {
                let _ = state
                    .form_uploads
                    .cleanup_ephemeral_if_settled(Some(submission.id), &[])
                    .await;
            }
            let _ = webhooks
                .enqueue_event(
                    "form.submitted",
                    json!({
                        "form": form.handle,
                        "submission_id": submission.submission_id,
                        "site": site.handle,
                        "entry_id": bound_entry_id,
                        "origin_uri": origin_uri,
                        "submitted_at": now.to_rfc3339(),
                    }),
                )
                .await;
        }

        let _ = event::dispatch(FormSubmitted {
            handle: form.handle.clone(),
            submission_id: submission.submission_id.clone(),
            status: submission.status.clone(),
            is_spam,
            created_at: now.to_rfc3339(),
        })
        .await;
        let _ = event::dispatch(FormInboxUpdated {
            handle: form.handle.clone(),
            is_spam,
            updated_at: now.to_rfc3339(),
        })
        .await;
    } else {
        submission_public_id = None;
        if !is_spam {
            let synthetic_id = format!("sub_pt_{}", Ulid::generate());
            let snap = FormConnectSnapshot {
                submission_id: synthetic_id.clone(),
                form_handle: form.handle.clone(),
                site: site.handle.clone(),
                entry_id: bound_entry_id.clone(),
                origin_uri: origin_uri.clone(),
                submitted_at: now.to_rfc3339(),
                data: coerced_data,
                file_ids: stored_file_ids.clone(),
            };
            let emails_queued = match FormConnectService::dispatch_passthrough(&form, snap).await {
                Ok(report) => report.emails_queued,
                Err(err) => {
                    tracing::warn!(error = %err, form = %form.handle, "failed dispatching passthrough Connect deliveries");
                    0
                }
            };
            if emails_queued == 0 && !upload_records.is_empty() {
                for rec in &upload_records {
                    let _ = state.form_uploads.rollback_unbound_upload(rec).await;
                }
            }
            let _ = webhooks
                .enqueue_event(
                    "form.submitted",
                    json!({
                        "form": form.handle,
                        "submission_id": synthetic_id,
                        "site": site.handle,
                        "entry_id": bound_entry_id,
                        "origin_uri": origin_uri,
                        "submitted_at": now.to_rfc3339(),
                        "stored": false,
                    }),
                )
                .await;
        } else {
            for rec in &upload_records {
                let _ = state.form_uploads.rollback_unbound_upload(rec).await;
            }
        }
    }

    // 13. Response disposition: quarantined spam with `silent_fake_success == false` when the
    //     honeypot specifically opted out of silent success returns 422; silent-honeypot &
    //     quarantined bot responses return standard success so bots cannot oracle filters.
    if is_spam && !silent_fake_success && !form.spam.honeypot_silent_success {
        return error_response(
            wants_json,
            false,
            StatusCode::UNPROCESSABLE_ENTITY,
            "submission_rejected",
            "Submission could not be accepted.",
            BTreeMap::new(),
            old_map,
            &form.handle,
            form.automagic.enabled,
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    let success_msg = form
        .automagic
        .thank_you_message
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Thank you. Your submission has been received.")
        .to_owned();

    let safe_redirect_url = form
        .automagic
        .redirect_url
        .as_deref()
        .filter(|u| is_safe_configured_redirect_url(u))
        .map(str::to_owned);

    if wants_json {
        return no_store_json(
            StatusCode::OK,
            json!({
                "ok": true,
                "form": form.handle,
                "submission_id": if is_spam { None } else { submission_public_id },
                "message": success_msg,
                "redirect_url": safe_redirect_url,
            }),
        );
    }

    let target = safe_redirect_url
        .or(origin_uri)
        .unwrap_or_else(|| {
            if form.automagic.enabled {
                format!("/f/{}", form.handle)
            } else {
                "/".to_owned()
            }
        });

    let flash = FormFlashState {
        form: form.handle.clone(),
        status: "success".to_owned(),
        message: success_msg,
        submission_id: if is_spam { None } else { submission_public_id },
        errors: BTreeMap::new(),
        old: BTreeMap::new(),
    };
    // Only emit `stoke_form_flash` cookie when redirecting to a same-origin relative path.
    if is_safe_relative_path(&target) {
        redirect_with_flash(&target, flash, state.signing_key(), is_https, now)
    } else {
        redirect_without_flash(&target)
    }
}

// =============================================================================
// Shared Response & Cookie Helpers
// =============================================================================

fn precognition_response(errors: BTreeMap<String, Vec<String>>) -> Response {
    let mut resp = if errors.is_empty() {
        let mut r = StatusCode::NO_CONTENT.into_response();
        r.headers_mut().insert(
            HEADER_PRECOGNITION_SUCCESS,
            HeaderValue::from_static("true"),
        );
        r
    } else {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "message": "The given data was invalid.",
                "errors": errors,
            })),
        )
            .into_response()
    };

    let headers = resp.headers_mut();
    headers.insert(HEADER_PRECOGNITION, HeaderValue::from_static("true"));
    headers.insert(
        VARY,
        HeaderValue::from_static("Precognition, Precognition-Validate-Only"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}

#[allow(clippy::too_many_arguments)]
fn error_response(
    wants_json: bool,
    is_precognitive: bool,
    status: StatusCode,
    code: &str,
    message: &str,
    errors: BTreeMap<String, Vec<String>>,
    old: BTreeMap<String, JsonValue>,
    form_handle: &str,
    automagic_enabled: bool,
    explicit_redirect: Option<&str>,
    referer: Option<&str>,
    host: &str,
    signing_key: &[u8],
    is_https: bool,
    now: DateTime<Utc>,
) -> Response {
    if wants_json || is_precognitive {
        let mut resp = no_store_json(
            status,
            json!({
                "error": code,
                "message": message,
                "errors": errors,
            }),
        );
        if is_precognitive {
            resp.headers_mut()
                .insert(HEADER_PRECOGNITION, HeaderValue::from_static("true"));
            resp.headers_mut().insert(
                VARY,
                HeaderValue::from_static("Precognition, Precognition-Validate-Only"),
            );
        }
        return resp;
    }

    let target = sanitize_same_origin_redirect(explicit_redirect, referer, host).unwrap_or_else(
        || {
            if automagic_enabled {
                format!("/f/{form_handle}")
            } else {
                "/".to_owned()
            }
        },
    );
    let flash = FormFlashState {
        form: form_handle.to_owned(),
        status: "error".to_owned(),
        message: message.to_owned(),
        submission_id: None,
        errors,
        old,
    };
    redirect_with_flash(&target, flash, signing_key, is_https, now)
}

fn redirect_with_flash(
    target: &str,
    flash: FormFlashState,
    signing_key: &[u8],
    is_https: bool,
    now: DateTime<Utc>,
) -> Response {
    let mut resp = redirect_without_flash(target);
    if let Some(signed) = sign_flash_cookie(signing_key, flash, now) {
        let secure_flag = if is_https { "; Secure" } else { "" };
        let cookie_val = format!(
            "{FORM_FLASH_COOKIE_NAME}={signed}; Path=/; HttpOnly; SameSite=Lax; Max-Age={FORM_FLASH_TTL_SECS}{secure_flag}"
        );
        if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
            resp.headers_mut().append(SET_COOKIE, hdr);
        }
    }
    resp
}

fn redirect_without_flash(target: &str) -> Response {
    let mut resp = StatusCode::SEE_OTHER.into_response();
    let headers = resp.headers_mut();
    if let Some(loc) = encode_location_header(target) {
        headers.insert(LOCATION, loc);
    }
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}

/// Appends an expired `Set-Cookie` header clearing `stoke_form_flash` after a one-shot render.
pub fn append_clear_flash_cookie(headers: &mut laravel::http::HeaderMap, is_https: bool) {
    let secure_flag = if is_https { "; Secure" } else { "" };
    let val = format!(
        "{FORM_FLASH_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{secure_flag}"
    );
    if let Ok(hdr) = HeaderValue::from_str(&val) {
        headers.append(SET_COOKIE, hdr);
    }
}

fn no_store_json(status: StatusCode, body: JsonValue) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}

fn request_prefers_json(request: &Request) -> bool {
    request.wants_json()
        || request
            .headers()
            .get(ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|a| a.to_ascii_lowercase().contains("application/json"))
}

fn extract_query_param(query: Option<&str>, name: &str) -> Option<String> {
    let q = query?;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn is_published_public_entry(graph: &ContentGraph, entry_id: &str, now: DateTime<Utc>) -> bool {
    graph.entries_by_id.get(entry_id).is_some_and(|entry| {
        entry.status == EntryStatus::Published && entry.published_at.is_none_or(|dt| dt <= now)
    })
}

pub(crate) fn current_utc() -> DateTime<Utc> {
    crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())
        .unwrap_or_else(|_| Utc::now())
}
