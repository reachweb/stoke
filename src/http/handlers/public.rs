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
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, ETAG, HeaderName, HeaderValue,
    X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Method, Request, Response, StatusCode};
use minijinja::Value as MiniJinjaValue;
use sha2::Sha256;
use stoke_core::augment::Augmenter;
use stoke_core::config::StokeConfig;
use stoke_core::models::Entry;
use stoke_core::store::{ContentGraph, normalize_uri};
use stoke_templates::{
    CascadeRequest, DataCascade, LazyCascadeContext, LazyEntry, RenderScope, RouteMatch,
    SiteRouter, is_vite_manifest_missing_error,
};

use crate::http::handlers::cp::assets::{
    PUBLIC_ASSET_CACHE_CONTROL, RawAssetLookup, RawAssetServeOptions, has_hidden_path_segment,
    serve_raw_asset,
};
use crate::http::handlers::forms::{append_clear_flash_cookie, is_https_request};
use crate::http::handlers::http_utils::{
    extract_host, if_none_match_matches, percent_decode_utf8,
};
use crate::services::form_spam::{
    FORM_FLASH_COOKIE_NAME, extract_raw_cookie, verify_flash_cookie,
};
use crate::state::{AppState, PreviewOverlay};

/// Default `Cache-Control` directive for public cache-validatable HTML responses carrying `ETag`.
const PUBLIC_HTML_CACHE_CONTROL: &str = "public, max-age=0, must-revalidate";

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

/// Styled local-development diagnostic HTML emitted ONLY when `APP_ENV=local` (`allow_vite_hmr`)
/// and `vite()` fails because compiled frontend assets (`public/build/manifest.json`) are missing
/// (for example after a fresh `git clone`). Production/staging always falls back to
/// [`FALLBACK_500_HTML`] without exposing build hints.
const VITE_MANIFEST_MISSING_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex, nofollow">
  <title>Frontend assets haven't been built yet</title>
  <style>
    :root { color-scheme: light dark; }
    body { margin: 0; font-family: system-ui, -apple-system, sans-serif; background: #FAFAFB; color: #1B1B1F; line-height: 1.6; }
    main { max-width: 38rem; margin: 4rem auto; padding: 0 1.5rem; }
    .card { background: #FFFFFF; border: 1px solid #E4E4E8; border-radius: 0.75rem; padding: 1.75rem; }
    h1 { margin: 0 0 0.75rem; font-size: 1.25rem; line-height: 1.3; }
    p { margin: 0 0 1rem; color: #56565F; font-size: 0.95rem; }
    pre { margin: 0 0 1rem; padding: 0.75rem 1rem; background: #F2F2F4; border: 1px solid #E4E4E8; border-radius: 0.5rem; overflow-x: auto; font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9rem; color: #1B1B1F; }
    code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.9em; }
    @media (prefers-color-scheme: dark) {
      body { background: #0D0D0F; color: #F5F5F6; }
      .card { background: #151518; border-color: #2A2A30; }
      p { color: #B2B2BA; }
      pre { background: #1D1D21; border-color: #2A2A30; color: #F5F5F6; }
    }
  </style>
</head>
<body>
  <main>
    <div class="card">
      <h1>Frontend assets haven't been built yet</h1>
      <p>The Vite manifest at <code>public/build/manifest.json</code> is missing (compiled assets under <code>public/build/</code> are ignored by Git).</p>
      <p>Build the frontend assets once and reload this page:</p>
      <pre>npm install &amp;&amp; npm run build</pre>
      <p>Or run Stoke together with the Vite+ dev server for live HMR:</p>
      <pre>npm install &amp;&amp; stoke dev</pre>
    </div>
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

/// Stores a transient in-memory [`Entry`] preview overlay in [`AppState::preview_store`] (and
/// mirrors it to `laravel::cache` when `CACHE_STORE` is `redis` or `database`) without touching
/// disk or mutating [`AppState::content_store`], returning a signed `<token_id>.<exp>.<sig_hex>`
/// token valid for `ttl`.
#[must_use]
pub async fn register_preview_overlay(state: &AppState, entry: Entry, ttl: Duration) -> String {
    let token_id = ulid::Ulid::generate().to_string();
    let expires_at = Utc::now() + ttl;
    let collection = Some(entry.collection.clone());
    let site = Some(entry.site.clone());
    let uri = entry.uri.as_deref().map(normalize_uri);

    let overlay = PreviewOverlay {
        token_id: token_id.clone(),
        owner_user_id: None,
        owner_session_hash: None,
        collection,
        site,
        uri,
        entry: Some(Arc::new(entry)),
        expires_at,
    };
    state.preview_store.insert(overlay.clone());
    state.preview_store.mirror_to_shared_cache(&overlay).await;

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
/// Mounted via `Router::fallback` (which in `laravel-rust v0.3+` restricts dispatch to `GET` and
/// `HEAD`, returning `404 Not Found` for other methods while preserving `public/` static file
/// serving ahead of the fallback handler). Serves server-rendered HTML with zero
/// session/CSRF/Inertia overhead, constant-time signed draft preview & transient in-memory overlay
/// support, strong BLAKE3 `ETag`/`304 Not Modified`, and safe custom/built-in 404 & 500 responses.
pub async fn resolve(state: Inject<AppState>, request: Request) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let is_head = *request.method() == Method::HEAD;

    let base_graph = state.content_store.load();

    // Serve raw media library files (e.g. `/assets/home/whale.svg`) after `public/` static
    // files have already had priority and before CMS page routing. Use boot-time `&state.config`
    // (which matches `state.media_service`) rather than hot-reloaded `base_graph.config` so a
    // pre-restart `config/stoke.yaml` edit can never expose a boot-time private or S3 disk.
    if let Some(asset_resp) =
        try_serve_public_asset(&state, &state.config, &request, is_head).await
    {
        return asset_resp;
    }

    let now = crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())
        .unwrap_or_else(|_| Utc::now());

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
    )
    .await;

    let site_locale = resolved.route_match.site().locale.trim();
    if !site_locale.is_empty() && laravel::context::Context::current().is_some() {
        laravel::lang::set_locale(site_locale);
    }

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

fn asset_error_response(status: StatusCode, message: &'static str, is_head: bool) -> Response {
    let body_len = message.len();
    let mut resp = if is_head {
        status.into_response()
    } else {
        (status, message).into_response()
    };
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if is_head && let Ok(len_hdr) = HeaderValue::from_str(&body_len.to_string()) {
        headers.insert(CONTENT_LENGTH, len_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

async fn try_serve_public_asset(
    state: &AppState,
    config: &StokeConfig,
    request: &Request,
    is_head: bool,
) -> Option<Response> {
    // Never serve private disks anonymously, and never proxy remote object-store disks (such as
    // S3) through the public fallback handler. Also confirm the active `MediaDisk` is backed by
    // a local directory as defense-in-depth against config/disk divergence.
    let prefix = config.storage.active_local_public_url_prefix()?;
    state.media_service.disk().local_path("")?;

    let raw_path = request.uri().path();
    let raw_rel = raw_path
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_prefix('/'))?;

    if raw_rel.is_empty() {
        return None;
    }

    let Some(decoded_rel) = percent_decode_utf8(raw_rel) else {
        return Some(asset_error_response(
            StatusCode::BAD_REQUEST,
            "Invalid asset path.",
            is_head,
        ));
    };

    if stoke_media::is_sidecar_path(&decoded_rel) || has_hidden_path_segment(&decoded_rel) {
        return Some(asset_error_response(
            StatusCode::NOT_FOUND,
            "Asset not found.",
            is_head,
        ));
    }

    // Trailing-slash paths without traversal/control tricks target directory-style routes (such as
    // a CMS page under `/assets/.../`) rather than a file on disk.
    if decoded_rel.ends_with('/')
        && !decoded_rel.contains("..")
        && !decoded_rel.contains('\\')
        && !decoded_rel.contains('\0')
        && !decoded_rel.chars().any(char::is_control)
    {
        return None;
    }

    match serve_raw_asset(
        state,
        request,
        &decoded_rel,
        RawAssetServeOptions {
            cache_control: PUBLIC_ASSET_CACHE_CONTROL,
            force_download: false,
            is_head,
        },
    )
    .await
    {
        RawAssetLookup::Served(resp) => Some(resp),
        RawAssetLookup::NotFound => None,
        RawAssetLookup::InvalidPath => Some(asset_error_response(
            StatusCode::BAD_REQUEST,
            "Invalid asset path.",
            is_head,
        )),
        RawAssetLookup::FileTooLarge { .. } => Some(asset_error_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Asset exceeds maximum servable size.",
            is_head,
        )),
        RawAssetLookup::IoError(err) => {
            tracing::error!(error = %err, path = %decoded_rel, "failed reading public media asset");
            Some(asset_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to read asset.",
                is_head,
            ))
        }
    }
}

struct ResolvedRequestContext {
    graph: Arc<ContentGraph>,
    route_match: RouteMatch,
    include_drafts: bool,
    is_preview: bool,
}

fn resolve_public_route(
    state: &AppState,
    graph: &ContentGraph,
    cascade_req: &CascadeRequest,
    include_drafts: bool,
    now: DateTime<Utc>,
) -> RouteMatch {
    state.site_router.resolve_request_with_engine_at(
        graph,
        &cascade_req.host,
        &cascade_req.path,
        include_drafts,
        now,
        &state.templates,
    )
}

async fn resolve_request_context(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    cascade_req: &CascadeRequest,
    preview_token: Option<&str>,
    now: DateTime<Utc>,
) -> ResolvedRequestContext {
    let Some(token) = preview_token.filter(|t| !t.is_empty()) else {
        let route_match = resolve_public_route(state, base_graph, cascade_req, false, now);
        return ResolvedRequestContext {
            graph: Arc::clone(base_graph),
            route_match,
            include_drafts: false,
            is_preview: false,
        };
    };

    // 1. Signed transient in-memory overlay token (`<token_id>.<exp>.<sig_hex>`).
    if let Some(token_id) = verify_preview_overlay_token(state.signing_key(), token, now) {
        if let Some(overlay) = state.preview_store.get_shared(token_id, now).await
            && let Some(resolved_overlay) =
                try_resolve_overlay(state, base_graph, cascade_req, &overlay, now).await
        {
            return resolved_overlay;
        }

        // Invalid, expired, missing, or out-of-scope overlay token -> fail closed to public view.
        let route_match = resolve_public_route(state, base_graph, cascade_req, false, now);
        return ResolvedRequestContext {
            graph: Arc::clone(base_graph),
            route_match,
            include_drafts: false,
            is_preview: false,
        };
    }

    // 2. Stateless draft preview token (`<exp>.<sig_hex>`).
    let public_match = resolve_public_route(state, base_graph, cascade_req, false, now);

    if verify_draft_preview_token(
        state.signing_key(),
        token,
        &public_match.site().handle,
        public_match.matched_path(),
        now,
    ) {
        let preview_match = resolve_public_route(state, base_graph, cascade_req, true, now);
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

async fn try_resolve_overlay(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    cascade_req: &CascadeRequest,
    overlay: &PreviewOverlay,
    now: DateTime<Utc>,
) -> Option<ResolvedRequestContext> {
    // O(1) scope pre-check BEFORE cloning any ContentGraph so out-of-scope requests carrying a
    // valid preview token cannot amplify CPU/memory load on the server.
    let (req_site, req_local_path) =
        SiteRouter::resolve_site(base_graph, &cascade_req.host, &cascade_req.path);
    let normalized_req_path = normalize_uri(&req_local_path);

    if let Some(overlay_entry) = &overlay.entry {
        let allowed_site = overlay
            .site
            .as_deref()
            .unwrap_or(overlay_entry.site.as_str());
        if req_site.handle != allowed_site {
            return None;
        }

        let expected_uri = base_graph
            .compute_preview_uri(overlay_entry)
            .or_else(|| overlay.uri.as_deref().map(normalize_uri))?;
        if normalized_req_path != expected_uri {
            return None;
        }

        // Offload the targeted single-entry graph clone + index patch to the blocking pool
        // (zero full-repository re-validation on every preview render).
        let graph_for_overlay = Arc::clone(base_graph);
        let entry_for_overlay = Arc::clone(overlay_entry);
        let explicit_uri = overlay.uri.clone();
        let (overlaid_graph, effective_uri) = tokio::task::spawn_blocking(move || {
            let (patched, uri) = graph_for_overlay
                .with_transient_entry_overlay(entry_for_overlay, explicit_uri.as_deref());
            (Arc::new(patched), uri)
        })
        .await
        .ok()?;

        let allowed_uri = effective_uri?;
        let candidate_match = resolve_public_route(state, &overlaid_graph, cascade_req, true, now);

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
    if req_site.handle != allowed_site || normalized_req_path != allowed_uri {
        return None;
    }

    let candidate_match = resolve_public_route(state, base_graph, cascade_req, true, now);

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
    let lazy_entry = match &resolved.route_match {
        RouteMatch::Entry { site, entry, .. } => Some(Arc::new(LazyEntry::with_site(
            Arc::clone(&resolved.graph),
            Arc::clone(entry),
            &site.handle,
        ))),
        _ => None,
    };

    // Reuse generation-cached Layer 1–2 MiniJinja values and skip eager Layer 6 entry augmentation.
    let mut base_vars = DataCascade::assemble_lazy_minijinja_base_with_options(
        &augmenter,
        &resolved.route_match,
        cascade_req,
        resolved.include_drafts,
        now,
    );
    base_vars.insert(
        "is_preview".to_owned(),
        MiniJinjaValue::from(resolved.is_preview),
    );
    if resolved.is_preview {
        base_vars.insert("seo_noindex".to_owned(), MiniJinjaValue::from(true));
    }

    let raw_flash_cookie = extract_raw_cookie(request.headers(), FORM_FLASH_COOKIE_NAME);
    let has_flash_cookie = raw_flash_cookie.is_some();
    let form_flash = raw_flash_cookie
        .as_deref()
        .and_then(|v| verify_flash_cookie(state.signing_key(), v, now));

    let ctx = LazyCascadeContext::new(base_vars, lazy_entry);
    let mut scope = RenderScope::new(
        Arc::clone(&resolved.graph),
        resolved.route_match.site().handle.clone(),
        resolved.route_match.matched_path().to_owned(),
    )
    .with_include_drafts(resolved.include_drafts)
    .with_now(now);
    let live_form_flag = scope.live_form_flag();
    if let Some(flash) = form_flash {
        scope = scope.with_form_flash(flash);
    }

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
            if state.templates.config().allow_vite_hmr && is_vite_manifest_missing_error(&err) {
                return build_error_html_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    VITE_MANIFEST_MISSING_HTML.to_owned(),
                    is_head,
                );
            }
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

    let rendered_live_form = live_form_flag.load(std::sync::atomic::Ordering::Acquire);
    let etag_hex = blake3::hash(html.as_bytes()).to_hex().to_string();
    let quoted_etag = format!("\"{etag_hex}\"");

    if !resolved.is_preview
        && !has_flash_cookie
        && !rendered_live_form
        && if_none_match_matches(request, &etag_hex)
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
            headers.insert(ETAG, etag_hdr);
        }
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static(PUBLIC_HTML_CACHE_CONTROL),
        );
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        return resp;
    }

    let body_len = html.len();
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
    if is_head && let Ok(len_hdr) = HeaderValue::from_str(&body_len.to_string()) {
        headers.insert(CONTENT_LENGTH, len_hdr);
    }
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
    } else if has_flash_cookie {
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        if !is_head {
            append_clear_flash_cookie(headers, is_https_request(request));
        }
    } else if rendered_live_form {
        // Pages embedding `{{ form(...) }}` or `{{ form_open(...) }}` contain single-use
        // `_stoke_form_sig` tokens and/or single-use Altcha challenges; mark non-cacheable so
        // `StaticHtmlCacheMiddleware` and CDNs never share one visitor's nonce with others.
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    } else {
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static(PUBLIC_HTML_CACHE_CONTROL),
        );
        if !is_head {
            let tags = crate::http::middleware::html_cache::compute_cache_tags(
                &resolved.route_match,
                &resolved.graph,
            );
            resp.extensions_mut()
                .insert(crate::http::middleware::html_cache::ResolvedRouteCacheTags(
                    tags,
                ));
        }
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
    let mut base_vars: IndexMap<String, MiniJinjaValue> = cascade
        .variables()
        .iter()
        .map(|(k, v)| (k.clone(), MiniJinjaValue::from_serialize(v)))
        .collect();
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
    let body_len = html.len();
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
    if is_head && let Ok(len_hdr) = HeaderValue::from_str(&body_len.to_string()) {
        headers.insert(CONTENT_LENGTH, len_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        HEADER_X_ROBOTS_TAG,
        HeaderValue::from_static("noindex, nofollow"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

fn select_existing_template<'a>(state: &AppState, candidates: &'a [String]) -> Option<&'a str> {
    candidates
        .iter()
        .map(String::as_str)
        .find(|cand| state.templates.has_template(cand))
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

    #[test]
    fn active_local_public_url_prefix_matches_local_disk_url_and_falls_back_to_assets() {
        let mut cfg = StokeConfig::default();
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/assets")
        );

        cfg.storage.disks.get_mut("public").unwrap().url = Some("/media/".to_owned());
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/media")
        );

        cfg.storage.disks.get_mut("public").unwrap().url = Some("/files/uploads/".to_owned());
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/files/uploads")
        );

        cfg.storage.disks.get_mut("public").unwrap().url =
            Some("https://cdn.example.com/media".to_owned());
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/assets")
        );

        cfg.storage.disks.get_mut("public").unwrap().url =
            Some("//cdn.example.com/media".to_owned());
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/assets")
        );

        cfg.storage.disks.get_mut("public").unwrap().url = Some("/".to_owned());
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/assets")
        );

        cfg.storage.disks.get_mut("public").unwrap().url = None;
        assert_eq!(
            cfg.storage.active_local_public_url_prefix().as_deref(),
            Some("/assets")
        );
    }
}
