//! Stateless SEO HTTP handlers (`/sitemap.xml`, `/robots.txt`, `/rss/{collection_xml}`,
//! and `/{site_prefix}/rss/{collection_xml}`) (`T2.7`).
//!
//! Designed for stateless registration under `routing.routes(...)` (zero session, zero CSRF,
//! zero Inertia JS overhead):
//! - `GET /sitemap.xml` — host-scoped, generation- & schedule-aware cached XML sitemap with
//!   BLAKE3 `ETag` & `304 Not Modified`.
//! - `GET /robots.txt` — dynamic `robots.txt` reflecting `config.brand.cp_prefix` & request host.
//! - `GET /rss/{collection_xml}` and `GET /{site_prefix}/rss/{collection_xml}` — RSS 2.0 feeds
//!   for dated collections enforcing the `.xml` suffix in-handler per `laravel-rust`
//!   segment-tail parameter rules (`R0.1`).

use std::sync::{Arc, OnceLock};

use chrono::{Duration, Utc};
use laravel::axum::body::{Body, Bytes};
use laravel::container::Inject;
use laravel::http::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE,
    ETAG, HeaderValue, VARY, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use stoke_core::store::{ContentGraph, normalize_uri};
use stoke_templates::normalize_host;
use stoke_templates::seo::{
    generate_robots_txt_for_host, generate_rss_xml, generate_sitemap_xml_for_host,
    next_sitemap_scheduled_publish_at,
};

use crate::http::handlers::http_utils::{extract_host, if_none_match_matches};
use crate::http::handlers::public;
use crate::http::middleware::response_optimization::{
    accept_encoding_headers_allow_gzip, gzip_compress,
};
use crate::state::{AppState, CachedSitemap};

const SITEMAP_CACHE_CONTROL: &str = "public, max-age=300";
const SITEMAP_CACHE_TTL_SECS: i64 = 300;
const MAX_CACHED_SITEMAP_HOSTS: usize = 64;
const MAX_CACHED_RSS_FEEDS: usize = 256;
const ROBOTS_CACHE_CONTROL: &str = "public, max-age=3600";
const RSS_CACHE_CONTROL: &str = "public, max-age=300";

/// Stateless HTTP handler for `GET /sitemap.xml`.
///
/// Loads the lock-free [`ContentGraph`] snapshot, serves from [`AppState::sitemap_cache`] keyed
/// by `(normalized_host, graph.generation)` with automatic expiry on both TTL (300s) and the
/// earliest future scheduled `published_at`, honors `If-None-Match` with `304 Not Modified`, and
/// sets `application/xml; charset=utf-8` + `nosniff`.
pub async fn sitemap(state: Inject<AppState>, request: Request) -> Response {
    let now = Utc::now();
    let graph = state.content_store.load();
    let raw_host = extract_host(&request);
    let normalized_host = normalize_host(raw_host);

    // Bucket cache key by normalized host when it matches a configured site, else `"*"`.
    let matched_host_opt = (!normalized_host.is_empty()
        && graph.config.sites.iter().any(|s| {
            let configured = normalize_host(&s.url);
            !configured.is_empty() && configured == normalized_host
        }))
    .then_some(normalized_host.as_str());
    let cache_key = matched_host_opt.unwrap_or("*");

    let cached = {
        let cached_hit = state
            .sitemap_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(cache_key)
            .filter(|entry| entry.generation == graph.generation && now < entry.expires_at)
            .cloned();

        if let Some(hit) = cached_hit {
            hit
        } else {
            let generated = Bytes::from(generate_sitemap_xml_for_host(&graph, matched_host_opt, now));
            let digest = blake3::hash(&generated).to_hex();
            let etag: Arc<str> = Arc::from(digest.as_str());
            let ttl_expiry = now + Duration::seconds(SITEMAP_CACHE_TTL_SECS);
            let expires_at = next_sitemap_scheduled_publish_at(&graph, now)
                .map_or(ttl_expiry, |next_pub| next_pub.min(ttl_expiry));

            let entry = CachedSitemap {
                generation: graph.generation,
                expires_at,
                xml: generated,
                gzip_xml: Arc::new(OnceLock::new()),
                etag,
            };

            let mut guard = state
                .sitemap_cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|_, v| v.generation == graph.generation && v.expires_at > now);
            if guard.len() >= MAX_CACHED_SITEMAP_HOSTS && !guard.contains_key(cache_key) {
                guard.clear();
            }
            guard.insert(cache_key.to_owned(), entry.clone());
            entry
        }
    };

    build_cached_xml_response(
        &request,
        &cached,
        "application/xml; charset=utf-8",
        SITEMAP_CACHE_CONTROL,
    )
}

/// Stateless HTTP handler for `GET /robots.txt`.
///
/// Dynamically reflects `config.brand.cp_prefix` and the request host's matching site `Sitemap:`
/// URL (falling back to the configured default site).
pub async fn robots(state: Inject<AppState>, request: Request) -> Response {
    let config = state.content_store.config();
    let host = extract_host(&request);
    let body = generate_robots_txt_for_host(&config, (!host.is_empty()).then_some(host));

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
/// Per `laravel-rust` path parameter rules, captures `{collection_xml}` and strips the
/// mandatory `.xml` suffix in-handler, returning `404 Not Found` if `.xml` is missing, the handle
/// is invalid, or the collection does not exist / is not dated.
pub async fn rss(
    Params(collection_xml): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let graph = state.content_store.load();
    let site_handle = resolve_site_handle_from_request(&graph, &request, None);
    render_rss_response(&state, &graph, &collection_xml, site_handle.as_deref(), &request)
}

/// Stateless HTTP handler for prefix-scoped multi-site feeds (`GET /{site_prefix}/rss/{collection_xml}`).
///
/// If `/{site_prefix}` matches a configured non-root `SiteConfig::url_prefix` (e.g. `/fr`),
/// serves that site's dated RSS 2.0 feed (enforcing `.xml` suffix). Otherwise transparently
/// delegates to [`public::resolve`] so regular CMS pages under `/{segment}/rss/...` are never
/// shadowed.
pub async fn rss_prefixed(
    Params((site_prefix, collection_xml)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let graph = state.content_store.load();
    let normalized_prefix = normalize_uri(&format!("/{site_prefix}"));
    if let Some(site_handle) =
        resolve_site_handle_from_request(&graph, &request, Some(&normalized_prefix))
    {
        return render_rss_response(
            &state,
            &graph,
            &collection_xml,
            Some(&site_handle),
            &request,
        );
    }

    public::resolve(state, request).await
}

// =============================================================================
// Internal HTTP Helpers
// =============================================================================

fn render_rss_response(
    state: &AppState,
    graph: &ContentGraph,
    collection_xml: &str,
    site_handle: Option<&str>,
    request: &Request,
) -> Response {
    let Some(collection_handle) = collection_xml.strip_suffix(".xml") else {
        return not_found_response();
    };
    if !is_safe_collection_handle(collection_handle) {
        return not_found_response();
    }

    let resolved_site = site_handle
        .and_then(|h| graph.config.site(h))
        .or_else(|| graph.config.default_site())
        .or_else(|| graph.config.sites.first());
    let Some(site_cfg) = resolved_site else {
        return not_found_response();
    };

    let now = Utc::now();
    let cache_key = (site_cfg.handle.clone(), collection_handle.to_owned());

    let cached = {
        let cached_hit = state
            .rss_cache
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&cache_key)
            .filter(|entry| entry.generation == graph.generation && now < entry.expires_at)
            .cloned();

        if let Some(hit) = cached_hit {
            hit
        } else {
            let Some(xml_str) =
                generate_rss_xml(graph, collection_handle, Some(&site_cfg.handle), now)
            else {
                return not_found_response();
            };
            let generated = Bytes::from(xml_str);
            let digest = blake3::hash(&generated).to_hex();
            let etag: Arc<str> = Arc::from(digest.as_str());
            let ttl_expiry = now + Duration::seconds(SITEMAP_CACHE_TTL_SECS);
            let expires_at = graph
                .next_scheduled_publish_at(now)
                .map_or(ttl_expiry, |next_pub| next_pub.min(ttl_expiry));

            let entry = CachedSitemap {
                generation: graph.generation,
                expires_at,
                xml: generated,
                gzip_xml: Arc::new(OnceLock::new()),
                etag,
            };

            let mut guard = state
                .rss_cache
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.retain(|_, v| v.generation == graph.generation && v.expires_at > now);
            if guard.len() >= MAX_CACHED_RSS_FEEDS && !guard.contains_key(&cache_key) {
                guard.clear();
            }
            guard.insert(cache_key, entry.clone());
            entry
        }
    };

    build_cached_xml_response(
        request,
        &cached,
        "application/rss+xml; charset=utf-8",
        RSS_CACHE_CONTROL,
    )
}

fn build_cached_xml_response(
    request: &Request,
    cached: &CachedSitemap,
    content_type: &'static str,
    cache_control: &'static str,
) -> Response {
    let quoted_etag = format!("\"{}\"", cached.etag);
    let wants_gzip = !request.headers().contains_key(AUTHORIZATION)
        && cached.xml.len() >= 256
        && accept_encoding_headers_allow_gzip(
            request
                .headers()
                .get_all(ACCEPT_ENCODING)
                .iter()
                .filter_map(|v| v.to_str().ok()),
        );

    let gz_bytes = if wants_gzip {
        cached
            .gzip_xml
            .get_or_init(|| {
                gzip_compress(&cached.xml)
                    .ok()
                    .filter(|gz| gz.len() < cached.xml.len())
                    .map(Bytes::from)
            })
            .as_ref()
    } else {
        None
    };

    let is_gzip = gz_bytes.is_some();
    let should_vary_encoding = is_gzip || cached.xml.len() >= 256;
    let representation_etag = if is_gzip {
        format!("W/{quoted_etag}")
    } else {
        quoted_etag
    };

    if if_none_match_matches(request, &cached.etag) {
        let mut resp = not_modified_response(&representation_etag, cache_control);
        if should_vary_encoding {
            resp.headers_mut()
                .insert(VARY, HeaderValue::from_static("Accept-Encoding"));
        }
        return resp;
    }

    let body_bytes = match gz_bytes {
        Some(gz) => gz.clone(),
        None => cached.xml.clone(),
    };
    let content_len = body_bytes.len();

    let mut http_resp = laravel::axum::http::Response::new(Body::from(body_bytes));
    *http_resp.status_mut() = StatusCode::OK;
    let headers = http_resp.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache_control));
    if let Ok(len_hdr) = HeaderValue::from_str(&content_len.to_string()) {
        headers.insert(CONTENT_LENGTH, len_hdr);
    }
    if is_gzip {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if should_vary_encoding {
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if let Ok(etag_hdr) = HeaderValue::from_str(&representation_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Response::from_http(http_resp)
}

fn is_safe_collection_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn resolve_site_handle_from_request(
    graph: &ContentGraph,
    request: &Request,
    required_prefix: Option<&str>,
) -> Option<String> {
    let req_host = normalize_host(extract_host(request));

    if let Some(prefix) = required_prefix {
        // Match sites whose normalized `url_prefix` equals `prefix` (non-root), preferring host match.
        let mut matches: Vec<(usize, bool, &stoke_core::config::SiteConfig)> = graph
            .config
            .sites
            .iter()
            .enumerate()
            .filter(|(_, s)| normalize_uri(&s.url_prefix) == prefix && prefix != "/")
            .map(|(idx, s)| {
                let host_matches = !req_host.is_empty() && normalize_host(&s.url) == req_host;
                (idx, host_matches, s)
            })
            .collect();

        if matches.is_empty() {
            return None;
        }
        // Prefer matching host, then default site, then declaration order.
        matches.sort_by_key(|(idx, host_matches, s)| (!*host_matches, !s.default, *idx));
        return matches.first().map(|(_, _, s)| s.handle.clone());
    }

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
