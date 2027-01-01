//! Baseline HTTP security headers and per-request nonce-based Control Panel CSP (`T6.1`).
//!
//! Replaces `laravel-rust`'s minimal default `SecurityHeaders` middleware with Stoke's
//! defense-in-depth policy:
//!
//! 1. **Global non-clobbering baseline headers** on every response (public HTML, SEO XML/RSS,
//!    `/img/*`, `/api/v1/*`, `/mcp`, `/cp/*`, and error pages):
//!    - `X-Content-Type-Options: nosniff`
//!    - `Referrer-Policy: strict-origin-when-cross-origin`
//!    - `X-Frame-Options: SAMEORIGIN`
//!    - `Permissions-Policy: camera=(), microphone=(), geolocation=()`
//!
//!    Existing route-specific headers (such as `/cp/preview/{token}`'s `Referrer-Policy: same-origin`
//!    and `PREVIEW_CSP_HEADER`, `/cp/favicon.svg` and `/cp/assets/file/*`'s sandbox CSP, or `/img/*`'s
//!    immutable `Cache-Control`) are NEVER overwritten.
//! 2. **Strict per-request nonce-based `Content-Security-Policy`** on Control Panel HTML responses
//!    (`cp_prefix`, default `/cp`):
//!    - Mints a fresh 128-bit CSPRNG base64url nonce per CP request and registers it via
//!      `laravel::view::use_csp_nonce(&nonce)` BEFORE executing downstream handlers so
//!      `resources/views/app.html` (`<meta name="csp-nonce">`, inline FOUC theme `<script>`,
//!      `<style id="stoke-brand-accent">`, `vite_react_refresh()`, and `vite(...)`) all share the
//!      exact same nonce.
//!    - Emits `script-src 'self' 'nonce-<nonce>'` with ZERO `'unsafe-inline'` and ZERO `'unsafe-eval'`.
//!    - Permits Vite dev server HMR origins ONLY when `APP_ENV=local` AND `public/hot` is active.
//!    - Scopes WebSocket `connect-src` strictly to the configured Laravel Reverb host when enabled.
//! 3. **Zero-JS / Stateless isolation**: Runs as stateless global middleware with zero session,
//!    cookie, CSRF, or Inertia overhead on public delivery, SEO, `/img/*`, `/api/v1/*`, and `/mcp`.

use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use laravel::config::Config;
use laravel::config::app::Environment;
use laravel::config::broadcasting::{Broadcasting, ConnectionConfig};
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, HeaderMap,
    HeaderName, HeaderValue, ORIGIN, PRAGMA, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use laravel::http::{IntoResponse, Method, Middleware, Next, Request, Response, StatusCode};
use laravel::view;
use stoke_core::config::StorageConfig;
use url::Url;

use crate::http::handlers::cp::assets::has_hidden_path_segment;
use crate::http::handlers::forms::is_https_request;
use crate::http::handlers::http_utils::percent_decode_utf8;
use crate::http::origin::{ParsedOrigin, parse_authority, parse_origin_header};

/// Sandbox CSP applied to any `image/svg+xml` response that does not already carry a stricter
/// `Content-Security-Policy` (protecting SVGs served via `ServeDir` / legacy `public/assets`
/// symlinks identically to `public::resolve` and `/cp/favicon.svg`).
pub const SVG_SANDBOX_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; sandbox";

/// `Permissions-Policy` HTTP header name.
pub const HEADER_PERMISSIONS_POLICY: HeaderName = HeaderName::from_static("permissions-policy");

/// Baseline `Referrer-Policy` applied when a handler has not set a stricter value.
pub const DEFAULT_REFERRER_POLICY: &str = "strict-origin-when-cross-origin";

/// Baseline `Permissions-Policy` restricting sensitive browser hardware APIs.
pub const DEFAULT_PERMISSIONS_POLICY: &str = "camera=(), microphone=(), geolocation=()";

/// Maximum bytes read from `public/hot` when checking local Vite HMR dev-server URL.
const MAX_HOT_FILE_BYTES: usize = 512;

/// Global security headers and Control Panel CSP nonce middleware.
#[derive(Debug, Clone)]
pub struct StokeSecurityHeaders {
    cp_prefix: String,
    is_local_env: bool,
    hot_file_path: PathBuf,
    reverb_ws_origin: Option<String>,
    media_url_prefixes: Vec<String>,
    remote_media_origins: Vec<String>,
}

impl StokeSecurityHeaders {
    /// Builds [`StokeSecurityHeaders`] from the configured CP mount prefix and loaded `laravel-rust`
    /// application [`Config`], honoring `STOKE_REVERB_PUBLIC_URL` from the process environment if set.
    #[must_use]
    pub fn from_config(cp_prefix: &str, config: &Config) -> Self {
        let public_url = std::env::var("STOKE_REVERB_PUBLIC_URL").ok();
        Self::from_config_with_reverb_public_url(cp_prefix, config, public_url.as_deref())
    }

    /// Builds [`StokeSecurityHeaders`] from the configured CP mount prefix, loaded `laravel-rust`
    /// application [`Config`], and an optional explicit `STOKE_REVERB_PUBLIC_URL` override so
    /// Docker Compose (`REVERB_HOST=reverb`) and reverse-proxied deployments (`REVERB_HOST=127.0.0.1`)
    /// can scope CSP `connect-src` to the browser-facing `ws://`/`wss://` origin.
    #[must_use]
    pub fn from_config_with_reverb_public_url(
        cp_prefix: &str,
        config: &Config,
        reverb_public_url: Option<&str>,
    ) -> Self {
        Self {
            cp_prefix: normalize_cp_prefix(cp_prefix),
            is_local_env: config.app.env == Environment::Local,
            hot_file_path: config.app.public_path(crate::embedded_cp::CP_HOT_REL_PATH),
            reverb_ws_origin: Self::extract_reverb_ws_origin(
                &config.broadcasting,
                reverb_public_url,
            ),
            media_url_prefixes: vec!["/assets".to_owned()],
            remote_media_origins: Vec::new(),
        }
    }

    /// Configures validated remote media origins (e.g. Laravel Cloud Object Storage / R2 or S3 CDN
    /// origins) allowed in Control Panel CSP `img-src` and `media-src`.
    #[must_use]
    pub fn with_remote_media_origins(mut self, origins: &[String]) -> Self {
        for raw in origins {
            if let Some(clean) = crate::compat::cloud::extract_clean_csp_origin(raw)
                && !self.remote_media_origins.contains(&clean)
            {
                self.remote_media_origins.push(clean);
            }
        }
        self
    }

    /// Configures the local media URL prefixes guarded against `.meta/` sidecar and dotfile
    /// disclosure (for sites that retain a `public/assets` or custom-prefix static symlink).
    #[must_use]
    pub fn with_storage_config(mut self, storage: &StorageConfig) -> Self {
        let mut prefixes = Vec::new();
        if let Some(active) = storage.active_local_public_url_prefix() {
            prefixes.push(active);
        }
        for disk in storage.disks.values() {
            if disk.driver == "local"
                && let Some(url) = disk.url.as_deref()
            {
                let trimmed = url.trim();
                if trimmed.starts_with('/') && !trimmed.starts_with("//") {
                    let norm = stoke_core::store::normalize_uri(trimmed);
                    if norm != "/" && !prefixes.contains(&norm) {
                        prefixes.push(norm);
                    }
                }
            }
        }
        if !prefixes.iter().any(|p| p == "/assets") {
            prefixes.push("/assets".to_owned());
        }
        self.media_url_prefixes = prefixes;
        self
    }

    /// Extracts a safe `ws://host[:port]` or `wss://host[:port]` origin from Reverb broadcasting
    /// settings when Reverb is the active default connection and properly configured.
    ///
    /// When `public_url` (`STOKE_REVERB_PUBLIC_URL`) is non-empty, validates it strictly as a clean
    /// `http://`, `https://`, `ws://`, or `wss://` origin and emits the corresponding browser-facing
    /// `ws://`/`wss://` origin (failing closed to `None` if malformed or unsafe). When `public_url`
    /// is `None` or whitespace-only, derives the origin from `settings.endpoint`.
    #[must_use]
    pub fn extract_reverb_ws_origin(
        broadcasting: &Broadcasting,
        public_url: Option<&str>,
    ) -> Option<String> {
        let ConnectionConfig::Reverb(settings) =
            broadcasting.connections.get(&broadcasting.default)?
        else {
            return None;
        };

        let app_id = settings.app_id.trim();
        if app_id.is_empty()
            || !app_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            || settings.key.trim().is_empty()
            || settings.secret.trim().is_empty()
        {
            return None;
        }

        let internal = parse_clean_http_origin(settings.endpoint.trim())?;
        let target = match public_url.map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_public) => parse_clean_reverb_public_origin(raw_public)?,
            None => internal,
        };
        let ws_scheme = match target.scheme() {
            "https" | "wss" => "wss",
            "http" | "ws" => "ws",
            _ => return None,
        };
        format_origin(ws_scheme, &target)
    }

    /// Builds [`StokeSecurityHeaders`] with explicit settings (primarily for unit tests).
    #[must_use]
    pub fn new(
        cp_prefix: impl AsRef<str>,
        is_local_env: bool,
        hot_file_path: PathBuf,
        reverb_ws_origin: Option<String>,
    ) -> Self {
        Self {
            cp_prefix: normalize_cp_prefix(cp_prefix.as_ref()),
            is_local_env,
            hot_file_path,
            reverb_ws_origin,
            media_url_prefixes: vec!["/assets".to_owned()],
            remote_media_origins: Vec::new(),
        }
    }

    /// Returns `true` when `path` targets a `.meta/` sidecar or hidden dotfile segment beneath a
    /// guarded local media URL prefix (while leaving `.` / `..` to traversal validation).
    #[must_use]
    pub fn is_blocked_hidden_media_path(&self, path: &str) -> bool {
        for prefix in &self.media_url_prefixes {
            let Some(raw_rel) = path
                .strip_prefix(prefix.as_str())
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            if raw_rel.is_empty() {
                continue;
            }
            let Some(decoded_rel) = percent_decode_utf8(raw_rel) else {
                continue;
            };
            if stoke_media::is_sidecar_path(&decoded_rel) || has_hidden_path_segment(&decoded_rel) {
                return true;
            }
        }
        false
    }

    /// Returns `true` when `path` targets the Control Panel (`cp_prefix` or `cp_prefix/...`).
    #[must_use]
    pub fn is_cp_path(&self, path: &str) -> bool {
        if self.cp_prefix.is_empty() || self.cp_prefix == "/" {
            return false;
        }
        path == self.cp_prefix
            || path
                .strip_prefix(&self.cp_prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    }

    /// Applies non-clobbering baseline security headers to `headers`.
    pub fn apply_baseline_headers(headers: &mut HeaderMap) {
        headers
            .entry(X_CONTENT_TYPE_OPTIONS)
            .or_insert(HeaderValue::from_static("nosniff"));
        headers
            .entry(REFERRER_POLICY)
            .or_insert(HeaderValue::from_static(DEFAULT_REFERRER_POLICY));
        headers
            .entry(X_FRAME_OPTIONS)
            .or_insert(HeaderValue::from_static("SAMEORIGIN"));
        headers
            .entry(HEADER_PERMISSIONS_POLICY)
            .or_insert(HeaderValue::from_static(DEFAULT_PERMISSIONS_POLICY));
    }

    /// Builds the strict nonce-based Control Panel `Content-Security-Policy` directive string.
    ///
    /// - `script-src` enforces `'self' 'nonce-<nonce>'` with ZERO `'unsafe-inline'` and ZERO
    ///   `'unsafe-eval'`. A validated Vite dev origin is added ONLY when `is_local_env == true`
    ///   and `public/hot` is active.
    /// - `style-src` permits `'self' 'unsafe-inline'` because `sonner` injects a nonceless runtime
    ///   `<style>` element and Radix/TipTap/dnd-kit use inline `style="..."` attributes (under CSP
    ///   Level 3, adding `'nonce-...'` alongside `'unsafe-inline'` disables `'unsafe-inline'`),
    ///   while `app.html` still emits `nonce` on `<style id="stoke-brand-accent">` and TipTap.
    /// - `connect-src` scopes WebSocket connections strictly to the configured Reverb origin (when
    ///   enabled) and local Vite HMR WebSocket origin (ONLY when `is_local_env` + `public/hot`).
    #[must_use]
    pub fn build_cp_csp(&self, nonce: &str) -> String {
        let vite_hmr = if self.is_local_env {
            read_vite_hmr_origins(&self.hot_file_path)
        } else {
            None
        };

        let mut script_src = if is_safe_csp_nonce(nonce) {
            format!("'self' 'nonce-{nonce}'")
        } else {
            String::from("'self'")
        };
        let mut style_src = String::from("'self' 'unsafe-inline'");
        let mut img_src = String::from("'self' data: blob:");
        let mut media_src = String::from("'self' blob:");
        let mut font_src = String::from("'self' data:");
        let mut connect_src = String::from("'self'");

        for origin in &self.remote_media_origins {
            img_src.push(' ');
            img_src.push_str(origin);
            media_src.push(' ');
            media_src.push_str(origin);
        }

        if let Some(ref reverb_origin) = self.reverb_ws_origin {
            connect_src.push(' ');
            connect_src.push_str(reverb_origin);
        }

        if let Some((ref http_origin, ref ws_origin)) = vite_hmr {
            script_src.push(' ');
            script_src.push_str(http_origin);

            style_src.push(' ');
            style_src.push_str(http_origin);

            img_src.push(' ');
            img_src.push_str(http_origin);

            media_src.push(' ');
            media_src.push_str(http_origin);

            font_src.push(' ');
            font_src.push_str(http_origin);

            connect_src.push(' ');
            connect_src.push_str(http_origin);
            connect_src.push(' ');
            connect_src.push_str(ws_origin);
        }

        format!(
            "default-src 'self'; \
             script-src {script_src}; \
             style-src {style_src}; \
             img-src {img_src}; \
             media-src {media_src}; \
             font-src {font_src}; \
             connect-src {connect_src}; \
             frame-src 'self'; \
             frame-ancestors 'self'; \
             object-src 'none'; \
             base-uri 'self'; \
             form-action 'self'"
        )
    }
}

impl Middleware for StokeSecurityHeaders {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let req_path = request.uri().path();
        if self.is_blocked_hidden_media_path(req_path) {
            let is_head = *request.method() == Method::HEAD;
            let message = "Asset not found.";
            let mut resp = if is_head {
                StatusCode::NOT_FOUND.into_response()
            } else {
                (StatusCode::NOT_FOUND, message).into_response()
            };
            let headers = resp.headers_mut();
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("text/plain; charset=utf-8"),
            );
            if is_head && let Ok(len_hdr) = HeaderValue::from_str(&message.len().to_string()) {
                headers.insert(CONTENT_LENGTH, len_hdr);
            }
            headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Self::apply_baseline_headers(headers);
            return Ok(resp);
        }

        let is_cp = self.is_cp_path(req_path);
        let nonce = if is_cp {
            let generated = generate_csp_nonce()?;
            view::use_csp_nonce(&generated);
            Some(generated)
        } else {
            None
        };

        let mut response = next.run(request).await;
        Self::apply_baseline_headers(response.headers_mut());

        // Prevent shared proxies, CDNs, or browser caches from storing authenticated Control Panel
        // HTML/Inertia responses unless a handler explicitly set its own `Cache-Control` (such as
        // `/cp/favicon.svg` or `/cp/assets/file/*`).
        if is_cp && !response.headers().contains_key(CACHE_CONTROL) {
            response.headers_mut().insert(
                CACHE_CONTROL,
                HeaderValue::from_static("private, no-store, max-age=0"),
            );
            response
                .headers_mut()
                .entry(PRAGMA)
                .or_insert(HeaderValue::from_static("no-cache"));
        }

        if !response.headers().contains_key(CONTENT_SECURITY_POLICY) {
            if let Some(ref nonce) = nonce
                && is_html_response(response.headers())
            {
                let policy = self.build_cp_csp(nonce);
                if let Ok(value) = HeaderValue::from_str(&policy) {
                    response.headers_mut().insert(CONTENT_SECURITY_POLICY, value);
                }
            } else if is_svg_response(response.headers()) {
                response.headers_mut().insert(
                    CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(SVG_SANDBOX_CSP),
                );
            }
        }

        Ok(response)
    }
}

/// Defense-in-depth same-origin & `Sec-Fetch-Site` middleware for state-changing Control Panel
/// mutations (`POST`, `PUT`, `PATCH`, `DELETE`).
///
/// Mounted inside `routing.web` AFTER `PreventRequestForgery` so invalid/missing CSRF tokens
/// continue returning `403` + `X-CSRF-Error: token-mismatch`, while cross-origin requests that
/// somehow carry a valid CSRF token (e.g., subdomain cookie tossing) are still blocked.
#[derive(Debug, Clone, Copy, Default)]
pub struct CpOriginGuard;

impl Middleware for CpOriginGuard {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        if !matches!(
            *request.method(),
            Method::GET | Method::HEAD | Method::OPTIONS
        ) && !cp_mutation_origin_is_same_site(&request)
        {
            let mut resp = (
                StatusCode::FORBIDDEN,
                r#"{"error":"cross_origin_forbidden","message":"Cross-origin Control Panel mutations are not permitted."}"#,
            )
                .into_response();
            let headers = resp.headers_mut();
            headers.insert(
                CONTENT_TYPE,
                HeaderValue::from_static("application/json; charset=utf-8"),
            );
            headers.insert(
                CACHE_CONTROL,
                HeaderValue::from_static("private, no-store, max-age=0"),
            );
            headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
            StokeSecurityHeaders::apply_baseline_headers(headers);
            return Ok(resp);
        }
        Ok(next.run(request).await)
    }
}

fn cp_mutation_origin_is_same_site(request: &Request) -> bool {
    // 1. Validate `Sec-Fetch-Site` fail-closed when present: reject duplicates, non-UTF-8, and
    //    any cross-site or cross-subdomain (`same-site`) mutation.
    let sec_fetch_site_hdr = HeaderName::from_static("sec-fetch-site");
    let mut sfs_values = request.headers().get_all(&sec_fetch_site_hdr).iter();
    if let Some(first_sfs) = sfs_values.next() {
        if sfs_values.next().is_some() {
            return false;
        }
        let Ok(sfs_str) = first_sfs.to_str() else {
            return false;
        };
        if !sfs_str.trim().eq_ignore_ascii_case("same-origin") {
            return false;
        }
    }

    // 2. Validate raw `Origin` headers fail-closed: reject duplicate, non-UTF-8, or empty values.
    let mut origin_values = request.headers().get_all(ORIGIN).iter();
    let Some(first_origin) = origin_values.next() else {
        return true;
    };
    if origin_values.next().is_some() {
        return false;
    }
    let Ok(raw_origin) = first_origin.to_str().map(str::trim) else {
        return false;
    };
    if raw_origin.is_empty() {
        return false;
    }

    let Some(ParsedOrigin::Tuple {
        host: origin_host,
        effective_port: origin_port,
        scheme: origin_scheme,
    }) = parse_origin_header(raw_origin, false)
    else {
        return false;
    };

    // Match against `APP_URL` directly (handles HTTP/2 / missing Host / reverse proxies).
    if let Ok(parsed_app) = Url::parse(&laravel::config().app.url)
        && let Some(app_host_raw) = parsed_app.host_str()
    {
        let app_host_clean = app_host_raw.trim_start_matches('[').trim_end_matches(']');
        let app_scheme = parsed_app.scheme();
        let app_default = if app_scheme.eq_ignore_ascii_case("https") {
            443
        } else {
            80
        };
        let app_port = parsed_app.port().unwrap_or(app_default);
        let app_host_canon = app_host_clean
            .parse::<std::net::Ipv6Addr>()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|_| app_host_clean.to_ascii_lowercase());
        if origin_host.eq_ignore_ascii_case(&app_host_canon)
            && origin_port == app_port
            && origin_scheme.eq_ignore_ascii_case(app_scheme)
        {
            return true;
        }
    }

    // Also match strictly against the request's effective `(scheme, canonical host, port)`,
    // preserving non-default ports on HTTP/2 requests via `uri().authority()`.
    let host_raw = request
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| request.uri().authority().map(|a| a.as_str()));

    if let Some(raw_host) = host_raw
        && let Some((req_host, req_port)) = parse_authority(raw_host)
    {
        let req_https = is_https_request(request);
        let req_scheme = if req_https { "https" } else { "http" };
        let req_default_port = if req_https { 443 } else { 80 };
        let effective_req_port = req_port.unwrap_or(req_default_port);
        if origin_scheme.eq_ignore_ascii_case(req_scheme)
            && origin_host.eq_ignore_ascii_case(&req_host)
            && origin_port == effective_req_port
        {
            return true;
        }
    }

    false
}

fn normalize_cp_prefix(raw: &str) -> String {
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

fn generate_csp_nonce() -> Result<String, laravel::Error> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|err| {
        std::io::Error::other(format!("failed to generate CSPRNG CSP nonce: {err}"))
    })?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn is_html_response(headers: &HeaderMap) -> bool {
    let Some(ct) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let media_type = ct.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("text/html")
}

fn is_svg_response(headers: &HeaderMap) -> bool {
    let Some(ct) = headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let media_type = ct.split(';').next().unwrap_or("").trim();
    media_type.eq_ignore_ascii_case("image/svg+xml")
}

fn is_safe_csp_nonce(nonce: &str) -> bool {
    !nonce.is_empty()
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'/' | b'='))
}

/// Reads a Vite HMR `hot` file in `Environment::Local` and returns `(http_origin, ws_origin)`.
/// Fails closed (returns `None`) if the file is missing, a symlink, oversized, or contains an invalid origin.
pub fn read_vite_hmr_origins(hot_file: &Path) -> Option<(String, String)> {
    let meta = fs::symlink_metadata(hot_file).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_HOT_FILE_BYTES as u64 {
        return None;
    }
    let raw = fs::read_to_string(hot_file).ok()?;
    let parsed = parse_clean_http_origin(raw.trim())?;

    let http_origin = format_origin(parsed.scheme(), &parsed)?;
    let ws_scheme = if parsed.scheme() == "https" {
        "wss"
    } else {
        "ws"
    };
    let ws_origin = format_origin(ws_scheme, &parsed)?;
    Some((http_origin, ws_origin))
}

fn contains_csp_forbidden_char(s: &str) -> bool {
    s.chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"'))
}

fn parse_clean_origin(raw: &str, allowed_schemes: &[&str]) -> Option<Url> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || contains_csp_forbidden_char(trimmed) {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !allowed_schemes.contains(&parsed.scheme())
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
    {
        return None;
    }
    parsed.host_str().filter(|h| !h.is_empty())?;
    Some(parsed)
}

fn parse_clean_http_origin(raw: &str) -> Option<Url> {
    parse_clean_origin(raw, &["http", "https"])
}

fn parse_clean_reverb_public_origin(raw: &str) -> Option<Url> {
    parse_clean_origin(raw, &["http", "https", "ws", "wss"])
}

fn format_origin(scheme: &str, parsed: &Url) -> Option<String> {
    let host = parsed.host_str()?;
    let default_port = match scheme {
        "https" | "wss" => 443,
        "http" | "ws" => 80,
        _ => return None,
    };
    let port = parsed.port();
    let origin = match port {
        Some(p) if p != default_port => format!("{scheme}://{host}:{p}"),
        _ => format!("{scheme}://{host}"),
    };
    if contains_csp_forbidden_char(&origin) {
        return None;
    }
    Some(origin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn cp_path_matching_respects_segment_boundaries() {
        let mw = StokeSecurityHeaders::new("/cp", false, PathBuf::from("/nonexistent"), None);
        assert!(mw.is_cp_path("/cp"));
        assert!(mw.is_cp_path("/cp/"));
        assert!(mw.is_cp_path("/cp/login"));
        assert!(mw.is_cp_path("/cp/collections/articles"));
        assert!(!mw.is_cp_path("/"));
        assert!(!mw.is_cp_path("/cpanel"));
        assert!(!mw.is_cp_path("/cp-public"));
        assert!(!mw.is_cp_path("/articles/cp"));

        let custom = StokeSecurityHeaders::new("studio/", false, PathBuf::from("/nonexistent"), None);
        assert!(custom.is_cp_path("/studio"));
        assert!(custom.is_cp_path("/studio/dashboard"));
        assert!(!custom.is_cp_path("/cp"));
    }

    #[test]
    fn baseline_headers_do_not_clobber_stricter_route_headers() {
        let mut headers = HeaderMap::new();
        headers.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
        headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));

        StokeSecurityHeaders::apply_baseline_headers(&mut headers);

        assert_eq!(headers.get(X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
        assert_eq!(headers.get(REFERRER_POLICY).unwrap(), "same-origin");
        assert_eq!(headers.get(X_FRAME_OPTIONS).unwrap(), "DENY");
        assert_eq!(
            headers.get(HEADER_PERMISSIONS_POLICY).unwrap(),
            DEFAULT_PERMISSIONS_POLICY
        );
    }

    #[test]
    fn cp_csp_emits_strict_nonce_without_unsafe_eval_or_hmr_outside_local() {
        let dir = TempDir::new().unwrap();
        let hot = dir.path().join("hot");
        fs::write(&hot, "http://127.0.0.1:5173\n").unwrap();

        // Production/Testing MUST ignore public/hot even if present on disk.
        let prod = StokeSecurityHeaders::new(
            "/cp",
            false,
            hot.clone(),
            Some("wss://reverb.example.com".to_owned()),
        );
        let prod_csp = prod.build_cp_csp("abc123XYZ_-nonce");
        assert!(prod_csp.contains("default-src 'self'"));
        assert!(prod_csp.contains("script-src 'self' 'nonce-abc123XYZ_-nonce';"));
        assert!(!prod_csp.contains("'unsafe-eval'"));
        assert!(!prod_csp.contains("5173"));
        assert!(prod_csp.contains("connect-src 'self' wss://reverb.example.com;"));
        assert!(prod_csp.contains("frame-src 'self'"));
        assert!(prod_csp.contains("frame-ancestors 'self'"));
        assert!(prod_csp.contains("object-src 'none'"));
        assert!(prod_csp.contains("base-uri 'self'"));
        assert!(prod_csp.contains("form-action 'self'"));

        // Local env WITH valid public/hot adds Vite HMR HTTP + WS origins cleanly.
        let local = StokeSecurityHeaders::new(
            "/cp",
            true,
            hot,
            Some("ws://127.0.0.1:8080".to_owned()),
        );
        let local_csp = local.build_cp_csp("localNonce99");
        assert!(local_csp.contains("script-src 'self' 'nonce-localNonce99' http://127.0.0.1:5173;"));
        assert!(
            local_csp.contains(
                "connect-src 'self' ws://127.0.0.1:8080 http://127.0.0.1:5173 ws://127.0.0.1:5173;"
            )
        );
    }

    #[test]
    fn malicious_hot_file_cannot_inject_csp_directives() {
        let dir = TempDir::new().unwrap();
        let hot = dir.path().join("hot");
        fs::write(&hot, "http://127.0.0.1:5173; script-src 'unsafe-inline' *").unwrap();

        assert!(read_vite_hmr_origins(&hot).is_none());

        fs::write(&hot, "javascript:alert(1)").unwrap();
        assert!(read_vite_hmr_origins(&hot).is_none());

        fs::write(&hot, "http://user:pass@127.0.0.1:5173").unwrap();
        assert!(read_vite_hmr_origins(&hot).is_none());

        fs::write(&hot, "http://127.0.0.1:5173,default-src *").unwrap();
        assert!(read_vite_hmr_origins(&hot).is_none());

        // Nonce containing CSP metacharacters is rejected cleanly instead of injected.
        let mw = StokeSecurityHeaders::new("/cp", false, hot.clone(), None);
        let sanitized = mw.build_cp_csp("bad'; script-src 'unsafe-eval");
        assert!(sanitized.contains("script-src 'self';"));
        assert!(!sanitized.contains("bad'"));
        assert!(!sanitized.contains("unsafe-eval"));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let target = dir.path().join("real-hot");
            fs::write(&target, "http://127.0.0.1:5173").unwrap();
            let sym_hot = dir.path().join("sym-hot");
            symlink(&target, &sym_hot).unwrap();
            assert!(
                read_vite_hmr_origins(&sym_hot).is_none(),
                "symlinked public/hot must fail closed"
            );
        }
    }

    #[test]
    fn nonces_are_unique_128_bit_base64url() {
        let a = generate_csp_nonce().unwrap();
        let b = generate_csp_nonce().unwrap();
        assert_eq!(a.len(), 22);
        assert_eq!(b.len(), 22);
        assert_ne!(a, b);
        assert!(
            a.bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
    }

    #[test]
    fn extract_reverb_ws_origin_supports_public_url_override_and_fails_closed() {
        use laravel::config::broadcasting::Reverb;

        let mut broadcasting = Broadcasting::default();
        broadcasting.add_connection(
            "reverb",
            Reverb::new("stoke-app", "stoke-key", "stoke-secret").endpoint("http://reverb:8080"),
        );
        broadcasting.default = "reverb".into();

        // Default (no public_url) derives from internal endpoint.
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(&broadcasting, None).as_deref(),
            Some("ws://reverb:8080")
        );
        // Whitespace-only override behaves as unset.
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(&broadcasting, Some("   ")).as_deref(),
            Some("ws://reverb:8080")
        );
        // Docker Compose browser override.
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(
                &broadcasting,
                Some("ws://localhost:8080")
            )
            .as_deref(),
            Some("ws://localhost:8080")
        );
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(
                &broadcasting,
                Some("http://127.0.0.1:8080/")
            )
            .as_deref(),
            Some("ws://127.0.0.1:8080")
        );
        // Reverse proxy TLS override normalizes default port 443.
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(
                &broadcasting,
                Some("wss://cms.example.com:443")
            )
            .as_deref(),
            Some("wss://cms.example.com")
        );
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(
                &broadcasting,
                Some("https://cms.example.com")
            )
            .as_deref(),
            Some("wss://cms.example.com")
        );
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(
                &broadcasting,
                Some("wss://ws.example.com:8443")
            )
            .as_deref(),
            Some("wss://ws.example.com:8443")
        );
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(&broadcasting, Some("ws://[::1]:8080"))
                .as_deref(),
            Some("ws://[::1]:8080")
        );

        // Malformed or injection attempts MUST fail closed to None.
        for bad in [
            "javascript:alert(1)",
            "wss://evil.com; script-src 'unsafe-inline'",
            "wss://user:pass@evil.com",
            "wss://evil.com/path",
            "wss://evil.com?a=1",
            "wss://evil.com#frag",
            "wss://evil.com///",
            "ftp://evil.com",
        ] {
            assert_eq!(
                StokeSecurityHeaders::extract_reverb_ws_origin(&broadcasting, Some(bad)),
                None,
                "malformed STOKE_REVERB_PUBLIC_URL {bad:?} must fail closed"
            );
        }

        // Disabled broadcasting driver ignores STOKE_REVERB_PUBLIC_URL.
        broadcasting.default = "discard".into();
        assert_eq!(
            StokeSecurityHeaders::extract_reverb_ws_origin(
                &broadcasting,
                Some("wss://cms.example.com")
            ),
            None
        );
    }

    #[test]
    fn blocks_hidden_and_meta_paths_under_media_prefixes_without_intercepting_traversal() {
        let cfg = stoke_core::config::StokeConfig::load_from_str_with_env(
            r#"
storage:
  default_disk: library
  disks:
    library:
      driver: local
      root: media/library
      url: /media
      visibility: public
"#,
            |_| None,
        )
        .expect("parse storage config");
        let mw = StokeSecurityHeaders::new("/cp", false, PathBuf::from("public/hot"), None)
            .with_storage_config(&cfg.storage);

        assert!(mw.is_blocked_hidden_media_path("/assets/home/.meta/whale.svg.yaml"));
        assert!(mw.is_blocked_hidden_media_path("/assets/home/%2emeta/whale.svg.yaml"));
        assert!(mw.is_blocked_hidden_media_path("/media/home/.meta/whale.svg.yaml"));
        assert!(mw.is_blocked_hidden_media_path("/media/.secret"));
        // Normal files, traversal (`..` handled as 400 downstream), and root `.well-known` pass through.
        assert!(!mw.is_blocked_hidden_media_path("/media/home/whale.svg"));
        assert!(!mw.is_blocked_hidden_media_path("/assets/%2e%2e/config/stoke.yaml"));
        assert!(!mw.is_blocked_hidden_media_path("/.well-known/security.txt"));
    }
}
