//! Outer HTTP layer enforcing canonical trailing-slash `301 Moved Permanently` redirects
//! before `laravel-rust`'s `KernelLayer::trim_trailing_slashes` normalizes request URIs.
//!
//! - Under default `trailing_slash: never`: `/en/` -> `301 /en`, `/support/` -> `301 /support`
//!   (preserving query strings, keeping `/` at `200 OK`, and passing 404s through directly).
//! - Under `trailing_slash: always`: `/en` -> `301 /en/`, `/support` -> `301 /support/`,
//!   while `/en/` and `/support/` pass through to `KernelLayer` and render `200 OK` with zero loop.

use std::sync::Arc;

use laravel::axum::Router;
use laravel::axum::extract::{Request as AxumRequest, State};
use laravel::axum::http::header::{CACHE_CONTROL, HOST, LOCATION, X_CONTENT_TYPE_OPTIONS};
use laravel::axum::http::{HeaderValue, Method, StatusCode};
use laravel::axum::middleware::{self, Next};
use laravel::axum::response::{IntoResponse as _, Response as AxumResponse};
use stoke_core::fs::SafePath;
use stoke_core::store::graph::{apply_trailing_slash, normalize_uri};

use crate::state::AppState;

/// Wraps a built `laravel-rust` [`Router`] with Stoke's outer canonical trailing-slash redirect layer.
///
/// Must be applied outside `Application::into_router()` (which already embeds `KernelLayer`)
/// so redirects observe the raw incoming path before `trim_trailing_slashes` mutates the URI and
/// before `StaticHtmlCacheMiddleware` serves cached entries.
pub fn wrap_public_router(router: Router, state: Arc<AppState>) -> Router {
    router.layer(middleware::from_fn_with_state(
        state,
        redirect_non_canonical_trailing_slash,
    ))
}

async fn redirect_non_canonical_trailing_slash(
    State(state): State<Arc<AppState>>,
    request: AxumRequest,
    next: Next,
) -> AxumResponse {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return next.run(request).await;
    }

    let raw_path = request.uri().path();
    if raw_path.is_empty() || raw_path == "/" {
        return next.run(request).await;
    }

    let graph = state.content_store.load();
    let mode = graph.config.trailing_slash;
    let cp_prefix = graph.config.brand.cp_prefix.as_str();
    let mcp_path = graph.config.mcp.http_path.as_str();
    let asset_prefix = state.config.storage.active_local_public_url_prefix();

    if is_reserved_or_non_cms_path(raw_path, cp_prefix, mcp_path, asset_prefix.as_deref()) {
        return next.run(request).await;
    }

    let canonical_path = apply_trailing_slash(raw_path, mode);
    if canonical_path == raw_path {
        return next.run(request).await;
    }

    // Never redirect existing files or directories under `public/` (ServeDir handles them).
    if path_exists_in_public_dir(state.root(), raw_path) {
        return next.run(request).await;
    }

    // Only issue a 301 redirect when the canonical path resolves to a real public CMS route
    // (avoiding 301 -> 404 chains on mistyped URLs).
    let host = extract_host_from_axum(&request);
    let lookup_path = normalize_uri(raw_path);
    let route_match = state.site_router.resolve_request_with_templates(
        &graph,
        host,
        &lookup_path,
        false,
        &state.templates,
    );
    if route_match.is_not_found() {
        return next.run(request).await;
    }

    // Defense-in-depth: guarantee a single leading `/` (never protocol-relative `//evil.com` or `\`).
    if !canonical_path.starts_with('/')
        || canonical_path.starts_with("//")
        || canonical_path.contains('\\')
    {
        return next.run(request).await;
    }

    let has_query = request.uri().query().is_some_and(|q| !q.is_empty());
    let location = match request.uri().query() {
        Some(q) if !q.is_empty() => format!("{canonical_path}?{q}"),
        _ => canonical_path,
    };
    let Ok(location_hdr) = HeaderValue::from_str(&location) else {
        return next.run(request).await;
    };

    let mut resp = StatusCode::MOVED_PERMANENTLY.into_response();
    let headers = resp.headers_mut();
    headers.insert(LOCATION, location_hdr);
    // Never publicly cache redirects carrying query strings (e.g. signed `?preview_token=...`).
    let cache_ctrl = if has_query {
        "private, no-store"
    } else {
        "public, max-age=3600"
    };
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_ctrl));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn extract_host_from_axum(request: &AxumRequest) -> &str {
    request
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| request.uri().host())
        .unwrap_or("localhost")
}

fn matches_prefix(path: &str, prefix: &str) -> bool {
    let clean = prefix.trim().trim_end_matches('/');
    if clean.is_empty() || clean == "/" {
        return false;
    }
    let normalized = normalize_uri(path);
    normalized == clean
        || normalized
            .strip_prefix(clean)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_reserved_or_non_cms_path(
    raw_path: &str,
    cp_prefix: &str,
    mcp_path: &str,
    asset_prefix: Option<&str>,
) -> bool {
    if matches_prefix(raw_path, cp_prefix) || matches_prefix(raw_path, mcp_path) {
        return true;
    }
    if let Some(ap) = asset_prefix
        && matches_prefix(raw_path, ap)
    {
        return true;
    }
    for prefix in [
        "/api",
        "/mcp",
        "/img",
        "/vendor",
        "/forms",
        "/broadcasting",
        "/up",
        "/_",
        "/f",
    ] {
        if matches_prefix(raw_path, prefix) {
            return true;
        }
    }
    false
}

fn path_exists_in_public_dir(workspace_root: &std::path::Path, raw_path: &str) -> bool {
    let public_dir = workspace_root.join("public");
    if !public_dir.is_dir() {
        return false;
    }
    let rel = raw_path.trim_start_matches('/').trim_end_matches('/');
    if rel.is_empty() {
        return true;
    }
    SafePath::resolve(&public_dir, rel)
        .map(|safe| safe.as_path().exists())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stoke_core::config::TrailingSlashMode;

    #[test]
    fn canonical_trailing_slash_helper_guards_against_open_redirects() {
        assert_eq!(
            apply_trailing_slash("//evil.com/", TrailingSlashMode::Never),
            "/evil.com"
        );
        assert_eq!(
            apply_trailing_slash("/en/", TrailingSlashMode::Never),
            "/en"
        );
        assert_eq!(
            apply_trailing_slash("/support/", TrailingSlashMode::Never),
            "/support"
        );
        assert_eq!(
            apply_trailing_slash("/en", TrailingSlashMode::Always),
            "/en/"
        );
        assert_eq!(
            apply_trailing_slash("/support", TrailingSlashMode::Always),
            "/support/"
        );
        assert_eq!(
            apply_trailing_slash("/sitemap.xml", TrailingSlashMode::Always),
            "/sitemap.xml"
        );
    }

    #[test]
    fn reserved_prefixes_are_not_redirected() {
        assert!(is_reserved_or_non_cms_path("/cp/", "/cp", "/mcp", Some("/assets")));
        assert!(is_reserved_or_non_cms_path("/ai-mcp/", "/cp", "/ai-mcp", Some("/assets")));
        assert!(is_reserved_or_non_cms_path("/api/v1/", "/cp", "/mcp", Some("/assets")));
        assert!(is_reserved_or_non_cms_path("/assets/video/", "/cp", "/mcp", Some("/assets")));
        assert!(is_reserved_or_non_cms_path("/img/thumb/", "/cp", "/mcp", Some("/assets")));
        assert!(!is_reserved_or_non_cms_path("/en/", "/cp", "/mcp", Some("/assets")));
        assert!(!is_reserved_or_non_cms_path("/support/", "/cp", "/mcp", Some("/assets")));
    }
}
