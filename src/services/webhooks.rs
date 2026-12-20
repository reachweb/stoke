//! SSRF-safe, HMAC-SHA256-signed outgoing webhook dispatcher, durable queue jobs, deploy-hook
//! deduplication (`#[job(unique_for)]`), and `JobProcessed` delivery tracking (`T2.9`, `R7.1` Wave 4).
//!
//! ## Security Controls
//! - **Strict SSRF Protection**: validates URL scheme (`http`/`https` only), rejects embedded
//!   credentials, checks literal IPs and ALL DNS-resolved addresses against private/loopback/
//!   link-local/CGNAT/metadata/multicast/reserved CIDRs (including IPv4-mapped IPv6 `::ffff:a.b.c.d`),
//!   pins the validated `SocketAddr` into a per-delivery `reqwest::Client`, disables proxies,
//!   and disables redirects (`Policy::none()`) to eliminate DNS rebinding and 302 metadata pivots.
//! - **Constant-Time HMAC-SHA256 Signing**: signs `"{timestamp}.{body}"` with the endpoint's
//!   shared secret (`X-Stoke-Signature-256: sha256=<hex>`), alongside `X-Stoke-Event`,
//!   `X-Stoke-Delivery` (ULID), and `X-Stoke-Timestamp`.
//! - **Zero Secret Persistence in Queue Payloads**: queued [`DeliverWebhookJob`] and
//!   [`DeliverDeployWebhookJob`] store only `endpoint_id` (never the signing secret) and resolve
//!   the live [`WebhookEndpoint`] from [`WebhookDispatcher`] at execution time.
//! - **Zero Sensitive Leakage**: webhook payloads contain only safe metadata (`entry_id`,
//!   `collection`, `site`, `slug`, `status`, public `uri`, `generation`) — never `source_path`
//!   or draft body content.

use std::fs::File;
use std::io::{ErrorKind, Read as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use laravel::container::Inject;
use laravel::context::{self, Context};
use laravel::event::{self, Dispatcher as EventDispatcher, Event};
use laravel::model::{create, update};
use laravel::queue::events::{JobOutcome, JobProcessed};
use laravel::queue::{Attempt, Job as _, JobId};
use laravel::time::ToSpan;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::Sha256;
use stoke_core::config::{MAX_CONFIG_BYTES, config_yaml_options};
use stoke_core::schema::EntryStatus;
use stoke_core::store::{ContentGraph, ContentStore, StoreEvent};
use tokio::sync::broadcast::error::RecvError;
use url::{Host, Url};

use crate::models::WebhookDelivery;

type HmacSha256 = Hmac<Sha256>;

/// HTTP header carrying the Stoke webhook event name (e.g. `entry.published`).
pub const HEADER_WEBHOOK_EVENT: &str = "X-Stoke-Event";

/// HTTP header carrying the unique ULID delivery identifier (stable across retries).
pub const HEADER_WEBHOOK_DELIVERY: &str = "X-Stoke-Delivery";

/// HTTP header carrying the Unix epoch timestamp (seconds) included in the HMAC signature.
pub const HEADER_WEBHOOK_TIMESTAMP: &str = "X-Stoke-Timestamp";

/// HTTP header carrying the `sha256=<hex>` HMAC-SHA256 signature over `"{timestamp}.{body}"`.
pub const HEADER_WEBHOOK_SIGNATURE: &str = "X-Stoke-Signature-256";

/// Default per-request HTTP delivery timeout.
pub const DEFAULT_WEBHOOK_TIMEOUT: Duration = Duration::from_secs(10);

/// Default number of retries on transient failures (network errors, HTTP 5xx, HTTP 429).
///
/// Corresponds to 4 total attempts (`1` initial + `3` retries), matching `tries = 4` and the 3
/// backoff slots `[5s, 30s, 120s]` on [`DeliverWebhookJob`] and [`DeliverDeployWebhookJob`].
pub const DEFAULT_WEBHOOK_MAX_RETRIES: u32 = 3;

/// Maximum per-endpoint `max_retries` supported by queued webhook jobs (`tries = 4`).
pub const MAX_QUEUED_WEBHOOK_RETRIES: u32 = DEFAULT_WEBHOOK_MAX_RETRIES;

/// Default base delay for exponential backoff (`base_backoff * 2^attempt`).
pub const DEFAULT_WEBHOOK_BASE_BACKOFF: Duration = Duration::from_millis(500);

/// Maximum number of concurrent background webhook delivery tasks spawned in standalone mode.
pub const DEFAULT_MAX_CONCURRENT_WEBHOOK_DELIVERIES: usize = 32;

/// Upper ceiling (in seconds) for deploy-hook coalescing delay, bounded within
/// [`DeliverDeployWebhookJob`]'s `unique_for = 10.minutes()` lock window.
pub const MAX_WEBHOOK_COALESCE_SECONDS: u64 = 600;

/// Maximum sanitized error message length persisted to `webhook_deliveries.error_message`.
const MAX_DELIVERY_ERROR_CHARS: usize = 512;

const CTX_DELIVERY_ID: &str = "stoke_webhook_delivery_id";
const CTX_ENDPOINT_ID: &str = "stoke_webhook_endpoint_id";
const CTX_EVENT: &str = "stoke_webhook_event";
const CTX_HTTP_STATUS: &str = "stoke_webhook_http_status";

// =============================================================================
// Error Types
// =============================================================================

/// Errors returned during webhook config loading, SSRF validation, or HTTP delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebhookError {
    /// Failed to read or parse `config/webhooks.yaml`.
    Config(String),
    /// Target URL failed syntax, scheme, credential, or host validation.
    InvalidUrl(String),
    /// DNS resolution for the target host failed or yielded zero addresses.
    DnsResolution(String),
    /// Target URL or one of its resolved IPs is blocked by SSRF policy.
    SsrfBlocked {
        /// Target URL or host that was rejected.
        target: String,
        /// Explanation of which SSRF rule matched.
        reason: String,
    },
    /// Failed to serialize payload or build HTTP client.
    Client(String),
    /// HTTP delivery failed after exhausting retry policy (or hit a non-retryable 3xx/4xx).
    DeliveryFailed {
        /// Endpoint identifier.
        endpoint_id: String,
        /// Unique delivery ULID.
        delivery_id: String,
        /// Total attempts performed.
        attempts: u32,
        /// Final HTTP status code, if a response was received.
        status_code: Option<u16>,
        /// Human-readable error detail.
        message: String,
    },
}

impl std::fmt::Display for WebhookError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "webhook configuration error: {msg}"),
            Self::InvalidUrl(msg) => write!(f, "invalid webhook URL: {msg}"),
            Self::DnsResolution(msg) => write!(f, "webhook DNS resolution failed: {msg}"),
            Self::SsrfBlocked { target, reason } => {
                write!(f, "webhook target '{target}' blocked by SSRF policy: {reason}")
            }
            Self::Client(msg) => write!(f, "webhook HTTP client error: {msg}"),
            Self::DeliveryFailed {
                endpoint_id,
                delivery_id,
                attempts,
                status_code,
                message,
            } => write!(
                f,
                "webhook delivery '{delivery_id}' to endpoint '{endpoint_id}' failed after {attempts} attempt(s) (status={status_code:?}): {message}"
            ),
        }
    }
}

impl std::error::Error for WebhookError {}

// =============================================================================
// Configuration Models (`config/webhooks.yaml`)
// =============================================================================

const fn default_enabled() -> bool {
    true
}

/// Configured outgoing webhook subscription endpoint.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebhookEndpoint {
    /// Unique endpoint identifier (e.g. `"vercel-rebuild"`).
    pub id: String,
    /// Target HTTP/HTTPS URL (validated against SSRF rules before every delivery attempt).
    pub url: String,
    /// Shared secret used to compute `X-Stoke-Signature-256`.
    pub secret: String,
    /// Subscribed event patterns (e.g. `["entry.published", "entry.deleted"]`, `"entry.*"`, or `"*"`).
    #[serde(default)]
    pub events: Vec<String>,
    /// Whether this endpoint is active.
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Optional per-endpoint HTTP timeout override in milliseconds.
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    /// Optional per-endpoint maximum retry count override.
    #[serde(default)]
    pub max_retries: Option<u32>,
    /// Optional deploy-hook coalescing window in seconds (`1..=600`).
    ///
    /// When set to a positive value, matching events dispatch a deduplicated
    /// [`DeliverDeployWebhookJob`] (`#[job(unique_for = 10.minutes())]`) keyed by endpoint ID and
    /// delayed by `coalesce_seconds`, collapsing bursts of edits into a single rebuild trigger.
    #[serde(default)]
    pub coalesce_seconds: Option<u64>,
}

impl std::fmt::Debug for WebhookEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebhookEndpoint")
            .field("id", &self.id)
            .field("url", &self.url)
            .field("secret", &"[REDACTED]")
            .field("events", &self.events)
            .field("enabled", &self.enabled)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_retries", &self.max_retries)
            .field("coalesce_seconds", &self.coalesce_seconds)
            .finish()
    }
}

impl WebhookEndpoint {
    /// Returns `true` if this endpoint is enabled and subscribed to `event`.
    #[must_use]
    pub fn matches_event(&self, event: &str) -> bool {
        if !self.enabled {
            return false;
        }
        self.events.iter().any(|pattern| {
            let pat = pattern.trim();
            if pat == "*" || pat == event {
                return true;
            }
            if let Some(prefix) = pat.strip_suffix(".*") {
                return event.starts_with(prefix)
                    && event.as_bytes().get(prefix.len()) == Some(&b'.');
            }
            false
        })
    }

    /// Returns the effective clamped deploy-hook coalesce delay in seconds, if enabled (`> 0`).
    #[must_use]
    pub fn effective_coalesce_seconds(&self) -> Option<u64> {
        self.coalesce_seconds
            .filter(|&secs| secs > 0)
            .map(|secs| secs.min(MAX_WEBHOOK_COALESCE_SECONDS))
    }
}

/// Root YAML schema for `config/webhooks.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebhooksConfig {
    /// Configured outgoing webhook endpoints.
    #[serde(default)]
    pub endpoints: Vec<WebhookEndpoint>,
}

impl WebhooksConfig {
    /// Parses [`WebhooksConfig`] from a YAML 1.2 string under locked `config_yaml_options()`.
    pub fn from_yaml_str(raw: &str) -> Result<Self, WebhookError> {
        if raw.len() > MAX_CONFIG_BYTES {
            return Err(WebhookError::Config(format!(
                "webhooks config exceeds maximum size of {MAX_CONFIG_BYTES} bytes"
            )));
        }
        let cleaned = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
        let is_empty = cleaned
            .lines()
            .map(str::trim)
            .all(|line| line.is_empty() || line.starts_with('#') || line == "---" || line == "...");
        if is_empty {
            return Ok(Self::default());
        }

        let parsed: Option<Self> = serde_saphyr::from_str_with_options(cleaned, config_yaml_options())
            .map_err(|err| WebhookError::Config(err.to_string()))?;
        let config = parsed.unwrap_or_default();
        config.validate()?;
        Ok(config)
    }

    /// Validates that every configured endpoint has a non-empty, unique `id` and a supported
    /// `max_retries` value (`0..=3`, matching queued job `tries = 4`).
    pub fn validate(&self) -> Result<(), WebhookError> {
        let mut seen = std::collections::HashSet::with_capacity(self.endpoints.len());
        for ep in &self.endpoints {
            let trimmed = ep.id.trim();
            if trimmed.is_empty() {
                return Err(WebhookError::Config(
                    "webhook endpoint 'id' must not be empty".to_owned(),
                ));
            }
            if !seen.insert(trimmed) {
                return Err(WebhookError::Config(format!(
                    "duplicate webhook endpoint id '{trimmed}'"
                )));
            }
            if let Some(max_retries) = ep.max_retries
                && max_retries > MAX_QUEUED_WEBHOOK_RETRIES
            {
                return Err(WebhookError::Config(format!(
                    "webhook endpoint '{trimmed}' max_retries ({max_retries}) exceeds queued job ceiling of {MAX_QUEUED_WEBHOOK_RETRIES}"
                )));
            }
        }
        Ok(())
    }

    /// Loads `config/webhooks.yaml` from `path`, returning an empty config if the file does not exist.
    pub fn load_from_file_or_default(path: impl AsRef<Path>) -> Result<Self, WebhookError> {
        let path = path.as_ref();
        let file = match File::open(path) {
            Ok(f) => f,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => {
                return Err(WebhookError::Config(format!(
                    "failed to open '{}': {err}",
                    path.display()
                )));
            }
        };

        let meta = file.metadata().map_err(|err| {
            WebhookError::Config(format!("failed to stat '{}': {err}", path.display()))
        })?;
        if meta.len() > MAX_CONFIG_BYTES as u64 {
            return Err(WebhookError::Config(format!(
                "'{}' exceeds maximum size of {MAX_CONFIG_BYTES} bytes",
                path.display()
            )));
        }

        let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
        file.take((MAX_CONFIG_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|err| {
                WebhookError::Config(format!("failed to read '{}': {err}", path.display()))
            })?;
        if buf.len() > MAX_CONFIG_BYTES {
            return Err(WebhookError::Config(format!(
                "'{}' exceeds maximum size of {MAX_CONFIG_BYTES} bytes",
                path.display()
            )));
        }
        let raw = String::from_utf8(buf).map_err(|err| {
            WebhookError::Config(format!("'{}' is not valid UTF-8: {err}", path.display()))
        })?;
        Self::from_yaml_str(&raw)
    }
}

/// Runtime tuning and test-escape configuration for [`WebhookDispatcher`].
#[derive(Debug, Clone)]
pub struct WebhookDispatcherConfig {
    /// Default HTTP timeout per attempt.
    pub default_timeout: Duration,
    /// Default maximum retry attempts after the initial try.
    pub default_max_retries: u32,
    /// Base delay for exponential backoff (`base_backoff * 2^attempt`).
    pub base_backoff: Duration,
    /// Allows `127.0.0.0/8` and `::1` loopback targets for local integration tests ONLY.
    ///
    /// Defaults to `false`. Even when `true`, all non-loopback private/link-local/metadata/
    /// CGNAT/multicast/reserved CIDRs remain strictly blocked!
    pub allow_loopback_for_tests: bool,
}

impl Default for WebhookDispatcherConfig {
    fn default() -> Self {
        Self {
            default_timeout: DEFAULT_WEBHOOK_TIMEOUT,
            default_max_retries: DEFAULT_WEBHOOK_MAX_RETRIES,
            base_backoff: DEFAULT_WEBHOOK_BASE_BACKOFF,
            allow_loopback_for_tests: false,
        }
    }
}

impl WebhookDispatcherConfig {
    /// Overrides the default per-attempt timeout.
    #[must_use]
    pub const fn with_default_timeout(mut self, timeout: Duration) -> Self {
        self.default_timeout = timeout;
        self
    }

    /// Overrides the default maximum retry count.
    #[must_use]
    pub const fn with_default_max_retries(mut self, max_retries: u32) -> Self {
        self.default_max_retries = max_retries;
        self
    }

    /// Overrides the exponential backoff base delay.
    #[must_use]
    pub const fn with_base_backoff(mut self, base_backoff: Duration) -> Self {
        self.base_backoff = base_backoff;
        self
    }

    /// Enables or disables loopback delivery (`127.0.0.0/8`, `::1`) for local tests.
    #[must_use]
    pub const fn with_allow_loopback_for_tests(mut self, allow: bool) -> Self {
        self.allow_loopback_for_tests = allow;
        self
    }
}

// =============================================================================
// Mandatory SSRF Validation & Pinned DNS Resolution
// =============================================================================

/// Validated webhook URL paired with its pinned, SSRF-checked [`SocketAddr`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedWebhookTarget {
    /// Parsed HTTP/HTTPS URL.
    pub url: Url,
    /// Hostname or IP literal string.
    pub host: String,
    /// Pinned socket address verified against the SSRF blocklist.
    pub resolved_addr: SocketAddr,
}

/// Returns `true` if `ip` falls inside any blocked SSRF address range.
///
/// Always blocks:
/// - IPv4: `0.0.0.0/8`, `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `169.254.0.0/16`
///   (cloud metadata `169.254.169.254`), `100.64.0.0/10`, `224.0.0.0/4`, `240.0.0.0/4`
/// - IPv6: `::`, `fc00::/7`, `fe80::/10`, `fec0::/10`, `ff00::/8`, plus IPv4-mapped IPv6
///   (`::ffff:a.b.c.d`) and NAT64 well-known prefix (`64:ff9b::/96`) checked recursively against
///   all IPv4 rules.
///
/// Loopback (`127.0.0.0/8` and `::1`, including `::ffff:127.0.0.1`) is blocked UNLESS
/// `allow_loopback == true`.
#[must_use]
pub fn is_blocked_ip(ip: IpAddr, allow_loopback: bool) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4, allow_loopback),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_ipv4(mapped, allow_loopback);
            }

            let segs = v6.segments();
            // Deprecated IPv4-compatible IPv6 `::a.b.c.d` (`0:0:0:0:0:0:xxxx:xxxx`, excluding `::` and `::1`).
            if segs[0] == 0
                && segs[1] == 0
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0
                && (segs[6] != 0 || segs[7] > 1)
            {
                let embedded = Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    (segs[6] & 0xff) as u8,
                    (segs[7] >> 8) as u8,
                    (segs[7] & 0xff) as u8,
                );
                return is_blocked_ipv4(embedded, allow_loopback);
            }
            // NAT64 well-known prefix 64:ff9b::/96 and RFC 8215 local-use NAT64 64:ff9b:1::/48.
            if segs[0] == 0x0064 && segs[1] == 0xff9b {
                if segs[2] == 0x0001 {
                    return true;
                }
                if segs[2] == 0 && segs[3] == 0 && segs[4] == 0 && segs[5] == 0 {
                    let embedded = Ipv4Addr::new(
                        (segs[6] >> 8) as u8,
                        (segs[6] & 0xff) as u8,
                        (segs[7] >> 8) as u8,
                        (segs[7] & 0xff) as u8,
                    );
                    return is_blocked_ipv4(embedded, allow_loopback);
                }
            }

            if v6.is_unspecified() {
                return true;
            }
            if v6.is_loopback() {
                return !allow_loopback;
            }

            // fc00::/7 (Unique Local Addresses)
            if (segs[0] & 0xfe00) == 0xfc00 {
                return true;
            }
            // fe80::/10 (Link-Local)
            if (segs[0] & 0xffc0) == 0xfe80 {
                return true;
            }
            // fec0::/10 (Deprecated Site-Local)
            if (segs[0] & 0xffc0) == 0xfec0 {
                return true;
            }
            // ff00::/8 (Multicast)
            if (segs[0] & 0xff00) == 0xff00 {
                return true;
            }

            false
        }
    }
}

fn is_blocked_ipv4(v4: Ipv4Addr, allow_loopback: bool) -> bool {
    let [a, b, _, _] = v4.octets();

    // 0.0.0.0/8 ("this network")
    if a == 0 {
        return true;
    }
    // 127.0.0.0/8 (loopback)
    if a == 127 {
        return !allow_loopback;
    }
    // 10.0.0.0/8 (RFC 1918 private)
    if a == 10 {
        return true;
    }
    // 172.16.0.0/12 (RFC 1918 private)
    if a == 172 && (16..=31).contains(&b) {
        return true;
    }
    // 192.168.0.0/16 (RFC 1918 private)
    if a == 192 && b == 168 {
        return true;
    }
    // 169.254.0.0/16 (link-local & cloud metadata 169.254.169.254)
    if a == 169 && b == 254 {
        return true;
    }
    // 100.64.0.0/10 (RFC 6598 shared / CGNAT)
    if a == 100 && (64..=127).contains(&b) {
        return true;
    }
    // 198.18.0.0/15 (RFC 2544 benchmarking / internal testing)
    if a == 198 && (18..=19).contains(&b) {
        return true;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved + broadcast)
    if a >= 224 {
        return true;
    }

    false
}

/// Validates a webhook URL and resolves its destination IP(s), rejecting any disallowed scheme,
/// embedded credentials, missing host, or SSRF-blocked IP address.
pub async fn validate_webhook_url_and_resolve(
    raw_url: &str,
    allow_loopback: bool,
) -> Result<ValidatedWebhookTarget, WebhookError> {
    let parsed = Url::parse(raw_url.trim())
        .map_err(|err| WebhookError::InvalidUrl(format!("failed to parse URL: {err}")))?;

    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(WebhookError::SsrfBlocked {
                target: raw_url.to_owned(),
                reason: format!("scheme '{other}' is not allowed (only http/https permitted)"),
            });
        }
    }

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(WebhookError::InvalidUrl(
            "webhook URL must not contain embedded username or password credentials".to_owned(),
        ));
    }

    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| WebhookError::InvalidUrl("webhook URL is missing a valid port".to_owned()))?;
    if port == 0 {
        return Err(WebhookError::InvalidUrl(
            "webhook URL port must be non-zero".to_owned(),
        ));
    }

    let Some(host) = parsed.host() else {
        return Err(WebhookError::InvalidUrl(
            "webhook URL is missing a host".to_owned(),
        ));
    };

    match host {
        Host::Ipv4(v4) => {
            let ip = IpAddr::V4(v4);
            if is_blocked_ip(ip, allow_loopback) {
                return Err(WebhookError::SsrfBlocked {
                    target: raw_url.to_owned(),
                    reason: format!("IPv4 address {v4} is in a blocked range"),
                });
            }
            Ok(ValidatedWebhookTarget {
                host: v4.to_string(),
                resolved_addr: SocketAddr::new(ip, port),
                url: parsed,
            })
        }
        Host::Ipv6(v6) => {
            let ip = IpAddr::V6(v6);
            if is_blocked_ip(ip, allow_loopback) {
                return Err(WebhookError::SsrfBlocked {
                    target: raw_url.to_owned(),
                    reason: format!("IPv6 address {v6} is in a blocked range"),
                });
            }
            Ok(ValidatedWebhookTarget {
                host: v6.to_string(),
                resolved_addr: SocketAddr::new(ip, port),
                url: parsed,
            })
        }
        Host::Domain(domain) => {
            if domain.is_empty() || domain.chars().any(char::is_whitespace) {
                return Err(WebhookError::InvalidUrl(
                    "webhook URL domain is empty or contains whitespace".to_owned(),
                ));
            }
            let domain_owned = domain.to_owned();
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((domain_owned.as_str(), port))
                .await
                .map_err(|err| {
                    WebhookError::DnsResolution(format!(
                        "DNS lookup for '{domain_owned}:{port}' failed: {err}"
                    ))
                })?
                .collect();

            if resolved.is_empty() {
                return Err(WebhookError::DnsResolution(format!(
                    "DNS lookup for '{domain_owned}:{port}' returned zero addresses"
                )));
            }

            // Reject if ANY resolved IP falls inside the SSRF blocklist.
            for addr in &resolved {
                if is_blocked_ip(addr.ip(), allow_loopback) {
                    return Err(WebhookError::SsrfBlocked {
                        target: raw_url.to_owned(),
                        reason: format!(
                            "host '{domain_owned}' resolved to blocked IP {}",
                            addr.ip()
                        ),
                    });
                }
            }

            Ok(ValidatedWebhookTarget {
                host: domain_owned,
                resolved_addr: resolved[0],
                url: parsed,
            })
        }
    }
}

// =============================================================================
// HMAC-SHA256 Signing & Constant-Time Verification
// =============================================================================

/// Signs a webhook request body with HMAC-SHA256 over `format!("{timestamp}.{body}")`,
/// returning `"sha256=<lowercase_hex>"`.
#[must_use]
pub fn sign_webhook_payload(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC-SHA256 accepts keys of any size");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Verifies an `X-Stoke-Signature-256` header (`"sha256=<hex>"`) in constant time.
#[must_use]
pub fn verify_webhook_signature(
    secret: &str,
    timestamp: i64,
    body: &[u8],
    header: &str,
) -> bool {
    let Some(sig_hex) = header.trim().strip_prefix("sha256=") else {
        return false;
    };
    if sig_hex.len() != 64 {
        return false;
    }
    let Ok(provided) = hex::decode(sig_hex) else {
        return false;
    };
    if provided.len() != 32 {
        return false;
    }

    let Ok(mut mac) = HmacSha256::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.verify_slice(&provided).is_ok()
}

// =============================================================================
// Event Mapping, Payloads & Delivery Execution
// =============================================================================

/// JSON envelope posted to outgoing webhook subscribers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookPayload {
    /// Event name (e.g. `"entry.published"`, `"entry.updated"`, `"entry.deleted"`, `"blueprint.changed"`).
    pub event: String,
    /// Unique ULID delivery ID (matches `X-Stoke-Delivery`).
    pub delivery_id: String,
    /// Unix epoch timestamp in seconds (matches `X-Stoke-Timestamp`).
    pub timestamp: i64,
    /// Non-sensitive event metadata (never includes `source_path` or draft bodies).
    pub data: Value,
}

/// Result summary for a single webhook endpoint delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryOutcome {
    /// Endpoint ID.
    pub endpoint_id: String,
    /// Unique delivery ULID.
    pub delivery_id: String,
    /// Dispatched event name.
    pub event: String,
    /// Total number of HTTP attempts made (`1..=max_retries+1`).
    pub attempts: u32,
    /// Final HTTP status code returned by the receiver.
    pub status_code: u16,
}

/// Maps a [`StoreEvent`] to a webhook `(event_name, safe_metadata)` pair using the current
/// [`ContentGraph`] snapshot without ever including `source_path` or draft body content.
#[must_use]
pub fn map_store_event_to_webhook(
    event: &StoreEvent,
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> (String, Value) {
    match event {
        StoreEvent::EntryUpserted {
            entry_id,
            collection,
            site,
            generation,
        } => {
            if let Some(entry) = graph.entry(entry_id) {
                let is_live_published = entry.status == EntryStatus::Published
                    && entry.published_at.is_none_or(|dt| dt <= now);
                let event_name = if is_live_published {
                    "entry.published"
                } else {
                    "entry.updated"
                };
                let public_uri = is_live_published.then(|| entry.uri.clone()).flatten();
                (
                    event_name.to_owned(),
                    json!({
                        "entry_id": entry_id,
                        "collection": collection,
                        "site": site,
                        "slug": entry.slug,
                        "status": entry.status,
                        "uri": public_uri,
                        "generation": generation,
                    }),
                )
            } else {
                (
                    "entry.updated".to_owned(),
                    json!({
                        "entry_id": entry_id,
                        "collection": collection,
                        "site": site,
                        "generation": generation,
                    }),
                )
            }
        }
        StoreEvent::EntryDeleted {
            entry_id,
            collection,
            site,
            generation,
        } => (
            "entry.deleted".to_owned(),
            json!({
                "entry_id": entry_id,
                "collection": collection,
                "site": site,
                "generation": generation,
            }),
        ),
        StoreEvent::BlueprintSaved { key, generation } => (
            "blueprint.changed".to_owned(),
            json!({
                "blueprint_key": key,
                "generation": generation,
            }),
        ),
        StoreEvent::CollectionSaved { handle, generation } => (
            "collection.saved".to_owned(),
            json!({
                "collection": handle,
                "generation": generation,
            }),
        ),
        StoreEvent::GlobalSaved {
            handle,
            site,
            generation,
        } => (
            "global.saved".to_owned(),
            json!({
                "handle": handle,
                "site": site,
                "generation": generation,
            }),
        ),
        StoreEvent::NavigationSaved {
            handle,
            site,
            generation,
        } => (
            "navigation.saved".to_owned(),
            json!({
                "handle": handle,
                "site": site,
                "generation": generation,
            }),
        ),
        StoreEvent::TreeSaved {
            collection,
            site,
            generation,
        } => (
            "tree.saved".to_owned(),
            json!({
                "collection": collection,
                "site": site,
                "generation": generation,
            }),
        ),
        StoreEvent::GraphReloaded { generation } => (
            "graph.reloaded".to_owned(),
            json!({
                "generation": generation,
            }),
        ),
    }
}

/// Domain event emitted after [`WebhookDispatcher::enqueue_event`] schedules one or more
/// outgoing webhook deliveries (only constructed and dispatched when
/// `laravel::event::has_listeners::<WebhookDispatched>()` is `true`).
#[derive(Debug, Clone, laravel::event::Event)]
pub struct WebhookDispatched {
    /// Logical CMS webhook event name (e.g. `"entry.published"`).
    pub event: String,
    /// Number of enabled endpoints that matched `event`.
    pub matched_endpoints: usize,
    /// Unique ULID delivery IDs allocated for each matched endpoint.
    pub delivery_ids: Vec<String>,
}

/// Domain event emitted after `on_webhook_job_processed` persists a `webhook_deliveries` row
/// (only emitted when `laravel::event::has_listeners::<WebhookDeliveryRecorded>()` is `true`).
#[derive(Debug, Clone, laravel::event::Event)]
pub struct WebhookDeliveryRecorded {
    /// Unique ULID delivery identifier (matches `X-Stoke-Delivery`).
    pub delivery_id: String,
    /// Target endpoint ID.
    pub endpoint_id: String,
    /// Logical CMS webhook event name.
    pub event: String,
    /// Recorded delivery status (`"delivered"`, `"retrying"`, `"failed"`, `"skipped"`).
    pub status: String,
    /// HTTP status code received from the webhook target, if any.
    pub http_status: Option<i32>,
    /// Attempt number recorded by the queue worker.
    pub attempts: u32,
}

/// Summary of a single queued outgoing webhook dispatch returned by [`WebhookDispatcher::enqueue_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedWebhookDispatch {
    /// Target endpoint ID.
    pub endpoint_id: String,
    /// Stable ULID delivery ID included in `X-Stoke-Delivery`.
    pub delivery_id: String,
    /// Laravel queue [`JobId`], or `None` when coalesced onto `context::on_finish_for` until request end.
    pub job_id: Option<JobId>,
    /// `true` when dispatched through the unique deploy-hook job ([`DeliverDeployWebhookJob`]).
    pub coalesced: bool,
    /// `true` when deferred to `laravel::context::on_finish_for` at HTTP request completion.
    pub deferred_to_finish: bool,
}

/// Outgoing webhook dispatcher enforcing SSRF validation, DNS pinning, HMAC-SHA256 signing,
/// durable queue dispatch, deploy-hook deduplication, and delivery telemetry.
#[derive(Debug, Clone)]
pub struct WebhookDispatcher {
    endpoints: Vec<WebhookEndpoint>,
    config: WebhookDispatcherConfig,
}

impl WebhookDispatcher {
    /// Creates a new [`WebhookDispatcher`] with explicit endpoints and configuration.
    #[must_use]
    pub fn new(endpoints: Vec<WebhookEndpoint>, config: WebhookDispatcherConfig) -> Self {
        Self { endpoints, config }
    }

    /// Creates a [`WebhookDispatcher`] from a parsed [`WebhooksConfig`].
    #[must_use]
    pub fn from_config(webhooks: WebhooksConfig, config: WebhookDispatcherConfig) -> Self {
        Self::new(webhooks.endpoints, config)
    }

    /// Returns the configured webhook endpoints.
    #[must_use]
    pub fn endpoints(&self) -> &[WebhookEndpoint] {
        &self.endpoints
    }

    /// Looks up a configured webhook endpoint by its unique ID.
    #[must_use]
    pub fn endpoint(&self, id: &str) -> Option<&WebhookEndpoint> {
        self.endpoints.iter().find(|ep| ep.id == id)
    }

    /// Returns `true` when at least one configured endpoint is enabled.
    #[must_use]
    pub fn has_active_endpoints(&self) -> bool {
        self.endpoints.iter().any(|ep| ep.enabled)
    }

    /// Returns `true` when at least one enabled endpoint matches `event`.
    #[must_use]
    pub fn has_matching_endpoints(&self, event: &str) -> bool {
        self.endpoints.iter().any(|ep| ep.matches_event(event))
    }

    /// Returns the dispatcher runtime configuration.
    #[must_use]
    pub const fn config(&self) -> &WebhookDispatcherConfig {
        &self.config
    }

    /// Performs a single SSRF-validated, DNS-pinned, HMAC-SHA256-signed HTTP POST attempt with a
    /// caller-supplied `delivery_id` (used by queued jobs so retries keep an identical
    /// `X-Stoke-Delivery` header).
    pub async fn deliver_single_attempt(
        &self,
        endpoint: &WebhookEndpoint,
        delivery_id: &str,
        event: &str,
        data: &Value,
        attempt_number: u32,
    ) -> Result<DeliveryOutcome, WebhookError> {
        let timestamp = Utc::now().timestamp();
        let payload = WebhookPayload {
            event: event.to_owned(),
            delivery_id: delivery_id.to_owned(),
            timestamp,
            data: data.clone(),
        };
        let body_bytes = serde_json::to_vec(&payload)
            .map_err(|err| WebhookError::Client(format!("failed to serialize payload: {err}")))?;
        let signature = sign_webhook_payload(&endpoint.secret, timestamp, &body_bytes);

        let timeout = endpoint
            .timeout_ms
            .map(Duration::from_millis)
            .unwrap_or(self.config.default_timeout);

        // Re-validate and re-resolve before EVERY attempt so DNS rebinding cannot sneak
        // past validation between queue retries.
        let target = validate_webhook_url_and_resolve(
            &endpoint.url,
            self.config.allow_loopback_for_tests,
        )
        .await?;

        let client = build_pinned_client(&target, timeout)?;

        let send_result = client
            .post(target.url.clone())
            .header("Content-Type", "application/json")
            .header(HEADER_WEBHOOK_EVENT, event)
            .header(HEADER_WEBHOOK_DELIVERY, delivery_id)
            .header(HEADER_WEBHOOK_TIMESTAMP, timestamp.to_string())
            .header(HEADER_WEBHOOK_SIGNATURE, &signature)
            .body(body_bytes)
            .send()
            .await;

        match send_result {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if (200..300).contains(&status) {
                    return Ok(DeliveryOutcome {
                        endpoint_id: endpoint.id.clone(),
                        delivery_id: delivery_id.to_owned(),
                        event: event.to_owned(),
                        attempts: attempt_number,
                        status_code: status,
                    });
                }

                Err(WebhookError::DeliveryFailed {
                    endpoint_id: endpoint.id.clone(),
                    delivery_id: delivery_id.to_owned(),
                    attempts: attempt_number,
                    status_code: Some(status),
                    message: format!("HTTP {status}"),
                })
            }
            Err(err) => Err(WebhookError::DeliveryFailed {
                endpoint_id: endpoint.id.clone(),
                delivery_id: delivery_id.to_owned(),
                attempts: attempt_number,
                status_code: None,
                // Strip the request URL so embedded deploy-hook secret path/query tokens
                // (e.g. Slack/Vercel/Netlify URLs) never leak into logs or `webhook_deliveries`.
                message: err.without_url().to_string(),
            }),
        }
    }

    /// Delivers a single event directly to `endpoint` with SSRF validation, DNS pinning, HMAC
    /// signing, and exponential backoff retry on transient network/429/5xx failures.
    ///
    /// Never retries SSRF rejections, URL errors, redirects (3xx), or non-429 4xx responses.
    pub async fn deliver_to_endpoint(
        &self,
        endpoint: &WebhookEndpoint,
        event: &str,
        data: &Value,
    ) -> Result<DeliveryOutcome, WebhookError> {
        let delivery_id = ulid::Ulid::generate().to_string();
        let max_retries = endpoint
            .max_retries
            .unwrap_or(self.config.default_max_retries);

        for attempt in 0..=max_retries {
            match self
                .deliver_single_attempt(endpoint, &delivery_id, event, data, attempt + 1)
                .await
            {
                Ok(outcome) => return Ok(outcome),
                Err(err) => {
                    if !is_retryable_webhook_error(&err) || attempt >= max_retries {
                        return Err(err);
                    }
                }
            }

            let backoff = self
                .config
                .base_backoff
                .saturating_mul(1u32.checked_shl(attempt.min(16)).unwrap_or(u32::MAX));
            tokio::time::sleep(backoff).await;
        }

        Err(WebhookError::DeliveryFailed {
            endpoint_id: endpoint.id.clone(),
            delivery_id,
            attempts: max_retries + 1,
            status_code: None,
            message: "webhook retry budget exhausted".to_owned(),
        })
    }

    /// Enqueues durable Laravel Rust jobs for every enabled endpoint subscribed to `event`.
    ///
    /// - Skips all work immediately when zero endpoints match and no [`WebhookDispatched`]
    ///   listeners are registered (`laravel::event::has_listeners`).
    /// - Endpoints with `coalesce_seconds > 0` dispatch [`DeliverDeployWebhookJob`]
    ///   (`#[job(unique_for = 10.minutes())]`, keyed by endpoint ID) delayed by
    ///   `coalesce_seconds`. Inside an HTTP request context, repeated triggers for the same deploy
    ///   endpoint within one request coalesce cleanly via `laravel::context::on_finish_for` so the
    ///   final payload flushes once at request completion.
    /// - Standard endpoints dispatch [`DeliverWebhookJob`] directly to the `webhooks` queue.
    pub async fn enqueue_event(
        &self,
        event: &str,
        data: Value,
    ) -> laravel::Result<Vec<QueuedWebhookDispatch>> {
        let has_dispatched_listeners = event::has_listeners::<WebhookDispatched>();
        let matching: Vec<&WebhookEndpoint> = self
            .endpoints
            .iter()
            .filter(|ep| ep.matches_event(event))
            .collect();

        if matching.is_empty() && !has_dispatched_listeners {
            return Ok(Vec::new());
        }

        let in_http_request = Context::current().is_some_and(|ctx| ctx.is_request());
        let mut dispatched = Vec::with_capacity(matching.len());
        let mut immediate_delivery_ids = Vec::with_capacity(matching.len());

        for endpoint in matching {
            let delivery_id = ulid::Ulid::generate().to_string();

            if let Some(coalesce_secs) = endpoint.effective_coalesce_seconds() {
                let delay_secs = i64::try_from(coalesce_secs).unwrap_or(600);
                let job = DeliverDeployWebhookJob {
                    delivery_id: delivery_id.clone(),
                    endpoint_id: endpoint.id.clone(),
                    event: event.to_owned(),
                    data: data.clone(),
                };

                if in_http_request {
                    let finish_key = format!("stoke:webhook:deploy:{}", endpoint.id);
                    let deferred_event = event.to_owned();
                    let deferred_delivery_id = delivery_id.clone();
                    context::on_finish_for(&finish_key, move || async move {
                        job.dispatch().delay(delay_secs.seconds()).await?;
                        if event::has_listeners::<WebhookDispatched>() {
                            event::dispatch(WebhookDispatched {
                                event: deferred_event,
                                matched_endpoints: 1,
                                delivery_ids: vec![deferred_delivery_id],
                            })
                            .await?;
                        }
                        Ok(())
                    });
                    dispatched.push(QueuedWebhookDispatch {
                        endpoint_id: endpoint.id.clone(),
                        delivery_id,
                        job_id: None,
                        coalesced: true,
                        deferred_to_finish: true,
                    });
                } else {
                    let job_id = job.dispatch().delay(delay_secs.seconds()).await?;
                    immediate_delivery_ids.push(delivery_id.clone());
                    dispatched.push(QueuedWebhookDispatch {
                        endpoint_id: endpoint.id.clone(),
                        delivery_id,
                        job_id: Some(job_id),
                        coalesced: true,
                        deferred_to_finish: false,
                    });
                }
            } else {
                let job = DeliverWebhookJob {
                    delivery_id: delivery_id.clone(),
                    endpoint_id: endpoint.id.clone(),
                    event: event.to_owned(),
                    data: data.clone(),
                };
                let job_id = job.dispatch().await?;
                immediate_delivery_ids.push(delivery_id.clone());
                dispatched.push(QueuedWebhookDispatch {
                    endpoint_id: endpoint.id.clone(),
                    delivery_id,
                    job_id: Some(job_id),
                    coalesced: false,
                    deferred_to_finish: false,
                });
            }
        }

        if has_dispatched_listeners && (!immediate_delivery_ids.is_empty() || dispatched.is_empty()) {
            event::dispatch(WebhookDispatched {
                event: event.to_owned(),
                matched_endpoints: immediate_delivery_ids.len(),
                delivery_ids: immediate_delivery_ids,
            })
            .await?;
        }

        Ok(dispatched)
    }

    /// Synchronously schedules matching outgoing webhooks onto the active HTTP request's
    /// `context::on_finish_for` hooks.
    ///
    /// - Deploy hooks (`coalesce_seconds > 0`) share the per-endpoint key
    ///   `stoke:webhook:deploy:<id>`, so repeated mutations within a single HTTP request overwrite
    ///   earlier callbacks and flush ONLY the final payload once the request completes.
    /// - Standard hooks register under a unique per-delivery key (`stoke:webhook:std:<ulid>`) and
    ///   flush at request completion without spawning detached tasks or holding `Context` cycles.
    pub fn schedule_in_request(&self, event: &str, data: Value) {
        let matching: Vec<&WebhookEndpoint> = self
            .endpoints
            .iter()
            .filter(|ep| ep.matches_event(event))
            .collect();

        if matching.is_empty() {
            return;
        }

        for endpoint in matching {
            let delivery_id = ulid::Ulid::generate().to_string();
            let event_owned = event.to_owned();

            if let Some(coalesce_secs) = endpoint.effective_coalesce_seconds() {
                let delay_secs = i64::try_from(coalesce_secs).unwrap_or(600);
                let job = DeliverDeployWebhookJob {
                    delivery_id: delivery_id.clone(),
                    endpoint_id: endpoint.id.clone(),
                    event: event_owned.clone(),
                    data: data.clone(),
                };
                let finish_key = format!("stoke:webhook:deploy:{}", endpoint.id);
                context::on_finish_for(&finish_key, move || async move {
                    job.dispatch().delay(delay_secs.seconds()).await?;
                    if event::has_listeners::<WebhookDispatched>() {
                        event::dispatch(WebhookDispatched {
                            event: event_owned,
                            matched_endpoints: 1,
                            delivery_ids: vec![delivery_id],
                        })
                        .await?;
                    }
                    Ok(())
                });
            } else {
                let job = DeliverWebhookJob {
                    delivery_id: delivery_id.clone(),
                    endpoint_id: endpoint.id.clone(),
                    event: event_owned.clone(),
                    data: data.clone(),
                };
                let finish_key = format!("stoke:webhook:std:{delivery_id}");
                context::on_finish_for(&finish_key, move || async move {
                    job.dispatch().await?;
                    if event::has_listeners::<WebhookDispatched>() {
                        event::dispatch(WebhookDispatched {
                            event: event_owned,
                            matched_endpoints: 1,
                            delivery_ids: vec![delivery_id],
                        })
                        .await?;
                    }
                    Ok(())
                });
            }
        }
    }

    /// Maps a [`StoreEvent`] using `store.load()` and enqueues durable webhook jobs.
    ///
    /// Returns immediately without loading the graph or building JSON payloads when no endpoints
    /// are enabled and no [`WebhookDispatched`] listeners are registered.
    pub async fn enqueue_store_event(
        &self,
        event: &StoreEvent,
        store: &ContentStore,
    ) -> laravel::Result<Vec<QueuedWebhookDispatch>> {
        if !self.has_active_endpoints() && !event::has_listeners::<WebhookDispatched>() {
            return Ok(Vec::new());
        }
        let graph = store.load();
        let (event_name, data) = map_store_event_to_webhook(event, &graph, Utc::now());
        self.enqueue_event(&event_name, data).await
    }

    /// Dispatches `event` with `data` directly (in-process, outside Laravel's queue) to every
    /// enabled matching endpoint. Retained for standalone/non-Laravel test utilities.
    pub async fn dispatch_event(
        &self,
        event: &str,
        data: Value,
    ) -> Vec<Result<DeliveryOutcome, WebhookError>> {
        let matching: Vec<WebhookEndpoint> = self
            .endpoints
            .iter()
            .filter(|ep| ep.matches_event(event))
            .cloned()
            .collect();

        let mut join_set = tokio::task::JoinSet::new();
        for endpoint in matching {
            let dispatcher = self.clone();
            let event_owned = event.to_owned();
            let data_clone = data.clone();
            join_set.spawn(async move {
                dispatcher
                    .deliver_to_endpoint(&endpoint, &event_owned, &data_clone)
                    .await
            });
        }

        let mut results = Vec::new();
        while let Some(joined) = join_set.join_next().await {
            match joined {
                Ok(res) => results.push(res),
                Err(err) => results.push(Err(WebhookError::Client(format!(
                    "webhook delivery task panicked: {err}"
                )))),
            }
        }
        results
    }

    /// Maps a [`StoreEvent`] using `store.load()` and dispatches directly in-process.
    pub async fn dispatch_store_event(
        &self,
        event: &StoreEvent,
        store: &ContentStore,
    ) -> Vec<Result<DeliveryOutcome, WebhookError>> {
        if !self.has_active_endpoints() {
            return Vec::new();
        }
        let graph = store.load();
        let (event_name, data) = map_store_event_to_webhook(event, &graph, Utc::now());
        self.dispatch_event(&event_name, data).await
    }

    /// Registers a leak-free synchronous [`stoke_core::store::StoreEventHook`] on `store` that
    /// dispatches matching webhooks inside the mutating caller's active `Context`:
    ///
    /// - **HTTP requests (`ctx.is_request()`):** calls [`Self::schedule_in_request`] synchronously,
    ///   coalescing deploy hooks via `context::on_finish_for` and flushing at request end with zero
    ///   background tasks or `Context` reference cycles.
    /// - **Non-request contexts (jobs, workflows, CLI, `app.scope`):** spawns a short-lived finite
    ///   `laravel::task::spawn` that enqueues once and immediately drops its `Context`.
    /// - **Out-of-context external watcher events (`Context::current().is_none()`):** forwards
    ///   `(event_name, data)` to `out_of_context_tx` when supplied (active during `stoke serve`
    ///   alongside `ContentWatcher`).
    pub fn attach_store_hook(
        dispatcher: Arc<Self>,
        store: &ContentStore,
        out_of_context_tx: Option<tokio::sync::mpsc::Sender<(String, Value)>>,
    ) {
        store.register_event_hook(Arc::new(move |store_event, graph| {
            let active_ctx = Context::current();
            let has_listeners = active_ctx
                .as_ref()
                .is_some_and(|_| event::has_listeners::<WebhookDispatched>());
            if !dispatcher.has_active_endpoints() && !has_listeners {
                return;
            }

            let (event_name, data) = map_store_event_to_webhook(store_event, graph, Utc::now());
            if !dispatcher.has_matching_endpoints(&event_name) && !has_listeners {
                return;
            }

            match active_ctx {
                Some(ctx) if ctx.is_request() => {
                    dispatcher.schedule_in_request(&event_name, data);
                }
                Some(_) => {
                    let disp = Arc::clone(&dispatcher);
                    drop(laravel::task::spawn(async move {
                        if let Err(err) = disp.enqueue_event(&event_name, data).await {
                            tracing::warn!(
                                error = %err,
                                event = %event_name,
                                "failed to enqueue outgoing webhook job"
                            );
                        }
                    }));
                }
                None => {
                    if let Some(tx) = &out_of_context_tx
                        && let Err(err) = tx.try_send((event_name.clone(), data))
                    {
                        tracing::warn!(
                            error = %err,
                            event = %event_name,
                            "dropped out-of-context webhook event because serve queue channel is full or closed"
                        );
                    }
                }
            }
        }));
    }

    /// Spawns a bounded consumer for out-of-context [`StoreEvent`] payloads (e.g. external
    /// filesystem edits detected by `ContentWatcher` during `stoke serve`).
    pub fn spawn_out_of_context_worker(
        dispatcher: Arc<Self>,
        mut rx: tokio::sync::mpsc::Receiver<(String, Value)>,
    ) -> tokio::task::JoinHandle<()> {
        laravel::task::spawn(async move {
            while let Some((event_name, data)) = rx.recv().await {
                if let Err(err) = dispatcher.enqueue_event(&event_name, data).await {
                    tracing::warn!(
                        error = %err,
                        event = %event_name,
                        "failed to enqueue out-of-context outgoing webhook job"
                    );
                }
            }
        })
    }

    /// Spawns a cancellable context-bound background listener subscribing to
    /// [`ContentStore::subscribe`] and enqueuing durable webhook jobs until `shutdown` signals
    /// `true` (or its sender drops) or the broadcast channel closes.
    ///
    /// Prefer [`Self::attach_store_hook`] for `ServiceProvider::boot` so no detached task holds a
    /// strong `Context` reference cycle across application lifetimes.
    pub fn spawn_queued_listener_with_shutdown(
        dispatcher: Arc<Self>,
        store: Arc<ContentStore>,
        shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        Self::spawn_queued_listener_inner(dispatcher, store, Some(shutdown))
    }

    /// Spawns a context-bound background listener subscribing to [`ContentStore::subscribe`] and
    /// enqueuing durable [`DeliverWebhookJob`] / [`DeliverDeployWebhookJob`] jobs onto Laravel's
    /// queue for every matching [`StoreEvent`].
    ///
    /// Note: Because `laravel::task::spawn` captures the caller's `Context`, callers must abort
    /// the returned `JoinHandle` (or use [`Self::spawn_queued_listener_with_shutdown`] /
    /// [`Self::attach_store_hook`]) to release the `Application` cleanly on shutdown.
    pub fn spawn_queued_listener(
        dispatcher: Arc<Self>,
        store: Arc<ContentStore>,
    ) -> tokio::task::JoinHandle<()> {
        Self::spawn_queued_listener_inner(dispatcher, store, None)
    }

    fn spawn_queued_listener_inner(
        dispatcher: Arc<Self>,
        store: Arc<ContentStore>,
        mut shutdown: Option<tokio::sync::watch::Receiver<bool>>,
    ) -> tokio::task::JoinHandle<()> {
        let mut rx = store.subscribe();
        let store_weak = Arc::downgrade(&store);
        drop(store);
        laravel::task::spawn(async move {
            loop {
                let wait_shutdown = async {
                    match shutdown.as_mut() {
                        Some(sig) => {
                            if *sig.borrow() {
                                return;
                            }
                            while sig.changed().await.is_ok() {
                                if *sig.borrow() {
                                    return;
                                }
                            }
                        }
                        None => std::future::pending::<()>().await,
                    }
                };

                tokio::select! {
                    biased;
                    () = wait_shutdown => break,
                    recv = rx.recv() => {
                        match recv {
                            Ok(event) => {
                                let Some(st) = store_weak.upgrade() else {
                                    break;
                                };
                                match dispatcher.enqueue_store_event(&event, &st).await {
                                    Ok(dispatches) if !dispatches.is_empty() => {
                                        tracing::debug!(
                                            count = dispatches.len(),
                                            "queued outgoing webhook job(s)"
                                        );
                                    }
                                    Ok(_) => {}
                                    Err(err) => {
                                        tracing::warn!(
                                            error = %err,
                                            "failed to enqueue outgoing webhook job"
                                        );
                                    }
                                }
                            }
                            Err(RecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "webhook queue listener lagged behind StoreEvent broadcast channel"
                                );
                            }
                            Err(RecvError::Closed) => break,
                        }
                    }
                }
            }
        })
    }

    /// Spawns a background listener subscribing to [`ContentStore::subscribe`].
    ///
    /// Inside a booted Laravel Rust context, delegates to [`Self::spawn_queued_listener`] so
    /// deliveries run through durable queue jobs. Outside an application context (standalone
    /// unit/integration fixtures), falls back to bounded direct delivery.
    pub fn spawn_listener(
        dispatcher: Arc<Self>,
        store: Arc<ContentStore>,
    ) -> tokio::task::JoinHandle<()> {
        if Context::current().is_some() {
            return Self::spawn_queued_listener(dispatcher, store);
        }

        let mut rx = store.subscribe();
        let store_weak = Arc::downgrade(&store);
        drop(store);
        let concurrency = Arc::new(tokio::sync::Semaphore::new(
            DEFAULT_MAX_CONCURRENT_WEBHOOK_DELIVERIES,
        ));
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let Some(st) = store_weak.upgrade() else {
                            break;
                        };
                        let Ok(permit) = Arc::clone(&concurrency).acquire_owned().await else {
                            break;
                        };
                        let disp = Arc::clone(&dispatcher);
                        tokio::spawn(async move {
                            let _permit = permit;
                            let outcomes = disp.dispatch_store_event(&event, &st).await;
                            for outcome in outcomes {
                                match outcome {
                                    Ok(ok) => tracing::debug!(
                                        endpoint_id = %ok.endpoint_id,
                                        delivery_id = %ok.delivery_id,
                                        event = %ok.event,
                                        attempts = ok.attempts,
                                        status = ok.status_code,
                                        "webhook delivered"
                                    ),
                                    Err(err) => tracing::warn!(
                                        error = %err,
                                        "webhook delivery failed"
                                    ),
                                }
                            }
                        });
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            skipped,
                            "webhook listener lagged behind StoreEvent broadcast channel"
                        );
                    }
                    Err(RecvError::Closed) => break,
                }
            }
        })
    }
}

fn is_retryable_webhook_error(err: &WebhookError) -> bool {
    match err {
        WebhookError::DnsResolution(_) => true,
        WebhookError::DeliveryFailed {
            status_code: Some(status),
            ..
        } => *status == 429 || *status >= 500,
        WebhookError::DeliveryFailed {
            status_code: None, ..
        } => true,
        WebhookError::Config(_)
        | WebhookError::InvalidUrl(_)
        | WebhookError::SsrfBlocked { .. }
        | WebhookError::Client(_) => false,
    }
}

/// Formats a [`WebhookError`] for persistence into `webhook_deliveries.error_message` and
/// `failed_jobs`, omitting raw target URLs (which may contain secret deploy-hook tokens in path
/// segments or query parameters).
fn format_safe_delivery_error(err: &WebhookError) -> String {
    let raw = match err {
        WebhookError::SsrfBlocked { reason, .. } => {
            format!("webhook target blocked by SSRF policy: {reason}")
        }
        WebhookError::InvalidUrl(msg) => format!("invalid webhook URL: {msg}"),
        WebhookError::DnsResolution(msg) => format!("webhook DNS resolution failed: {msg}"),
        WebhookError::Config(msg) => format!("webhook configuration error: {msg}"),
        WebhookError::Client(msg) => format!("webhook HTTP client error: {msg}"),
        WebhookError::DeliveryFailed {
            endpoint_id,
            delivery_id,
            attempts,
            status_code,
            message,
        } => format!(
            "webhook delivery '{delivery_id}' to endpoint '{endpoint_id}' failed after {attempts} attempt(s) (status={status_code:?}): {message}"
        ),
    };
    sanitize_delivery_error(&raw)
}

fn sanitize_delivery_error(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '\r' | '\n' | '\t' => ' ',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_DELIVERY_ERROR_CHARS)
        .collect()
}

fn build_pinned_client(
    target: &ValidatedWebhookTarget,
    timeout: Duration,
) -> Result<reqwest::Client, WebhookError> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(timeout)
        .no_proxy();

    if matches!(target.url.host(), Some(Host::Domain(_))) {
        builder = builder.resolve(&target.host, target.resolved_addr);
    }

    builder
        .build()
        .map_err(|err| WebhookError::Client(format!("failed to build HTTP client: {err}")))
}

// =============================================================================
// Laravel Rust Queue Jobs (`DeliverWebhookJob`, `DeliverDeployWebhookJob`) &
// `JobProcessed` Delivery Telemetry Listener
// =============================================================================

/// Queueable Laravel Rust job for asynchronous outgoing webhook delivery through configured queue
/// workers. Stores only `endpoint_id` (never the HMAC secret) and resolves the live endpoint from
/// [`WebhookDispatcher`] at execution time.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct DeliverWebhookJob {
    /// Stable ULID delivery ID (`X-Stoke-Delivery`) preserved across retries.
    pub delivery_id: String,
    /// Target endpoint ID resolved from [`WebhookDispatcher`].
    pub endpoint_id: String,
    /// Event name (e.g. `"entry.published"`).
    pub event: String,
    /// Non-sensitive JSON metadata payload.
    pub data: Value,
}

impl DeliverWebhookJob {
    /// Constructs a new [`DeliverWebhookJob`] with a freshly generated ULID `delivery_id`.
    #[must_use]
    pub fn new(endpoint_id: impl Into<String>, event: impl Into<String>, data: Value) -> Self {
        Self {
            delivery_id: ulid::Ulid::generate().to_string(),
            endpoint_id: endpoint_id.into(),
            event: event.into(),
            data,
        }
    }
}

#[laravel::queue::job(queue = "webhooks", tries = 4, backoff = [5.seconds(), 30.seconds(), 120.seconds()])]
impl DeliverWebhookJob {
    async fn handle(
        self,
        dispatcher: Inject<WebhookDispatcher>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        execute_queued_webhook_delivery(
            self.delivery_id,
            self.endpoint_id,
            self.event,
            self.data,
            &dispatcher,
            attempt,
        )
        .await
    }
}

/// Deduplicated queueable job for deploy / static-rebuild webhooks (`coalesce_seconds > 0`).
///
/// Keyed by [`Self::unique_id`] (`endpoint_id`) with `unique_for = 10.minutes()`, collapsing
/// bursts of content saves or MCP batch writes into a single queued rebuild trigger per endpoint.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct DeliverDeployWebhookJob {
    /// Stable ULID delivery ID (`X-Stoke-Delivery`) preserved across retries.
    pub delivery_id: String,
    /// Target deploy-hook endpoint ID (also used as the job's `unique_id`).
    pub endpoint_id: String,
    /// Event name that initiated the coalesced deploy trigger.
    pub event: String,
    /// Non-sensitive JSON metadata payload.
    pub data: Value,
}

impl DeliverDeployWebhookJob {
    /// Constructs a new [`DeliverDeployWebhookJob`] with a freshly generated ULID `delivery_id`.
    #[must_use]
    pub fn new(endpoint_id: impl Into<String>, event: impl Into<String>, data: Value) -> Self {
        Self {
            delivery_id: ulid::Ulid::generate().to_string(),
            endpoint_id: endpoint_id.into(),
            event: event.into(),
            data,
        }
    }
}

#[laravel::queue::job(
    queue = "webhooks",
    tries = 4,
    backoff = [5.seconds(), 30.seconds(), 120.seconds()],
    unique_for = 10.minutes()
)]
impl DeliverDeployWebhookJob {
    fn unique_id(&self) -> &str {
        &self.endpoint_id
    }

    async fn handle(
        self,
        dispatcher: Inject<WebhookDispatcher>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        execute_queued_webhook_delivery(
            self.delivery_id,
            self.endpoint_id,
            self.event,
            self.data,
            &dispatcher,
            attempt,
        )
        .await
    }
}

async fn execute_queued_webhook_delivery(
    delivery_id: String,
    endpoint_id: String,
    event: String,
    data: Value,
    dispatcher: &WebhookDispatcher,
    attempt: &Attempt,
) -> laravel::Result<()> {
    // Populate job context so the `JobProcessed` listener receives delivery correlation metadata
    // regardless of whether this attempt succeeds, retries, skips, or fails permanently.
    context::add(CTX_DELIVERY_ID, delivery_id.clone());
    context::add(CTX_ENDPOINT_ID, endpoint_id.clone());
    context::add(CTX_EVENT, event.clone());

    let Some(endpoint) = dispatcher.endpoint(&endpoint_id) else {
        tracing::info!(
            endpoint_id = %endpoint_id,
            delivery_id = %delivery_id,
            "skipping queued webhook job because endpoint no longer exists in configuration"
        );
        attempt.delete();
        return Ok(());
    };

    if !endpoint.enabled {
        tracing::info!(
            endpoint_id = %endpoint_id,
            delivery_id = %delivery_id,
            "skipping queued webhook job because endpoint is disabled"
        );
        attempt.delete();
        return Ok(());
    }

    match dispatcher
        .deliver_single_attempt(endpoint, &delivery_id, &event, &data, attempt.number())
        .await
    {
        Ok(outcome) => {
            context::add(CTX_HTTP_STATUS, i32::from(outcome.status_code));
            tracing::debug!(
                endpoint_id = %outcome.endpoint_id,
                delivery_id = %outcome.delivery_id,
                event = %outcome.event,
                attempt = outcome.attempts,
                status = outcome.status_code,
                "queued webhook delivered"
            );
            Ok(())
        }
        Err(err) => {
            if let WebhookError::DeliveryFailed {
                status_code: Some(code),
                ..
            } = &err
            {
                context::add(CTX_HTTP_STATUS, i32::from(*code));
            }
            let sanitized = format_safe_delivery_error(&err);
            let max_retries = endpoint
                .max_retries
                .unwrap_or(dispatcher.config.default_max_retries)
                .min(MAX_QUEUED_WEBHOOK_RETRIES);
            let retry_budget_exhausted = attempt.number() > max_retries;

            if !is_retryable_webhook_error(&err) || retry_budget_exhausted {
                attempt.fail(std::io::Error::other(sanitized));
                return Ok(());
            }

            Err(std::io::Error::other(sanitized).into())
        }
    }
}

/// Registers the [`JobProcessed`] listener that persists delivery telemetry for
/// [`DeliverWebhookJob`] and [`DeliverDeployWebhookJob`] into `webhook_deliveries`.
pub fn register_webhook_job_listeners(events: &mut EventDispatcher) {
    events.listen(on_webhook_job_processed);
}

fn is_webhook_job_name(name: &str) -> bool {
    name == DeliverWebhookJob::NAME || name == DeliverDeployWebhookJob::NAME
}

async fn on_webhook_job_processed(event: Event<JobProcessed>) {
    if !is_webhook_job_name(&event.job.name) {
        return;
    }

    let job_id_str = event.job.id.to_string();
    let delivery_id = context::get::<String>(CTX_DELIVERY_ID)
        .unwrap_or_else(|| format!("job:{job_id_str}"));
    let endpoint_id = context::get::<String>(CTX_ENDPOINT_ID)
        .unwrap_or_else(|| "unknown".to_owned());
    let event_name = context::get::<String>(CTX_EVENT)
        .unwrap_or_else(|| "unknown".to_owned());
    let http_status = context::get::<i32>(CTX_HTTP_STATUS);

    let (status, is_terminal) = match event.outcome {
        JobOutcome::Succeeded => ("delivered", true),
        JobOutcome::Retrying | JobOutcome::Released => ("retrying", false),
        JobOutcome::Deleted | JobOutcome::Debounced | JobOutcome::MissingModels => ("skipped", true),
        JobOutcome::Failed => ("failed", true),
        _ => ("failed", true),
    };

    let attempts = i32::try_from(event.job.attempt).unwrap_or(i32::MAX);
    let duration_ms = i64::try_from(Duration::from(event.duration).as_millis()).ok();
    let error_message = event
        .error
        .as_ref()
        .map(|err| sanitize_delivery_error(&err.to_string()));
    let now = laravel::now().timestamp();
    let completed_at = is_terminal.then_some(now);

    let persisted = async {
        if let Some(mut existing) = WebhookDelivery::query()
            .filter(WebhookDelivery::delivery_id.eq(&delivery_id))
            .first()
            .await?
        {
            update!(existing {
                job_id: Some(job_id_str.clone()),
                endpoint_id: endpoint_id.clone(),
                event: event_name.clone(),
                status: status,
                http_status: http_status,
                attempts: attempts,
                duration_ms: duration_ms,
                error_message: error_message.clone(),
                completed_at: completed_at,
            })
            .await?;
        } else {
            create!(WebhookDelivery {
                delivery_id: delivery_id.clone(),
                job_id: Some(job_id_str.clone()),
                endpoint_id: endpoint_id.clone(),
                event: event_name.clone(),
                status: status,
                http_status: http_status,
                attempts: attempts,
                duration_ms: duration_ms,
                error_message: error_message.clone(),
                dispatched_at: now,
                completed_at: completed_at,
            })
            .await?;
        }
        Ok::<_, laravel::Error>(())
    }
    .await;

    if let Err(err) = persisted {
        tracing::warn!(
            target: "stoke::webhooks",
            delivery_id = %delivery_id,
            endpoint_id = %endpoint_id,
            error = %err,
            "failed to persist webhook delivery telemetry row"
        );
        return;
    }

    if event::has_listeners::<WebhookDeliveryRecorded>() {
        let _ = event::dispatch(WebhookDeliveryRecorded {
            delivery_id,
            endpoint_id,
            event: event_name,
            status: status.to_owned(),
            http_status,
            attempts: event.job.attempt,
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    #[test]
    fn ssrf_blocklist_blocks_all_required_ipv4_and_ipv6_cidrs() {
        let always_blocked: &[IpAddr] = &[
            // IPv4 unspecified, RFC1918, link-local/metadata, CGNAT, multicast, reserved
            IpAddr::V4(Ipv4Addr::new(0, 0, 0, 0)),
            IpAddr::V4(Ipv4Addr::new(0, 1, 2, 3)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(10, 255, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 31, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
            IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(100, 127, 255, 254)),
            IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(255, 255, 255, 255)),
            // IPv6 unspecified, ULA, link-local, multicast
            IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            IpAddr::V6("fc00::1".parse().unwrap()),
            IpAddr::V6("fd12:3456:789a::1".parse().unwrap()),
            IpAddr::V6("fe80::1".parse().unwrap()),
            IpAddr::V6("ff02::1".parse().unwrap()),
            // IPv4-mapped IPv6
            IpAddr::V6("::ffff:169.254.169.254".parse().unwrap()),
            IpAddr::V6("::ffff:10.0.0.1".parse().unwrap()),
            IpAddr::V6("::ffff:172.16.0.1".parse().unwrap()),
            IpAddr::V6("::ffff:192.168.1.1".parse().unwrap()),
            // NAT64 well-known prefix & local-use NAT64 + IPv4-compatible IPv6 + RFC 2544 benchmark
            IpAddr::V6("64:ff9b::169.254.169.254".parse().unwrap()),
            IpAddr::V6("64:ff9b:1::1".parse().unwrap()),
            IpAddr::V6("::169.254.169.254".parse().unwrap()),
            IpAddr::V6("::10.0.0.1".parse().unwrap()),
            IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(198, 19, 255, 254)),
        ];

        for &ip in always_blocked {
            assert!(
                is_blocked_ip(ip, false),
                "expected {ip} to be blocked with allow_loopback=false"
            );
            assert!(
                is_blocked_ip(ip, true),
                "expected {ip} to STILL be blocked with allow_loopback=true"
            );
        }

        // Loopback addresses are blocked by default, allowed ONLY when allow_loopback=true.
        let loopbacks: &[IpAddr] = &[
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
            IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
        ];
        for &ip in loopbacks {
            assert!(is_blocked_ip(ip, false), "expected loopback {ip} blocked by default");
            assert!(!is_blocked_ip(ip, true), "expected loopback {ip} allowed for tests");
        }

        // Public IPs are permitted in both modes.
        let public_ips: &[IpAddr] = &[
            IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(172, 15, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(172, 32, 0, 1)),
            IpAddr::V6("2606:2800:220:1:248:1893:25c8:1946".parse().unwrap()),
        ];
        for &ip in public_ips {
            assert!(!is_blocked_ip(ip, false), "expected public IP {ip} allowed");
            assert!(!is_blocked_ip(ip, true), "expected public IP {ip} allowed");
        }
    }

    #[test]
    fn hmac_sha256_signing_and_constant_time_verification() {
        let secret = "whsec_super_secret_key";
        let ts = 1_765_000_000_i64;
        let body = br#"{"event":"entry.published","data":{"entry_id":"e1"}}"#;

        let sig = sign_webhook_payload(secret, ts, body);
        assert!(sig.starts_with("sha256="));
        assert_eq!(sig.len(), 7 + 64);

        assert!(verify_webhook_signature(secret, ts, body, &sig));
        assert!(!verify_webhook_signature("wrong-secret", ts, body, &sig));
        assert!(!verify_webhook_signature(secret, ts + 1, body, &sig));
        assert!(!verify_webhook_signature(secret, ts, b"tampered", &sig));
        assert!(!verify_webhook_signature(secret, ts, body, "sha256=deadbeef"));
        assert!(!verify_webhook_signature(secret, ts, body, "md5=0000"));
    }

    #[test]
    fn webhooks_config_parses_yaml_and_matches_event_patterns() {
        let yaml = r#"
endpoints:
  - id: rebuild
    url: https://hooks.example.com/deploy
    secret: top-secret
    events:
      - entry.published
      - blueprint.*
    timeout_ms: 5000
    max_retries: 2
  - id: disabled
    url: https://hooks.example.com/off
    secret: s
    enabled: false
    events: ["*"]
"#;
        let cfg = WebhooksConfig::from_yaml_str(yaml).expect("parse webhooks yaml");
        assert_eq!(cfg.endpoints.len(), 2);

        let ep = &cfg.endpoints[0];
        assert!(ep.matches_event("entry.published"));
        assert!(ep.matches_event("blueprint.changed"));
        assert!(!ep.matches_event("entry.deleted"));
        assert!(!ep.matches_event("blueprint_other"));

        let disabled = &cfg.endpoints[1];
        assert!(!disabled.matches_event("entry.published"));
    }

    #[tokio::test]
    async fn validate_webhook_url_rejects_non_http_credentials_and_blocked_ips() {
        for bad_url in [
            "file:///etc/passwd",
            "ftp://example.com/hook",
            "https://user:pass@93.184.216.34/hook",
            "http://127.0.0.1:8080/hook",
            "http://10.0.0.1/hook",
            "http://172.16.0.1/hook",
            "http://192.168.1.1/hook",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]:8080/hook",
            "http://[fc00::1]/hook",
            "http://[fe80::1]/hook",
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
        ] {
            assert!(
                validate_webhook_url_and_resolve(bad_url, false).await.is_err(),
                "expected SSRF/URL rejection for {bad_url}"
            );
        }

        // Loopback allowed ONLY with allow_loopback=true; metadata still blocked!
        assert!(
            validate_webhook_url_and_resolve("http://127.0.0.1:9999/hook", true)
                .await
                .is_ok()
        );
        assert!(
            validate_webhook_url_and_resolve("http://169.254.169.254/latest/meta-data/", true)
                .await
                .is_err()
        );
    }

    #[test]
    fn webhook_endpoint_debug_redacts_secret_and_clamps_coalesce_seconds() {
        let ep = WebhookEndpoint {
            id: "prod".to_owned(),
            url: "https://hooks.example.com/deploy".to_owned(),
            secret: "whsec_live_do_not_log_me".to_owned(),
            events: vec!["entry.published".to_owned()],
            enabled: true,
            timeout_ms: None,
            max_retries: None,
            coalesce_seconds: Some(900),
        };
        let rendered = format!("{ep:?}");
        assert!(
            !rendered.contains("whsec_live_do_not_log_me"),
            "Debug output leaked webhook secret: {rendered}"
        );
        assert!(rendered.contains("[REDACTED]"));
        assert_eq!(ep.effective_coalesce_seconds(), Some(MAX_WEBHOOK_COALESCE_SECONDS));

        let mut zero_ep = ep.clone();
        zero_ep.coalesce_seconds = Some(0);
        assert_eq!(zero_ep.effective_coalesce_seconds(), None);
    }

    #[test]
    fn sanitize_delivery_error_strips_controls_and_bounds_length() {
        let dirty = "HTTP 503\r\nInjected:\tLine\0End";
        assert_eq!(sanitize_delivery_error(dirty), "HTTP 503 Injected: Line End");

        let huge = "x".repeat(1024);
        assert_eq!(sanitize_delivery_error(&huge).chars().count(), MAX_DELIVERY_ERROR_CHARS);
    }

    #[test]
    fn webhooks_config_rejects_empty_and_duplicate_endpoint_ids() {
        let duplicate_yaml = r#"
endpoints:
  - id: deploy
    url: https://hooks.example.com/a
    secret: s1
    events: ["entry.published"]
  - id: deploy
    url: https://hooks.example.com/b
    secret: s2
    events: ["entry.deleted"]
"#;
        let dup_err = WebhooksConfig::from_yaml_str(duplicate_yaml).unwrap_err();
        assert!(dup_err.to_string().contains("duplicate webhook endpoint id"));

        let empty_yaml = r#"
endpoints:
  - id: "   "
    url: https://hooks.example.com/a
    secret: s1
    events: ["*"]
"#;
        let empty_err = WebhooksConfig::from_yaml_str(empty_yaml).unwrap_err();
        assert!(empty_err.to_string().contains("must not be empty"));

        let excessive_retries_yaml = r#"
endpoints:
  - id: deploy
    url: https://hooks.example.com/a
    secret: s1
    max_retries: 5
    events: ["entry.published"]
"#;
        let retries_err = WebhooksConfig::from_yaml_str(excessive_retries_yaml).unwrap_err();
        assert!(retries_err.to_string().contains("exceeds queued job ceiling"));

        let max_allowed_yaml = r#"
endpoints:
  - id: deploy
    url: https://hooks.example.com/a
    secret: s1
    max_retries: 3
    events: ["entry.published"]
"#;
        assert!(WebhooksConfig::from_yaml_str(max_allowed_yaml).is_ok());
    }

    #[test]
    fn format_safe_delivery_error_omits_secret_webhook_target_urls() {
        let err = WebhookError::SsrfBlocked {
            target: "https://hooks.example.com/deploy/SECRET_TOKEN_XYZ?api_key=TOPSECRET"
                .to_owned(),
            reason: "host resolved to blocked IP 169.254.169.254".to_owned(),
        };
        let safe = format_safe_delivery_error(&err);
        assert!(safe.contains("SSRF"));
        assert!(!safe.contains("SECRET_TOKEN_XYZ"));
        assert!(!safe.contains("TOPSECRET"));
    }
}
