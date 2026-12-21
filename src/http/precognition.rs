//! Laravel Precognition helpers for dynamic Control Panel validators (`R7.1` Wave 5).
//!
//! `laravel-rust v0.4.0` automatically short-circuits `.precognitive()` routes with
//! `204 No Content` + `Precognition-Success: true` as soon as every handler extractor returns
//! `Ok(...)`. Typed endpoints using `Valid<T>` / `ValidRequest<T>` get this natively; dynamic
//! Blueprint, Entry, Settings, and Taxonomy endpoints implement `FromRequest` extractors backed
//! by the helpers in this module so:
//!
//! 1. Validation runs strictly inside extraction before the handler body (guaranteeing zero disk,
//!    SQL, revision, audit, or broadcast side effects on `Precognition: true` requests).
//! 2. `Precognition-Validate-Only` filters normalized dot-notation field paths using a
//!    zero-allocation, ReDoS-safe wildcard matcher mirroring `laravel-rust`'s `ValidateOnly`.
//! 3. Non-precognitive requests retain exact backward-compatible error shapes and execute the
//!    handler body normally without reparsing or revalidating the request payload.

use laravel::axum::response::{IntoResponse as AxumIntoResponse, Response as AxumResponse};
use laravel::http::{Request, Response};

use crate::compat::inertia::{FieldError, normalize_field_path, to_invalid_input};

/// Maximum byte length accepted for `Precognition-Validate-Only` headers.
pub const MAX_VALIDATE_ONLY_BYTES: usize = 4_096;

/// Maximum comma-separated field patterns accepted in `Precognition-Validate-Only`.
pub const MAX_VALIDATE_ONLY_PATTERNS: usize = 128;

/// Zero-allocation, ReDoS-safe matcher for the `Precognition-Validate-Only` header.
///
/// Supports comma-separated dotted field patterns where `*` matches one or more non-`.`
/// characters within a single path segment (e.g. `slug`, `data.author`, `data.blocks.*.cta_url`).
/// Both concrete and wildcard patterns (e.g. `sections`, `sections.*`, `data.blocks.*`,
/// `data.related`) match exact paths and dot-separated descendant paths (`sections.0.key`,
/// `data.blocks.0.cta_url`) while preventing partial segment prefix collisions (`slug` never
/// matches `slug_extra`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidateOnlyMatcher(String);

impl ValidateOnlyMatcher {
    /// Constructs a matcher from a raw header string.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// Parses the optional `Precognition-Validate-Only` header from `request`.
    ///
    /// - Returns `Ok(None)` when the header is absent or blank/whitespace-only so invalid
    ///   payloads are never silently passed by an empty filter.
    /// - Returns `400 Bad Request` on invalid UTF-8 or headers exceeding [`MAX_VALIDATE_ONLY_BYTES`]
    ///   or [`MAX_VALIDATE_ONLY_PATTERNS`].
    pub fn from_request(request: &Request) -> laravel::Result<Option<Self>> {
        let Some(header) = request.headers().get("precognition-validate-only") else {
            return Ok(None);
        };
        let raw = header
            .to_str()
            .map_err(|_| laravel::abort_with(400, "Invalid Precognition-Validate-Only header."))?;
        if raw.len() > MAX_VALIDATE_ONLY_BYTES {
            return Err(laravel::abort_with(
                400,
                "Precognition-Validate-Only header exceeds maximum allowed length.",
            ));
        }
        let pattern_count = raw
            .split(',')
            .map(str::trim)
            .filter(|pat| !pat.is_empty())
            .count();
        if pattern_count == 0 {
            return Ok(None);
        }
        if pattern_count > MAX_VALIDATE_ONLY_PATTERNS {
            return Err(laravel::abort_with(
                400,
                "Precognition-Validate-Only header exceeds maximum allowed pattern count.",
            ));
        }
        Ok(Some(Self::new(raw)))
    }

    /// Returns `true` when normalized dotted `path` matches any pattern in this header.
    #[must_use]
    pub fn matches(&self, path: &str) -> bool {
        let normalized_path = normalize_precognition_path(path);
        if normalized_path.is_empty() {
            return false;
        }
        self.0
            .split(',')
            .map(str::trim)
            .filter(|pat| !pat.is_empty())
            .any(|pattern| matches_pattern(pattern, &normalized_path))
    }

    /// Filters a list of [`FieldError`] diagnostics down to those matching this header.
    #[must_use]
    pub fn filter_field_errors(&self, errors: Vec<FieldError>) -> Vec<FieldError> {
        errors
            .into_iter()
            .filter(|err| self.matches(&err.field_path))
            .collect()
    }
}

/// Normalizes a CMS diagnostic path into canonical Precognition dot notation (`meta.slug` -> `slug`).
#[must_use]
pub fn normalize_precognition_path(path: &str) -> String {
    let normalized = normalize_field_path(path);
    if normalized == "meta.slug" {
        "slug".to_owned()
    } else {
        normalized
    }
}

fn matches_pattern(raw_pattern: &str, path: &str) -> bool {
    let pattern = normalize_precognition_path(raw_pattern);
    if pattern.is_empty() {
        return false;
    }
    matches_dotted_pattern(&pattern, path)
}

fn matches_dotted_pattern(pattern: &str, path: &str) -> bool {
    let mut pat_segments = pattern.split('.');
    let mut path_segments = path.split('.');
    loop {
        match (pat_segments.next(), path_segments.next()) {
            (Some(pat), Some(seg)) => {
                if !matches_segment(pat, seg) {
                    return false;
                }
            }
            (None, None) => return true,
            // Any matched segment prefix (concrete or wildcard, e.g. `sections`, `sections.*`,
            // `data.blocks.*`, `fields.*`) matches dot-separated descendants while preventing
            // partial segment prefix collisions (`slug` never matches `slug_extra`).
            (None, Some(seg)) => {
                return !seg.is_empty() && path_segments.all(|s| !s.is_empty());
            }
            (Some(_), None) => return false,
        }
    }
}

fn matches_segment(pattern: &str, segment: &str) -> bool {
    if pattern == "*" {
        return !segment.is_empty();
    }
    if !pattern.contains('*') {
        return pattern == segment;
    }
    let (p, s) = (pattern.as_bytes(), segment.as_bytes());
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while si < s.len() || pi < p.len() {
        if pi < p.len() && p[pi] == b'*' {
            if si >= s.len() {
                return false;
            }
            let ch_len = segment[si..].chars().next().map_or(1, char::len_utf8);
            si += ch_len;
            pi += 1;
            star = Some((pi, si));
        } else if pi < p.len() && si < s.len() && p[pi] == s[si] {
            pi += 1;
            si += 1;
        } else if let Some((star_pi, star_si)) = star
            && star_si < s.len()
        {
            let ch_len = segment[star_si..].chars().next().map_or(1, char::len_utf8);
            let next_si = star_si + ch_len;
            pi = star_pi;
            si = next_si;
            star = Some((star_pi, next_si));
        } else {
            return false;
        }
    }
    true
}

/// Converts a [`laravel::Error`] into an Axum HTTP response suitable as a `FromRequest::Rejection`.
#[must_use]
pub fn error_to_axum_response(err: laravel::Error) -> AxumResponse {
    AxumIntoResponse::into_response(err)
}

/// Converts a [`Response`] into an Axum HTTP response suitable as a `FromRequest::Rejection`.
#[must_use]
pub fn response_to_axum(resp: Response) -> AxumResponse {
    resp.into_http()
}

/// Evaluates `errors` for a Precognition request (`request.is_precognitive() == true`):
/// - Returns `Some(400)` if `Precognition-Validate-Only` header is invalid UTF-8.
/// - Filters `errors` through `Precognition-Validate-Only` (when present).
/// - Returns `Some(422 InvalidInput)` when any matching error remains.
/// - Returns `None` when validation passes so the caller can return `Ok(...)` and let
///   `laravel-rust`'s router emit `204 No Content` + `Precognition-Success: true`.
#[must_use]
pub fn precognitive_rejection_for_errors(
    request: &Request,
    errors: Vec<FieldError>,
) -> Option<AxumResponse> {
    let only = match ValidateOnlyMatcher::from_request(request) {
        Ok(matcher) => matcher,
        Err(err) => return Some(error_to_axum_response(err)),
    };

    let normalized: Vec<FieldError> = errors
        .into_iter()
        .map(|err| FieldError::new(normalize_precognition_path(&err.field_path), err.message))
        .collect();

    let filtered = match only {
        Some(matcher) => matcher.filter_field_errors(normalized),
        None => normalized,
    };

    if filtered.is_empty() {
        None
    } else {
        Some(error_to_axum_response(to_invalid_input(&filtered, None).into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_only_matcher_supports_exact_wildcards_descendants_and_normalization() {
        let matcher = ValidateOnlyMatcher::new("slug, data.blocks.*.cta_url, sections");

        assert!(matcher.matches("slug"));
        assert!(matcher.matches("meta.slug"));
        assert!(!matcher.matches("slug_extra"));
        assert!(!matcher.matches("data.title"));

        assert!(matcher.matches("data.blocks[1].cta_url"));
        assert!(matcher.matches("data.blocks.0.cta_url"));
        assert!(!matcher.matches("data.blocks.0.title"));

        assert!(matcher.matches("sections"));
        assert!(matcher.matches("sections.0.key"));
        assert!(!matcher.matches("sections_extra"));
    }

    #[test]
    fn validate_only_matcher_supports_descendants_of_wildcard_patterns_without_prefix_collisions() {
        let matcher = ValidateOnlyMatcher::new("sections.*, data.blocks.*, fields.*, slug");

        // Composite wildcard patterns match direct and deeply nested descendants.
        assert!(matcher.matches("sections.0"));
        assert!(matcher.matches("sections.0.key"));
        assert!(matcher.matches("sections.0.fields.2.handle"));
        assert!(matcher.matches("sections[0].display"));
        assert!(!matcher.matches("sections"));
        assert!(!matcher.matches("sections_extra.0.key"));

        assert!(matcher.matches("data.blocks.0"));
        assert!(matcher.matches("data.blocks.0.cta_url"));
        assert!(matcher.matches("data.blocks[1].nested.href"));
        assert!(!matcher.matches("data.blocks"));
        assert!(!matcher.matches("data.blocks_extra.0.cta_url"));
        assert!(!matcher.matches("data.title"));

        assert!(matcher.matches("fields.type"));
        assert!(matcher.matches("fields.title.width"));
        assert!(matcher.matches("fields.seo_title.validate"));
        assert!(!matcher.matches("fields"));
        assert!(!matcher.matches("fields_extra.type"));

        // Concrete patterns still block partial segment prefix collisions.
        assert!(matcher.matches("slug"));
        assert!(matcher.matches("meta.slug"));
        assert!(!matcher.matches("slug_extra"));
    }

    #[test]
    fn validate_only_matcher_resists_adversarial_wildcard_patterns() {
        let huge = (0..2_000)
            .map(|i| format!("*.f{i}.*"))
            .collect::<Vec<_>>()
            .join(",");
        let matcher = ValidateOnlyMatcher::new(huge);
        assert!(matcher.matches("a.f1999.b"));
        assert!(!matcher.matches("a.f2000.b"));
    }

    #[test]
    fn validate_only_from_request_treats_blank_as_none_and_rejects_oversized_headers() {
        let make_req = |header_val: &str| {
            let http_req = laravel::axum::http::Request::builder()
                .method("POST")
                .uri("/cp/settings")
                .header("precognition-validate-only", header_val)
                .body(laravel::axum::body::Body::empty())
                .unwrap();
            Request::from_http(http_req)
        };

        let blank_req = make_req("   ,  ");
        assert!(ValidateOnlyMatcher::from_request(&blank_req).unwrap().is_none());

        let too_many = (0..=MAX_VALIDATE_ONLY_PATTERNS)
            .map(|i| format!("f{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let many_req = make_req(&too_many);
        assert!(ValidateOnlyMatcher::from_request(&many_req).is_err());

        let oversized = "a".repeat(MAX_VALIDATE_ONLY_BYTES + 1);
        let big_req = make_req(&oversized);
        assert!(ValidateOnlyMatcher::from_request(&big_req).is_err());

        let valid_req = make_req("slug, data.author");
        let parsed = ValidateOnlyMatcher::from_request(&valid_req)
            .unwrap()
            .expect("valid header parses");
        assert!(parsed.matches("meta.slug"));
        assert!(parsed.matches("data.author"));
    }
}
