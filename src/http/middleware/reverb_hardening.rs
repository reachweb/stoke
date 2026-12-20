//! Laravel Reverb upgrade-hardening middleware registered via `.with_reverb(...)` (`R7.1` Wave 3).
//!
//! Guards every Reverb server route (`/app/{key}` WebSocket upgrades, `/apps/*` signed HTTP API,
//! and `/up` health checks) with three defense-in-depth layers:
//!
//! 1. **Fail-closed RFC 6454 `Origin` validation** derived from configured Stoke site URLs,
//!    explicit `APP_URL`, `STOKE_REVERB_ALLOWED_ORIGINS`, and explicit non-wildcard
//!    `REVERB_APP_ALLOWED_ORIGINS` (tightening Reverb's permissive `["*"]` default). WebSocket
//!    upgrade endpoints (`/app/{key}`) strictly require a valid allowed `Origin` header to block
//!    Cross-Site WebSocket Hijacking (CSWSH); `/apps/*` and `/up` permit omitted `Origin` for
//!    server-to-server API calls and health checks while rejecting disallowed `Origin` headers.
//! 2. **Shared-store per-IP rate limiting via [`Throttle::by`]** (`reverb:upgrade:{ip}` on
//!    `/app/{key}`, `reverb:api:{ip}` on `/apps/*`) backed by Laravel's configured cache store.
//! 3. **Baseline security headers** (`X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`,
//!    `Referrer-Policy: no-referrer`, and `Cache-Control: no-store` on non-`101` HTTP responses).

use laravel::config::Config;
use laravel::config::app::Environment;
use laravel::http::header::{
    CACHE_CONTROL, HeaderMap, HeaderValue, ORIGIN, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS,
    X_FRAME_OPTIONS,
};
use laravel::http::middleware::Throttle;
use laravel::http::{Middleware, Next, Request, Response, StatusCode};
use stoke_core::config::StokeConfig;
use url::Url;

use crate::http::errors::api_error_response;

/// Default maximum WebSocket upgrade attempts per minute per client IP (`STOKE_REVERB_UPGRADE_RPM`).
pub const DEFAULT_REVERB_UPGRADE_RPM: u32 = 60;

/// Default maximum signed Reverb HTTP API requests per minute per client IP (`STOKE_REVERB_API_RPM`).
pub const DEFAULT_REVERB_API_RPM: u32 = 600;

/// Environment overrides resolved during [`ServiceProvider::config`] for Reverb middleware.
#[derive(Debug, Clone, Default)]
pub struct ReverbHardeningEnv {
    /// Explicit `APP_URL` value if set in the active environment.
    pub explicit_app_url: Option<String>,
    /// Comma-separated `STOKE_REVERB_ALLOWED_ORIGINS` overrides.
    pub extra_allowed_origins: Option<String>,
    /// Optional `STOKE_REVERB_UPGRADE_RPM` override.
    pub upgrade_rpm: Option<u32>,
    /// Optional `STOKE_REVERB_API_RPM` override.
    pub api_rpm: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowedPort {
    Any,
    Exact(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ReverbOriginRule {
    /// Strict RFC 6454 `<scheme>://<host>[:<port>]` match (with optional `:*` port wildcard).
    Exact {
        scheme: String,
        host: String,
        port: AllowedPort,
    },
    /// Hostname rule from explicit non-`*` `REVERB_APP_ALLOWED_ORIGINS` (`admin.example.com` or
    /// `*.example.com`). Requires `https` outside `local`/`testing`.
    HostPattern {
        suffix: String,
        wildcard_subdomain: bool,
        allow_http: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedOrigin {
    scheme: String,
    host: String,
    effective_port: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReverbRouteKind {
    WebSocketUpgrade,
    HttpApi,
    Health,
    Other,
}

/// Hardening middleware mounted in front of Laravel Reverb via `.with_reverb(...)`.
#[derive(Debug, Clone)]
pub struct ReverbHardeningMiddleware {
    path_prefix: String,
    allowed_origins: Vec<ReverbOriginRule>,
    upgrade_limit_rpm: u32,
    api_limit_rpm: u32,
}

impl ReverbHardeningMiddleware {
    /// Builds [`ReverbHardeningMiddleware`] from Stoke's resolved [`StokeConfig`], Laravel's
    /// [`Config`], and optional environment overrides captured during provider configuration.
    #[must_use]
    pub fn from_config(
        stoke_config: &StokeConfig,
        config: &Config,
        env_overrides: &ReverbHardeningEnv,
    ) -> Self {
        let is_local = config.app.env == Environment::Local;
        let allow_http_host_patterns =
            matches!(config.app.env, Environment::Local | Environment::Testing);

        let mut rules: Vec<ReverbOriginRule> = Vec::new();
        let push_unique = |rules: &mut Vec<ReverbOriginRule>, rule: ReverbOriginRule| {
            if !rules.iter().any(|existing| existing == &rule) {
                rules.push(rule);
            }
        };

        // 1. Origins from configured `sites[].url`.
        for site in &stoke_config.sites {
            if let Some(rule) = parse_origin_from_url(site.url.trim()) {
                push_unique(&mut rules, rule);
            }
        }

        // 2. Explicit `APP_URL` (or Laravel's default `config.app.url` only if no site URLs were valid).
        if let Some(raw_app_url) = env_overrides
            .explicit_app_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(rule) = parse_origin_from_url(raw_app_url) {
                push_unique(&mut rules, rule);
            }
        } else if rules.is_empty()
            && let Some(rule) = parse_origin_from_url(config.app.url.trim())
        {
            push_unique(&mut rules, rule);
        }

        // 3. Explicit `STOKE_REVERB_ALLOWED_ORIGINS` (comma-separated RFC 6454 origins / `:*`).
        if let Some(raw_extra) = env_overrides.extra_allowed_origins.as_deref() {
            for candidate in raw_extra.split(',') {
                if let Some(rule) = parse_allowed_origin_rule(candidate) {
                    push_unique(&mut rules, rule);
                }
            }
        }

        // 4. Explicit non-wildcard entries from `REVERB_APP_ALLOWED_ORIGINS` (`config.reverb.apps`).
        //    Bare `"*"` is intentionally ignored so Reverb's permissive default never weakens
        //    Stoke's fail-closed Origin allowlist.
        for reverb_app in &config.reverb.apps {
            for raw_entry in &reverb_app.allowed_origins {
                let trimmed = raw_entry.trim();
                if trimmed.is_empty() || trimmed == "*" {
                    continue;
                }
                if let Some(rule) = parse_allowed_origin_rule(trimmed) {
                    push_unique(&mut rules, rule);
                } else if let Some(rule) =
                    parse_reverb_host_pattern(trimmed, allow_http_host_patterns)
                {
                    push_unique(&mut rules, rule);
                }
            }
        }

        // 5. In local development, allow loopback HTTP origins on any dev port (`stoke dev` / Vite).
        if is_local {
            for loopback in [
                "http://localhost:*",
                "http://127.0.0.1:*",
                "http://[::1]:*",
            ] {
                if let Some(rule) = parse_allowed_origin_rule(loopback) {
                    push_unique(&mut rules, rule);
                }
            }
        }

        let upgrade_limit_rpm = env_overrides
            .upgrade_rpm
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_REVERB_UPGRADE_RPM);
        let api_limit_rpm = env_overrides
            .api_rpm
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_REVERB_API_RPM);

        Self {
            path_prefix: normalize_reverb_path_prefix(&config.reverb.path),
            allowed_origins: rules,
            upgrade_limit_rpm,
            api_limit_rpm,
        }
    }

    /// Validates an incoming `Origin` header value against the fail-closed allowlist.
    #[must_use]
    pub fn is_origin_allowed(&self, raw_origin: &str) -> bool {
        let Some(parsed) = parse_origin_header(raw_origin) else {
            return false;
        };

        self.allowed_origins.iter().any(|rule| match rule {
            ReverbOriginRule::Exact { scheme, host, port } => {
                scheme == &parsed.scheme
                    && host == &parsed.host
                    && match port {
                        AllowedPort::Any => true,
                        AllowedPort::Exact(expected) => *expected == parsed.effective_port,
                    }
            }
            ReverbOriginRule::HostPattern {
                suffix,
                wildcard_subdomain,
                allow_http,
            } => {
                let scheme_ok =
                    parsed.scheme == "https" || (*allow_http && parsed.scheme == "http");
                if !scheme_ok {
                    return false;
                }
                if *wildcard_subdomain {
                    parsed.host.strip_suffix(suffix.as_str()).is_some_and(|prefix| {
                        prefix.ends_with('.') && prefix.len() > 1 && !prefix.starts_with('.')
                    })
                } else {
                    parsed.host == *suffix
                }
            }
        })
    }

    fn classify_route(&self, path: &str) -> ReverbRouteKind {
        let subpath = if self.path_prefix.is_empty() {
            path
        } else if let Some(rest) = path.strip_prefix(&self.path_prefix) {
            if rest.is_empty() {
                "/"
            } else if rest.starts_with('/') {
                rest
            } else {
                return ReverbRouteKind::Other;
            }
        } else {
            return ReverbRouteKind::Other;
        };

        if subpath.starts_with("/app/") {
            ReverbRouteKind::WebSocketUpgrade
        } else if subpath == "/apps" || subpath.starts_with("/apps/") {
            ReverbRouteKind::HttpApi
        } else if subpath == "/up" {
            ReverbRouteKind::Health
        } else {
            ReverbRouteKind::Other
        }
    }

    /// Applies non-clobbering security headers to any Reverb HTTP response.
    pub fn apply_security_headers(headers: &mut HeaderMap, status: StatusCode) {
        headers
            .entry(X_CONTENT_TYPE_OPTIONS)
            .or_insert(HeaderValue::from_static("nosniff"));
        headers
            .entry(X_FRAME_OPTIONS)
            .or_insert(HeaderValue::from_static("DENY"));
        headers
            .entry(REFERRER_POLICY)
            .or_insert(HeaderValue::from_static("no-referrer"));
        if status != StatusCode::SWITCHING_PROTOCOLS {
            headers
                .entry(CACHE_CONTROL)
                .or_insert(HeaderValue::from_static("no-store"));
        }
    }
}

impl Middleware for ReverbHardeningMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let route_kind = self.classify_route(request.path());

        // 1. Fail-closed Origin validation (reject duplicates, non-UTF-8, and disallowed origins).
        let mut origins = request.headers().get_all(ORIGIN).iter();
        match (origins.next(), origins.next()) {
            (Some(_), Some(_)) => {
                return Ok(reverb_forbidden_response(
                    "Multiple Origin headers are not permitted.",
                ));
            }
            (Some(origin_hdr), None) => {
                let Ok(origin_str) = origin_hdr.to_str() else {
                    return Ok(reverb_forbidden_response("Origin header is not valid UTF-8."));
                };
                if !self.is_origin_allowed(origin_str) {
                    return Ok(reverb_forbidden_response(
                        "Origin is not permitted for WebSocket connections.",
                    ));
                }
            }
            (None, None) => {
                // WebSocket upgrades MUST include an allowed browser Origin (blocks CSWSH &
                // unauthenticated non-browser probing); signed `/apps/*` API and `/up` health
                // checks do not send `Origin`.
                if route_kind == ReverbRouteKind::WebSocketUpgrade {
                    return Ok(reverb_forbidden_response(
                        "Missing Origin header on WebSocket upgrade request.",
                    ));
                }
            }
            (None, Some(_)) => unreachable!("second iterator item cannot exist without first"),
        }

        // 2. Shared-store per-IP rate limiting via `Throttle::by`.
        let response_result = match route_kind {
            ReverbRouteKind::WebSocketUpgrade => {
                let key = format!("reverb:upgrade:{}", request.ip());
                let throttle = Throttle::per_minute(self.upgrade_limit_rpm)
                    .bucket("reverb-upgrade")
                    .by(key);
                throttle.handle(request, next).await
            }
            ReverbRouteKind::HttpApi => {
                let key = format!("reverb:api:{}", request.ip());
                let throttle = Throttle::per_minute(self.api_limit_rpm)
                    .bucket("reverb-api")
                    .by(key);
                throttle.handle(request, next).await
            }
            ReverbRouteKind::Health | ReverbRouteKind::Other => Ok(next.run(request).await),
        };

        // 3. Attach baseline security headers to both normal responses and propagated throttle errors.
        match response_result {
            Ok(mut response) => {
                let status = response.status();
                Self::apply_security_headers(response.headers_mut(), status);
                Ok(response)
            }
            Err(err) => Err(attach_reverb_error_headers(err)),
        }
    }
}

fn reverb_forbidden_response(message: &str) -> Response {
    let mut response = api_error_response(StatusCode::FORBIDDEN, "forbidden_origin", message);
    ReverbHardeningMiddleware::apply_security_headers(response.headers_mut(), StatusCode::FORBIDDEN);
    response
}

fn attach_reverb_error_headers(error: laravel::Error) -> laravel::Error {
    error
        .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
        .with_header(X_FRAME_OPTIONS, "DENY")
        .with_header(REFERRER_POLICY, "no-referrer")
        .with_header(CACHE_CONTROL, "no-store")
}

fn normalize_reverb_path_prefix(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("/{trimmed}")
    }
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn parse_origin_header(raw: &str) -> Option<ParsedOrigin> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("null")
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    let default_port = default_port_for_scheme(&scheme)?;

    if rest.is_empty()
        || rest.contains('/')
        || rest.contains('?')
        || rest.contains('#')
        || rest.contains('@')
        || rest.contains('\\')
    {
        return None;
    }

    let authority = laravel::axum::http::uri::Authority::try_from(rest).ok()?;
    let host = normalize_host(authority.host());
    if host.is_empty() {
        return None;
    }
    let effective_port = authority.port_u16().unwrap_or(default_port);

    Some(ParsedOrigin {
        scheme,
        host,
        effective_port,
    })
}

fn parse_origin_from_url(raw: &str) -> Option<ReverbOriginRule> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let default_port = default_port_for_scheme(&scheme)?;
    let host = normalize_host(parsed.host_str()?);
    if host.is_empty() {
        return None;
    }
    let effective_port = parsed.port().unwrap_or(default_port);
    Some(ReverbOriginRule::Exact {
        scheme,
        host,
        port: AllowedPort::Exact(effective_port),
    })
}

fn parse_allowed_origin_rule(raw: &str) -> Option<ReverbOriginRule> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("null") {
        return None;
    }
    if let Some(base) = trimmed.strip_suffix(":*") {
        let parsed = parse_origin_header(base)?;
        // Reject double port such as `http://localhost:8000:*`.
        let after_scheme = base.split_once("://")?.1;
        if let Ok(auth) = laravel::axum::http::uri::Authority::try_from(after_scheme)
            && auth.port_u16().is_some()
        {
            return None;
        }
        return Some(ReverbOriginRule::Exact {
            scheme: parsed.scheme,
            host: parsed.host,
            port: AllowedPort::Any,
        });
    }

    let parsed = parse_origin_header(trimmed)?;
    Some(ReverbOriginRule::Exact {
        scheme: parsed.scheme,
        host: parsed.host,
        port: AllowedPort::Exact(parsed.effective_port),
    })
}

fn parse_reverb_host_pattern(raw: &str, allow_http: bool) -> Option<ReverbOriginRule> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.contains("://")
        || trimmed.contains('/')
        || trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("*.") {
        if rest.is_empty() || rest.contains('*') || rest.starts_with('.') || !rest.contains('.') {
            return None;
        }
        return Some(ReverbOriginRule::HostPattern {
            suffix: rest.to_owned(),
            wildcard_subdomain: true,
            allow_http,
        });
    }

    if trimmed.contains('*') {
        return None;
    }

    let authority = laravel::axum::http::uri::Authority::try_from(trimmed.as_str()).ok()?;
    let host = normalize_host(authority.host());
    if host.is_empty() || authority.port_u16().is_some() {
        return None;
    }

    Some(ReverbOriginRule::HostPattern {
        suffix: host,
        wildcard_subdomain: false,
        allow_http,
    })
}

#[cfg(test)]
mod tests {
    use laravel::Application;
    use laravel::config::reverb::App as ReverbApp;
    use laravel::testing::prelude::*;

    use super::*;

    fn prod_config() -> (StokeConfig, Config) {
        let mut stoke = StokeConfig::default();
        stoke.sites[0].url = "https://cms.example.com".to_owned();

        let mut cfg = Config::default();
        cfg.app.env = Environment::Production;
        cfg.app.url = "http://localhost".to_owned();
        // Simulates Reverb's permissive default `allowed_origins: ["*"]`.
        cfg.reverb
            .apps
            .push(ReverbApp::new("app-id", "app-key", "app-secret"));
        (stoke, cfg)
    }

    #[test]
    fn production_origin_allowlist_ignores_wildcard_default_and_fails_closed() {
        let (stoke, cfg) = prod_config();
        let env = ReverbHardeningEnv {
            explicit_app_url: Some("https://studio.example.com:8443".to_owned()),
            extra_allowed_origins: Some("https://preview.example.com".to_owned()),
            upgrade_rpm: None,
            api_rpm: None,
        };
        let mw = ReverbHardeningMiddleware::from_config(&stoke, &cfg, &env);

        assert!(mw.is_origin_allowed("https://cms.example.com"));
        assert!(mw.is_origin_allowed("https://cms.example.com:443"));
        assert!(mw.is_origin_allowed("https://studio.example.com:8443"));
        assert!(mw.is_origin_allowed("https://preview.example.com"));

        // Scheme downgrade, wrong port, default localhost, null, subdomain spoof, evil domain rejected.
        assert!(!mw.is_origin_allowed("http://cms.example.com"));
        assert!(!mw.is_origin_allowed("https://studio.example.com:9000"));
        assert!(!mw.is_origin_allowed("http://localhost:8000"));
        assert!(!mw.is_origin_allowed("null"));
        assert!(!mw.is_origin_allowed("https://evil.example.com"));
        assert!(!mw.is_origin_allowed("https://cms.example.com.evil.test"));
        assert!(!mw.is_origin_allowed("https://cms.example.com/path"));
        assert!(!mw.is_origin_allowed("https://user@cms.example.com"));
    }

    #[test]
    fn explicit_reverb_host_patterns_enforce_https_in_production_and_reject_wildcard_bypass() {
        let (stoke, mut cfg) = prod_config();
        cfg.reverb.apps[0].allowed_origins = vec![
            "*".to_owned(),
            "*.editorial.example.com".to_owned(),
            "admin.example.com".to_owned(),
        ];
        let mw = ReverbHardeningMiddleware::from_config(&stoke, &cfg, &ReverbHardeningEnv::default());

        assert!(mw.is_origin_allowed("https://desk.editorial.example.com"));
        assert!(mw.is_origin_allowed("https://admin.example.com"));
        assert!(!mw.is_origin_allowed("http://desk.editorial.example.com"));
        assert!(!mw.is_origin_allowed("https://editorial.example.com"));
        assert!(!mw.is_origin_allowed("https://evil-editorial.example.com"));
        assert!(!mw.is_origin_allowed("https://unlisted.other.test"));
    }

    #[tokio::test]
    async fn middleware_enforces_origin_throttle_by_ip_and_security_headers() {
        let (stoke, mut cfg) = prod_config();
        cfg.reverb.path = "/reverb".to_owned();
        let mw = ReverbHardeningMiddleware::from_config(
            &stoke,
            &cfg,
            &ReverbHardeningEnv {
                upgrade_rpm: Some(2),
                ..ReverbHardeningEnv::default()
            },
        );

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_routing(move |routing, _| {
                routing.routes(move |route| {
                    route.middleware(mw).group(|route| {
                        route.get("/reverb/app/{key}", async || "upgrade-ok");
                        route.post("/reverb/apps/{app}/events", async || "events-ok");
                        route.get("/reverb/up", async || "up-ok");
                    });
                });
            })
            .create();

        // 1. Missing Origin on /app/{key} -> 403 + security headers.
        let missing = app.get("/reverb/app/stoke-key").await;
        missing.assert_forbidden();
        assert_eq!(missing.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(missing.header("x-frame-options"), Some("DENY"));
        assert_eq!(missing.header("referrer-policy"), Some("no-referrer"));
        assert_eq!(missing.header("cache-control"), Some("no-store"));

        // 2. Disallowed Origin on /app/{key} -> 403.
        let bad_origin = app
            .get("/reverb/app/stoke-key")
            .header("Origin", "https://evil.attacker.test")
            .await;
        bad_origin.assert_forbidden();

        // 3. Server-to-server /apps/* and /up work without Origin, but reject disallowed Origin.
        let api_ok = app.post("/reverb/apps/1/events").await;
        api_ok.assert_ok();
        assert_eq!(api_ok.header("x-frame-options"), Some("DENY"));

        let api_bad_origin = app
            .post("/reverb/apps/1/events")
            .header("Origin", "https://evil.attacker.test")
            .await;
        api_bad_origin.assert_forbidden();

        let health_ok = app.get("/reverb/up").await;
        health_ok.assert_ok();
        assert_eq!(health_ok.header("x-content-type-options"), Some("nosniff"));

        // 4. Allowed Origin on /app/{key} succeeds up to upgrade_limit_rpm (2), then 429 with
        //    Retry-After and security headers.
        let ok1 = app
            .get("/reverb/app/stoke-key")
            .header("Origin", "https://cms.example.com")
            .await;
        ok1.assert_ok();
        assert_eq!(ok1.header("x-ratelimit-limit"), Some("2"));
        assert_eq!(ok1.header("x-ratelimit-remaining"), Some("1"));
        assert_eq!(ok1.header("x-content-type-options"), Some("nosniff"));

        let ok2 = app
            .get("/reverb/app/stoke-key")
            .header("Origin", "https://cms.example.com")
            .await;
        ok2.assert_ok();
        assert_eq!(ok2.header("x-ratelimit-remaining"), Some("0"));

        let throttled = app
            .get("/reverb/app/stoke-key")
            .header("Origin", "https://cms.example.com")
            .await;
        throttled.assert_status(429);
        assert!(throttled.header("retry-after").is_some());
        assert_eq!(throttled.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(throttled.header("x-frame-options"), Some("DENY"));
        assert_eq!(throttled.header("referrer-policy"), Some("no-referrer"));
    }
}
