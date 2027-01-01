//! Stateless Origin / Fetch-Metadata CSRF checks, safe redirect sanitization, HTTPS detection,
//! and percent-encoded `Location` header construction for public forms.

use std::fmt::Write as _;

use laravel::config::app::Environment;
use laravel::http::header::{HeaderName, HeaderValue, ORIGIN, REFERER};
use laravel::http::Request;
use stoke_core::store::ContentGraph;

use crate::http::origin::{
    AllowedPort, OriginRule, ParsedOrigin, parse_authority, parse_origin_from_url,
    parse_origin_header,
};

const HEADER_SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

/// Returns `true` when the request arrived over HTTPS (honoring `TrustProxies` via
/// `request.is_secure()`) or when `APP_URL` is configured as `https://`.
#[must_use]
pub fn is_https_request(request: &Request) -> bool {
    request.is_secure()
        || laravel::config()
            .app
            .url
            .trim()
            .to_ascii_lowercase()
            .starts_with("https://")
}

fn extract_single_header_strict<'a>(
    request: &'a Request,
    name: &laravel::axum::http::HeaderName,
    label: &str,
) -> Result<Option<&'a str>, String> {
    let mut values = request.headers().get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(format!("Duplicate {label} headers are not permitted."));
    }
    let text = first
        .to_str()
        .map(str::trim)
        .map_err(|_| format!("Invalid non-UTF-8 {label} header."))?;
    if text.is_empty() {
        return Err(format!("Empty {label} header is not permitted."));
    }
    Ok(Some(text))
}

/// Validates stateless Origin / `Sec-Fetch-Site` / `Referer` rules on public form POSTs.
///
/// - Binds allowed scheme and default port strictly to `request.is_secure()` (`https:443` or
///   `http:80`) when no explicit port is in `Host` (no `AllowedPort::Any` or HTTP downgrade).
/// - Fails closed on duplicate, empty, or non-UTF-8 `Origin`/`Referer` headers and on
///   unparseable or hostless `Referer` when `Origin` is absent.
/// - Does NOT conflate `mcp.allowed_origins` with public form CSRF trust.
pub(crate) fn validate_stateless_origin(
    request: &Request,
    graph: &ContentGraph,
    request_host: &str,
) -> Result<(), String> {
    let config = laravel::config();
    let include_loopback = matches!(config.app.env, Environment::Local | Environment::Testing);

    let mut allowed_rules: Vec<OriginRule> = Vec::new();
    if let Some((host_only, explicit_port)) = parse_authority(request_host) {
        let is_https = is_https_request(request);
        let (scheme, default_port) = if is_https {
            ("https", 443u16)
        } else {
            ("http", 80u16)
        };
        let port = explicit_port.unwrap_or(default_port);
        allowed_rules.push(OriginRule::Tuple {
            scheme: scheme.to_owned(),
            host: host_only.clone(),
            port: AllowedPort::Exact(port),
        });
        // In local/testing environments (where test harnesses often send `http://localhost` even
        // when APP_URL is configured or vice-versa), permit matching loopback scheme on exact port.
        if include_loopback && matches!(host_only.as_str(), "localhost" | "127.0.0.1" | "::1") {
            let alt_scheme = if is_https { "http" } else { "https" };
            let alt_port = explicit_port.unwrap_or(if alt_scheme == "https" { 443 } else { 80 });
            allowed_rules.push(OriginRule::Tuple {
                scheme: alt_scheme.to_owned(),
                host: host_only,
                port: AllowedPort::Exact(alt_port),
            });
        }
    }
    if let Some(rule) = parse_origin_from_url(&config.app.url) {
        allowed_rules.push(rule);
    }
    for site in &graph.config.sites {
        if let Some(rule) = parse_origin_from_url(&site.url) {
            allowed_rules.push(rule);
        }
    }
    if include_loopback {
        for lh in ["localhost", "127.0.0.1", "::1"] {
            allowed_rules.push(OriginRule::Tuple {
                scheme: "http".to_owned(),
                host: lh.to_owned(),
                port: AllowedPort::Any,
            });
            allowed_rules.push(OriginRule::Tuple {
                scheme: "https".to_owned(),
                host: lh.to_owned(),
                port: AllowedPort::Any,
            });
        }
    }

    let origin_header = extract_single_header_strict(request, &ORIGIN, "Origin")?;

    // Check `Sec-Fetch-Site` when present.
    if let Some(sfs) = request
        .headers()
        .get(HEADER_SEC_FETCH_SITE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        && sfs == "cross-site"
    {
        let origin_allowed = origin_header
            .and_then(|o| parse_origin_header(o, false))
            .is_some_and(|parsed| allowed_rules.iter().any(|r| r.matches(&parsed)));
        if !origin_allowed {
            return Err("Cross-site form submission rejected.".to_owned());
        }
    }

    if let Some(raw_origin) = origin_header {
        let Some(parsed) = parse_origin_header(raw_origin, false) else {
            return Err("Invalid request Origin header.".to_owned());
        };
        if !allowed_rules.iter().any(|r| r.matches(&parsed)) {
            return Err("Request Origin is not allowed.".to_owned());
        }
        return Ok(());
    }

    // If `Origin` is absent (e.g. legacy browser or cross-origin Referer-only client), check
    // `Referer` fail-closed on BOTH browser form posts and JSON API routes.
    if let Some(raw_ref) = extract_single_header_strict(request, &REFERER, "Referer")? {
        let Ok(parsed_url) = url::Url::parse(raw_ref) else {
            return Err("Invalid Referer header.".to_owned());
        };
        let Some(ref_host) = parsed_url.host_str() else {
            return Err("Invalid Referer header host.".to_owned());
        };
        let scheme = parsed_url.scheme().to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" => 80,
            "https" => 443,
            _ => return Err("Invalid Referer scheme.".to_owned()),
        };
        let parsed = ParsedOrigin::Tuple {
            scheme,
            host: ref_host
                .trim_start_matches('[')
                .trim_end_matches(']')
                .to_ascii_lowercase(),
            effective_port: parsed_url.port().unwrap_or(default_port),
        };
        if !allowed_rules.iter().any(|r| r.matches(&parsed)) {
            return Err("Cross-origin Referer rejected.".to_owned());
        }
    }

    Ok(())
}

/// Collects valid hostnames for Turnstile/hCaptcha `hostname` attestation checks.
pub(crate) fn allowed_captcha_hostnames(graph: &ContentGraph, request_host: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    if let Some((host_only, _)) = parse_authority(request_host) {
        hosts.push(host_only);
    }
    if let Ok(u) = url::Url::parse(&laravel::config().app.url)
        && let Some(h) = u.host_str()
    {
        let norm = h.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
        if !hosts.iter().any(|x| x.eq_ignore_ascii_case(&norm)) {
            hosts.push(norm);
        }
    }
    for site in &graph.config.sites {
        if let Ok(u) = url::Url::parse(&site.url)
            && let Some(h) = u.host_str()
        {
            let norm = h.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
            if !hosts.iter().any(|x| x.eq_ignore_ascii_case(&norm)) {
                hosts.push(norm);
            }
        }
    }
    hosts
}

/// Validates a redirect path strictly as same-origin relative (`/foo/bar`) to prevent open redirects.
pub(crate) fn sanitize_same_origin_redirect(
    explicit_redirect: Option<&str>,
    referer: Option<&str>,
    request_host: &str,
) -> Option<String> {
    if let Some(raw) = explicit_redirect.map(str::trim).filter(|s| !s.is_empty())
        && is_safe_relative_path(raw)
    {
        return Some(raw.to_owned());
    }

    if let Some(raw_ref) = referer.map(str::trim).filter(|s| !s.is_empty())
        && let Ok(parsed) = url::Url::parse(raw_ref)
        && let Some(ref_host) = parsed.host_str()
        && let Some((req_host_only, _)) = parse_authority(request_host)
        && ref_host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .eq_ignore_ascii_case(&req_host_only)
    {
        let candidate = match parsed.query() {
            Some(q) if !q.is_empty() => format!("{}?{q}", parsed.path()),
            _ => parsed.path().to_owned(),
        };
        if is_safe_relative_path(&candidate) {
            return Some(candidate);
        }
    }

    None
}

pub(crate) fn is_safe_relative_path(raw: &str) -> bool {
    raw.starts_with('/')
        && !raw.starts_with("//")
        && !raw.contains('\\')
        && !raw.chars().any(char::is_control)
}

pub(crate) fn is_safe_configured_redirect_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.chars().any(char::is_control) {
        return false;
    }
    if is_safe_relative_path(trimmed) {
        return true;
    }
    url::Url::parse(trimmed).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Encodes a redirect target into a valid HTTP `Location` `HeaderValue`, percent-encoding any
/// non-ASCII UTF-8 bytes so paths like `/fr/café` never silently omit the `Location` header.
pub(crate) fn encode_location_header(target: &str) -> Option<HeaderValue> {
    if let Ok(hdr) = HeaderValue::from_str(target) {
        return Some(hdr);
    }
    let mut encoded = String::with_capacity(target.len() + 16);
    for byte in target.as_bytes() {
        if byte.is_ascii() && *byte >= 0x20 && *byte != 0x7f {
            encoded.push(*byte as char);
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    HeaderValue::from_str(&encoded).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_sanitizers_block_open_redirects_and_encode_utf8_locations() {
        assert_eq!(
            sanitize_same_origin_redirect(Some("//evil.example/phish"), None, "example.com"),
            None
        );
        assert_eq!(
            sanitize_same_origin_redirect(Some("https://evil.example"), None, "example.com"),
            None
        );
        assert_eq!(
            sanitize_same_origin_redirect(
                None,
                Some("https://example.com/events/workshop?tab=rsvp"),
                "example.com",
            ),
            Some("/events/workshop?tab=rsvp".to_owned())
        );
        assert!(!is_safe_configured_redirect_url("javascript:alert(1)"));
        assert!(!is_safe_configured_redirect_url(
            "https://example.com/ok\r\nSet-Cookie: a=b"
        ));
        assert!(is_safe_configured_redirect_url("https://example.com/thanks"));
        assert!(is_safe_configured_redirect_url("/thanks"));

        let utf8_loc = encode_location_header("/fr/café?ok=1").expect("encoded utf-8 location");
        assert_eq!(utf8_loc.to_str().unwrap(), "/fr/caf%C3%A9?ok=1");
    }
}
