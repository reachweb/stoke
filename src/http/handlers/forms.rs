//! Stateless public form submission endpoints, Precognition blur validation, Automagic
//! standalone public pages (`/f/{handle}`), token minting (`/forms/{handle}/token`),
//! and embedded progressive script serving (`/vendor/stoke-forms/forms.js`)
//! (`T11.3`, `T11.5`, `R11.1 §3 & §4`).
//!
//! Mounted inside stateless `routing.routes(...)` so public pages and forms incur ZERO session,
//! CSRF-token, or Inertia JS overhead while remaining 100% compatible with
//! `StaticHtmlCacheMiddleware` and `stoke build --static`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::axum::body::{Body, to_bytes};
use laravel::axum::extract::{FromRequest, FromRequestParts};
use laravel::axum::http::Request as RawHttpRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::config::app::Environment;
use laravel::config::session::Driver as SessionDriver;
use laravel::container::Inject;
use laravel::db::{self, col};
use laravel::event;
use laravel::http::header::{
    ACCEPT, CACHE_CONTROL, CONTENT_TYPE, HeaderName, HeaderValue, LOCATION, ORIGIN, REFERER,
    RETRY_AFTER, SET_COOKIE, USER_AGENT, VARY, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::routing::Params;
use minijinja::Value as MiniJinjaValue;
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use subtle::ConstantTimeEq as _;
use stoke_core::config::SiteConfig;
use stoke_core::models::{FormConfig, FormRuntimeStatus};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, EntryStatus, FieldDefinition, FieldType, FieldValue,
    ResolvedField,
};
use stoke_core::store::ContentGraph;
use stoke_core::validation::{ValidationContext, validate_data};
use stoke_templates::{
    AutomagicRenderParams, FormFlashState, RenderScope, SiteRouter, render_automagic_page_html,
};
use ulid::Ulid;

use crate::events::form::{FormInboxUpdated, FormSubmitted};
use crate::http::handlers::http_utils::extract_host;
use crate::http::origin::{
    AllowedPort, OriginRule, ParsedOrigin, parse_authority, parse_origin_from_url,
    parse_origin_header,
};
use crate::models::User;
use crate::services::form_connect::{FormConnectService, FormConnectSnapshot};
use crate::services::form_spam::{
    FORM_FLASH_COOKIE_NAME, FORM_FLASH_TTL_SECS, FORM_TOKEN_TTL_SECS, FormSpamConfig,
    FormSpamGuard, SpamCheckInput, SpamVerdict, VerifiedFormToken, captcha_token_metadata,
    extract_raw_cookie, sign_flash_cookie, sign_form_token, verify_flash_cookie, verify_form_token,
};
use crate::services::form_submissions::{
    CreateSubmissionInput, FormSubmissionError, FormSubmissionService,
};
use crate::services::form_uploads::{FormUploadService, FormUploadStorageMode};
use crate::services::webhooks::WebhookDispatcher;
use crate::state::AppState;

const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");
const HEADER_PRECOGNITION: HeaderName = HeaderName::from_static("precognition");
const HEADER_PRECOGNITION_SUCCESS: HeaderName = HeaderName::from_static("precognition-success");
const HEADER_PRECOGNITION_VALIDATE_ONLY: HeaderName =
    HeaderName::from_static("precognition-validate-only");
const HEADER_SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Maximum URL-encoded or JSON body size accepted by public form submission endpoints (2 MiB).
const MAX_NON_MULTIPART_FORM_BYTES: usize = 2 * 1024 * 1024;

/// Maximum total number of multipart parts processed on a single form submission.
const MAX_MULTIPART_PARTS: usize = 128;

// =============================================================================
// Embedded Progressive Script (`GET /vendor/stoke-forms/forms.js`)
// =============================================================================

/// Serves the standalone opt-in progressive form script (`<= 4 KB` gzipped, zero React/Inertia).
///
/// Prefers on-disk `public/vendor/stoke-forms/forms.js` when present (dev rebuilds), falling back
/// to the bytes embedded into the binary by `build.rs`.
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
    let mut resp = (StatusCode::OK, bytes).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/javascript; charset=utf-8"),
    );
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

// =============================================================================
// Stateless Token Minting (`GET /forms/{handle}/token`)
// =============================================================================

/// Stateless endpoint minting a fresh HMAC-signed `_stoke_form_sig` token and public CAPTCHA
/// configuration (`Cache-Control: private, no-store`).
///
/// Enables `stoke build --static` exports and edge-cached pages to hydrate tokens safely.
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
// Automagic Standalone Public Pages (`GET /f/{handle}`, `GET /{site_prefix}/f/{handle}`)
// =============================================================================

/// Renders the Automagic standalone public form page at `GET /f/{handle}`.
pub async fn show_automagic(
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    render_automagic_response(&state, None, &handle, &request).await
}

/// Renders the multi-site prefixed Automagic standalone public form page at
/// `GET /{site_prefix}/f/{handle}`.
pub async fn show_automagic_prefixed(
    Params((site_prefix, handle)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    render_automagic_response(&state, Some(&site_prefix), &handle, &request).await
}

async fn render_automagic_response(
    state: &AppState,
    site_prefix: Option<&str>,
    handle: &str,
    request: &Request,
) -> Response {
    let graph = state.content_store.load();
    let Some(form) = graph.form(handle).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !form.automagic.enabled {
        return StatusCode::NOT_FOUND.into_response();
    }

    let host = extract_host(request);
    let site = resolve_site_for_automagic(&graph, host, site_prefix);
    let now = current_utc();

    // Check optional signed PRG flash cookie (`stoke_form_flash`).
    let raw_flash_cookie = extract_raw_cookie(request.headers(), FORM_FLASH_COOKIE_NAME);
    let has_flash_cookie = raw_flash_cookie.is_some();
    let flash = raw_flash_cookie
        .as_deref()
        .and_then(|v| verify_flash_cookie(state.signing_key(), v, now))
        .filter(|f| f.form == form.handle);

    // Check `require_login` read-only without emitting session cookies to anonymous visitors.
    let login_required_blocked = if form.require_login {
        resolve_authenticated_user_id_readonly(request).await.is_none()
    } else {
        false
    };

    // Determine runtime status (open / scheduled / closed / limit_reached).
    let active_count = if form.limits.cap_mode != stoke_core::models::FormCapMode::Unlimited {
        FormSubmissionService::count_active_in_window(&form, None, now)
            .await
            .unwrap_or(0)
    } else {
        0
    };
    let runtime_status = form.runtime_status(now, active_count);

    let current_path = request.uri().path().to_owned();
    let mut scope = RenderScope::new(Arc::clone(&graph), site.handle.clone(), current_path.clone())
        .with_now(now);
    if let Some(ref f) = flash {
        scope = scope.with_form_flash(f.clone());
    }

    // Check optional custom Automagic template override (`form.automagic.template` or `templates/forms/automagic.html`).
    let custom_tpl = form
        .automagic
        .template
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && state.templates.has_template(s))
        .or_else(|| {
            state
                .templates
                .has_template("forms/automagic.html")
                .then_some("forms/automagic.html")
        });

    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let login_url = format!("{cp_prefix}/login");

    let html = if let Some(tpl_name) = custom_tpl {
        let ctx = json!({
            "form": form,
            "site": site,
            "brand_name": state.brand_name.as_ref(),
            "runtime_status": runtime_status,
            "login_required_blocked": login_required_blocked,
            "login_url": login_url,
            "flash": flash,
        });
        match state
            .templates
            .render_with_graph(tpl_name, MiniJinjaValue::from_serialize(&ctx), scope)
        {
            Ok(rendered) => rendered,
            Err(err) => {
                tracing::error!(error = %err, template = %tpl_name, form = %form.handle, "automagic form template render failed");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    } else {
        // Render form body via `{{ form(handle, js=true) }}` inside a tiny inline MiniJinja snippet
        // so user `templates/forms/{handle}.html` overrides still work cleanly inside Automagic pages.
        let form_snippet = render_form_markup_for_automagic(state, &form, scope);
        render_automagic_page_html(&AutomagicRenderParams {
            form: &form,
            brand_name: &state.brand_name,
            site_locale: &site.locale,
            runtime_status,
            login_required_blocked,
            login_url: &login_url,
            form_html: &form_snippet,
            flash: flash.as_ref(),
        })
    };

    let mut resp = (StatusCode::OK, html).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if form.automagic.noindex {
        headers.insert(
            HEADER_X_ROBOTS_TAG,
            HeaderValue::from_static("noindex, nofollow"),
        );
    }
    if has_flash_cookie || form.require_login {
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    if has_flash_cookie {
        append_clear_flash_cookie(headers, is_https_request(request));
    }
    resp
}

fn render_form_markup_for_automagic(
    state: &AppState,
    form: &FormConfig,
    scope: RenderScope,
) -> String {
    // Render through MiniJinja's registered `form()` function using an anonymous template evaluation.
    let expr = format!(r#"{{{{ form("{}") }}}}"#, form.handle);
    state
        .templates
        .render_inline_with_graph(&expr, MiniJinjaValue::from_serialize(json!({})), scope)
        .unwrap_or_default()
}

fn resolve_site_for_automagic(
    graph: &ContentGraph,
    host: &str,
    site_prefix: Option<&str>,
) -> SiteConfig {
    if let Some(prefix) = site_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        let wanted = format!("/{}", prefix.trim_matches('/'));
        if let Some(found) = graph
            .config
            .sites
            .iter()
            .find(|s| s.url_prefix.trim_end_matches('/') == wanted)
        {
            return found.clone();
        }
    }
    let (site, _) = SiteRouter::resolve_site(graph, host, "/");
    site
}

// =============================================================================
// Public Submission Endpoints (`POST /forms/{handle}`, `POST /api/v1/forms/{handle}`)
// =============================================================================

/// Custom `FromRequest` extractor that bridges `laravel-rust v0.7.0`'s route-level
/// `.precognitive()` middleware with Stoke's dynamic YAML Blueprint form validation.
///
/// - When `Precognition: true` is active (`request.is_precognitive()`), this extractor validates
///   the request against the form Blueprint (respecting `Precognition-Validate-Only`) without
///   executing any anti-spam consumption, DB writes, uploads, caps, or Connect dispatches.
///   Returning `Ok` causes `laravel-rust`'s handler wrapper to short-circuit with `204 No Content`
///   (`Precognition-Success: true`) before entering `submit_public`/`submit_api`.
/// - On normal requests, it passes the unconsumed [`Request`] straight to the handler so JSON,
///   URL-encoded, and RFC 7578 multipart payloads can be parsed with full Blueprint type knowledge.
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

        run_precognitive_validation(&handle, &state, request, FORCE_JSON)
            .await
            .map_err(Response::into_http)?;

        Ok(Self {
            handle,
            request: None,
        })
    }
}

/// Runs pure validation for `Precognition: true` requests (ZERO DB, upload, cap, or Connect
/// side effects). Returns `Ok(())` when validation passes so `laravel-rust` emits `204 No Content`.
async fn run_precognitive_validation(
    handle: &str,
    state: &AppState,
    request: Request,
    force_json: bool,
) -> Result<(), Response> {
    let validate_only: Option<Vec<String>> = request
        .headers()
        .get(HEADER_PRECOGNITION_VALIDATE_ONLY)
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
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
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    };

    if let Err(reason) = validate_stateless_origin(&request, &graph, &host, force_json) {
        return Err(error_response(
            true,
            true,
            StatusCode::FORBIDDEN,
            "origin_forbidden",
            &reason,
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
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
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    }

    let max_upload_bytes =
        crate::routes::web::effective_upload_limit_bytes(state.config.media.max_upload_bytes);
    let parsed = parse_submission_request(request, &form, max_upload_bytes)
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
                None,
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            )
        })?;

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
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        ));
    };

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
///
/// Supports Zero-JS `application/x-www-form-urlencoded` and `multipart/form-data` (PRG redirect
/// with signed 60s `stoke_form_flash` cookie), `Accept: application/json`, and `Precognition: true`.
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
///
/// Always responds in JSON and supports `Precognition: true` blur validation.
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

struct ParsedSubmissionBody {
    raw_fields: IndexMap<String, Vec<String>>,
    nested_fields: HashMap<String, IndexMap<String, Vec<String>>>,
    files: Vec<RawUploadedPart>,
    token: Option<String>,
    redirect: Option<String>,
    honeypot_value: Option<String>,
    captcha_response: Option<String>,
}

struct RawUploadedPart {
    field_handle: String,
    filename: String,
    bytes: Vec<u8>,
}

#[allow(clippy::too_many_lines)]
async fn handle_submission(
    handle: &str,
    state: &AppState,
    spam_cfg: &FormSpamConfig,
    webhooks: &WebhookDispatcher,
    request: Request,
    force_json: bool,
) -> Response {
    let is_precognitive = request
        .headers()
        .get(HEADER_PRECOGNITION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));

    let validate_only: Option<Vec<String>> = request
        .headers()
        .get(HEADER_PRECOGNITION_VALIDATE_ONLY)
        .and_then(|v| v.to_str().ok())
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .filter(|v: &Vec<String>| !v.is_empty());

    let wants_json = force_json || is_precognitive || request_prefers_json(&request);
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
        .map(|s| s.chars().take(256).collect::<String>());
    let exact_client_ip = Some(request.ip().to_string());
    let rate_limit_bucket = request.ip_network();

    let graph = state.content_store.load();
    let Some(form) = graph.form(handle).cloned() else {
        return error_response(
            wants_json,
            is_precognitive,
            StatusCode::NOT_FOUND,
            "not_found",
            "Form not found.",
            BTreeMap::new(),
            BTreeMap::new(),
            handle,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            current_utc(),
        );
    };

    // 1. Stateless Origin / Fetch-Metadata CSRF verification (`R11.1 §3.2`).
    if let Err(reason) = validate_stateless_origin(&request, &graph, &host, force_json) {
        return error_response(
            wants_json,
            is_precognitive,
            StatusCode::FORBIDDEN,
            "origin_forbidden",
            &reason,
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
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
            is_precognitive,
            StatusCode::UNAUTHORIZED,
            "login_required",
            "Sign in is required to submit this form.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            None,
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    // 3. Parse request body (JSON, URL-encoded, or multipart/form-data).
    let max_upload_bytes = crate::routes::web::effective_upload_limit_bytes(
        state.config.media.max_upload_bytes,
    );
    let parsed = match parse_submission_request(request, &form, max_upload_bytes).await {
        Ok(p) => p,
        Err((status, msg)) => {
            return error_response(
                wants_json,
                is_precognitive,
                status,
                "invalid_payload",
                &msg,
                BTreeMap::new(),
                BTreeMap::new(),
                &form.handle,
                None,
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }
    };

    let Some(blueprint) = graph.blueprint_for_form(&form).cloned() else {
        return error_response(
            wants_json,
            is_precognitive,
            StatusCode::INTERNAL_SERVER_ERROR,
            "missing_blueprint",
            "Form blueprint is missing.",
            BTreeMap::new(),
            BTreeMap::new(),
            &form.handle,
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    };

    // 4. Coerce raw submitted fields against Blueprint and collect safe `old` input map.
    let (mut coerced_data, mut field_errors, old_map) =
        coerce_and_validate_form_input(&graph, &blueprint, &parsed, is_precognitive);

    // 5. Precognition fast-path (`R11.1 §3.4`) — ZERO DB, upload, cap, or Connect side effects!
    if is_precognitive {
        if let Some(ref only) = validate_only {
            field_errors.retain(|k, _| {
                only.iter()
                    .any(|wanted| k == wanted || k.starts_with(&format!("{wanted}.")))
            });
        }
        return precognition_response(field_errors);
    }

    // 6. Verify `_stoke_form_sig` (mandatory on browser posts, entry-scoped forms, or min_fill > 0).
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

    // 7. Entry-scoping integrity check (`R11.1 §3.1`).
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

    // 8. Check open/close schedule BEFORE running spam/upload storage.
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
            old_map,
            &form.handle,
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    // 9. Run 5-layer FormSpamGuard (`R11.1 §4`).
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
            now,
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

    // 10. If not quarantined as silent-honeypot spam, fail fast on Blueprint validation errors.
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
            parsed.redirect.as_deref(),
            referer.as_deref(),
            &host,
            state.signing_key(),
            is_https,
            now,
        );
    }

    // 11. Persist validated private/ephemeral file uploads (skip disk writes for quarantined spam).
    let mut stored_file_ids: Vec<String> = Vec::new();
    let mut upload_records = Vec::new();
    if !is_spam && !parsed.files.is_empty() {
        let upload_svc = FormUploadService::new(state.root_dir.as_ref());
        let resolved_fields = blueprint
            .resolve_fields(&graph.fieldsets, &graph.blocks)
            .unwrap_or_default();
        let file_field_map: HashMap<String, FieldDefinition> = resolved_fields
            .into_iter()
            .filter(|rf| rf.field.field_type == FieldType::File)
            .map(|rf| (rf.field.handle.clone(), rf.field))
            .collect();

        let mut counts_per_field: HashMap<String, usize> = HashMap::new();
        let mut stored_ids_per_field: HashMap<String, Vec<String>> = HashMap::new();

        for part in &parsed.files {
            let Some(field_def) = file_field_map.get(&part.field_handle) else {
                continue;
            };
            let max_files = field_def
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
                    .entry(part.field_handle.clone())
                    .or_default()
                    .push(format!("Upload at most {max_files} file(s)."));
                break;
            }
            *count += 1;

            let mut eff_field = field_def.clone();
            if !form.store {
                // `store: false` pass-through forms force ephemeral email-only storage so no visitor
                // file stays persisted after Connect emails finish.
                eff_field.config.insert(
                    "storage_mode".to_owned(),
                    JsonValue::String(FormUploadStorageMode::EphemeralEmailOnly.as_str().to_owned()),
                );
            }

            match upload_svc
                .store_upload(
                    &form.handle,
                    &eff_field,
                    &part.filename,
                    &part.bytes,
                    None,
                )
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
                Err(err) => {
                    field_errors
                        .entry(part.field_handle.clone())
                        .or_default()
                        .push(err.to_string());
                    break;
                }
            }
        }

        if !field_errors.is_empty() {
            // Roll back any partial uploads from this request before returning 422.
            for rec in &upload_records {
                let _ = upload_svc.delete_upload_file(rec).await;
            }
            return error_response(
                wants_json,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
                "upload_failed",
                "One or more uploaded files could not be accepted.",
                field_errors,
                old_map,
                &form.handle,
                parsed.redirect.as_deref(),
                referer.as_deref(),
                &host,
                state.signing_key(),
                is_https,
                now,
            );
        }

        for (field_handle, ids) in stored_ids_per_field {
            if let Some(field_def) = file_field_map.get(&field_handle) {
                if field_def.is_multiple() {
                    coerced_data.insert(
                        field_handle,
                        FieldValue::List(ids.into_iter().map(FieldValue::String).collect()),
                    );
                } else if let Some(first) = ids.into_iter().next() {
                    coerced_data.insert(field_handle, FieldValue::String(first));
                }
            }
        }
    }

    let (site, _) = SiteRouter::resolve_site(&graph, &host, "/");
    let origin_uri = sanitize_same_origin_redirect(parsed.redirect.as_deref(), referer.as_deref(), &host);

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
                // Roll back uploaded files if cap was reached inside the transaction.
                let upload_svc = FormUploadService::new(state.root_dir.as_ref());
                for rec in &upload_records {
                    let _ = upload_svc.delete_upload_file(rec).await;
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
                    parsed.redirect.as_deref(),
                    referer.as_deref(),
                    &host,
                    state.signing_key(),
                    is_https,
                    now,
                );
            }
            Err(err) => {
                let upload_svc = FormUploadService::new(state.root_dir.as_ref());
                for rec in &upload_records {
                    let _ = upload_svc.delete_upload_file(rec).await;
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

        // Dispatch Connect rules & global `form.submitted` webhooks ONLY for clean (non-spam) submissions.
        if !is_spam {
            if let Err(err) =
                FormConnectService::dispatch_for_submission(&form, &submission, &coerced_data).await
            {
                tracing::warn!(error = %err, form = %form.handle, submission_id = %submission.submission_id, "failed dispatching Connect deliveries");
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

        // Immediate Reverb broadcast (zero PII on wire).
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
        // `store: false` pass-through mode: discard spam silently, fire Connect without inserting a row.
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
                let upload_svc = FormUploadService::new(state.root_dir.as_ref());
                for rec in &upload_records {
                    let _ = upload_svc.delete_upload_file(rec).await;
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
            let upload_svc = FormUploadService::new(state.root_dir.as_ref());
            for rec in &upload_records {
                let _ = upload_svc.delete_upload_file(rec).await;
            }
        }
    }

    // 13. Response disposition: honeypot with `silent_fake_success: false` returns 422;
    // clean submissions and silent-honeypot submissions return 200/303 success.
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

    if wants_json {
        return no_store_json(
            StatusCode::OK,
            json!({
                "ok": true,
                "form": form.handle,
                "submission_id": if is_spam { None } else { submission_public_id },
                "message": success_msg,
                "redirect_url": form.automagic.redirect_url,
            }),
        );
    }

    // Browser PRG redirect (`303 See Other`) with signed 60s `stoke_form_flash` cookie.
    let target = form
        .automagic
        .redirect_url
        .as_deref()
        .filter(|u| is_safe_configured_redirect_url(u))
        .map(str::to_owned)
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
    redirect_with_flash(&target, flash, state.signing_key(), is_https, now)
}

// =============================================================================
// Request Parsing, Coercion & Blueprint Validation
// =============================================================================

async fn parse_submission_request(
    request: Request,
    form: &FormConfig,
    max_multipart_bytes: usize,
) -> Result<ParsedSubmissionBody, (StatusCode, String)> {
    let raw_ct = request
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let ct = raw_ct.to_ascii_lowercase();

    let mut raw_fields: IndexMap<String, Vec<String>> = IndexMap::new();
    let mut nested_fields: HashMap<String, IndexMap<String, Vec<String>>> = HashMap::new();
    let mut files: Vec<RawUploadedPart> = Vec::new();
    let mut token: Option<String> = None;
    let mut redirect: Option<String> = None;
    let mut honeypot_value: Option<String> = None;
    let mut captcha_response: Option<String> = None;

    let hp_name = form.spam.honeypot_field.as_str();

    if ct.starts_with("application/json") {
        let body = to_bytes(request.into_http().into_body(), MAX_NON_MULTIPART_FORM_BYTES)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large.".to_owned()))?;
        let parsed: JsonValue = serde_json::from_slice(&body)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Malformed JSON payload.".to_owned()))?;
        let Some(obj) = parsed.as_object() else {
            return Err((StatusCode::BAD_REQUEST, "Expected JSON object payload.".to_owned()));
        };
        for (k, v) in obj {
            if k == "_stoke_form_sig" {
                token = v.as_str().map(str::to_owned);
            } else if k == "_stoke_redirect" {
                redirect = v.as_str().map(str::to_owned);
            } else if k == hp_name {
                honeypot_value = json_scalar_to_string(v);
            } else if matches!(
                k.as_str(),
                "cf-turnstile-response" | "h-captcha-response" | "altcha" | "_captcha_token"
            ) {
                if let Some(s) = v.as_str().filter(|s| !s.trim().is_empty()) {
                    captcha_response = Some(s.to_owned());
                }
            } else if let Some(inner) = v.as_object() {
                let entry = nested_fields.entry(k.clone()).or_default();
                for (ck, cv) in inner {
                    insert_json_field_values(entry, ck, cv);
                }
            } else {
                insert_json_field_values(&mut raw_fields, k, v);
            }
        }
    } else if ct.starts_with("multipart/form-data") {
        let boundary = extract_multipart_boundary(&raw_ct).ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                "Missing multipart boundary parameter.".to_owned(),
            )
        })?;
        let body = to_bytes(request.into_http().into_body(), max_multipart_bytes)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Uploaded form payload exceeded limit.".to_owned()))?;

        parse_multipart_parts(
            &body,
            &boundary,
            hp_name,
            &mut raw_fields,
            &mut nested_fields,
            &mut files,
            &mut token,
            &mut redirect,
            &mut honeypot_value,
            &mut captcha_response,
        )?;
    } else {
        // Default: `application/x-www-form-urlencoded`
        let body = to_bytes(request.into_http().into_body(), MAX_NON_MULTIPART_FORM_BYTES)
            .await
            .map_err(|_| (StatusCode::PAYLOAD_TOO_LARGE, "Request body too large.".to_owned()))?;
        for (k, v) in url::form_urlencoded::parse(&body) {
            route_form_kv(
                &k,
                v.into_owned(),
                hp_name,
                &mut raw_fields,
                &mut nested_fields,
                &mut token,
                &mut redirect,
                &mut honeypot_value,
                &mut captcha_response,
            );
        }
    }

    Ok(ParsedSubmissionBody {
        raw_fields,
        nested_fields,
        files,
        token,
        redirect,
        honeypot_value,
        captcha_response,
    })
}

fn extract_multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim().eq_ignore_ascii_case("boundary")
        {
            let cleaned = v.trim().trim_matches('"').trim();
            if !cleaned.is_empty() && cleaned.len() <= 200 {
                return Some(cleaned.to_owned());
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn parse_multipart_parts(
    body: &[u8],
    boundary: &str,
    hp_name: &str,
    raw_fields: &mut IndexMap<String, Vec<String>>,
    nested_fields: &mut HashMap<String, IndexMap<String, Vec<String>>>,
    files: &mut Vec<RawUploadedPart>,
    token: &mut Option<String>,
    redirect: &mut Option<String>,
    honeypot_value: &mut Option<String>,
    captcha_response: &mut Option<String>,
) -> Result<(), (StatusCode, String)> {
    let delim = format!("--{boundary}");
    let delim_bytes = delim.as_bytes();
    let mut positions = Vec::new();
    let mut search_from = 0usize;
    while search_from + delim_bytes.len() <= body.len() {
        if let Some(rel) = find_subsequence(&body[search_from..], delim_bytes) {
            let pos = search_from + rel;
            let line_anchored = pos == 0 || body[pos - 1] == b'\n';
            if line_anchored {
                positions.push(pos);
            }
            search_from = pos + delim_bytes.len();
        } else {
            break;
        }
    }

    if positions.len() < 2 {
        return Err((
            StatusCode::BAD_REQUEST,
            "Malformed multipart form body.".to_owned(),
        ));
    }

    let mut parts_seen = 0usize;
    for pair in positions.windows(2) {
        let start_after_delim = pair[0] + delim_bytes.len();
        let next_delim = pair[1];
        if start_after_delim >= next_delim {
            continue;
        }
        let mut part = &body[start_after_delim..next_delim];
        if part.starts_with(b"--") {
            break;
        }
        if let Some(stripped) = part.strip_prefix(b"\r\n") {
            part = stripped;
        } else if let Some(stripped) = part.strip_prefix(b"\n") {
            part = stripped;
        }
        if let Some(stripped) = part.strip_suffix(b"\r\n") {
            part = stripped;
        } else if let Some(stripped) = part.strip_suffix(b"\n") {
            part = stripped;
        }

        let (header_bytes, value_bytes) = if let Some(idx) = find_subsequence(part, b"\r\n\r\n") {
            (&part[..idx], &part[idx + 4..])
        } else if let Some(idx) = find_subsequence(part, b"\n\n") {
            (&part[..idx], &part[idx + 2..])
        } else {
            continue;
        };

        parts_seen += 1;
        if parts_seen > MAX_MULTIPART_PARTS {
            return Err((
                StatusCode::PAYLOAD_TOO_LARGE,
                "Too many multipart fields.".to_owned(),
            ));
        }

        let header_str = std::str::from_utf8(header_bytes).unwrap_or("");
        let (field_name, filename) = parse_content_disposition(header_str);
        let Some(raw_name) = field_name.filter(|s| !s.is_empty()) else {
            continue;
        };

        if let Some(fname) = filename {
            let clean_name = raw_name.strip_suffix("[]").unwrap_or(&raw_name).to_owned();
            if !fname.trim().is_empty() {
                files.push(RawUploadedPart {
                    field_handle: clean_name,
                    filename: fname,
                    bytes: value_bytes.to_vec(),
                });
            }
            continue;
        }

        let text = std::str::from_utf8(value_bytes)
            .map_err(|_| (StatusCode::BAD_REQUEST, "Invalid UTF-8 form field.".to_owned()))?
            .to_owned();
        route_form_kv(
            &raw_name,
            text,
            hp_name,
            raw_fields,
            nested_fields,
            token,
            redirect,
            honeypot_value,
            captcha_response,
        );
    }

    Ok(())
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_content_disposition(headers: &str) -> (Option<String>, Option<String>) {
    let mut name = None;
    let mut filename = None;
    for line in headers.lines() {
        let Some((h_name, h_val)) = line.split_once(':') else {
            continue;
        };
        if !h_name.trim().eq_ignore_ascii_case("content-disposition") {
            continue;
        }
        for param in h_val.split(';').skip(1) {
            let Some((k, v)) = param.trim().split_once('=') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().trim_matches('"').to_owned();
            if key == "name" {
                name = Some(val);
            } else if key == "filename" {
                filename = Some(val);
            }
        }
    }
    (name, filename)
}

#[allow(clippy::too_many_arguments)]
fn route_form_kv(
    raw_key: &str,
    val: String,
    hp_name: &str,
    raw_fields: &mut IndexMap<String, Vec<String>>,
    nested_fields: &mut HashMap<String, IndexMap<String, Vec<String>>>,
    token: &mut Option<String>,
    redirect: &mut Option<String>,
    honeypot_value: &mut Option<String>,
    captcha_response: &mut Option<String>,
) {
    if raw_key == "_stoke_form_sig" {
        *token = Some(val);
        return;
    }
    if raw_key == "_stoke_redirect" {
        *redirect = Some(val);
        return;
    }
    if raw_key == hp_name {
        *honeypot_value = Some(val);
        return;
    }
    if matches!(
        raw_key,
        "cf-turnstile-response" | "h-captcha-response" | "altcha" | "_captcha_token"
    ) {
        if !val.trim().is_empty() {
            *captcha_response = Some(val);
        }
        return;
    }

    // Group syntax `group[child]` or `group[child][]`.
    if let Some((parent, rest)) = raw_key.split_once('[')
        && let Some(child_raw) = rest.strip_suffix(']').or_else(|| rest.strip_suffix("][]"))
        && !parent.is_empty()
        && !child_raw.is_empty()
    {
        nested_fields
            .entry(parent.to_owned())
            .or_default()
            .entry(child_raw.to_owned())
            .or_default()
            .push(val);
        return;
    }

    let clean_key = raw_key.strip_suffix("[]").unwrap_or(raw_key);
    raw_fields
        .entry(clean_key.to_owned())
        .or_default()
        .push(val);
}

fn insert_json_field_values(target: &mut IndexMap<String, Vec<String>>, key: &str, val: &JsonValue) {
    let clean = key.strip_suffix("[]").unwrap_or(key).to_owned();
    match val {
        JsonValue::Null => {}
        JsonValue::Array(arr) => {
            let vals: Vec<String> = arr.iter().filter_map(json_scalar_to_string).collect();
            target.insert(clean, vals);
        }
        other => {
            if let Some(s) = json_scalar_to_string(other) {
                target.entry(clean).or_default().push(s);
            }
        }
    }
}

fn json_scalar_to_string(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

type CoercedFormResult = (
    IndexMap<String, FieldValue>,
    BTreeMap<String, Vec<String>>,
    BTreeMap<String, JsonValue>,
);

fn coerce_and_validate_form_input(
    graph: &ContentGraph,
    blueprint: &Blueprint,
    parsed: &ParsedSubmissionBody,
    is_precognitive: bool,
) -> CoercedFormResult {
    let mut data: IndexMap<String, FieldValue> = IndexMap::new();
    let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut old_map: BTreeMap<String, JsonValue> = BTreeMap::new();

    let resolved = blueprint
        .resolve_fields(&graph.fieldsets, &graph.blocks)
        .unwrap_or_default();

    for ResolvedField { field, .. } in &resolved {
        coerce_single_field(
            field,
            &parsed.raw_fields,
            &parsed.nested_fields,
            &parsed.files,
            None,
            is_precognitive,
            &mut data,
            &mut errors,
            &mut old_map,
        );
    }

    // Prune conditionally hidden fields before validation (parity with CP `BlueprintForm`).
    let snapshot_root = data.clone();
    for ResolvedField { field, .. } in &resolved {
        if !field.is_visible(&snapshot_root) {
            data.shift_remove(&field.handle);
            errors.remove(&field.handle);
        }
    }

    let ctx = ValidationContext {
        file: format!("content/forms/{}.yaml", blueprint.handle),
        site: "default".to_owned(),
        collection: None,
        entry_id: None,
        fieldsets: &graph.fieldsets,
        blocks: &graph.blocks,
        referential: None,
        strict: false,
        allow_unknown_fields: false,
    };
    let diags = validate_data(blueprint, &data, &ctx);
    for diag in diags {
        if diag.severity != stoke_core::validation::DiagnosticSeverity::Error {
            continue;
        }
        let key = diag
            .field_path
            .as_deref()
            .unwrap_or("_form")
            .strip_prefix("data.")
            .unwrap_or(diag.field_path.as_deref().unwrap_or("_form"))
            .to_owned();
        errors.entry(key).or_default().push(diag.message);
    }

    (data, errors, old_map)
}

#[allow(clippy::too_many_arguments)]
fn coerce_single_field(
    field: &FieldDefinition,
    raw_fields: &IndexMap<String, Vec<String>>,
    nested_fields: &HashMap<String, IndexMap<String, Vec<String>>>,
    files: &[RawUploadedPart],
    prefix: Option<&str>,
    is_precognitive: bool,
    out_data: &mut IndexMap<String, FieldValue>,
    errors: &mut BTreeMap<String, Vec<String>>,
    old_map: &mut BTreeMap<String, JsonValue>,
) {
    let err_key = match prefix {
        Some(p) => format!("{p}.{}", field.handle),
        None => field.handle.clone(),
    };

    match field.field_type {
        FieldType::Group => {
            let empty_map = IndexMap::new();
            let child_raw = nested_fields.get(&field.handle).unwrap_or(&empty_map);
            let mut group_data = IndexMap::new();
            let mut group_old = BTreeMap::new();
            let children: Vec<FieldDefinition> = field
                .config
                .get("fields")
                .and_then(|raw| serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()).ok())
                .map(|entries| {
                    entries
                        .into_iter()
                        .filter_map(|e| match e {
                            BlueprintFieldEntry::Inline(def) => Some(def),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default();
            for child in &children {
                coerce_single_field(
                    child,
                    child_raw,
                    nested_fields,
                    files,
                    Some(&err_key),
                    is_precognitive,
                    &mut group_data,
                    errors,
                    &mut group_old,
                );
            }
            if !group_data.is_empty() {
                out_data.insert(field.handle.clone(), FieldValue::Map(group_data));
            }
            if !group_old.is_empty() {
                let mut map = JsonMap::new();
                for (k, v) in group_old {
                    map.insert(k, v);
                }
                old_map.insert(field.handle.clone(), JsonValue::Object(map));
            }
        }
        FieldType::Toggle => {
            let raw_first = raw_fields
                .get(&field.handle)
                .and_then(|v| v.last())
                .map(|s| s.trim().to_ascii_lowercase());
            let b = matches!(
                raw_first.as_deref(),
                Some("true" | "1" | "yes" | "on")
            );
            out_data.insert(field.handle.clone(), FieldValue::Bool(b));
            old_map.insert(field.handle.clone(), JsonValue::Bool(b));
        }
        FieldType::Number => {
            let raw_str = raw_fields
                .get(&field.handle)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            if !raw_str.is_empty() {
                old_map.insert(
                    field.handle.clone(),
                    JsonValue::String(raw_str.to_owned()),
                );
                if let Ok(i) = raw_str.parse::<i64>() {
                    out_data.insert(field.handle.clone(), FieldValue::Integer(i));
                } else if let Ok(f) = raw_str.parse::<f64>()
                    && f.is_finite()
                {
                    out_data.insert(field.handle.clone(), FieldValue::Float(f));
                } else {
                    errors
                        .entry(err_key)
                        .or_default()
                        .push("Enter a valid number.".to_owned());
                }
            }
        }
        FieldType::Checkboxes => {
            let vals: Vec<String> = raw_fields
                .get(&field.handle)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !vals.is_empty() {
                old_map.insert(field.handle.clone(), json!(vals));
                out_data.insert(
                    field.handle.clone(),
                    FieldValue::List(vals.into_iter().map(FieldValue::String).collect()),
                );
            }
        }
        FieldType::Select if field.is_multiple() => {
            let vals: Vec<String> = raw_fields
                .get(&field.handle)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !vals.is_empty() {
                old_map.insert(field.handle.clone(), json!(vals));
                out_data.insert(
                    field.handle.clone(),
                    FieldValue::List(vals.into_iter().map(FieldValue::String).collect()),
                );
            }
        }
        FieldType::Date
            if field.config.get("mode").and_then(JsonValue::as_str) == Some("range") =>
        {
            let start_key = format!("{}_start", field.handle);
            let end_key = format!("{}_end", field.handle);
            let start_v = raw_fields
                .get(&start_key)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            let end_v = raw_fields
                .get(&end_key)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            let combined = if !start_v.is_empty() || !end_v.is_empty() {
                format!("{start_v}..{end_v}")
            } else {
                raw_fields
                    .get(&field.handle)
                    .and_then(|v| v.first())
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default()
            };
            if !combined.is_empty() {
                old_map.insert(field.handle.clone(), JsonValue::String(combined.clone()));
                // Store start date as valid ISO date when range is complete; full range string preserved.
                out_data.insert(field.handle.clone(), FieldValue::String(combined));
            }
        }
        FieldType::File => {
            // Never put file payloads into `old_map`.
            let matching_files: Vec<&RawUploadedPart> = files
                .iter()
                .filter(|f| f.field_handle == field.handle)
                .collect();
            if !matching_files.is_empty() {
                let names: Vec<FieldValue> = matching_files
                    .iter()
                    .map(|f| FieldValue::String(f.filename.clone()))
                    .collect();
                if field.is_multiple() {
                    out_data.insert(field.handle.clone(), FieldValue::List(names));
                } else if let Some(first) = names.into_iter().next() {
                    out_data.insert(field.handle.clone(), first);
                }
            } else if is_precognitive
                && let Some(vals) = raw_fields.get(&field.handle)
                && !vals.is_empty()
            {
                // Precognition JSON blur requests send filename(s) rather than raw bytes.
                let non_empty: Vec<FieldValue> = vals
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| FieldValue::String(s.to_owned()))
                    .collect();
                if !non_empty.is_empty() {
                    if field.is_multiple() {
                        out_data.insert(field.handle.clone(), FieldValue::List(non_empty));
                    } else if let Some(first) = non_empty.into_iter().next() {
                        out_data.insert(field.handle.clone(), first);
                    }
                }
            }
        }
        _ => {
            let raw_str = raw_fields
                .get(&field.handle)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            if !raw_str.is_empty() {
                old_map.insert(field.handle.clone(), JsonValue::String(raw_str.to_owned()));
                out_data.insert(
                    field.handle.clone(),
                    FieldValue::String(raw_str.to_owned()),
                );
            }
        }
    }
}

// =============================================================================
// Stateless CSRF / Origin, Safe Redirect & Read-Only Session Login Check
// =============================================================================

fn validate_stateless_origin(
    request: &Request,
    graph: &ContentGraph,
    request_host: &str,
    is_api_route: bool,
) -> Result<(), String> {
    let config = laravel::config();
    let include_loopback = matches!(config.app.env, Environment::Local | Environment::Testing);

    let mut allowed_rules: Vec<OriginRule> = Vec::new();
    if let Some((host_only, explicit_port)) = parse_authority(request_host) {
        let port_rule = match explicit_port {
            Some(p) => AllowedPort::Exact(p),
            None => AllowedPort::Any,
        };
        allowed_rules.push(OriginRule::Tuple {
            scheme: "http".to_owned(),
            host: host_only.clone(),
            port: port_rule,
        });
        allowed_rules.push(OriginRule::Tuple {
            scheme: "https".to_owned(),
            host: host_only,
            port: port_rule,
        });
    }
    if let Some(rule) = parse_origin_from_url(&config.app.url) {
        allowed_rules.push(rule);
    }
    for site in &graph.config.sites {
        if let Some(rule) = parse_origin_from_url(&site.url) {
            allowed_rules.push(rule);
        }
    }
    for cors_origin in &graph.config.mcp.allowed_origins {
        if let Some(rule) = crate::http::origin::parse_allowed_origin_rule(cors_origin, false) {
            allowed_rules.push(rule);
        }
    }
    if include_loopback {
        for lh in ["localhost", "127.0.0.1", "::1"] {
            allowed_rules.push(OriginRule::Tuple {
                scheme: "http".to_owned(),
                host: lh.to_owned(),
                port: AllowedPort::Any,
            });
            allowed_rules.push(OriginRule::Tuple {
                scheme: "https".to_owned(),
                host: lh.to_owned(),
                port: AllowedPort::Any,
            });
        }
    }

    let origin_header = request
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    // Check `Sec-Fetch-Site` when present.
    if let Some(sfs) = request
        .headers()
        .get(HEADER_SEC_FETCH_SITE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        && sfs == "cross-site"
    {
        let origin_allowed = origin_header
            .and_then(|o| parse_origin_header(o, false))
            .is_some_and(|parsed| allowed_rules.iter().any(|r| r.matches(&parsed)));
        if !origin_allowed {
            return Err("Cross-site form submission rejected.".to_owned());
        }
    }

    if let Some(raw_origin) = origin_header {
        let Some(parsed) = parse_origin_header(raw_origin, false) else {
            return Err("Invalid request Origin header.".to_owned());
        };
        if !allowed_rules.iter().any(|r| r.matches(&parsed)) {
            return Err("Request Origin is not allowed.".to_owned());
        }
        return Ok(());
    }

    // If `Origin` is absent on browser form posts (not JSON API), check `Referer` when present.
    if !is_api_route
        && let Some(raw_ref) = request
            .headers()
            .get(REFERER)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        && let Ok(parsed_url) = url::Url::parse(raw_ref)
        && let Some(ref_host) = parsed_url.host_str()
    {
        let scheme = parsed_url.scheme().to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return Err("Invalid Referer scheme.".to_owned()),
        };
        let parsed = ParsedOrigin::Tuple {
            scheme,
            host: ref_host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_ascii_lowercase(),
            effective_port: parsed_url.port().unwrap_or(default_port),
        };
        if !allowed_rules.iter().any(|r| r.matches(&parsed)) {
            return Err("Cross-origin Referer rejected.".to_owned());
        }
    }

    Ok(())
}

/// Validates a redirect path strictly as same-origin relative (`/foo/bar`) to prevent open redirects.
fn sanitize_same_origin_redirect(
    explicit_redirect: Option<&str>,
    referer: Option<&str>,
    request_host: &str,
) -> Option<String> {
    if let Some(raw) = explicit_redirect.map(str::trim).filter(|s| !s.is_empty())
        && is_safe_relative_path(raw)
    {
        return Some(raw.to_owned());
    }

    if let Some(raw_ref) = referer.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(parsed) = url::Url::parse(raw_ref)
        && let Some(ref_host) = parsed.host_str()
        && let Some((req_host_only, _)) = parse_authority(request_host)
        && ref_host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .eq_ignore_ascii_case(&req_host_only)
    {
        let candidate = match parsed.query() {
            Some(q) if !q.is_empty() => format!("{}?{q}", parsed.path()),
            _ => parsed.path().to_owned(),
        };
        if is_safe_relative_path(&candidate) {
            return Some(candidate);
        }
    }

    None
}

fn is_safe_relative_path(raw: &str) -> bool {
    raw.starts_with('/')
        && !raw.starts_with("//")
        && !raw.contains('\\')
        && !raw.chars().any(char::is_control)
}

fn is_safe_configured_redirect_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return false;
    }
    if is_safe_relative_path(trimmed) {
        return true;
    }
    url::Url::parse(trimmed).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Read-only lookup of an authenticated user ID from an existing encrypted Laravel session cookie
/// WITHOUT starting a session or emitting any `Set-Cookie` header to anonymous visitors.
///
/// Cryptographically verifies `laravel-rust`'s `HMAC-SHA1(key, cookie_name || "v2")|` cookie-name
/// binding prefix across all configured encrypter keys so an encrypted cookie minted under another
/// name can never spoof a session ID.
async fn resolve_authenticated_user_id_readonly(request: &Request) -> Option<i64> {
    let config = laravel::config();
    let cookie_name = config.session.cookie.as_str();
    let raw_cookie = extract_raw_cookie(request.headers(), cookie_name)?;
    let decoded_cookie = url::form_urlencoded::parse(format!("v={raw_cookie}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or(raw_cookie);

    let encrypter = request.encrypter().ok()?;
    let decrypted = encrypter.decrypt_string(&decoded_cookie).ok()?;
    let (prefix_hex, value) = decrypted.split_once('|')?;
    let expected_match = encrypter.keys().any(|key| {
        let expected = laravel_cookie_prefix_hex(cookie_name, key);
        bool::from(prefix_hex.as_bytes().ct_eq(expected.as_bytes()))
    });
    if !expected_match {
        return None;
    }

    match config.session.driver {
        SessionDriver::Database => {
            if value.is_empty() || value.len() > 128 || !value.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let lifetime_secs = config.session.lifetime.as_secs();
            let cutoff = laravel::now().timestamp()
                - std::time::Duration::from_secs(lifetime_secs);
            let uid: Option<i64> = db::table(config.session.table.as_str())
                .filter(col("id").eq(value) & col("last_activity").ge(cutoff))
                .value("user_id")
                .await
                .ok()
                .flatten();
            let uid = uid?;
            // Confirm user still exists in `users`.
            let exists = User::query().filter(User::id.eq(uid)).exists().await.ok()?;
            exists.then_some(uid)
        }
        SessionDriver::Cookie => {
            let payload: JsonValue = serde_json::from_str(value).ok()?;
            let data = payload.get("data")?;
            let uid = data
                .get("_auth")
                .and_then(|a| a.get("web"))
                .and_then(|w| w.get("id"))
                .or_else(|| data.get("_auth.web.id"))
                .and_then(JsonValue::as_i64)?;
            let exists = User::query().filter(User::id.eq(uid)).exists().await.ok()?;
            exists.then_some(uid)
        }
        _ => None,
    }
}

// =============================================================================
// Response Builders & Helpers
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

    let target = sanitize_same_origin_redirect(explicit_redirect, referer, host)
        .unwrap_or_else(|| format!("/f/{form_handle}"));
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
    let mut resp = StatusCode::SEE_OTHER.into_response();
    let headers = resp.headers_mut();
    if let Ok(loc) = HeaderValue::from_str(target) {
        headers.insert(LOCATION, loc);
    }
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    if let Some(signed) = sign_flash_cookie(signing_key, flash, now) {
        let secure_flag = if is_https { "; Secure" } else { "" };
        let cookie_val = format!(
            "{FORM_FLASH_COOKIE_NAME}={signed}; Path=/; HttpOnly; SameSite=Lax; Max-Age={FORM_FLASH_TTL_SECS}{secure_flag}"
        );
        if let Ok(hdr) = HeaderValue::from_str(&cookie_val) {
            headers.append(SET_COOKIE, hdr);
        }
    }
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

fn is_https_request(request: &Request) -> bool {
    request
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("https"))
        || laravel::config()
            .app
            .url
            .trim()
            .to_ascii_lowercase()
            .starts_with("https://")
}

fn extract_query_param(query: Option<&str>, name: &str) -> Option<String> {
    let q = query?;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

fn is_published_public_entry(graph: &ContentGraph, entry_id: &str, now: DateTime<Utc>) -> bool {
    graph
        .entries_by_id
        .get(entry_id)
        .is_some_and(|entry| {
            entry.status == EntryStatus::Published && entry.published_at.is_none_or(|dt| dt <= now)
        })
}

fn current_utc() -> DateTime<Utc> {
    crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())
        .unwrap_or_else(|_| Utc::now())
}

/// Computes `hex(HMAC-SHA1(key, cookie_name || "v2"))` matching `laravel-rust-http`'s
/// `EncryptCookies` cookie-name binding prefix.
fn laravel_cookie_prefix_hex(cookie_name: &str, key: &[u8]) -> String {
    let mut msg = Vec::with_capacity(cookie_name.len() + 2);
    msg.extend_from_slice(cookie_name.as_bytes());
    msg.extend_from_slice(b"v2");
    hex::encode(hmac_sha1(key, &msg))
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1_digest(key);
        key_block[..20].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= key_block[i];
        opad[i] ^= key_block[i];
    }

    let mut inner = Vec::with_capacity(64 + message.len());
    inner.extend_from_slice(&ipad);
    inner.extend_from_slice(message);
    let inner_hash = sha1_digest(&inner);

    let mut outer = [0u8; 84];
    outer[..64].copy_from_slice(&opad);
    outer[64..].copy_from_slice(&inner_hash);
    sha1_digest(&outer)
}

fn sha1_digest(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha1_matches_rfc_2202_test_vector_2() {
        // RFC 2202 Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha1(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(hex::encode(mac), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[test]
    fn cookie_prefix_binds_cookie_name_distinctly() {
        let key = [7u8; 32];
        let sess = laravel_cookie_prefix_hex("laravel_session", &key);
        let other = laravel_cookie_prefix_hex("xsrf_token", &key);
        assert_eq!(sess.len(), 40);
        assert_ne!(sess, other);
    }

    #[test]
    fn redirect_sanitizers_block_open_redirects_and_control_chars() {
        assert_eq!(
            sanitize_same_origin_redirect(Some("//evil.example/phish"), None, "example.com"),
            None
        );
        assert_eq!(
            sanitize_same_origin_redirect(Some("https://evil.example"), None, "example.com"),
            None
        );
        assert_eq!(
            sanitize_same_origin_redirect(
                None,
                Some("https://example.com/events/workshop?tab=rsvp"),
                "example.com",
            ),
            Some("/events/workshop?tab=rsvp".to_owned())
        );
        assert!(!is_safe_configured_redirect_url("javascript:alert(1)"));
        assert!(!is_safe_configured_redirect_url(
            "https://example.com/ok\r\nSet-Cookie: a=b"
        ));
        assert!(is_safe_configured_redirect_url("https://example.com/thanks"));
        assert!(is_safe_configured_redirect_url("/thanks"));
    }

    #[test]
    fn multipart_parser_ignores_midline_boundary_and_keeps_empty_named_file() {
        let boundary = "StokeBnd";
        let payload = concat!(
            "--StokeBnd\r\n",
            "Content-Disposition: form-data; name=\"message\"\r\n\r\n",
            "Line with --StokeBnd inside text\r\n",
            "--StokeBnd\r\n",
            "Content-Disposition: form-data; name=\"doc\"; filename=\"empty.pdf\"\r\n\r\n",
            "\r\n",
            "--StokeBnd--\r\n",
        );
        let mut raw = IndexMap::new();
        let mut nested = HashMap::new();
        let mut files = Vec::new();
        let (mut tok, mut redir, mut hp, mut cap) = (None, None, None, None);

        parse_multipart_parts(
            payload.as_bytes(),
            boundary,
            "_hp_website",
            &mut raw,
            &mut nested,
            &mut files,
            &mut tok,
            &mut redir,
            &mut hp,
            &mut cap,
        )
        .unwrap();

        assert_eq!(
            raw.get("message").and_then(|v| v.first()).map(String::as_str),
            Some("Line with --StokeBnd inside text")
        );
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].filename, "empty.pdf");
        assert!(files[0].bytes.is_empty());
    }
}
