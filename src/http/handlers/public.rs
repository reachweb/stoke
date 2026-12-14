//! Stateless catch-all public delivery handler and signed draft preview overlay engine (`T2.4`).
//!
//! Designed to be mounted via `route.fallback(public::resolve)` inside `routing.routes(...)`
//! so anonymous public site traffic runs with **zero session, zero CSRF, zero Inertia JS,
//! and zero SPA script injection**:
//! - Lock-free `ContentStore::load()` reads on every request.
//! - Multi-site URI resolution (`SiteRouter`) + 7-layer `DataCascade` + lazy `LazyCascadeContext`.
//! - Constant-time HMAC-SHA256 draft preview tokens (`?preview_token=...`) supporting both
//!   stateless draft previews and transient in-memory `Entry` overlays (`PreviewOverlayStore`)
//!   with zero disk writes and zero mutation of the live `ContentStore`.
//! - Strong BLAKE3 `ETag` + `If-None-Match` (`304 Not Modified`) for public responses, disabled
//!   on preview renders (`Cache-Control: no-store, private`, `X-Robots-Tag: noindex, nofollow`).
//! - Custom `errors/404.html` / `404.html` and `errors/500.html` / `500.html` templates with
//!   clean built-in semantic HTML fallbacks that never leak internal errors.

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use indexmap::IndexMap;
use laravel::container::Inject;
use laravel::http::header::{
    ALLOW, CACHE_CONTROL, CONTENT_TYPE, ETAG, HOST, HeaderName, HeaderValue, IF_NONE_MATCH,
    X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Method, Request, Response, StatusCode};
use minijinja::value::{Enumerator, Object, ObjectRepr};
use minijinja::{Error as MiniJinjaError, ErrorKind as MiniJinjaErrorKind, State as MiniJinjaState, Value as MiniJinjaValue};
use sha2::Sha256;
use stoke_core::augment::Augmenter;
use stoke_core::models::Entry;
use stoke_core::store::{ContentGraph, normalize_uri};
use stoke_templates::{CascadeRequest, DataCascade, LazyCascadeContext, LazyEntry, RenderScope, RouteMatch};

use crate::state::{AppState, PreviewOverlay};

type HmacSha256 = Hmac<Sha256>;

/// Domain separation prefix included in every draft/overlay preview HMAC-SHA256 message.
const PREVIEW_SIGNING_DOMAIN: &str = "stoke-preview-v1";

/// Query parameter carrying a signed draft or overlay preview token.
const PREVIEW_TOKEN_QUERY_KEY: &str = "preview_token";

/// Maximum accepted byte length for an overlay `token_id`.
const MAX_PREVIEW_TOKEN_ID_LEN: usize = 128;

/// HTTP header name for search engine indexing directives (`X-Robots-Tag`).
const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");

/// Ordered candidate templates for HTTP 404 Not Found responses.
const NOT_FOUND_TEMPLATES: &[&str] = &["errors/404.html", "404.html"];

/// Ordered candidate templates for HTTP 500 Internal Server Error responses.
const INTERNAL_ERROR_TEMPLATES: &[&str] = &["errors/500.html", "500.html"];

/// Built-in semantic HTML fallback emitted when no custom 404 template exists (or fails to render).
const FALLBACK_404_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex, nofollow">
  <title>404 Not Found</title>
</head>
<body>
  <main>
    <h1>404 Not Found</h1>
    <p>The requested page could not be found.</p>
  </main>
</body>
</html>
"#;

/// Built-in semantic HTML fallback emitted when no custom 500 template exists (or fails to render).
const FALLBACK_500_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex, nofollow">
  <title>500 Internal Server Error</title>
</head>
<body>
  <main>
    <h1>500 Internal Server Error</h1>
    <p>Something went wrong while rendering this page.</p>
  </main>
</body>
</html>
"#;

// =============================================================================
// Signed Draft Preview & In-Memory Overlay Helpers
// =============================================================================

/// Signs a stateless draft preview token authorizing preview of an existing draft or future-dated
/// entry at exact `(site, normalized_uri)` until `expires_at`.
///
/// Format: `<exp_unix_secs>.<hmac_sha256_hex>`.
#[must_use]
pub fn sign_draft_preview_token(
    signing_key: &[u8],
    site: &str,
    uri: &str,
    expires_at: DateTime<Utc>,
) -> String {
    let exp = expires_at.timestamp();
    let msg = draft_preview_signing_message(site, uri, exp);
    let sig = compute_hmac_hex(signing_key, &msg);
    format!("{exp}.{sig}")
}

/// Verifies a stateless draft preview token for `(site, uri)` at `now` in constant time.
///
/// Fails closed when `signing_key` is empty, the token is malformed or expired, or the HMAC
/// signature does not match `(site, normalized_uri)`.
#[must_use]
pub fn verify_draft_preview_token(
    signing_key: &[u8],
    token: &str,
    site: &str,
    uri: &str,
    now: DateTime<Utc>,
) -> bool {
    if signing_key.is_empty() {
        return false;
    }

    let Some((exp_str, sig_hex)) = token.split_once('.') else {
        return false;
    };
    if sig_hex.contains('.') {
        return false;
    }

    let Ok(exp) = exp_str.parse::<i64>() else {
        return false;
    };
    if now.timestamp() > exp {
        return false;
    }

    let msg = draft_preview_signing_message(site, uri, exp);
    verify_hmac_hex(signing_key, &msg, sig_hex)
}

/// Signs a transient in-memory preview overlay token (`<token_id>.<exp>.<sig_hex>`).
#[must_use]
pub fn sign_preview_overlay_token(
    signing_key: &[u8],
    token_id: &str,
    expires_at: DateTime<Utc>,
) -> String {
    let exp = expires_at.timestamp();
    let msg = overlay_preview_signing_message(token_id, exp);
    let sig = compute_hmac_hex(signing_key, &msg);
    format!("{token_id}.{exp}.{sig}")
}

/// Verifies a signed preview overlay token (`<token_id>.<exp>.<sig_hex>`) at `now` in constant
/// time, returning the verified `token_id` on success.
///
/// Fails closed when `signing_key` is empty, `token_id` is invalid, the token is expired, or the
/// HMAC signature does not match.
#[must_use]
pub fn verify_preview_overlay_token<'a>(
    signing_key: &[u8],
    token: &'a str,
    now: DateTime<Utc>,
) -> Option<&'a str> {
    if signing_key.is_empty() {
        return None;
    }

    let mut parts = token.split('.');
    let token_id = parts.next()?;
    let exp_str = parts.next()?;
    let sig_hex = parts.next()?;
    if parts.next().is_some() {
        return None;
    }

    if !is_valid_token_id(token_id) {
        return None;
    }

    let exp = exp_str.parse::<i64>().ok()?;
    if now.timestamp() > exp {
        return None;
    }

    let msg = overlay_preview_signing_message(token_id, exp);
    if verify_hmac_hex(signing_key, &msg, sig_hex) {
        Some(token_id)
    } else {
        None
    }
}

/// Stores a transient in-memory [`Entry`] preview overlay in [`AppState::preview_store`] without
/// touching disk or mutating [`AppState::content_store`], returning a signed
/// `<token_id>.<exp>.<sig_hex>` token valid for `ttl`.
#[must_use]
pub fn register_preview_overlay(state: &AppState, entry: Entry, ttl: Duration) -> String {
    let token_id = ulid::Ulid::new().to_string();
    let expires_at = Utc::now() + ttl;
    let site = Some(entry.site.clone());
    let uri = entry.uri.as_deref().map(normalize_uri);

    state.preview_store.insert(PreviewOverlay {
        token_id: token_id.clone(),
        site,
        uri,
        entry: Some(Arc::new(entry)),
        expires_at,
    });

    sign_preview_overlay_token(state.signing_key(), &token_id, expires_at)
}

fn draft_preview_signing_message(site: &str, uri: &str, exp: i64) -> String {
    let normalized_site = site.trim();
    let normalized_uri = normalize_uri(uri);
    format!("{PREVIEW_SIGNING_DOMAIN}\ndraft\n{normalized_site}\n{normalized_uri}\n{exp}")
}

fn overlay_preview_signing_message(token_id: &str, exp: i64) -> String {
    format!("{PREVIEW_SIGNING_DOMAIN}\noverlay\n{token_id}\n{exp}")
}

fn compute_hmac_hex(signing_key: &[u8], message: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(signing_key).expect("HMAC-SHA256 accepts keys of any length");
    mac.update(message.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn verify_hmac_hex(signing_key: &[u8], message: &str, signature_hex: &str) -> bool {
    if signing_key.is_empty() || signature_hex.len() != 64 {
        return false;
    }
    let Ok(provided) = hex::decode(signature_hex) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }
    let Ok(mut mac) = HmacSha256::new_from_slice(signing_key) else {
        return false;
    };
    mac.update(message.as_bytes());
    mac.verify_slice(&provided).is_ok()
}

fn is_valid_token_id(token_id: &str) -> bool {
    !token_id.is_empty()
        && token_id.len() <= MAX_PREVIEW_TOKEN_ID_LEN
        && token_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

// =============================================================================
// Stateless Catch-All Public Delivery Handler
// =============================================================================

/// Stateless catch-all HTTP handler for public CMS delivery (`route.fallback(public::resolve)`).
///
/// Serves server-rendered HTML with zero session/CSRF/Inertia overhead, constant-time signed
/// draft preview & transient in-memory overlay support, strong BLAKE3 `ETag`/`304 Not Modified`,
/// and safe custom/built-in 404 & 500 responses.
pub async fn resolve(state: Inject<AppState>, request: Request) -> Response {
    let method = request.method();
    if *method != Method::GET && *method != Method::HEAD {
        return method_not_allowed_response();
    }
    let is_head = *method == Method::HEAD;

    let now = Utc::now();
    let base_graph = state.content_store.load();

    let host = extract_host(&request).to_owned();
    let path_and_query = request
        .uri()
        .path_and_query()
        .map_or("/", |pq| pq.as_str());
    let mut cascade_req = CascadeRequest::from_uri(&host, path_and_query);

    // Always strip `preview_token` before assembling the Data Cascade so templates never echo
    // secret preview credentials into generated links or query state.
    let preview_token = cascade_req.query_params.shift_remove(PREVIEW_TOKEN_QUERY_KEY);

    let resolved = resolve_request_context(
        &state,
        &base_graph,
        &cascade_req,
        preview_token.as_deref(),
        now,
    );

    match &resolved.route_match {
        RouteMatch::NotFound { .. } => render_not_found_response(
            &state,
            &base_graph,
            &resolved.route_match,
            &cascade_req,
            now,
            is_head,
        ),
        _ => render_matched_response(&state, &base_graph, &resolved, &cascade_req, &request, now, is_head),
    }
}

struct ResolvedRequestContext {
    graph: Arc<ContentGraph>,
    route_match: RouteMatch,
    include_drafts: bool,
    is_preview: bool,
}

fn resolve_request_context(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    cascade_req: &CascadeRequest,
    preview_token: Option<&str>,
    now: DateTime<Utc>,
) -> ResolvedRequestContext {
    let Some(token) = preview_token.filter(|t| !t.is_empty()) else {
        let route_match = state.site_router.resolve_request_at(
            base_graph,
            &cascade_req.host,
            &cascade_req.path,
            false,
            now,
        );
        return ResolvedRequestContext {
            graph: Arc::clone(base_graph),
            route_match,
            include_drafts: false,
            is_preview: false,
        };
    };

    // 1. Signed transient in-memory overlay token (`<token_id>.<exp>.<sig_hex>`).
    if let Some(token_id) = verify_preview_overlay_token(state.signing_key(), token, now) {
        if let Some(overlay) = state.preview_store.get(token_id, now)
            && let Some(resolved_overlay) =
                try_resolve_overlay(state, base_graph, cascade_req, &overlay, now)
        {
            return resolved_overlay;
        }

        // Invalid, expired, missing, or out-of-scope overlay token -> fail closed to public view.
        let route_match = state.site_router.resolve_request_at(
            base_graph,
            &cascade_req.host,
            &cascade_req.path,
            false,
            now,
        );
        return ResolvedRequestContext {
            graph: Arc::clone(base_graph),
            route_match,
            include_drafts: false,
            is_preview: false,
        };
    }

    // 2. Stateless draft preview token (`<exp>.<sig_hex>`).
    let public_match = state.site_router.resolve_request_at(
        base_graph,
        &cascade_req.host,
        &cascade_req.path,
        false,
        now,
    );

    if verify_draft_preview_token(
        state.signing_key(),
        token,
        &public_match.site().handle,
        public_match.matched_path(),
        now,
    ) {
        let preview_match = state.site_router.resolve_request_at(
            base_graph,
            &cascade_req.host,
            &cascade_req.path,
            true,
            now,
        );
        return ResolvedRequestContext {
            graph: Arc::clone(base_graph),
            route_match: preview_match,
            include_drafts: true,
            is_preview: true,
        };
    }

    // 3. Invalid, tampered, wrong-URI/site, or expired token -> treat as anonymous public visit.
    ResolvedRequestContext {
        graph: Arc::clone(base_graph),
        route_match: public_match,
        include_drafts: false,
        is_preview: false,
    }
}

fn try_resolve_overlay(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    cascade_req: &CascadeRequest,
    overlay: &PreviewOverlay,
    now: DateTime<Utc>,
) -> Option<ResolvedRequestContext> {
    if let Some(overlay_entry) = &overlay.entry {
        let (overlaid_graph, effective_uri) =
            apply_preview_overlay_to_graph(base_graph, overlay_entry, overlay.uri.as_deref());
        let allowed_site = overlay
            .site
            .as_deref()
            .unwrap_or(overlay_entry.site.as_str());
        let allowed_uri = effective_uri?;

        let candidate_match = state.site_router.resolve_request_at(
            &overlaid_graph,
            &cascade_req.host,
            &cascade_req.path,
            true,
            now,
        );

        if candidate_match.site().handle == allowed_site
            && normalize_uri(candidate_match.matched_path()) == allowed_uri
        {
            return Some(ResolvedRequestContext {
                graph: overlaid_graph,
                route_match: candidate_match,
                include_drafts: true,
                is_preview: true,
            });
        }

        return None;
    }

    // Overlay without a replacement entry still requires explicit `(site, uri)` scope.
    let allowed_site = overlay.site.as_deref()?;
    let allowed_uri = normalize_uri(overlay.uri.as_deref()?);

    let candidate_match = state.site_router.resolve_request_at(
        base_graph,
        &cascade_req.host,
        &cascade_req.path,
        true,
        now,
    );

    if candidate_match.site().handle == allowed_site
        && normalize_uri(candidate_match.matched_path()) == allowed_uri
    {
        return Some(ResolvedRequestContext {
            graph: Arc::clone(base_graph),
            route_match: candidate_match,
            include_drafts: true,
            is_preview: true,
        });
    }

    None
}

fn apply_preview_overlay_to_graph(
    base_graph: &ContentGraph,
    overlay_entry: &Arc<Entry>,
    explicit_uri: Option<&str>,
) -> (Arc<ContentGraph>, Option<String>) {
    let mut cloned = base_graph.clone();
    cloned
        .entries_by_id
        .insert(overlay_entry.id.clone(), Arc::clone(overlay_entry));
    cloned.rebuild_indexes_and_validation();

    let computed_uri = cloned
        .entries_by_id
        .get(&overlay_entry.id)
        .and_then(|entry| entry.uri.as_deref())
        .map(normalize_uri);

    let effective_uri = match computed_uri {
        Some(uri) => {
            cloned.entries_by_uri.insert(
                (overlay_entry.site.clone(), uri.clone()),
                overlay_entry.id.clone(),
            );
            Some(uri)
        }
        None => explicit_uri.map(|raw_uri| {
            let norm = normalize_uri(raw_uri);
            if let Some(entry_arc) = cloned.entries_by_id.get_mut(&overlay_entry.id) {
                Arc::make_mut(entry_arc).uri = Some(norm.clone());
            }
            cloned.entries_by_uri.insert(
                (overlay_entry.site.clone(), norm.clone()),
                overlay_entry.id.clone(),
            );
            norm
        }),
    };

    (Arc::new(cloned), effective_uri)
}

fn render_matched_response(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    resolved: &ResolvedRequestContext,
    cascade_req: &CascadeRequest,
    request: &Request,
    now: DateTime<Utc>,
    is_head: bool,
) -> Response {
    let Some(template) = select_existing_template(state, resolved.route_match.template_candidates())
    else {
        tracing::error!(
            path = %cascade_req.path,
            candidates = ?resolved.route_match.template_candidates(),
            "public page render failed: no candidate template found"
        );
        return render_internal_error_response(
            state,
            base_graph,
            &resolved.route_match,
            cascade_req,
            now,
            is_head,
        );
    };

    let augmenter = Augmenter::new(&resolved.graph);
    let cascade = DataCascade::assemble_with_options(
        &augmenter,
        &resolved.route_match,
        cascade_req,
        resolved.include_drafts,
        now,
    );

    let lazy_entry = match &resolved.route_match {
        RouteMatch::Entry { entry, .. } => Some(Arc::new(LazyEntry::new(
            Arc::clone(&resolved.graph),
            Arc::clone(entry),
        ))),
        _ => None,
    };

    let mut base_vars = cascade_to_minijinja_map(&cascade);
    base_vars.insert(
        "is_preview".to_owned(),
        MiniJinjaValue::from(resolved.is_preview),
    );
    if resolved.is_preview {
        base_vars.insert("seo_noindex".to_owned(), MiniJinjaValue::from(true));
    }

    let ctx = LazyCascadeContext::new(base_vars, lazy_entry);
    let scope = RenderScope::new(
        Arc::clone(&resolved.graph),
        resolved.route_match.site().handle.clone(),
        resolved.route_match.matched_path().to_owned(),
    )
    .with_include_drafts(resolved.include_drafts)
    .with_now(now);

    let html = match state
        .templates
        .render_with_graph(template, MiniJinjaValue::from_object(ctx), scope)
    {
        Ok(rendered) => rendered,
        Err(err) => {
            tracing::error!(
                error = %err,
                template = %template,
                path = %cascade_req.path,
                "public page render failed"
            );
            return render_internal_error_response(
                state,
                base_graph,
                &resolved.route_match,
                cascade_req,
                now,
                is_head,
            );
        }
    };

    let etag_hex = blake3::hash(html.as_bytes()).to_hex().to_string();
    let quoted_etag = format!("\"{etag_hex}\"");

    if !resolved.is_preview && if_none_match_matches(request, &etag_hex) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
            headers.insert(ETAG, etag_hdr);
        }
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        return resp;
    }

    let mut resp = if is_head {
        StatusCode::OK.into_response()
    } else {
        (StatusCode::OK, html).into_response()
    };
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    if resolved.is_preview {
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("no-store, private"),
        );
        headers.insert(
            HEADER_X_ROBOTS_TAG,
            HeaderValue::from_static("noindex, nofollow"),
        );
    }
    resp
}

fn render_not_found_response(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    route_match: &RouteMatch,
    cascade_req: &CascadeRequest,
    now: DateTime<Utc>,
    is_head: bool,
) -> Response {
    let html = render_error_template(
        state,
        base_graph,
        route_match,
        cascade_req,
        now,
        404,
        NOT_FOUND_TEMPLATES,
        FALLBACK_404_HTML,
    );
    build_error_html_response(StatusCode::NOT_FOUND, html, is_head)
}

fn render_internal_error_response(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    route_match: &RouteMatch,
    cascade_req: &CascadeRequest,
    now: DateTime<Utc>,
    is_head: bool,
) -> Response {
    // Use a sanitized NotFound-shaped RouteMatch for the 500 cascade so error templates receive
    // site/globals/nav/request without risking entry-augmentation failures or leaking drafts.
    let error_route = RouteMatch::NotFound {
        site: route_match.site().clone(),
        matched_path: route_match.matched_path().to_owned(),
        template: "errors/500.html".to_owned(),
        template_candidates: INTERNAL_ERROR_TEMPLATES
            .iter()
            .map(|s| (*s).to_owned())
            .collect(),
    };
    let html = render_error_template(
        state,
        base_graph,
        &error_route,
        cascade_req,
        now,
        500,
        INTERNAL_ERROR_TEMPLATES,
        FALLBACK_500_HTML,
    );
    build_error_html_response(StatusCode::INTERNAL_SERVER_ERROR, html, is_head)
}

#[allow(clippy::too_many_arguments)]
fn render_error_template(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    route_match: &RouteMatch,
    cascade_req: &CascadeRequest,
    now: DateTime<Utc>,
    http_status: u16,
    candidates: &[&str],
    fallback_html: &'static str,
) -> String {
    let Some(template) = candidates
        .iter()
        .copied()
        .find(|cand| state.templates.has_template(cand))
    else {
        return fallback_html.to_owned();
    };

    let augmenter = Augmenter::new(base_graph);
    let cascade =
        DataCascade::assemble_with_options(&augmenter, route_match, cascade_req, false, now);
    let mut base_vars = cascade_to_minijinja_map(&cascade);
    base_vars.insert("http_status".to_owned(), MiniJinjaValue::from(http_status));
    base_vars.insert("seo_noindex".to_owned(), MiniJinjaValue::from(true));
    base_vars.insert("is_preview".to_owned(), MiniJinjaValue::from(false));

    let ctx = LazyCascadeContext::new(base_vars, None);
    let scope = RenderScope::new(
        Arc::clone(base_graph),
        route_match.site().handle.clone(),
        route_match.matched_path().to_owned(),
    )
    .with_include_drafts(false)
    .with_now(now);

    match state
        .templates
        .render_with_graph(template, MiniJinjaValue::from_object(ctx), scope)
    {
        Ok(rendered) => rendered,
        Err(err) => {
            tracing::error!(
                error = %err,
                template = %template,
                http_status,
                path = %cascade_req.path,
                "custom error template render failed; emitting built-in fallback"
            );
            fallback_html.to_owned()
        }
    }
}

fn build_error_html_response(status: StatusCode, html: String, is_head: bool) -> Response {
    let mut resp = if is_head {
        status.into_response()
    } else {
        (status, html).into_response()
    };
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        HEADER_X_ROBOTS_TAG,
        HeaderValue::from_static("noindex, nofollow"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn method_not_allowed_response() -> Response {
    let mut resp = (StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed").into_response();
    let headers = resp.headers_mut();
    headers.insert(ALLOW, HeaderValue::from_static("GET, HEAD"));
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn select_existing_template<'a>(state: &AppState, candidates: &'a [String]) -> Option<&'a str> {
    candidates
        .iter()
        .map(String::as_str)
        .find(|cand| state.templates.has_template(cand))
}

/// Dual-purpose MiniJinja `Object` wrapping a Data Cascade namespace map (`collection`,
/// `taxonomy`, `nav`) so templates can both read its properties (`{{ collection.title }}`,
/// `{{ nav.main }}`) and call the identically named built-in global query function
/// (`collection("articles")`, `taxonomy("tags")`, `nav("main")`) without context shadowing.
#[derive(Debug)]
struct CallableCascadeMap {
    global_name: &'static str,
    inner: MiniJinjaValue,
}

impl Object for CallableCascadeMap {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        self.inner.is_true()
    }

    fn get_value(self: &Arc<Self>, key: &MiniJinjaValue) -> Option<MiniJinjaValue> {
        self.inner
            .get_item(key)
            .ok()
            .filter(|v| !v.is_undefined())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        match self.inner.try_iter() {
            Ok(iter) => Enumerator::Values(iter.collect()),
            Err(_) => Enumerator::Empty,
        }
    }

    fn call(
        self: &Arc<Self>,
        state: &MiniJinjaState<'_, '_>,
        args: &[MiniJinjaValue],
    ) -> Result<MiniJinjaValue, MiniJinjaError> {
        let Some((_, global_fn)) = state
            .env()
            .globals()
            .find(|(name, _)| *name == self.global_name)
        else {
            return Err(MiniJinjaError::new(
                MiniJinjaErrorKind::InvalidOperation,
                format!("global function '{}' is not registered", self.global_name),
            ));
        };
        global_fn.call(state, args)
    }
}

fn cascade_to_minijinja_map(cascade: &DataCascade) -> IndexMap<String, MiniJinjaValue> {
    cascade
        .variables()
        .iter()
        .map(|(k, v)| {
            let mj_val = MiniJinjaValue::from_serialize(v);
            let wrapped = match k.as_str() {
                "collection" => MiniJinjaValue::from_object(CallableCascadeMap {
                    global_name: "collection",
                    inner: mj_val,
                }),
                "taxonomy" => MiniJinjaValue::from_object(CallableCascadeMap {
                    global_name: "taxonomy",
                    inner: mj_val,
                }),
                "nav" => MiniJinjaValue::from_object(CallableCascadeMap {
                    global_name: "nav",
                    inner: mj_val,
                }),
                _ => mj_val,
            };
            (k.clone(), wrapped)
        })
        .collect()
}

fn extract_host(request: &Request) -> &str {
    request
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or("")
}

fn if_none_match_matches(request: &Request, current_etag_unquoted: &str) -> bool {
    for header_val in request.headers().get_all(IF_NONE_MATCH) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        for candidate in raw.split(',') {
            let trimmed = candidate.trim();
            if trimmed == "*" {
                return true;
            }
            let stripped = trimmed
                .strip_prefix("W/")
                .or_else(|| trimmed.strip_prefix("w/"))
                .unwrap_or(trimmed)
                .trim();
            let unquoted = stripped
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(stripped);
            if !unquoted.is_empty() && unquoted == current_etag_unquoted {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = b"stoke-public-preview-test-key-32b";

    #[test]
    fn draft_preview_token_sign_verify_and_fail_closed() {
        let now = Utc::now();
        let exp = now + Duration::minutes(10);
        let token = sign_draft_preview_token(KEY, "default", "/articles/secret-draft/", exp);

        assert!(verify_draft_preview_token(
            KEY,
            &token,
            "default",
            "/articles/secret-draft",
            now
        ));
        // Wrong URI, wrong site, wrong key, empty key, tampered signature, expired -> fail closed.
        assert!(!verify_draft_preview_token(
            KEY,
            &token,
            "default",
            "/articles/other-draft",
            now
        ));
        assert!(!verify_draft_preview_token(
            KEY,
            &token,
            "fr",
            "/articles/secret-draft",
            now
        ));
        assert!(!verify_draft_preview_token(
            b"wrong-key",
            &token,
            "default",
            "/articles/secret-draft",
            now
        ));
        assert!(!verify_draft_preview_token(
            b"",
            &token,
            "default",
            "/articles/secret-draft",
            now
        ));
        assert!(!verify_draft_preview_token(
            KEY,
            &token,
            "default",
            "/articles/secret-draft",
            exp + Duration::seconds(5)
        ));

        let mut tampered = token.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'a' { 'b' } else { 'a' });
        assert!(!verify_draft_preview_token(
            KEY,
            &tampered,
            "default",
            "/articles/secret-draft",
            now
        ));
    }

    #[test]
    fn overlay_preview_token_sign_verify_and_fail_closed() {
        let now = Utc::now();
        let exp = now + Duration::minutes(10);
        let token_id = "01JPREVIEWOVERLAYTOKEN00001";
        let token = sign_preview_overlay_token(KEY, token_id, exp);

        assert_eq!(verify_preview_overlay_token(KEY, &token, now), Some(token_id));
        assert!(verify_preview_overlay_token(b"", &token, now).is_none());
        assert!(verify_preview_overlay_token(b"other-key", &token, now).is_none());
        assert!(verify_preview_overlay_token(KEY, &token, exp + Duration::seconds(5)).is_none());
        // Must not cross-verify against stateless draft preview token format.
        let draft_tok = sign_draft_preview_token(KEY, "default", "/articles/x", exp);
        assert!(verify_preview_overlay_token(KEY, &draft_tok, now).is_none());
        assert!(!verify_draft_preview_token(KEY, &token, "default", "/articles/x", now));
    }
}
