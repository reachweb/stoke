//! Outer HTTP layer enforcing canonical trailing-slash `301 Moved Permanently` redirects
//! before `laravel-rust`'s `KernelLayer::trim_trailing_slashes` normalizes request URIs.
//!
//! - Under default `trailing_slash: never`: `/en/` -> `301 /en`, `/support/` -> `301 /support`
//!   (preserving query strings, keeping `/` at `200 OK`, and passing 404s through directly).
//! - Under `trailing_slash: always`: `/en` -> `301 /en/`, `/support` -> `301 /support/`,
//!   while `/en/` and `/support/` pass through to `KernelLayer` and render `200 OK` with zero loop.

use std::net::{IpAddr, SocketAddr};
use std::str::FromStr;
use std::sync::Arc;

use laravel::axum::Router;
use laravel::axum::extract::{ConnectInfo, Request as AxumRequest, State};
use laravel::axum::http::header::{CACHE_CONTROL, HOST, HeaderName, LOCATION};
use laravel::axum::http::{HeaderValue, Method, StatusCode};
use laravel::axum::middleware::{self, Next};
use laravel::axum::response::{IntoResponse as _, Response as AxumResponse};
use laravel::config::Config;
use laravel::config::app::Environment;
use stoke_core::fs::SafePath;
use stoke_core::store::graph::{apply_trailing_slash, normalize_uri};

use crate::http::middleware::reverb_hardening::TrustedProxyEntry;
use crate::http::middleware::security_headers::StokeSecurityHeaders;
use crate::http::origin::parse_authority;
use crate::state::AppState;

const HEADER_X_FORWARDED_HOST: HeaderName = HeaderName::from_static("x-forwarded-host");

#[derive(Clone)]
struct TrailingSlashLayerState {
    app_state: Arc<AppState>,
    /// Whether `LARAVEL_CLOUD=1` is active (mirrors `laravel-rust`'s `TrustHosts::is_off`).
    is_laravel_cloud: bool,
    /// Allowed host patterns enforced in non-local/non-testing environments (mirrors `TrustHosts`).
    trusted_hosts: Option<Vec<String>>,
    /// Parsed trusted proxy IP/CIDR/wildcard entries mirroring `TrustProxies` & `ReverbHardeningMiddleware`.
    trusted_proxies: Vec<TrustedProxyEntry>,
    /// Whether `X-Forwarded-Host` is honored from trusted proxies.
    trust_forwarded_host: bool,
}

impl TrailingSlashLayerState {
    fn from_state(app_state: Arc<AppState>, app_config: Option<&Config>) -> Self {
        let is_laravel_cloud = app_config.is_some_and(|cfg| cfg.app.laravel_cloud);
        let trusted_hosts = app_config.and_then(|cfg| {
            if matches!(cfg.app.env, Environment::Local | Environment::Testing) {
                return None;
            }
            let mut hosts: Vec<String> = Vec::new();
            if let Ok(parsed) = url::Url::parse(&cfg.app.url)
                && let Some(host) = parsed.host_str()
            {
                let lower = host
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_ascii_lowercase();
                if !lower.is_empty() && !hosts.contains(&lower) {
                    hosts.push(lower.clone());
                }
                if !lower.is_empty() && IpAddr::from_str(&lower).is_err() {
                    let wildcard = format!("*.{lower}");
                    if !hosts.contains(&wildcard) {
                        hosts.push(wildcard);
                    }
                }
            }
            if !is_laravel_cloud {
                for site in &app_state.config.sites {
                    if let Ok(parsed) = url::Url::parse(&site.url)
                        && let Some(host) = parsed.host_str()
                    {
                        let lower = host
                            .trim_start_matches('[')
                            .trim_end_matches(']')
                            .to_ascii_lowercase();
                        if !lower.is_empty() && !hosts.contains(&lower) {
                            hosts.push(lower);
                        }
                    }
                }
            }
            (!hosts.is_empty()).then_some(hosts)
        });

        let boot_settings = app_state.trusted_proxy_settings();
        let mut trusted_proxies: Vec<TrustedProxyEntry> = boot_settings
            .proxies
            .iter()
            .filter_map(|tok| TrustedProxyEntry::parse(tok))
            .collect();
        // Mirror `laravel-rust`'s native Laravel Cloud load-balancer proxy trust when
        // `LARAVEL_CLOUD=1` and the application has not configured custom trusted proxies.
        if trusted_proxies.is_empty() && is_laravel_cloud {
            trusted_proxies.push(TrustedProxyEntry::All);
        }

        let header_tokens = &boot_settings.forwarded_headers;
        let trust_forwarded_host = !trusted_proxies.is_empty()
            && (header_tokens.is_empty()
                || header_tokens
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case("x-forwarded-host")));

        Self {
            app_state,
            is_laravel_cloud,
            trusted_hosts,
            trusted_proxies,
            trust_forwarded_host,
        }
    }

    fn peer_is_trusted_proxy(&self, request: &AxumRequest) -> bool {
        if !self.trust_forwarded_host || self.trusted_proxies.is_empty() {
            return false;
        }
        // Match `laravel-rust`'s `TrustProxies::apply`: require a verified peer `ConnectInfo`
        // before honoring forwarded headers even when `TrustedProxyEntry::All` is configured.
        let Some(ci) = request.extensions().get::<ConnectInfo<SocketAddr>>() else {
            return false;
        };
        if self
            .trusted_proxies
            .iter()
            .any(|entry| matches!(entry, TrustedProxyEntry::All))
        {
            return true;
        }
        let canonical = ci.0.ip().to_canonical();
        self.trusted_proxies
            .iter()
            .any(|entry| entry.contains(canonical))
    }

    #[cfg(test)]
    fn host_is_trusted(&self, host_with_optional_port: &str) -> bool {
        self.host_is_trusted_for_request(None, host_with_optional_port)
    }

    fn host_is_trusted_for_request(
        &self,
        request: Option<&AxumRequest>,
        host_with_optional_port: &str,
    ) -> bool {
        let has_any_forwarded_host = request.is_some_and(|req| {
            req.headers()
                .get_all(&HEADER_X_FORWARDED_HOST)
                .iter()
                .any(|val| !val.as_bytes().iter().all(u8::is_ascii_whitespace))
        });

        // Mirror `laravel-rust`'s `TrustHosts::is_off`: on Laravel Cloud, platform ingress only
        // routes the environment's own domains, so bypass host allowlist ONLY when EVERY
        // `X-Forwarded-Host` header line is absent or blank (preventing duplicate-header bypass).
        if self.is_laravel_cloud && !has_any_forwarded_host {
            return true;
        }
        let Some(ref allowed) = self.trusted_hosts else {
            return true;
        };

        let host_matches_allowed = |candidate: &str| -> bool {
            let Some((host, _port)) = parse_authority(candidate) else {
                return false;
            };
            if host.is_empty() {
                return false;
            }
            allowed.iter().any(|pattern| {
                if let Some(suffix) = pattern.strip_prefix("*.") {
                    host.ends_with(&format!(".{suffix}")) && host.len() > suffix.len() + 1
                } else {
                    host == *pattern
                }
            })
        };

        // When a trusted proxy forwards `X-Forwarded-Host`, also verify the leftmost non-empty
        // token (matching `laravel-rust`'s `TrustHosts` / `request::lazy_origin` parsing) and
        // reject non-UTF-8 / disagreeing forwarded headers so we never emit a `301` for a request
        // that `TrustHosts` would reject with `400 Bad Request`.
        if let Some(req) = request
            && has_any_forwarded_host
            && self.peer_is_trusted_proxy(req)
        {
            let mut first_non_empty: Option<&str> = None;
            for raw_hdr in req.headers().get_all(&HEADER_X_FORWARDED_HOST) {
                let Ok(hdr_str) = raw_hdr.to_str() else {
                    return false;
                };
                for token in hdr_str.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    if token.chars().any(|c| c.is_control() || c.is_whitespace()) {
                        return false;
                    }
                    if first_non_empty.is_none() {
                        first_non_empty = Some(token);
                    }
                }
            }
            if let Some(leftmost) = first_non_empty
                && !host_matches_allowed(leftmost)
            {
                return false;
            }
        }

        host_matches_allowed(host_with_optional_port)
    }
}

/// Wraps a built `laravel-rust` [`Router`] with Stoke's outer canonical trailing-slash redirect layer.
///
/// Must be applied outside `Application::into_router()` (which already embeds `KernelLayer`)
/// so redirects observe the raw incoming path before `trim_trailing_slashes` mutates the URI and
/// before `StaticHtmlCacheMiddleware` serves cached entries.
pub fn wrap_public_router(router: Router, state: Arc<AppState>) -> Router {
    let layer_state = TrailingSlashLayerState::from_state(state, None);
    router.layer(middleware::from_fn_with_state(
        layer_state,
        redirect_non_canonical_trailing_slash,
    ))
}

/// Same as [`wrap_public_router`], additionally enforcing `TrustHosts` and `TrustProxies`
/// alignment with `app_config` in production deployments (`stoke serve`).
pub fn wrap_public_router_with_config(
    router: Router,
    state: Arc<AppState>,
    app_config: &Config,
) -> Router {
    let layer_state = TrailingSlashLayerState::from_state(state, Some(app_config));
    router.layer(middleware::from_fn_with_state(
        layer_state,
        redirect_non_canonical_trailing_slash,
    ))
}

async fn redirect_non_canonical_trailing_slash(
    State(layer_state): State<TrailingSlashLayerState>,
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

    let state = &layer_state.app_state;
    let graph = state.content_store.load();
    let mode = graph.config.trailing_slash;

    // Zero-allocation fast path (>99.5% of requests): if `raw_path` already conforms to the
    // active trailing-slash mode without duplicate slashes, pass through immediately before
    // running prefix normalizations or allocations.
    let already_canonical = !raw_path.contains("//")
        && match mode {
            stoke_core::config::TrailingSlashMode::Never => !raw_path.ends_with('/'),
            stoke_core::config::TrailingSlashMode::Always => {
                raw_path.ends_with('/')
                    && !raw_path
                        .trim_end_matches('/')
                        .rsplit('/')
                        .next()
                        .unwrap_or("")
                        .contains('.')
            }
        };
    if already_canonical {
        return next.run(request).await;
    }

    // Use boot-time `state.config` for mounted system prefixes (matching Axum's actual mounts).
    let cp_prefix = state.config.brand.cp_prefix.as_str();
    let mcp_path = state.config.mcp.http_path.as_str();
    let asset_prefix = (!state.uses_remote_storage())
        .then(|| state.config.storage.active_local_public_url_prefix())
        .flatten();

    if is_reserved_or_non_cms_path(raw_path, cp_prefix, mcp_path, asset_prefix.as_deref()) {
        return next.run(request).await;
    }

    let canonical_path = apply_trailing_slash(raw_path, mode);
    if canonical_path == raw_path {
        return next.run(request).await;
    }

    // Respect `TrustProxies` (`X-Forwarded-Host`) and `TrustHosts` before issuing redirects so
    // untrusted hosts fall through to `TrustHosts` (`400 Bad Request`) instead of getting a 301.
    let host = extract_effective_host(&request, &layer_state);
    if !layer_state.host_is_trusted_for_request(Some(&request), &host) {
        return next.run(request).await;
    }

    // Never redirect existing files or directories under `public/` (offload fs check off worker).
    let root_dir = state.root().to_path_buf();
    let raw_path_owned = raw_path.to_owned();
    let exists_in_public = tokio::task::spawn_blocking(move || {
        path_exists_in_public_dir(&root_dir, &raw_path_owned)
    })
    .await
    .unwrap_or(false);
    if exists_in_public {
        return next.run(request).await;
    }

    // Only issue a 301 redirect when the canonical path resolves to a real public CMS route
    // (avoiding 301 -> 404 chains on mistyped URLs).
    let lookup_path = normalize_uri(raw_path);
    let route_match = state.site_router.resolve_request_with_templates(
        &graph,
        &host,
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
    StokeSecurityHeaders::apply_baseline_headers(headers);
    resp
}

fn extract_effective_host(request: &AxumRequest, layer_state: &TrailingSlashLayerState) -> String {
    if layer_state.peer_is_trusted_proxy(request)
        // Inspect strictly the rightmost header line and rightmost comma-separated token appended
        // by the closest trusted proxy — never fall back leftward to client-supplied values.
        && let Some(last_header) = request
            .headers()
            .get_all(&HEADER_X_FORWARDED_HOST)
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
        && let Some(rightmost) = last_header.rsplit(',').next().map(str::trim)
        && !rightmost.is_empty()
        && !rightmost
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return rightmost.to_owned();
    }
    request
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or("localhost")
        .to_owned()
}

fn matches_normalized_prefix(normalized_path: &str, prefix: &str) -> bool {
    let clean = prefix.trim().trim_end_matches('/');
    if clean.is_empty() || clean == "/" {
        return false;
    }
    normalized_path == clean
        || normalized_path
            .strip_prefix(clean)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn is_reserved_or_non_cms_path(
    raw_path: &str,
    cp_prefix: &str,
    mcp_path: &str,
    asset_prefix: Option<&str>,
) -> bool {
    let normalized = normalize_uri(raw_path);
    if matches_normalized_prefix(&normalized, cp_prefix)
        || matches_normalized_prefix(&normalized, mcp_path)
    {
        return true;
    }
    if let Some(ap) = asset_prefix
        && matches_normalized_prefix(&normalized, ap)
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
        if matches_normalized_prefix(&normalized, prefix) {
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

    #[test]
    fn trusted_proxy_header_allowlist_cidrs_ipv6_mapped_and_rightmost_xfh() {
        let dir = tempfile::TempDir::new().unwrap();
        let cfg = stoke_core::config::StokeConfig::default();

        // 1. Disallowing `x-forwarded-host` via TrustedProxySettings ignores X-Forwarded-Host.
        let state_no_xfh = Arc::new(
            AppState::try_from_config_with_options(
                dir.path().to_path_buf(),
                cfg.clone(),
                Arc::from(&b"test-key-32-bytes-for-unit-tests"[..]),
                crate::state::AppStateOptions::default().with_trusted_proxies(
                    crate::state::TrustedProxySettings {
                        proxies: vec!["10.0.0.0/8".to_owned()],
                        forwarded_headers: vec![
                            "x-forwarded-for".to_owned(),
                            "x-forwarded-proto".to_owned(),
                        ],
                    },
                ),
            )
            .unwrap(),
        );
        let layer_no_xfh = TrailingSlashLayerState::from_state(state_no_xfh, None);
        assert!(!layer_no_xfh.trust_forwarded_host);

        let mut req_no_xfh = AxumRequest::builder()
            .uri("/about/")
            .header(HOST, "fieldnotes.dev")
            .header(&HEADER_X_FORWARDED_HOST, "spoofed.example")
            .body(laravel::axum::body::Body::empty())
            .unwrap();
        req_no_xfh
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([10, 1, 2, 3], 44321))));
        assert_eq!(extract_effective_host(&req_no_xfh, &layer_no_xfh), "fieldnotes.dev");

        // 2. Allowing `x-forwarded-host` matches CIDR and IPv4-mapped IPv6 peers, and selects the
        //    rightmost proxy-appended X-Forwarded-Host value (ignoring leftmost client spoof).
        let state_with_xfh = Arc::new(
            AppState::try_from_config_with_options(
                dir.path().to_path_buf(),
                cfg,
                Arc::from(&b"test-key-32-bytes-for-unit-tests"[..]),
                crate::state::AppStateOptions::default().with_trusted_proxies(
                    crate::state::TrustedProxySettings {
                        proxies: vec!["10.0.0.0/8".to_owned()],
                        forwarded_headers: vec!["x-forwarded-host".to_owned()],
                    },
                ),
            )
            .unwrap(),
        );
        let layer_with_xfh = TrailingSlashLayerState::from_state(state_with_xfh, None);
        assert!(layer_with_xfh.trust_forwarded_host);

        let mut req_mapped_v6 = AxumRequest::builder()
            .uri("/about/")
            .header(HOST, "internal.local")
            .header(&HEADER_X_FORWARDED_HOST, "evil.example, fieldnotes.dev")
            .body(laravel::axum::body::Body::empty())
            .unwrap();
        let mapped_v6: IpAddr = "::ffff:10.9.8.7".parse().unwrap();
        req_mapped_v6
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(mapped_v6, 51234)));
        assert_eq!(
            extract_effective_host(&req_mapped_v6, &layer_with_xfh),
            "fieldnotes.dev"
        );

        // 3. Trailing blank X-Forwarded-Host token must NOT fall back leftward to client spoof.
        let mut req_trailing_blank = AxumRequest::builder()
            .uri("/about/")
            .header(HOST, "fieldnotes.dev")
            .header(&HEADER_X_FORWARDED_HOST, "evil.example, ")
            .body(laravel::axum::body::Body::empty())
            .unwrap();
        req_trailing_blank
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(mapped_v6, 51234)));
        assert_eq!(
            extract_effective_host(&req_trailing_blank, &layer_with_xfh),
            "fieldnotes.dev"
        );

        // 4. `host_is_trusted` rejects bracketed host spoofing and empty-port syntax.
        let mut strict_layer = layer_with_xfh.clone();
        strict_layer.trusted_hosts = Some(vec!["fieldnotes.dev".to_owned()]);
        assert!(strict_layer.host_is_trusted("fieldnotes.dev"));
        assert!(strict_layer.host_is_trusted("fieldnotes.dev:443"));
        assert!(!strict_layer.host_is_trusted("[fieldnotes.dev]evil.com"));
        assert!(!strict_layer.host_is_trusted("fieldnotes.dev:"));

        // 5. On Laravel Cloud, duplicate empty + attacker `X-Forwarded-Host` MUST NOT bypass
        //    host allowlist, and leftmost untrusted token MUST fail closed to match `TrustHosts`.
        let mut cloud_layer = strict_layer.clone();
        cloud_layer.is_laravel_cloud = true;
        cloud_layer.trusted_proxies = vec![TrustedProxyEntry::All];
        cloud_layer.trust_forwarded_host = true;

        let mut dup_xfh_req = AxumRequest::builder()
            .uri("/about/")
            .header(HOST, "fieldnotes.dev")
            .header(&HEADER_X_FORWARDED_HOST, "")
            .header(&HEADER_X_FORWARDED_HOST, "attacker.example")
            .body(laravel::axum::body::Body::empty())
            .unwrap();
        dup_xfh_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(mapped_v6, 51234)));
        let dup_host = extract_effective_host(&dup_xfh_req, &cloud_layer);
        assert_eq!(dup_host, "attacker.example");
        assert!(
            !cloud_layer.host_is_trusted_for_request(Some(&dup_xfh_req), &dup_host),
            "empty first X-Forwarded-Host + attacker second X-Forwarded-Host must NOT bypass Laravel Cloud host check"
        );

        let leftmost_spoof_host = extract_effective_host(&req_mapped_v6, &cloud_layer);
        assert_eq!(leftmost_spoof_host, "fieldnotes.dev");
        assert!(
            !cloud_layer.host_is_trusted_for_request(Some(&req_mapped_v6), &leftmost_spoof_host),
            "leftmost untrusted X-Forwarded-Host token must fail closed to align with laravel-rust TrustHosts"
        );
    }
}
