//! Shared RFC 6454 `Origin` and RFC 9110 `Host` authority parsing, normalization, and allowlist
//! matching used by both MCP Streamable HTTP (`McpBearerAuth`) and Laravel Reverb
//! (`ReverbHardeningMiddleware`).

use std::net::Ipv6Addr;
use std::str::FromStr as _;

use url::{Host, Url};

/// Port matching rule for an RFC 6454 origin allowlist entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllowedPort {
    /// Matches any port (`<scheme>://<host>:*`, e.g. `http://localhost:*`).
    Any,
    /// Matches a single effective port (explicit port, or the scheme's default `80`/`443`).
    Exact(u16),
}

/// Parsed incoming HTTP `Origin` header value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedOrigin {
    /// Opaque `"null"` origin (only emitted when `allow_null` is `true`).
    Null,
    /// Strict RFC 6454 `(scheme, normalized_host, effective_port)` tuple.
    Tuple {
        /// Lowercased `http` or `https` scheme.
        scheme: String,
        /// Lowercased host with IPv6 brackets stripped.
        host: String,
        /// Explicit port or scheme default (`80` / `443`).
        effective_port: u16,
    },
}

/// Compiled RFC 6454 allowlist entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginRule {
    /// Explicit `"null"` origin rule (only parsed when `allow_null` is `true`).
    Null,
    /// Strict `<scheme>://<host>[:<port>|:*]` rule.
    Tuple {
        /// Lowercased `http` or `https` scheme.
        scheme: String,
        /// Lowercased host with IPv6 brackets stripped.
        host: String,
        /// Exact effective port or wildcard port (`:*`).
        port: AllowedPort,
    },
}

impl OriginRule {
    /// Returns `true` when `origin` matches this compiled RFC 6454 allowlist rule.
    #[must_use]
    pub fn matches(&self, origin: &ParsedOrigin) -> bool {
        match (self, origin) {
            (Self::Null, ParsedOrigin::Null) => true,
            (
                Self::Tuple {
                    scheme: rule_scheme,
                    host: rule_host,
                    port: rule_port,
                },
                ParsedOrigin::Tuple {
                    scheme: origin_scheme,
                    host: origin_host,
                    effective_port,
                },
            ) => {
                rule_scheme == origin_scheme
                    && rule_host == origin_host
                    && match rule_port {
                        AllowedPort::Any => true,
                        AllowedPort::Exact(expected) => expected == effective_port,
                    }
            }
            _ => false,
        }
    }
}

/// Returns the RFC 6454 default TCP port for `http` (`80`) and `https` (`443`).
#[must_use]
pub fn default_port_for_scheme(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// Normalizes a hostname or bracketed IPv6 literal for case-insensitive comparison.
#[must_use]
pub fn normalize_host(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn parse_strict_port(raw: &str) -> Option<u16> {
    if raw.is_empty()
        || raw.starts_with('0')
        || !raw.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    raw.parse::<u16>().ok().filter(|&port| port > 0)
}

/// Strictly parses a `host[:port]` authority into `(normalized_host, optional_port)`.
///
/// Defends against `http::uri::Authority` parser quirks:
/// - Bracketed hosts (`[...]`) MUST contain a valid IPv6 literal (`Ipv6Addr`) and may only be
///   followed by `""` or `:<valid_port>` (rejecting `[allowed.host]evil.com` spoofing).
/// - Unbracketed hosts MUST NOT contain `[`/`]`, percent escapes, userinfo, slashes, backslashes,
///   whitespace, or control characters, and MUST validate via `url::Host::parse` (`Domain`/`Ipv4`).
/// - Any `:` port delimiter MUST be followed by a non-empty strict decimal port in `1..=65535`
///   (rejecting empty `:`, non-numeric `:abc`, port `0`, leading zeros, and `>65535`).
#[must_use]
pub fn parse_authority(raw: &str) -> Option<(String, Option<u16>)> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('@')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('%')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }

    if let Some(after_open) = trimmed.strip_prefix('[') {
        let (inside, after_close) = after_open.split_once(']')?;
        let ipv6 = Ipv6Addr::from_str(inside).ok()?;
        let port = if after_close.is_empty() {
            None
        } else {
            let port_raw = after_close.strip_prefix(':')?;
            Some(parse_strict_port(port_raw)?)
        };
        return Some((ipv6.to_string(), port));
    }

    if trimmed.contains('[') || trimmed.contains(']') {
        return None;
    }

    let (host_part, port) = match trimmed.split_once(':') {
        Some((host_raw, port_raw)) => {
            if port_raw.contains(':') {
                return None;
            }
            (host_raw, Some(parse_strict_port(port_raw)?))
        }
        None => (trimmed, None),
    };

    if host_part.is_empty()
        || host_part.starts_with('.')
        || host_part.ends_with('.')
        || host_part.contains("..")
    {
        return None;
    }

    let normalized = match Host::parse(host_part).ok()? {
        Host::Domain(domain) => {
            let lower = domain.to_ascii_lowercase();
            if lower.is_empty()
                || lower.starts_with('.')
                || lower.ends_with('.')
                || lower.contains("..")
                || !lower
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
            {
                return None;
            }
            lower
        }
        Host::Ipv4(ipv4) => ipv4.to_string(),
        Host::Ipv6(_) => return None,
    };

    Some((normalized, port))
}

/// Strictly parses an incoming RFC 6454 `Origin` header (`<scheme>://<host>[:<port>]`).
///
/// Rejects paths, query strings, fragments, userinfo, backslashes, control characters,
/// non-HTTP(S) schemes, bracketed non-IPv6 spoofs, malformed/overflowing ports, and
/// (unless `allow_null` is `true`) the `"null"` opaque origin.
#[must_use]
pub fn parse_origin_header(raw: &str, allow_null: bool) -> Option<ParsedOrigin> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("null") {
        return allow_null.then_some(ParsedOrigin::Null);
    }

    let (scheme_raw, rest) = trimmed.split_once("://")?;
    let scheme = scheme_raw.to_ascii_lowercase();
    let default_port = default_port_for_scheme(&scheme)?;

    let (host, explicit_port) = parse_authority(rest)?;
    let effective_port = explicit_port.unwrap_or(default_port);

    Some(ParsedOrigin::Tuple {
        scheme,
        host,
        effective_port,
    })
}

/// Extracts an exact RFC 6454 [`OriginRule`] from a full HTTP/HTTPS URL (such as `sites[].url`
/// or `APP_URL`, ignoring any path/query component on the URL).
#[must_use]
pub fn parse_origin_from_url(raw: &str) -> Option<OriginRule> {
    let parsed = Url::parse(raw.trim()).ok()?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    let default_port = default_port_for_scheme(&scheme)?;
    let host = normalize_host(parsed.host_str()?);
    if host.is_empty() {
        return None;
    }
    let effective_port = parsed.port().unwrap_or(default_port);
    Some(OriginRule::Tuple {
        scheme,
        host,
        port: AllowedPort::Exact(effective_port),
    })
}

/// Parses a configured allowlist rule (`<scheme>://<host>[:<port>]` or `<scheme>://<host>:*`,
/// tolerating at most one trailing `/`).
#[must_use]
pub fn parse_allowed_origin_rule(raw: &str, allow_null: bool) -> Option<OriginRule> {
    let trimmed = raw.trim();
    let normalized = trimmed.strip_suffix('/').unwrap_or(trimmed);
    if normalized.is_empty() {
        return None;
    }
    if normalized.eq_ignore_ascii_case("null") {
        return allow_null.then_some(OriginRule::Null);
    }

    if let Some(base) = normalized.strip_suffix(":*") {
        let (scheme_raw, authority_raw) = base.split_once("://")?;
        let scheme = scheme_raw.to_ascii_lowercase();
        let _ = default_port_for_scheme(&scheme)?;
        let (host, explicit_port) = parse_authority(authority_raw)?;
        // Reject double port such as `http://example.com:8080:*` or `http://localhost:99999:*`.
        if explicit_port.is_some() {
            return None;
        }
        return Some(OriginRule::Tuple {
            scheme,
            host,
            port: AllowedPort::Any,
        });
    }

    match parse_origin_header(normalized, allow_null)? {
        ParsedOrigin::Null => Some(OriginRule::Null),
        ParsedOrigin::Tuple {
            scheme,
            host,
            effective_port,
        } => Some(OriginRule::Tuple {
            scheme,
            host,
            port: AllowedPort::Exact(effective_port),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_strict_rfc6454_origins_and_rejects_malformed_inputs() {
        assert_eq!(
            parse_origin_header("HTTPS://Example.COM:443", false),
            Some(ParsedOrigin::Tuple {
                scheme: "https".to_owned(),
                host: "example.com".to_owned(),
                effective_port: 443,
            })
        );
        assert_eq!(
            parse_origin_header("http://[::1]:8000", false),
            Some(ParsedOrigin::Tuple {
                scheme: "http".to_owned(),
                host: "::1".to_owned(),
                effective_port: 8000,
            })
        );
        assert_eq!(parse_origin_header("null", false), None);
        assert_eq!(parse_origin_header("null", true), Some(ParsedOrigin::Null));
        assert_eq!(parse_origin_header("https://example.com/path", false), None);
        assert_eq!(parse_origin_header("https://user@example.com", false), None);
        assert_eq!(parse_origin_header("ws://example.com", false), None);
        assert_eq!(parse_origin_header("https://example.com?q=1", false), None);
        assert_eq!(parse_origin_header("https://example.com#frag", false), None);

        // Adversarial authority bypass regressions (`http::uri::Authority` quirks).
        assert_eq!(parse_origin_header("https://[example.com]evil.com", false), None);
        assert_eq!(parse_origin_header("https://[example.com]:443", false), None);
        assert_eq!(parse_origin_header("http://[::1]evil.com", false), None);
        assert_eq!(parse_origin_header("https://example.com:99999", false), None);
        assert_eq!(parse_origin_header("https://example.com:abc", false), None);
        assert_eq!(parse_origin_header("https://example.com:", false), None);
        assert_eq!(parse_origin_header("https://example.com:0", false), None);
        assert_eq!(parse_origin_header("https://example.com:0443", false), None);
        assert_eq!(parse_origin_header("https://example.com:+443", false), None);
    }

    #[test]
    fn parses_strict_authorities_and_rejects_bracket_spoofing_and_bad_ports() {
        assert_eq!(
            parse_authority("CMS.Example.COM:8443"),
            Some(("cms.example.com".to_owned(), Some(8443)))
        );
        assert_eq!(
            parse_authority("[2001:DB8::1]:8000"),
            Some(("2001:db8::1".to_owned(), Some(8000)))
        );
        assert_eq!(parse_authority("[::1]"), Some(("::1".to_owned(), None)));
        assert_eq!(parse_authority("127.0.0.1:8000"), Some(("127.0.0.1".to_owned(), Some(8000))));

        // Bracketed non-IPv6 spoofing and trailing suffixes MUST fail closed.
        assert_eq!(parse_authority("[cms.example.com]evil.com"), None);
        assert_eq!(parse_authority("[cms.example.com]:443"), None);
        assert_eq!(parse_authority("[::1]evil.com"), None);
        assert_eq!(parse_authority("::1"), None);

        // Overflowing, non-numeric, zero, or empty ports MUST fail closed.
        assert_eq!(parse_authority("cms.example.com:99999"), None);
        assert_eq!(parse_authority("cms.example.com:abc"), None);
        assert_eq!(parse_authority("cms.example.com:"), None);
        assert_eq!(parse_authority("cms.example.com:0"), None);
        assert_eq!(parse_authority("cms.example.com:080"), None);
        assert_eq!(parse_authority("cms.example.com:80:80"), None);
    }

    #[test]
    fn parses_allowed_rules_including_wildcard_ports_and_rejects_double_ports() {
        let wildcard = parse_allowed_origin_rule("http://localhost:*", false).expect("wildcard");
        assert!(wildcard.matches(&parse_origin_header("http://localhost:3000", false).unwrap()));
        assert!(wildcard.matches(&parse_origin_header("http://localhost", false).unwrap()));
        assert!(!wildcard.matches(&parse_origin_header("https://localhost:3000", false).unwrap()));

        assert!(parse_allowed_origin_rule("http://localhost:8000:*", false).is_none());
        assert!(parse_allowed_origin_rule("http://localhost:99999:*", false).is_none());
        assert!(parse_allowed_origin_rule("https://[example.com]evil.com", false).is_none());
        assert!(parse_allowed_origin_rule("https://example.com///", false).is_none());
        assert!(parse_allowed_origin_rule("https://example.com/", false).is_some());
        assert_eq!(parse_allowed_origin_rule("null", false), None);
        assert_eq!(parse_allowed_origin_rule("null", true), Some(OriginRule::Null));
    }

    #[test]
    fn extracts_exact_origin_rule_from_site_urls() {
        let rule =
            parse_origin_from_url("https://Blog.Example.com/en/articles?preview=1").expect("rule");
        assert!(rule.matches(&parse_origin_header("https://blog.example.com:443", false).unwrap()));
        assert!(!rule.matches(&parse_origin_header("http://blog.example.com", false).unwrap()));
        assert!(!rule.matches(&parse_origin_header("https://blog.example.com:8443", false).unwrap()));
    }
}
