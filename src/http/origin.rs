//! Shared RFC 6454 `Origin` parsing, normalization, and allowlist matching used by both
//! MCP Streamable HTTP (`McpBearerAuth`) and Laravel Reverb (`ReverbHardeningMiddleware`).

use url::Url;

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

/// Strictly parses an incoming RFC 6454 `Origin` header (`<scheme>://<host>[:<port>]`).
///
/// Rejects paths, query strings, fragments, userinfo, backslashes, control characters,
/// non-HTTP(S) schemes, and (unless `allow_null` is `true`) the `"null"` opaque origin.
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
        let ParsedOrigin::Tuple { scheme, host, .. } = parse_origin_header(base, false)? else {
            return None;
        };
        // Reject double port such as `http://example.com:8080:*`.
        let after_scheme = base.split_once("://")?.1;
        if let Ok(auth) = laravel::axum::http::uri::Authority::try_from(after_scheme)
            && auth.port_u16().is_some()
        {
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
    }

    #[test]
    fn parses_allowed_rules_including_wildcard_ports_and_rejects_double_ports() {
        let wildcard = parse_allowed_origin_rule("http://localhost:*", false).expect("wildcard");
        assert!(wildcard.matches(&parse_origin_header("http://localhost:3000", false).unwrap()));
        assert!(wildcard.matches(&parse_origin_header("http://localhost", false).unwrap()));
        assert!(!wildcard.matches(&parse_origin_header("https://localhost:3000", false).unwrap()));

        assert!(parse_allowed_origin_rule("http://localhost:8000:*", false).is_none());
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
