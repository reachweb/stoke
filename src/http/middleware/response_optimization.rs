//! HTTP response compression (`gzip`) and default `Cache-Control` headers for static `public/`
//! files (`ServeDir`) served by `stoke serve`.
//!
//! Responsibilities:
//! 1. **Static `public/` caching:** Adds sensible `Cache-Control` headers to `GET`/`HEAD` `200 OK`
//!    responses served from `public/` (such as `public/fonts/*.woff2` and `public/build/assets/*`)
//!    that do not already declare a `Cache-Control` header, without clobbering route-specific
//!    headers from Stoke handlers (`/img/*`, `/assets/*`, `/sitemap.xml`, HTML cache, `/cp/*`).
//! 2. **Response compression (`gzip`):** Compresses eligible public text/CSS/JS/HTML/SVG/XML/JSON
//!    responses (`>= 256` bytes, `<= 16 MiB`) using pure-Rust `flate2` when the client advertises
//!    `Accept-Encoding: gzip` (including `gzip, br`), appends `Vary: Accept-Encoding`, weakens
//!    strong `ETag` values per RFC 9110 §8.8.3.3, and skips streaming SSE (`text/event-stream`),
//!    range (`206`), `Cache-Control: no-transform|private|no-store`, `Set-Cookie`, and Control
//!    Panel routes (BREACH defense).

use std::io::Write as _;
use std::sync::Arc;

use flate2::Compression;
use flate2::write::GzEncoder;
use laravel::axum::body::{Body, HttpBody as _, to_bytes};
use laravel::http::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, AUTHORIZATION, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH,
    CONTENT_TYPE, ETAG, HeaderMap, HeaderValue, SET_COOKIE, VARY,
};
use laravel::http::{Method, Middleware, Next, Request, Response, StatusCode};
use tokio::sync::Semaphore;

/// Minimum uncompressed response body size (bytes) worth gzip-compressing.
const MIN_COMPRESS_BYTES: usize = 256;

/// Maximum uncompressed response body size (bytes) buffered for on-the-fly gzip compression (2 MiB).
const MAX_COMPRESS_BYTES: usize = 2 * 1024 * 1024;

/// Payload size above which synchronous `flate2` compression is offloaded to `spawn_blocking`.
const BLOCKING_COMPRESS_THRESHOLD: usize = 16 * 1024;

/// Maximum number of concurrent buffered gzip compressions allowed in flight (caps peak memory).
const MAX_CONCURRENT_COMPRESSIONS: usize = 16;

/// Cache policy for Vite content-hashed build bundles under `/build/assets/*`.
pub const PUBLIC_BUILD_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// Cache policy for self-hosted web fonts under `public/fonts/*` or font file extensions.
pub const PUBLIC_FONT_CACHE_CONTROL: &str = "public, max-age=604800";

/// Default cache policy for unhashed static files under `public/` (CSS, JS, icons, manifests).
pub const PUBLIC_STATIC_CACHE_CONTROL: &str = "public, max-age=3600";

/// Global HTTP response optimization middleware providing static `public/` `Cache-Control`
/// defaults and `gzip` content compression.
#[derive(Debug, Clone)]
pub struct ResponseOptimizationMiddleware {
    cp_prefix: String,
    mcp_http_path: String,
    compression_slots: Arc<Semaphore>,
}

impl ResponseOptimizationMiddleware {
    /// Creates a new [`ResponseOptimizationMiddleware`] scoped to exclude `cp_prefix` and the
    /// configured MCP HTTP path from compression (BREACH / SSE streaming defense) and static caching.
    #[must_use]
    pub fn new(cp_prefix: impl AsRef<str>) -> Self {
        Self::with_mcp_path(cp_prefix, "/mcp")
    }

    /// Creates a new [`ResponseOptimizationMiddleware`] with an explicit MCP HTTP mount path.
    #[must_use]
    pub fn with_mcp_path(cp_prefix: impl AsRef<str>, mcp_http_path: impl AsRef<str>) -> Self {
        Self {
            cp_prefix: normalize_prefix(cp_prefix.as_ref()),
            mcp_http_path: normalize_prefix(mcp_http_path.as_ref()),
            compression_slots: Arc::new(Semaphore::new(MAX_CONCURRENT_COMPRESSIONS)),
        }
    }

    fn is_excluded_path(&self, raw_path: &str) -> bool {
        let path = stoke_core::store::graph::normalize_uri(raw_path);
        path_matches_prefix(&path, &self.cp_prefix)
            || path_matches_prefix(&path, &self.mcp_http_path)
            || path_matches_prefix(&path, "/mcp")
            || path_matches_prefix(&path, "/broadcasting")
            || path_matches_prefix(&path, "/forms")
            || path_matches_prefix(&path, "/f")
            || path_matches_prefix(&path, "/up")
    }

    fn is_static_cache_excluded_path(&self, raw_path: &str) -> bool {
        let path = stoke_core::store::graph::normalize_uri(raw_path);
        self.is_excluded_path(&path) || path_matches_prefix(&path, "/api")
    }
}

impl Middleware for ResponseOptimizationMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let method = request.method().clone();
        let req_path = request.uri().path().to_owned();
        let has_authorization = request.headers().contains_key(AUTHORIZATION);
        let accepts_gzip = accept_encoding_headers_allow_gzip(
            request
                .headers()
                .get_all(ACCEPT_ENCODING)
                .iter()
                .filter_map(|v| v.to_str().ok()),
        );

        let mut response = next.run(request).await;

        // 1. Apply non-clobbering default `Cache-Control` for static `public/` files (`ServeDir`).
        if matches!(method, Method::GET | Method::HEAD)
            && !has_authorization
            && response.status() == StatusCode::OK
            && !self.is_static_cache_excluded_path(&req_path)
            && !response.headers().contains_key(CACHE_CONTROL)
            && !response.headers().contains_key(SET_COOKIE)
            && let Some(policy) = default_public_cache_control(&req_path, response.headers())
        {
            response
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static(policy));
        }

        // 2. Emit `Vary: Accept-Encoding` on eligible `304 Not Modified` responses so shared caches
        //    keep revalidated entries consistent with compressed `200 OK` representations (RFC 9110 §15.4.5).
        if matches!(method, Method::GET | Method::HEAD)
            && !has_authorization
            && !self.is_excluded_path(&req_path)
            && response.status() == StatusCode::NOT_MODIFIED
            && is_headers_cacheable_for_vary(response.headers())
        {
            append_vary_accept_encoding(response.headers_mut());
            return Ok(response);
        }

        // 3. Evaluate eligibility for gzip compression (never buffer SSE, range, auth, or CP/private responses).
        if !matches!(method, Method::GET | Method::HEAD)
            || has_authorization
            || self.is_excluded_path(&req_path)
            || !is_response_eligible_for_compression(response.status(), response.headers())
        {
            return Ok(response);
        }

        // Always advertise `Vary: Accept-Encoding` on compressible representations (RFC 9110 §12.5.5).
        append_vary_accept_encoding(response.headers_mut());

        if method != Method::GET || !accepts_gzip {
            return Ok(response);
        }

        // Pre-check known lengths before consuming the body stream so unbounded or oversized
        // streaming responses pass through untouched without buffering.
        let header_len = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok());
        let hint = response.body().size_hint();
        let known_upper = header_len.or_else(|| hint.upper().and_then(|u| usize::try_from(u).ok()));
        let Some(upper) = known_upper else {
            return Ok(response);
        };
        if !(MIN_COMPRESS_BYTES..=MAX_COMPRESS_BYTES).contains(&upper) {
            return Ok(response);
        }

        // Bound concurrent buffered compressions; pass through uncompressed under saturation.
        let Ok(_permit) = Arc::clone(&self.compression_slots).try_acquire_owned() else {
            return Ok(response);
        };

        let (mut parts, body) = response.into_http().into_parts();
        let Ok(raw_bytes) = to_bytes(body, MAX_COMPRESS_BYTES).await else {
            // Fail closed on stream error / size-hint mismatch rather than emitting a truncated
            // 200 OK with the original Content-Length and public Cache-Control headers.
            let mut err_resp = laravel::axum::http::Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header(CACHE_CONTROL, "no-store")
                .body(Body::empty())
                .unwrap_or_else(|_| laravel::axum::http::Response::new(Body::empty()));
            err_resp
                .headers_mut()
                .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return Ok(Response::from_http(err_resp));
        };

        if raw_bytes.len() < MIN_COMPRESS_BYTES {
            return Ok(Response::from_http(
                laravel::axum::http::Response::from_parts(parts, Body::from(raw_bytes)),
            ));
        }

        let compress_res = if raw_bytes.len() >= BLOCKING_COMPRESS_THRESHOLD {
            let owned = raw_bytes.clone();
            tokio::task::spawn_blocking(move || gzip_compress(&owned))
                .await
                .unwrap_or_else(|_| Err(std::io::Error::other("gzip worker panicked")))
        } else {
            gzip_compress(&raw_bytes)
        };

        let compressed = match compress_res {
            Ok(buf) if buf.len() < raw_bytes.len() => buf,
            _ => {
                return Ok(Response::from_http(
                    laravel::axum::http::Response::from_parts(parts, Body::from(raw_bytes)),
                ));
            }
        };

        parts
            .headers
            .insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        if let Ok(len_val) = HeaderValue::from_str(&compressed.len().to_string()) {
            parts.headers.insert(CONTENT_LENGTH, len_val);
        } else {
            parts.headers.remove(CONTENT_LENGTH);
        }
        parts.headers.remove(ACCEPT_RANGES);
        weaken_strong_etag(&mut parts.headers);

        Ok(Response::from_http(
            laravel::axum::http::Response::from_parts(parts, Body::from(compressed)),
        ))
    }
}

fn normalize_prefix(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "/cp".to_owned();
    }
    if trimmed.starts_with('/') {
        trimmed.to_owned()
    } else {
        format!("/{trimmed}")
    }
}

fn path_matches_prefix(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() || prefix == "/" {
        return false;
    }
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Returns the default `Cache-Control` directive for an uncached static `public/` file,
/// or `None` for HTML/JSON/SSE/unknown dynamic responses.
#[must_use]
pub fn default_public_cache_control(path: &str, headers: &HeaderMap) -> Option<&'static str> {
    let media_type = extract_media_type(headers);
    if matches!(
        media_type.as_deref(),
        Some("text/html" | "application/json" | "text/event-stream")
    ) {
        return None;
    }

    if path.starts_with("/build/assets/") {
        return Some(PUBLIC_BUILD_CACHE_CONTROL);
    }

    let lower_path = path.to_ascii_lowercase();
    let is_font = lower_path.starts_with("/fonts/")
        || lower_path.ends_with(".woff2")
        || lower_path.ends_with(".woff")
        || lower_path.ends_with(".ttf")
        || lower_path.ends_with(".otf")
        || lower_path.ends_with(".eot")
        || media_type
            .as_deref()
            .is_some_and(|mt| mt.starts_with("font/") || mt == "application/font-woff");
    if is_font {
        return Some(PUBLIC_FONT_CACHE_CONTROL);
    }

    let is_static_asset = matches!(
        media_type.as_deref(),
        Some(
            "text/css"
                | "text/javascript"
                | "application/javascript"
                | "application/manifest+json"
                | "text/plain"
                | "application/xml"
                | "text/xml"
        )
    ) || media_type
        .as_deref()
        .is_some_and(|mt| mt.starts_with("image/"));

    if is_static_asset {
        return Some(PUBLIC_STATIC_CACHE_CONTROL);
    }

    None
}

fn is_headers_cacheable_for_vary(headers: &HeaderMap) -> bool {
    if headers.contains_key(CONTENT_ENCODING) || headers.contains_key(SET_COOKIE) {
        return false;
    }
    for val in headers.get_all(CACHE_CONTROL) {
        if let Ok(raw) = val.to_str() {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("no-transform")
                || lower.contains("no-store")
                || lower.contains("private")
            {
                return false;
            }
        }
    }
    true
}

fn is_response_eligible_for_compression(status: StatusCode, headers: &HeaderMap) -> bool {
    if !matches!(status, StatusCode::OK | StatusCode::NOT_FOUND) {
        return false;
    }
    if !is_headers_cacheable_for_vary(headers) {
        return false;
    }
    let Some(media_type) = extract_media_type(headers) else {
        return false;
    };
    is_compressible_media_type(&media_type)
}

fn extract_media_type(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    let mt = raw.split(';').next()?.trim();
    (!mt.is_empty()).then(|| mt.to_ascii_lowercase())
}

fn is_compressible_media_type(media_type: &str) -> bool {
    if media_type == "text/event-stream" {
        return false;
    }
    if media_type.starts_with("text/") {
        return true;
    }
    matches!(
        media_type,
        "application/javascript"
            | "application/json"
            | "application/ld+json"
            | "application/xml"
            | "application/rss+xml"
            | "application/atom+xml"
            | "application/manifest+json"
            | "application/xhtml+xml"
            | "application/wasm"
            | "image/svg+xml"
    )
}

/// Parses one or more RFC 9110 `Accept-Encoding` header values combined into a single coding list
/// and returns `true` if `gzip` is accepted with non-zero quality (`q > 0`).
#[must_use]
pub fn accept_encoding_headers_allow_gzip<'a>(
    values: impl IntoIterator<Item = &'a str>,
) -> bool {
    let mut explicit_gzip: Option<f32> = None;
    let mut explicit_x_gzip: Option<f32> = None;
    let mut wildcard_q: Option<f32> = None;

    for header_value in values {
        for part in header_value.split(',') {
            let mut segments = part.split(';');
            let Some(coding) = segments.next().map(str::trim) else {
                continue;
            };
            if coding.is_empty() {
                continue;
            }
            let mut q = 1.0_f32;
            let mut invalid_q = false;
            for param in segments {
                let trimmed = param.trim();
                if let Some((k, v)) = trimmed.split_once('=')
                    && k.trim().eq_ignore_ascii_case("q")
                {
                    match v.trim().parse::<f32>() {
                        Ok(parsed) if parsed.is_finite() && (0.0..=1.0).contains(&parsed) => {
                            q = parsed;
                        }
                        _ => {
                            invalid_q = true;
                        }
                    }
                }
            }
            if invalid_q {
                continue;
            }
            if coding.eq_ignore_ascii_case("gzip") {
                explicit_gzip = Some(q);
            } else if coding.eq_ignore_ascii_case("x-gzip") {
                explicit_x_gzip = Some(q);
            } else if coding == "*" {
                wildcard_q = Some(q);
            }
        }
    }

    match explicit_gzip.or(explicit_x_gzip) {
        Some(q) => q > 0.0,
        None => wildcard_q.is_some_and(|q| q > 0.0),
    }
}

/// Parses a single RFC 9110 `Accept-Encoding` header value and returns `true` if `gzip` is
/// accepted with non-zero quality (`q > 0`).
#[must_use]
pub fn accept_encoding_allows_gzip(header_value: &str) -> bool {
    accept_encoding_headers_allow_gzip(std::iter::once(header_value))
}

fn append_vary_accept_encoding(headers: &mut HeaderMap) {
    let already_present = headers.get_all(VARY).iter().any(|v| {
        v.to_str().ok().is_some_and(|s| {
            s.split(',')
                .any(|tok| tok.trim().eq_ignore_ascii_case("accept-encoding") || tok.trim() == "*")
        })
    });
    if already_present {
        return;
    }
    let existing_values: Vec<String> = headers
        .get_all(VARY)
        .iter()
        .filter_map(|v| v.to_str().ok().map(|s| s.trim().to_owned()))
        .filter(|s| !s.is_empty())
        .collect();
    if !existing_values.is_empty() {
        let combined = format!("{}, Accept-Encoding", existing_values.join(", "));
        if let Ok(val) = HeaderValue::from_str(&combined) {
            headers.insert(VARY, val);
        }
    } else {
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
}

fn weaken_strong_etag(headers: &mut HeaderMap) {
    let Some(raw) = headers.get(ETAG).and_then(|v| v.to_str().ok()) else {
        return;
    };
    let trimmed = raw.trim();
    if trimmed.starts_with("W/") || trimmed.starts_with("w/") || !trimmed.starts_with('"') {
        return;
    }
    let weak = format!("W/{trimmed}");
    if let Ok(val) = HeaderValue::from_str(&weak) {
        headers.insert(ETAG, val);
    }
}

pub(crate) fn gzip_compress(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::with_capacity(input.len() / 2), Compression::new(4));
    encoder.write_all(input)?;
    encoder.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_encoding_parser_respects_q_values_and_wildcards() {
        assert!(accept_encoding_allows_gzip("gzip, br"));
        assert!(accept_encoding_allows_gzip("br, gzip;q=0.8, deflate"));
        assert!(accept_encoding_allows_gzip("*"));
        assert!(!accept_encoding_allows_gzip("br, deflate"));
        assert!(!accept_encoding_allows_gzip("gzip;q=0, br"));
        assert!(!accept_encoding_allows_gzip("gzip;q=0, *"));
        assert!(!accept_encoding_allows_gzip("*;q=0"));
        // Multi-header fold: `gzip;q=0` on header 1 still beats `*` on header 2 (RFC 9110 §5.3).
        assert!(!accept_encoding_headers_allow_gzip(["gzip;q=0", "*"]));
        assert!(accept_encoding_headers_allow_gzip(["br", "gzip;q=0.5"]));
    }

    #[test]
    fn default_public_cache_control_targets_fonts_builds_and_static_files_only() {
        let mut font_hdrs = HeaderMap::new();
        font_hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("font/woff2"));
        assert_eq!(
            default_public_cache_control("/fonts/inter.woff2", &font_hdrs),
            Some(PUBLIC_FONT_CACHE_CONTROL)
        );

        let mut css_hdrs = HeaderMap::new();
        css_hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("text/css"));
        assert_eq!(
            default_public_cache_control("/build/assets/app-abc123.css", &css_hdrs),
            Some(PUBLIC_BUILD_CACHE_CONTROL)
        );
        assert_eq!(
            default_public_cache_control("/styles.css", &css_hdrs),
            Some(PUBLIC_STATIC_CACHE_CONTROL)
        );

        let mut html_hdrs = HeaderMap::new();
        html_hdrs.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
        assert_eq!(default_public_cache_control("/about", &html_hdrs), None);

        let mut sse_hdrs = HeaderMap::new();
        sse_hdrs.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        assert_eq!(default_public_cache_control("/events", &sse_hdrs), None);
    }

    #[test]
    fn weaken_strong_etag_converts_only_strong_tags() {
        let mut headers = HeaderMap::new();
        headers.insert(ETAG, HeaderValue::from_static("\"abc123\""));
        weaken_strong_etag(&mut headers);
        assert_eq!(headers.get(ETAG).unwrap(), "W/\"abc123\"");
        // Calling twice does not double-prefix.
        weaken_strong_etag(&mut headers);
        assert_eq!(headers.get(ETAG).unwrap(), "W/\"abc123\"");
    }

    #[test]
    fn compressible_media_types_exclude_sse_and_binary_media() {
        assert!(is_compressible_media_type("text/html"));
        assert!(is_compressible_media_type("text/css"));
        assert!(is_compressible_media_type("application/javascript"));
        assert!(is_compressible_media_type("image/svg+xml"));
        assert!(!is_compressible_media_type("text/event-stream"));
        assert!(!is_compressible_media_type("font/woff2"));
        assert!(!is_compressible_media_type("image/webp"));
        assert!(!is_compressible_media_type("video/mp4"));
        assert!(!is_compressible_media_type("audio/mp4"));
    }
}
