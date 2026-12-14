//! Stateless SEO HTTP handlers (`/sitemap.xml`, `/robots.txt`, `/rss/{collection_xml}`) (`T2.7`).
//!
//! Designed for stateless registration under `routing.routes(...)` (zero session, zero CSRF,
//! zero Inertia JS overhead):
//! - `GET /sitemap.xml` — generation-keyed cached XML sitemap with BLAKE3 `ETag` & `304`.
//! - `GET /robots.txt` — dynamic `robots.txt` reflecting `config.brand.cp_prefix` & default site.
//! - `GET /rss/{collection_xml}` — RSS 2.0 feed for dated collections enforcing the `.xml` suffix
//!   in-handler per `laravel-rust v0.1.5` segment-tail parameter rules (`R0.1`).

use std::sync::Arc;

use chrono::Utc;
use laravel::container::Inject;
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, HOST, HeaderValue, IF_NONE_MATCH, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use stoke_core::store::ContentGraph;
use stoke_templates::seo::{generate_robots_txt, generate_rss_xml, generate_sitemap_xml};

use crate::state::{AppState, CachedSitemap};

const SITEMAP_CACHE_CONTROL: &str = "public, max-age=300";
const ROBOTS_CACHE_CONTROL: &str = "public, max-age=3600";
const RSS_CACHE_CONTROL: &str = "public, max-age=300";

/// Stateless HTTP handler for `GET /sitemap.xml`.
///
/// Loads the lock-free [`ContentGraph`] snapshot, serves from [`AppState::sitemap_cache`] keyed
/// by `graph.generation` (rebuilding XML + strong BLAKE3 `ETag` on miss), honors `If-None-Match`
/// with `304 Not Modified`, and sets `application/xml; charset=utf-8` + `nosniff`.
pub async fn sitemap(state: Inject<AppState>, request: Request) -> Response {
    let graph = state.content_store.load();

    let (xml, etag) = {
        let cached_hit = state
            .sitemap_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|entry| entry.generation == graph.generation)
            .map(|entry| (Arc::clone(&entry.xml), Arc::clone(&entry.etag)));

        if let Some(hit) = cached_hit {
            hit
        } else {
            let generated = Arc::new(generate_sitemap_xml(&graph, Utc::now()));
            let digest = blake3::hash(generated.as_bytes()).to_hex();
            let etag: Arc<str> = Arc::from(digest.as_str());
            let mut guard = state
                .sitemap_cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some(CachedSitemap {
                generation: graph.generation,
                xml: Arc::clone(&generated),
                etag: Arc::clone(&etag),
            });
            (generated, etag)
        }
    };

    let quoted_etag = format!("\"{etag}\"");
    if if_none_match_matches(&request, &etag) {
        return not_modified_response(&quoted_etag, SITEMAP_CACHE_CONTROL);
    }

    let mut resp = (StatusCode::OK, xml.as_str().to_owned()).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(SITEMAP_CACHE_CONTROL));
    if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

/// Stateless HTTP handler for `GET /robots.txt`.
///
/// Dynamically reflects `config.brand.cp_prefix` and the configured default site's `Sitemap:` URL.
pub async fn robots(state: Inject<AppState>) -> Response {
    let config = state.content_store.config();
    let body = generate_robots_txt(&config);

    let mut resp = (StatusCode::OK, body).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(ROBOTS_CACHE_CONTROL));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

/// Stateless HTTP handler for `GET /rss/{collection_xml}`.
///
/// Per `laravel-rust v0.1.5` path parameter rules, captures `{collection_xml}` and strips the
/// mandatory `.xml` suffix in-handler, returning `404 Not Found` if `.xml` is missing, the handle
/// is invalid, or the collection does not exist / is not dated.
pub async fn rss(
    Params(collection_xml): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let Some(collection_handle) = collection_xml.strip_suffix(".xml") else {
        return not_found_response();
    };
    if !is_safe_collection_handle(collection_handle) {
        return not_found_response();
    }

    let graph = state.content_store.load();
    let site_handle = resolve_site_handle_from_request(&graph, &request);

    let Some(xml) = generate_rss_xml(&graph, collection_handle, site_handle.as_deref(), Utc::now())
    else {
        return not_found_response();
    };

    let digest = blake3::hash(xml.as_bytes()).to_hex();
    let clean_etag = digest.as_str();
    let quoted_etag = format!("\"{clean_etag}\"");

    if if_none_match_matches(&request, clean_etag) {
        return not_modified_response(&quoted_etag, RSS_CACHE_CONTROL);
    }

    let mut resp = (StatusCode::OK, xml).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/rss+xml; charset=utf-8"),
    );
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(RSS_CACHE_CONTROL));
    if let Ok(etag_hdr) = HeaderValue::from_str(&quoted_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

// =============================================================================
// Internal HTTP Helpers
// =============================================================================

fn is_safe_collection_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn resolve_site_handle_from_request(graph: &ContentGraph, request: &Request) -> Option<String> {
    let raw_host = request
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().host())?;

    let req_host = normalize_host(raw_host);
    if req_host.is_empty() {
        return None;
    }

    let mut matches: Vec<(usize, &stoke_core::config::SiteConfig)> = graph
        .config
        .sites
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            let configured = normalize_host(&s.url);
            !configured.is_empty() && configured == req_host
        })
        .collect();

    if matches.is_empty() {
        return None;
    }

    // Prefer default site, then root prefix (`/`), then shortest prefix, then declaration order.
    matches.sort_by_key(|(idx, s)| {
        let is_root = s.url_prefix.trim() == "/";
        (!s.default, !is_root, s.url_prefix.len(), *idx)
    });

    matches.first().map(|(_, s)| s.handle.clone())
}

fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_scheme = trimmed
        .split_once("://")
        .map_or(trimmed, |(_, rest)| rest);
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, rest)| rest);

    let host_only = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed
            .split_once(']')
            .map_or(host_port, |(ipv6, _)| ipv6)
    } else if let Some((h, port)) = host_port.rsplit_once(':') {
        if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host_port
        }
    } else {
        host_port
    };

    host_only.trim_end_matches('.').to_ascii_lowercase()
}

fn not_modified_response(quoted_etag: &str, cache_control: &'static str) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    let headers = resp.headers_mut();
    if let Ok(etag_hdr) = HeaderValue::from_str(quoted_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn not_found_response() -> Response {
    let mut resp = (StatusCode::NOT_FOUND, "Not Found").into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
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
