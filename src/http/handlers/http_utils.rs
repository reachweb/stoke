//! Shared stateless HTTP header and conditional-request utilities used across public, media,
//! and SEO handlers.

use laravel::http::Request;
use laravel::http::header::{HOST, IF_NONE_MATCH};

/// Extracts the request's host/authority string from the `Host` header, falling back to the
/// request URI authority (or `""` if neither is present).
#[must_use]
pub fn extract_host(request: &Request) -> &str {
    request
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or("")
}

/// Evaluates `If-None-Match` headers against an unquoted ETag digest, supporting `*`,
/// comma-separated entity-tag lists, and optional weak (`W/` / `w/`) prefixes.
#[must_use]
pub fn if_none_match_matches(request: &Request, current_etag_unquoted: &str) -> bool {
    for header_val in request.headers().get_all(IF_NONE_MATCH) {
        let Ok(raw) = header_val.to_str() else {
            continue;
        };
        for candidate in raw.split(',') {
            let trimmed = candidate.trim();
            if trimmed == "*" {
                return true;
            }
            let stripped = trimmed
                .strip_prefix("W/")
                .or_else(|| trimmed.strip_prefix("w/"))
                .unwrap_or(trimmed)
                .trim();
            let unquoted = stripped
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .unwrap_or(stripped);
            if !unquoted.is_empty() && unquoted == current_etag_unquoted {
                return true;
            }
        }
    }
    false
}
