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

/// Percent-decodes a URL path component strictly as UTF-8, keeping `+` literal.
///
/// Returns `None` on truncated or invalid `%XX` sequences or non-UTF-8 byte sequences.
#[must_use]
pub fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).ok()
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_utf8_decodes_paths_and_rejects_invalid_sequences() {
        assert_eq!(
            percent_decode_utf8("team%20photo+1.png").as_deref(),
            Some("team photo+1.png")
        );
        assert_eq!(
            percent_decode_utf8("home/caf%C3%A9.svg").as_deref(),
            Some("home/café.svg")
        );
        assert_eq!(
            percent_decode_utf8("%2e%2e%2Fconfig/stoke.yaml").as_deref(),
            Some("../config/stoke.yaml")
        );
        assert!(percent_decode_utf8("broken%2").is_none());
        assert!(percent_decode_utf8("broken%ZZ.png").is_none());
        assert!(percent_decode_utf8("bad%FF.png").is_none());
    }
}
