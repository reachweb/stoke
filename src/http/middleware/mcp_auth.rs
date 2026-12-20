//! Fail-closed Streamable HTTP MCP authentication, DNS-rebinding (`Origin` + `Host`) protection,
//! token-to-session binding, and shared-store per-token rate limiting (`T3.6`, `R3.1` §4, `R7.1` Wave 3).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use laravel::http::header::{
    AUTHORIZATION, HOST, HeaderName, HeaderValue, ORIGIN, RETRY_AFTER,
};
use laravel::http::{Method, Middleware, Next, Request, Response, StatusCode};
use laravel::model::update;
use laravel::rate_limit::{self, Limit, Quota, TooManyAttempts};
use sha2::{Digest as _, Sha256};
use stoke_core::config::StokeConfig;
use stoke_mcp::{McpCallerContext, McpScope};
use subtle::ConstantTimeEq as _;
use url::Url;

use crate::http::errors::mcp_json_error;
use crate::models::McpToken;
use crate::services::mcp_sinks::McpHttpRuntime;

/// Canonical Personal Access Token prefix (`R3.1` §4.6).
pub const PAT_PREFIX: &str = "stoke_pat_";

/// Number of leading characters stored in `mcp_tokens.token_prefix` for CP display.
pub const PAT_DISPLAY_PREFIX_LEN: usize = 16;

/// Minimum interval between `mcp_tokens.last_used_at` database writes per token.
const LAST_USED_UPDATE_THROTTLE: Duration = Duration::from_secs(60);

/// Hard upper bound on tracked session bindings to prevent unbounded memory growth.
const MAX_TRACKED_SESSIONS: usize = 16_384;

/// Idle TTL for tracked session bindings (2x `LocalSessionManager` default 300s keep-alive).
const SESSION_BINDING_TTL: Duration = Duration::from_secs(600);

/// Soft upper bound triggering stale-entry pruning on per-token `last_used_at` throttle cache.
const MAX_TRACKED_TOKENS: usize = 16_384;

/// Custom MCP session ID header (`Mcp-Session-Id`).
pub const HEADER_MCP_SESSION_ID: HeaderName = HeaderName::from_static("mcp-session-id");

/// Custom rate-limit header advertising the active per-minute request cap.
pub const HEADER_RATE_LIMIT: HeaderName = HeaderName::from_static("x-ratelimit-limit");

/// Custom rate-limit header advertising remaining requests in the active 60-second window.
pub const HEADER_RATE_REMAINING: HeaderName = HeaderName::from_static("x-ratelimit-remaining");

/// Custom rate-limit header advertising the Unix timestamp when the next request is allowed.
pub const HEADER_RATE_RESET: HeaderName = HeaderName::from_static("x-ratelimit-reset");

/// Returns the canonical shared-cache rate-limit key for an MCP Personal Access Token.
#[must_use]
pub fn mcp_token_rate_limit_key(token_id: i64) -> String {
    format!("mcp:token:{token_id}")
}

/// Freshly generated Personal Access Token materials (plaintext returned once, hash persisted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedPat {
    /// Full plaintext token (`stoke_pat_<43-char base64url>`). Display once; never persist or log.
    pub plaintext: String,
    /// First 16 characters stored in `mcp_tokens.token_prefix` for safe UI identification.
    pub token_prefix: String,
    /// 64-character lowercase hex SHA-256 digest stored in `mcp_tokens.token_hash`.
    pub token_hash: String,
}

/// Generates a new cryptographically random 256-bit Personal Access Token (`R3.1` §4.6).
pub fn generate_pat() -> Result<GeneratedPat, String> {
    let mut random_bytes = [0u8; 32];
    getrandom::fill(&mut random_bytes)
        .map_err(|err| format!("failed to gather CSPRNG entropy for MCP PAT: {err}"))?;
    let encoded = URL_SAFE_NO_PAD.encode(random_bytes);
    let plaintext = format!("{PAT_PREFIX}{encoded}");
    let token_prefix: String = plaintext.chars().take(PAT_DISPLAY_PREFIX_LEN).collect();
    let token_hash = hash_pat(&plaintext);
    Ok(GeneratedPat {
        plaintext,
        token_prefix,
        token_hash,
    })
}

/// Computes the canonical 64-character lowercase hex SHA-256 hash of a plaintext PAT.
#[must_use]
pub fn hash_pat(plaintext: &str) -> String {
    let digest = Sha256::digest(plaintext.as_bytes());
    hex::encode(digest)
}

/// Constant-time comparison of two SHA-256 hex digest strings.
#[must_use]
pub fn constant_time_hash_eq(stored: &str, presented: &str) -> bool {
    let a = stored.as_bytes();
    let b = presented.as_bytes();
    if a.len() != b.len() {
        return false;
    }
    bool::from(a.ct_eq(b))
}

// =============================================================================
// RFC 6454 Origin & Host Allowlist Validation
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AllowedPort {
    Any,
    Exact(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum AllowedOriginRule {
    Null,
    Tuple {
        scheme: String,
        host: String,
        port: AllowedPort,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedOrigin {
    Null,
    Tuple {
        scheme: String,
        host: String,
        effective_port: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedHost {
    host: String,
    port: Option<u16>,
}

fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn normalize_host_str(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn parse_origin_header(raw: &str) -> Option<ParsedOrigin> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Some(ParsedOrigin::Null);
    }

    // Strict RFC 6454 origin must be `<scheme>://<host>[:<port>]` with NO path, query, fragment, or userinfo.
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
    let host = normalize_host_str(authority.host());
    if host.is_empty() {
        return None;
    }
    let effective_port = authority.port_u16().unwrap_or(default_port);

    Some(ParsedOrigin::Tuple {
        scheme,
        host,
        effective_port,
    })
}

fn parse_allowed_origin_rule(raw: &str) -> Option<AllowedOriginRule> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return Some(AllowedOriginRule::Null);
    }
    if let Some(base) = trimmed.strip_suffix(":*") {
        let ParsedOrigin::Tuple { scheme, host, .. } = parse_origin_header(base)? else {
            return None;
        };
        // Reject `http://example.com:8080:*` (double port)
        let after_scheme = base.split_once("://")?.1;
        if let Ok(auth) = laravel::axum::http::uri::Authority::try_from(after_scheme)
            && auth.port_u16().is_some()
        {
            return None;
        }
        return Some(AllowedOriginRule::Tuple {
            scheme,
            host,
            port: AllowedPort::Any,
        });
    }

    match parse_origin_header(trimmed)? {
        ParsedOrigin::Null => Some(AllowedOriginRule::Null),
        ParsedOrigin::Tuple {
            scheme,
            host,
            effective_port,
        } => Some(AllowedOriginRule::Tuple {
            scheme,
            host,
            port: AllowedPort::Exact(effective_port),
        }),
    }
}

fn parse_host_authority(raw: &str) -> Option<ParsedHost> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let authority = laravel::axum::http::uri::Authority::try_from(trimmed).ok()?;
    let host = normalize_host_str(authority.host());
    if host.is_empty() {
        return None;
    }
    Some(ParsedHost {
        host,
        port: authority.port_u16(),
    })
}

/// Derives the fail-closed `allowed_hosts` allowlist from `config.sites[].url`, optional `APP_URL`,
/// and loopback defaults (when `include_loopback_defaults` is `true`, i.e., `local`/`testing`).
#[must_use]
pub fn compute_allowed_hosts(
    config: &StokeConfig,
    app_url: Option<&str>,
    include_loopback_defaults: bool,
) -> Vec<String> {
    let mut hosts: Vec<String> = Vec::new();
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !hosts.iter().any(|existing| existing == &candidate) {
            hosts.push(candidate);
        }
    };

    if include_loopback_defaults {
        for loopback in ["localhost", "127.0.0.1", "::1"] {
            push_unique(loopback.to_owned());
        }
    }

    for site in &config.sites {
        if let Ok(parsed) = Url::parse(site.url.trim())
            && let Some(host) = parsed.host_str()
        {
            let norm = normalize_host_str(host);
            if let Some(port) = parsed.port() {
                if norm.contains(':') {
                    push_unique(format!("[{norm}]:{port}"));
                } else {
                    push_unique(format!("{norm}:{port}"));
                }
            } else {
                push_unique(norm);
            }
        }
    }

    if let Some(raw_app_url) = app_url
        && let Ok(parsed) = Url::parse(raw_app_url.trim())
        && let Some(host) = parsed.host_str()
    {
        let norm = normalize_host_str(host);
        if let Some(port) = parsed.port() {
            if norm.contains(':') {
                push_unique(format!("[{norm}]:{port}"));
            } else {
                push_unique(format!("{norm}:{port}"));
            }
        } else {
            push_unique(norm);
        }
    }

    // Never leave allowed_hosts empty (rmcp treats empty allowed_hosts as disabled!).
    drop(push_unique);
    if hosts.is_empty() {
        hosts.push("localhost".to_owned());
        hosts.push("127.0.0.1".to_owned());
        hosts.push("::1".to_owned());
    }

    hosts
}

// =============================================================================
// Shared Auth State & Rate Limiter
// =============================================================================

#[derive(Debug, Clone, Copy)]
struct SessionBinding {
    token_id: i64,
    last_seen: Instant,
}

/// Shared fail-closed state backing [`McpBearerAuth`].
#[derive(Debug)]
pub struct McpAuthState {
    enabled: bool,
    draft_only_policy: Arc<AtomicBool>,
    default_rate_limit_rpm: u32,
    raw_allowed_origins: Vec<String>,
    allowed_origin_rules: Vec<AllowedOriginRule>,
    raw_allowed_hosts: Vec<String>,
    allowed_host_rules: Vec<ParsedHost>,
    session_bindings: Mutex<HashMap<String, SessionBinding>>,
    last_used_throttle: Mutex<HashMap<i64, Instant>>,
}

impl McpAuthState {
    /// Builds [`McpAuthState`] from `StokeConfig`, optional `APP_URL`, and environment mode.
    #[must_use]
    pub fn from_config(
        config: &StokeConfig,
        app_url: Option<&str>,
        include_loopback_defaults: bool,
    ) -> Self {
        let mut raw_allowed_origins: Vec<String> = Vec::new();
        let mut allowed_origin_rules: Vec<AllowedOriginRule> = Vec::new();
        for origin in &config.mcp.allowed_origins {
            let trimmed = origin.trim();
            let normalized = trimmed.strip_suffix('/').unwrap_or(trimmed);
            if normalized.is_empty() {
                continue;
            }
            let Some(rule) = parse_allowed_origin_rule(normalized) else {
                continue;
            };
            if !raw_allowed_origins.iter().any(|existing| existing == normalized) {
                raw_allowed_origins.push(normalized.to_owned());
                allowed_origin_rules.push(rule);
            }
        }

        let raw_allowed_hosts =
            compute_allowed_hosts(config, app_url, include_loopback_defaults);
        let allowed_host_rules = raw_allowed_hosts
            .iter()
            .filter_map(|raw| parse_host_authority(raw))
            .collect();

        Self {
            enabled: config.mcp.enabled,
            draft_only_policy: Arc::new(AtomicBool::new(config.mcp.draft_only_policy)),
            default_rate_limit_rpm: config.mcp.rate_limit_rpm.max(1),
            raw_allowed_origins,
            allowed_origin_rules,
            raw_allowed_hosts,
            allowed_host_rules,
            session_bindings: Mutex::new(HashMap::new()),
            last_used_throttle: Mutex::new(HashMap::new()),
        }
    }

    /// Returns whether MCP HTTP transport is enabled.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Returns whether the site-wide draft-only agent policy is currently active.
    #[must_use]
    pub fn is_draft_only_policy(&self) -> bool {
        self.draft_only_policy.load(Ordering::Acquire)
    }

    /// Updates the site-wide draft-only agent policy live (takes effect immediately across all tokens).
    pub fn set_draft_only_policy(&self, enabled: bool) {
        self.draft_only_policy.store(enabled, Ordering::Release);
    }

    /// Returns a cloned handle to the live atomic `draft_only_policy` flag for [`StokeMcpServer`].
    #[must_use]
    pub fn draft_only_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.draft_only_policy)
    }

    /// Returns the raw configured `allowed_origins` list for `StreamableHttpServerConfig`.
    #[must_use]
    pub fn allowed_origins(&self) -> &[String] {
        &self.raw_allowed_origins
    }

    /// Returns the derived `allowed_hosts` list for `StreamableHttpServerConfig`.
    #[must_use]
    pub fn allowed_hosts(&self) -> &[String] {
        &self.raw_allowed_hosts
    }

    /// Validates an `Origin` header string against the fail-closed RFC 6454 allowlist.
    #[must_use]
    pub fn is_origin_allowed(&self, raw_origin: &str) -> bool {
        let Some(parsed) = parse_origin_header(raw_origin) else {
            return false;
        };
        self.allowed_origin_rules.iter().any(|rule| match (rule, &parsed) {
            (AllowedOriginRule::Null, ParsedOrigin::Null) => true,
            (
                AllowedOriginRule::Tuple {
                    scheme: a_scheme,
                    host: a_host,
                    port: a_port,
                },
                ParsedOrigin::Tuple {
                    scheme: o_scheme,
                    host: o_host,
                    effective_port,
                },
            ) => {
                a_scheme == o_scheme
                    && a_host == o_host
                    && match a_port {
                        AllowedPort::Any => true,
                        AllowedPort::Exact(p) => p == effective_port,
                    }
            }
            _ => false,
        })
    }

    /// Validates a `Host` header or URI authority string against the fail-closed `allowed_hosts` list.
    #[must_use]
    pub fn is_host_allowed(&self, raw_host: &str) -> Option<bool> {
        let parsed = parse_host_authority(raw_host)?;
        let allowed = self.allowed_host_rules.iter().any(|rule| {
            rule.host == parsed.host
                && match rule.port {
                    Some(expected_port) => parsed.port == Some(expected_port),
                    None => true,
                }
        });
        Some(allowed)
    }

    /// Checks and records one request against the per-token 60-second rate limit stored in
    /// Laravel's configured shared cache store (`database`, `redis`, or `memory`).
    ///
    /// Survives process restarts and coordinates across multi-node replicas.
    pub async fn check_rate_limit(
        &self,
        token_id: i64,
        limit_rpm: u32,
    ) -> laravel::Result<Result<Quota, TooManyAttempts>> {
        let limit = Limit::per_minute(limit_rpm.max(1));
        let key = mcp_token_rate_limit_key(token_id);
        rate_limit::attempt(&key, limit).await
    }

    /// Verifies that `session_id` (if tracked) belongs to `token_id`, refreshing its TTL on hit.
    #[must_use]
    pub fn check_session_owner(&self, session_id: &str, token_id: i64) -> bool {
        let now = Instant::now();
        let mut guard = self
            .session_bindings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.get_mut(session_id) {
            Some(binding) if binding.token_id == token_id => {
                binding.last_seen = now;
                true
            }
            Some(_) => false,
            None => true,
        }
    }

    /// Binds a newly initialized `Mcp-Session-Id` to its authenticating `token_id`.
    pub fn bind_session(&self, session_id: String, token_id: i64) {
        let now = Instant::now();
        let mut guard = self
            .session_bindings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_TRACKED_SESSIONS && !guard.contains_key(&session_id) {
            // First reap idle sessions past TTL, then evict the least-recently-seen entry.
            guard.retain(|_, b| now.saturating_duration_since(b.last_seen) < SESSION_BINDING_TTL);
            if guard.len() >= MAX_TRACKED_SESSIONS
                && let Some(oldest_key) = guard
                    .iter()
                    .min_by_key(|(_, b)| b.last_seen)
                    .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(
            session_id,
            SessionBinding {
                token_id,
                last_seen: now,
            },
        );
    }

    /// Removes a terminated or expired `Mcp-Session-Id` binding.
    pub fn unbind_session(&self, session_id: &str) {
        let mut guard = self
            .session_bindings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(session_id);
    }

    fn should_touch_last_used(&self, token_id: i64) -> bool {
        let now = Instant::now();
        let mut guard = self
            .last_used_throttle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.len() >= MAX_TRACKED_TOKENS && !guard.contains_key(&token_id) {
            guard.retain(|_, prev| now.saturating_duration_since(*prev) < LAST_USED_UPDATE_THROTTLE);
        }
        match guard.get(&token_id) {
            Some(&prev) if now.saturating_duration_since(prev) < LAST_USED_UPDATE_THROTTLE => false,
            _ => {
                guard.insert(token_id, now);
                true
            }
        }
    }
}

// =============================================================================
// Laravel Rust Middleware (`McpBearerAuth`)
// =============================================================================

/// Stateless Streamable HTTP middleware enforcing `R3.1` §4 security invariants:
///
/// 1. `Origin` header RFC 6454 allowlist (`403 Forbidden`)
/// 2. `Host` header DNS-rebinding allowlist (`400 Bad Request` / `403 Forbidden`)
/// 3. Constant-time SHA-256 Bearer PAT lookup against `mcp_tokens` checking expiry & revocation (`401 Unauthorized`)
/// 4. Minimum MCP scope check (`403 Forbidden` with `error="insufficient_scope"` when token holds zero MCP scopes)
/// 5. Token-to-`Mcp-Session-Id` ownership binding (`403 Forbidden` on cross-token hijack)
/// 6. Per-token sliding-window RPM rate limit (`429 Too Many Requests` + `Retry-After`)
/// 7. Attaches [`McpCallerContext`] to `request.extensions_mut()` for `StokeMcpServer::resolve_caller`
#[derive(Debug, Default, Clone)]
pub struct McpBearerAuth {
    explicit_state: Option<Arc<McpAuthState>>,
}

impl McpBearerAuth {
    /// Creates an [`McpBearerAuth`] middleware that resolves [`McpHttpRuntime`] from the
    /// Laravel Rust service container on each request.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            explicit_state: None,
        }
    }

    /// Creates an [`McpBearerAuth`] middleware bound to an explicit [`McpAuthState`].
    #[must_use]
    pub const fn with_state(state: Arc<McpAuthState>) -> Self {
        Self {
            explicit_state: Some(state),
        }
    }

    async fn resolve_state(&self) -> Option<Arc<McpAuthState>> {
        if let Some(ref state) = self.explicit_state {
            return Some(Arc::clone(state));
        }
        laravel::resolve::<McpHttpRuntime>()
            .await
            .ok()
            .map(|rt| Arc::clone(rt.auth_state()))
    }
}

impl Middleware for McpBearerAuth {
    async fn handle(&self, mut request: Request, next: Next) -> laravel::Result<Response> {
        let Some(auth_state) = self.resolve_state().await else {
            return Ok(mcp_json_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "MCP_UNAVAILABLE",
                "Stoke MCP Streamable HTTP runtime is not initialized.",
                None,
            ));
        };

        if !auth_state.is_enabled() {
            return Ok(mcp_json_error(
                StatusCode::NOT_FOUND,
                "MCP_DISABLED",
                "Stoke MCP HTTP transport is disabled.",
                None,
            ));
        }

        // 1. Fail-closed Origin validation BEFORE any DB lookup (DNS rebinding & cross-origin CSRF).
        // Reject duplicate Origin headers to prevent proxy/smuggling ambiguity.
        let mut origin_headers = request.headers().get_all(ORIGIN).iter();
        if let Some(origin_hdr) = origin_headers.next() {
            if origin_headers.next().is_some() {
                return Ok(mcp_json_error(
                    StatusCode::FORBIDDEN,
                    "FORBIDDEN_ORIGIN",
                    "Multiple Origin headers are not permitted.",
                    None,
                ));
            }
            let Ok(origin_str) = origin_hdr.to_str() else {
                return Ok(mcp_json_error(
                    StatusCode::FORBIDDEN,
                    "FORBIDDEN_ORIGIN",
                    "Origin header is not valid UTF-8.",
                    None,
                ));
            };
            if !auth_state.is_origin_allowed(origin_str) {
                return Ok(mcp_json_error(
                    StatusCode::FORBIDDEN,
                    "FORBIDDEN_ORIGIN",
                    format!("Origin '{origin_str}' is not in the MCP allowed_origins allowlist."),
                    None,
                ));
            }
        }

        // 2. Fail-closed Host validation BEFORE any DB lookup (localhost / LAN DNS rebinding).
        // Reject duplicate Host headers per RFC 9112 §3.2.
        let mut host_headers = request.headers().get_all(HOST).iter();
        let host_candidate: Option<String> = if let Some(host_hdr) = host_headers.next() {
            if host_headers.next().is_some() {
                return Ok(mcp_json_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_HOST",
                    "Multiple Host headers are not permitted.",
                    None,
                ));
            }
            match host_hdr.to_str() {
                Ok(s) => Some(s.to_owned()),
                Err(_) => {
                    return Ok(mcp_json_error(
                        StatusCode::BAD_REQUEST,
                        "INVALID_HOST",
                        "Host header is not valid UTF-8.",
                        None,
                    ));
                }
            }
        } else {
            request.uri().authority().map(|a| a.as_str().to_owned())
        };

        let Some(host_str) = host_candidate else {
            return Ok(mcp_json_error(
                StatusCode::BAD_REQUEST,
                "MISSING_HOST",
                "Missing Host header.",
                None,
            ));
        };

        match auth_state.is_host_allowed(&host_str) {
            None => {
                return Ok(mcp_json_error(
                    StatusCode::BAD_REQUEST,
                    "INVALID_HOST",
                    format!("Malformed Host header '{host_str}'."),
                    None,
                ));
            }
            Some(false) => {
                return Ok(mcp_json_error(
                    StatusCode::FORBIDDEN,
                    "FORBIDDEN_HOST",
                    format!("Host '{host_str}' is not in the MCP allowed_hosts allowlist."),
                    None,
                ));
            }
            Some(true) => {}
        }

        // 3. Extract Bearer PAT from `Authorization` header.
        let Some(raw_token) = extract_bearer_token(&request) else {
            return Ok(mcp_json_error(
                StatusCode::UNAUTHORIZED,
                "UNAUTHENTICATED",
                "Missing or malformed Authorization: Bearer token.",
                Some("Bearer realm=\"Stoke CMS MCP\""),
            ));
        };

        // 4. Constant-time SHA-256 verification against `mcp_tokens` (checking revocation & expiry).
        let presented_hash = hash_pat(raw_token);
        let token_opt = McpToken::query()
            .filter(McpToken::token_hash.eq(presented_hash.as_str()))
            .first()
            .await?;

        let Some(mut token_row) = token_opt else {
            return Ok(invalid_token_response());
        };

        if !constant_time_hash_eq(token_row.token_hash.as_str(), &presented_hash)
            || !token_row.is_active()
        {
            return Ok(invalid_token_response());
        }

        // 5. Require at least one recognized MCP scope to access the `/mcp` endpoint
        //    (per-tool and per-resource handlers then enforce exact required scopes).
        let scopes = token_row.scope_list();
        let draft_only = token_row.draft_only || auth_state.is_draft_only_policy();
        let caller = McpCallerContext::from_token(
            token_row.id,
            token_row.user_id,
            format!("mcp_token:{}", token_row.id),
            scopes,
            draft_only,
        );
        let has_any_mcp_scope = [
            McpScope::Read,
            McpScope::Schema,
            McpScope::Write,
            McpScope::Publish,
        ]
        .iter()
        .any(|scope| caller.has_scope(scope.as_str()));
        if !has_any_mcp_scope {
            return Ok(mcp_json_error(
                StatusCode::FORBIDDEN,
                "INSUFFICIENT_SCOPE",
                "Access token does not grant any valid MCP scope for MCP transport.",
                Some(
                    "Bearer realm=\"Stoke CMS MCP\", error=\"insufficient_scope\", scope=\"mcp:read\"",
                ),
            ));
        }

        // 6. Token-to-session ownership binding (`R3.1` §4.3).
        let incoming_session_id = request
            .headers()
            .get(&HEADER_MCP_SESSION_ID)
            .and_then(|h| h.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if let Some(ref sid) = incoming_session_id
            && !auth_state.check_session_owner(sid, token_row.id)
        {
            return Ok(mcp_json_error(
                StatusCode::FORBIDDEN,
                "SESSION_OWNER_MISMATCH",
                "Mcp-Session-Id belongs to a different access token.",
                None,
            ));
        }

        // 7. Distributed per-token RPM rate limiting backed by Laravel's shared cache store (`R7.1` Wave 3).
        let effective_limit = u32::try_from(token_row.rate_limit_rpm)
            .ok()
            .filter(|&v| v > 0)
            .unwrap_or(auth_state.default_rate_limit_rpm);

        let remaining = match auth_state
            .check_rate_limit(token_row.id, effective_limit)
            .await?
        {
            Ok(quota) => quota.remaining(),
            Err(too_many) => {
                let retry_after_secs = u64::try_from(
                    too_many.retry_after().as_nanos().div_ceil(1_000_000_000),
                )
                .unwrap_or(60)
                .max(1);
                let reset_at = laravel::now()
                    .timestamp()
                    .as_second()
                    .saturating_add(i64::try_from(retry_after_secs).unwrap_or(60));
                let mut resp = mcp_json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "RATE_LIMITED",
                    format!(
                        "Rate limit of {effective_limit} requests/minute exceeded. Retry after {retry_after_secs}s."
                    ),
                    None,
                );
                if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                    resp.headers_mut().insert(RETRY_AFTER, val);
                }
                if let Ok(val) = HeaderValue::from_str(&effective_limit.to_string()) {
                    resp.headers_mut().insert(HEADER_RATE_LIMIT, val);
                }
                resp.headers_mut()
                    .insert(HEADER_RATE_REMAINING, HeaderValue::from_static("0"));
                if let Ok(val) = HeaderValue::from_str(&reset_at.to_string()) {
                    resp.headers_mut().insert(HEADER_RATE_RESET, val);
                }
                return Ok(resp);
            }
        };

        // 8. Throttled `last_used_at` update (max once per 60s per token).
        let token_id = token_row.id;
        if auth_state.should_touch_last_used(token_id) {
            let now_ts = laravel::now().timestamp();
            if let Err(err) = update!(token_row {
                last_used_at: Some(now_ts),
            })
            .await
            {
                tracing::warn!(
                    target: "stoke::mcp::http",
                    token_id,
                    error = %err,
                    "failed to update mcp_tokens.last_used_at"
                );
            }
        }

        // 9. Attach verified McpCallerContext to request extensions for StokeMcpServer.
        let method = request.method().clone();
        request.extensions_mut().insert(caller);

        let mut response = next.run(request).await;

        // 10. Record new session binding or clean up on DELETE / 404.
        if let Some(new_sid) = response
            .headers()
            .get(&HEADER_MCP_SESSION_ID)
            .and_then(|h| h.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            auth_state.bind_session(new_sid.to_owned(), token_id);
        }

        if let Some(ref sid) = incoming_session_id
            && (method == Method::DELETE || response.status() == StatusCode::NOT_FOUND)
        {
            auth_state.unbind_session(sid);
        }

        if let Ok(val) = HeaderValue::from_str(&effective_limit.to_string()) {
            response.headers_mut().insert(HEADER_RATE_LIMIT, val);
        }
        if let Ok(val) = HeaderValue::from_str(&remaining.to_string()) {
            response.headers_mut().insert(HEADER_RATE_REMAINING, val);
        }

        Ok(response)
    }
}

fn extract_bearer_token(request: &Request) -> Option<&str> {
    let header_val = request.headers().get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = header_val.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = token.trim();
    if token.is_empty() || token.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(token)
}

fn invalid_token_response() -> Response {
    mcp_json_error(
        StatusCode::UNAUTHORIZED,
        "INVALID_TOKEN",
        "The access token is invalid, expired, or revoked.",
        Some(
            "Bearer realm=\"Stoke CMS MCP\", error=\"invalid_token\", error_description=\"The access token is invalid, expired, or revoked\"",
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pat_generation_format_prefix_and_constant_time_hash_work() {
        let pat = generate_pat().expect("generate pat");
        assert!(pat.plaintext.starts_with(PAT_PREFIX));
        assert_eq!(pat.plaintext.len(), PAT_PREFIX.len() + 43);
        assert_eq!(pat.token_prefix.len(), PAT_DISPLAY_PREFIX_LEN);
        assert_eq!(pat.token_hash.len(), 64);
        assert_eq!(hash_pat(&pat.plaintext), pat.token_hash);
        assert!(constant_time_hash_eq(&pat.token_hash, &hash_pat(&pat.plaintext)));
        assert!(!constant_time_hash_eq(&pat.token_hash, &hash_pat("wrong")));
    }

    #[test]
    fn origin_and_host_allowlists_fail_closed() {
        let mut cfg = StokeConfig::default();
        cfg.mcp.allowed_origins = vec![
            "http://127.0.0.1:8000".to_owned(),
            "http://127.0.0.1:8000/".to_owned(),
            "http://localhost:*".to_owned(),
            "https://cms.example.com:443".to_owned(),
            "https://malformed.example.com/subpath".to_owned(),
            "https://slashes.example.com///".to_owned(),
        ];
        let state = McpAuthState::from_config(&cfg, Some("https://cms.example.com"), true);

        // Deduplicated and validated origins only (malformed entries are never forwarded to rmcp).
        assert_eq!(
            state.allowed_origins(),
            &[
                "http://127.0.0.1:8000".to_owned(),
                "http://localhost:*".to_owned(),
                "https://cms.example.com:443".to_owned(),
            ]
        );

        // Allowed origins
        assert!(state.is_origin_allowed("http://127.0.0.1:8000"));
        assert!(state.is_origin_allowed("http://localhost:3000"));
        assert!(state.is_origin_allowed("http://localhost"));
        assert!(state.is_origin_allowed("https://cms.example.com"));
        assert!(state.is_origin_allowed("https://cms.example.com:443"));

        // Rejected origins (wrong port, wrong host, null, path/userinfo injection)
        assert!(!state.is_origin_allowed("http://127.0.0.1:9000"));
        assert!(!state.is_origin_allowed("https://evil.example.com"));
        assert!(!state.is_origin_allowed("null"));
        assert!(!state.is_origin_allowed("http://127.0.0.1:8000/extra"));
        assert!(!state.is_origin_allowed("http://user@127.0.0.1:8000"));

        // Allowed hosts
        assert_eq!(state.is_host_allowed("localhost"), Some(true));
        assert_eq!(state.is_host_allowed("localhost:8000"), Some(true));
        assert_eq!(state.is_host_allowed("127.0.0.1:8000"), Some(true));
        assert_eq!(state.is_host_allowed("cms.example.com"), Some(true));

        // Disallowed and malformed hosts
        assert_eq!(state.is_host_allowed("evil.attacker.test"), Some(false));
        assert_eq!(state.is_host_allowed("bad host/path"), None);

        // Production site with explicit port rejects mismatched ports (no implicit wildcard port).
        let mut prod_cfg = StokeConfig::default();
        prod_cfg.sites[0].url = "https://cms.example.com:8443".to_owned();
        let prod_state = McpAuthState::from_config(&prod_cfg, None, false);
        assert_eq!(prod_state.is_host_allowed("cms.example.com:8443"), Some(true));
        assert_eq!(prod_state.is_host_allowed("cms.example.com:80"), Some(false));
        assert_eq!(prod_state.is_host_allowed("localhost"), Some(false));
    }

    #[tokio::test]
    async fn shared_store_rate_limit_enforces_exact_rpm_across_reinstantiation_and_session_binding()
    {
        let app = laravel::Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .create();

        app.scope(async || {
            let cfg = StokeConfig::default();
            let state_a = McpAuthState::from_config(&cfg, None, true);

            let q1 = state_a
                .check_rate_limit(1, 2)
                .await
                .expect("cache ok")
                .expect("attempt 1 allowed");
            assert_eq!(q1.limit(), 2);
            assert_eq!(q1.remaining(), 1);

            // Re-instantiating `McpAuthState` (simulating restart or another replica) MUST share
            // the same Laravel cache-backed rate-limit state.
            let state_b = McpAuthState::from_config(&cfg, None, true);
            let q2 = state_b
                .check_rate_limit(1, 2)
                .await
                .expect("cache ok")
                .expect("attempt 2 allowed");
            assert_eq!(q2.remaining(), 0);

            let throttled = state_b
                .check_rate_limit(1, 2)
                .await
                .expect("cache ok")
                .expect_err("attempt 3 must be rate limited across instances");
            assert_eq!(throttled.limit(), 2);
            assert!(throttled.retry_after().as_nanos() > 0);

            // Different token has an independent bucket.
            let other = state_b
                .check_rate_limit(2, 2)
                .await
                .expect("cache ok")
                .expect("other token allowed");
            assert_eq!(other.remaining(), 1);

            state_a.bind_session("sess-a".to_owned(), 1);
            assert!(state_a.check_session_owner("sess-a", 1));
            assert!(!state_a.check_session_owner("sess-a", 2));
            state_a.unbind_session("sess-a");
            assert!(state_a.check_session_owner("sess-a", 2));
        })
        .await;
    }
}
