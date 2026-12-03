//! Deterministic YAML 1.2 frontmatter parser and serializer backed by `serde-saphyr`.

use std::borrow::Cow;

use indexmap::IndexMap;
use serde_json::Value;

/// Maximum permitted raw YAML frontmatter byte size (2 MiB).
pub const MAX_FRONTMATTER_BYTES: usize = 2 * 1024 * 1024;

/// Canonical ordering of Stoke system keys emitted first in serialized frontmatter.
pub const SYSTEM_KEYS: &[&str] = &["id", "blueprint", "title", "slug", "status", "published_at"];

/// A parsed flat-file Markdown document split into ordered YAML frontmatter and body.
#[derive(Debug, Clone, PartialEq)]
pub struct FrontmatterDocument {
    /// Frontmatter key/value fields in deterministic order.
    pub data: IndexMap<String, Value>,
    /// Markdown body with LF (`\n`) normalized line endings.
    pub body: String,
}

/// Errors produced while parsing or serializing Markdown YAML frontmatter.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    /// Document began with a `---` opening fence but had no closing `---` fence.
    #[error("unclosed frontmatter fence: missing closing `---`")]
    UnclosedFrontmatter,

    /// Raw YAML frontmatter exceeded the configured byte budget.
    #[error("frontmatter size ({size} bytes) exceeds maximum allowed budget ({limit} bytes)")]
    FrontmatterTooLarge {
        /// Actual frontmatter byte length.
        size: usize,
        /// Configured byte limit.
        limit: usize,
    },

    /// Root YAML value inside frontmatter was not a key/value mapping.
    #[error("frontmatter root must be a YAML mapping")]
    NonMappingRoot,

    /// YAML parsing failed (syntax error, duplicate key, DoS budget violation, or forbidden anchor/alias).
    #[error("YAML frontmatter parse error: {0}")]
    YamlParse(#[from] serde_saphyr::Error),

    /// YAML serialization failed.
    #[error("YAML frontmatter serialize error: {0}")]
    YamlSerialize(#[from] serde_saphyr::SerializeError),
}

/// Returns the locked `serde-saphyr` deserialization options for entry frontmatter.
///
/// Enforces YAML 1.2 strict booleans, rejects duplicate keys, merge keys, non-finite floats,
/// anchors/aliases (zero alias-bomb surface), and bounds nesting depth and total scalar bytes.
#[must_use]
pub fn frontmatter_parse_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        legacy_octal_numbers: false,
        leading_zero_numbers_as_strings: true,
        underscored_numbers_as_strings: true,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        non_finite_float_policy: serde_saphyr::NonFiniteFloatPolicy::Reject,
        budget: serde_saphyr::budget! {
            max_reader_input_bytes: Some(MAX_FRONTMATTER_BYTES),
            max_documents: 1,
            max_depth: 32,
            flow_nesting_limit: 16,
            max_events: 100_000,
            max_nodes: 50_000,
            max_total_scalar_bytes: MAX_FRONTMATTER_BYTES,
            max_anchors: 0,
            max_aliases: 0,
            max_recorded_anchor_events: 0,
            max_recorded_anchor_bytes: 0,
            max_merge_keys: 0,
            max_inclusion_depth: 0,
        },
        alias_limits: serde_saphyr::alias_limits! {
            max_total_replayed_events: 0,
            max_replay_stack_depth: 0,
            max_alias_expansions_per_anchor: 0,
        },
    }
}

/// Returns the locked `serde-saphyr` serialization options for entry frontmatter.
///
/// Uses deterministic 2-space indentation, literal block scalars for multiline strings,
/// no unexpected wrapping of single-line strings, and defensive YAML 1.1 trap quoting.
#[must_use]
pub fn frontmatter_serializer_options() -> serde_saphyr::SerializerOptions {
    serde_saphyr::ser_options! {
        indent_step: 2,
        compact_list_indent: false,
        prefer_block_scalars: true,
        folded_wrap_chars: usize::MAX,
        yaml_12: false,
    }
}

/// Parses a Markdown document with optional YAML 1.2 frontmatter.
///
/// - Strips a leading UTF-8 BOM (`\u{FEFF}`) if present.
/// - Scans raw lines directly without allocating full copies up front, failing fast once
///   frontmatter exceeds [`MAX_FRONTMATTER_BYTES`] (even on unclosed inputs).
/// - Normalizes `\r\n` and `\r` line endings to `\n` (zero-copy for LF-only inputs).
/// - Returns an empty `IndexMap` and normalized body if the document has no opening `---` fence.
/// - Rejects unclosed frontmatter fences, oversized frontmatter (> 2 MiB), non-mapping YAML roots,
///   duplicate keys, anchors/aliases, and excessive nesting depth.
pub fn parse_frontmatter(raw: &str) -> Result<FrontmatterDocument, CodecError> {
    let raw = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);

    let Some((first_line, _, after_open)) = split_next_raw_line(raw) else {
        return Ok(FrontmatterDocument {
            data: IndexMap::new(),
            body: String::new(),
        });
    };

    if !is_fence_line(first_line) {
        return Ok(FrontmatterDocument {
            data: IndexMap::new(),
            body: normalize_newlines(raw).into_owned(),
        });
    }

    let Some(after_open) = after_open else {
        // File consisted solely of an opening `---` line with no closing fence.
        return Err(CodecError::UnclosedFrontmatter);
    };

    let mut raw_offset = 0usize;
    let mut normalized_yaml_len = 0usize;
    let mut fence_bounds: Option<(usize, usize)> = None;

    while raw_offset < after_open.len() {
        let remaining = &after_open[raw_offset..];
        let remaining_budget = MAX_FRONTMATTER_BYTES.saturating_sub(normalized_yaml_len);

        // Fast-fail before scanning past the remaining byte budget when this line cannot be
        // a closing `---` fence.
        if !remaining.starts_with("---") && remaining.len() > remaining_budget {
            let scan_limit = remaining_budget + 1;
            let has_eol = remaining.as_bytes()[..scan_limit]
                .iter()
                .any(|&b| b == b'\n' || b == b'\r');
            if !has_eol {
                return Err(CodecError::FrontmatterTooLarge {
                    size: normalized_yaml_len + scan_limit,
                    limit: MAX_FRONTMATTER_BYTES,
                });
            }
        }

        let Some((line, consumed, rest)) = split_next_raw_line(remaining) else {
            break;
        };

        if is_fence_line(line) {
            fence_bounds = Some((raw_offset, raw_offset + consumed));
            break;
        }

        normalized_yaml_len += line.len() + usize::from(rest.is_some());
        if normalized_yaml_len > MAX_FRONTMATTER_BYTES {
            return Err(CodecError::FrontmatterTooLarge {
                size: normalized_yaml_len,
                limit: MAX_FRONTMATTER_BYTES,
            });
        }

        raw_offset += consumed;
    }

    let Some((yaml_end, body_start)) = fence_bounds else {
        return Err(CodecError::UnclosedFrontmatter);
    };

    let yaml_raw = &after_open[..yaml_end];
    let yaml_str = normalize_newlines(yaml_raw);
    if yaml_str.len() > MAX_FRONTMATTER_BYTES {
        return Err(CodecError::FrontmatterTooLarge {
            size: yaml_str.len(),
            limit: MAX_FRONTMATTER_BYTES,
        });
    }

    let raw_body = &after_open[body_start..];
    // Strip the single canonical blank separator line between `---\n` and body content if present.
    let stripped_body = raw_body
        .strip_prefix("\r\n")
        .or_else(|| raw_body.strip_prefix('\n'))
        .or_else(|| raw_body.strip_prefix('\r'))
        .unwrap_or(raw_body);
    let body = normalize_newlines(stripped_body).into_owned();

    if is_empty_yaml(&yaml_str) {
        return Ok(FrontmatterDocument {
            data: IndexMap::new(),
            body,
        });
    }

    let parsed: Value = serde_saphyr::from_str_with_options(&yaml_str, frontmatter_parse_options())?;
    let data = match parsed {
        Value::Object(map) => map.into_iter().collect(),
        _ => return Err(CodecError::NonMappingRoot),
    };

    Ok(FrontmatterDocument { data, body })
}

/// Serializes frontmatter fields and a Markdown body into canonical, deterministic Markdown.
///
/// Key emission order:
/// 1. [`SYSTEM_KEYS`] in canonical order for keys present in `map`,
/// 2. Keys listed in `blueprint_field_order` (deduplicated) for keys present in `map`,
/// 3. Remaining unknown keys in lexicographical order.
///
/// Line endings are normalized to `\n` (LF), and the output guarantees zero-diff round-trip
/// idempotency under `serialize -> parse -> serialize`.
pub fn serialize_frontmatter(
    map: &IndexMap<String, Value>,
    body: &str,
    blueprint_field_order: &[&str],
) -> Result<String, CodecError> {
    let mut ordered: IndexMap<&str, &Value> = IndexMap::with_capacity(map.len());

    // 1. Canonical system keys first.
    for &key in SYSTEM_KEYS {
        if let Some(val) = map.get(key) {
            ordered.insert(key, val);
        }
    }

    // 2. Blueprint-declared fields in declaration order (skipping already-placed keys).
    for &key in blueprint_field_order {
        if !ordered.contains_key(key)
            && let Some(val) = map.get(key)
        {
            ordered.insert(key, val);
        }
    }

    // 3. Remaining unknown keys sorted lexicographically.
    let mut unknown_keys: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|key| !ordered.contains_key(*key))
        .collect();
    unknown_keys.sort_unstable();
    for key in unknown_keys {
        if let Some(val) = map.get(key) {
            ordered.insert(key, val);
        }
    }

    let yaml = if ordered.is_empty() {
        String::new()
    } else {
        let mut rendered =
            serde_saphyr::to_string_with_options(&ordered, frontmatter_serializer_options())?;
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        rendered
    };

    let normalized_body = normalize_newlines(body);
    let trimmed_body = normalized_body
        .trim_start_matches('\n')
        .trim_end_matches('\n');

    let mut out = String::with_capacity(yaml.len() + trimmed_body.len() + 16);
    out.push_str("---\n");
    out.push_str(&yaml);
    out.push_str("---\n");
    if !trimmed_body.is_empty() {
        out.push('\n');
        out.push_str(trimmed_body);
        out.push('\n');
    }

    Ok(out)
}

fn normalize_newlines(input: &str) -> Cow<'_, str> {
    if input.contains('\r') {
        Cow::Owned(input.replace("\r\n", "\n").replace('\r', "\n"))
    } else {
        Cow::Borrowed(input)
    }
}

/// Splits `input` at the first line terminator (`\r\n`, `\n`, or `\r`).
///
/// Returns `(line_without_terminator, consumed_bytes, remaining_after_terminator)` where
/// `remaining_after_terminator` is `None` when no terminator was found.
fn split_next_raw_line(input: &str) -> Option<(&str, usize, Option<&str>)> {
    if input.is_empty() {
        return None;
    }
    let bytes = input.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            return Some((&input[..idx], idx + 1, Some(&input[idx + 1..])));
        }
        if b == b'\r' {
            if bytes.get(idx + 1) == Some(&b'\n') {
                return Some((&input[..idx], idx + 2, Some(&input[idx + 2..])));
            }
            return Some((&input[..idx], idx + 1, Some(&input[idx + 1..])));
        }
    }
    Some((input, input.len(), None))
}

fn is_fence_line(line: &str) -> bool {
    line.trim_end_matches([' ', '\t']) == "---"
}

fn is_empty_yaml(yaml: &str) -> bool {
    let yaml = yaml.strip_prefix('\u{FEFF}').unwrap_or(yaml);
    yaml.lines().all(|line| {
        let trimmed = line.trim_matches(|c: char| c.is_whitespace() || c == '\u{FEFF}');
        trimmed.is_empty() || trimmed.starts_with('#')
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_plain_markdown_without_frontmatter() {
        let raw = "# Hello World\r\n\r\nJust markdown.\r\n";
        let doc = parse_frontmatter(raw).unwrap();
        assert!(doc.data.is_empty());
        assert_eq!(doc.body, "# Hello World\n\nJust markdown.\n");
    }

    #[test]
    fn parses_empty_frontmatter_and_eof_closing_fence() {
        let doc1 = parse_frontmatter("---\n---").unwrap();
        assert!(doc1.data.is_empty());
        assert_eq!(doc1.body, "");

        let doc2 = parse_frontmatter("---\n---\n\nBody\n").unwrap();
        assert!(doc2.data.is_empty());
        assert_eq!(doc2.body, "Body\n");

        let doc3 = parse_frontmatter("---\ntitle: EOF Fence\n---").unwrap();
        assert_eq!(doc3.data.get("title"), Some(&json!("EOF Fence")));
        assert_eq!(doc3.body, "");
    }

    #[test]
    fn rejects_unclosed_frontmatter() {
        assert!(matches!(
            parse_frontmatter("---\ntitle: Missing Close\n"),
            Err(CodecError::UnclosedFrontmatter)
        ));
        assert!(matches!(
            parse_frontmatter("---"),
            Err(CodecError::UnclosedFrontmatter)
        ));
    }

    #[test]
    fn enforces_raw_byte_budget_before_parsing() {
        let oversized = format!("---\nblob: {}\n---\n", "a".repeat(MAX_FRONTMATTER_BYTES + 1));
        assert!(matches!(
            parse_frontmatter(&oversized),
            Err(CodecError::FrontmatterTooLarge { .. })
        ));
    }

    #[test]
    fn rejects_non_mapping_root() {
        assert!(matches!(
            parse_frontmatter("---\n- one\n- two\n---\n"),
            Err(CodecError::NonMappingRoot)
        ));
        assert!(matches!(
            parse_frontmatter("---\njust a scalar\n---\n"),
            Err(CodecError::NonMappingRoot)
        ));
    }

    #[test]
    fn rejects_yaml_anchors_and_billion_laughs_bombs() {
        // Simple anchor & alias.
        let simple_anchor = "---\nbase: &a hello\ncopy: *a\n---\n";
        assert!(matches!(
            parse_frontmatter(simple_anchor),
            Err(CodecError::YamlParse(_))
        ));

        // Exponential nested billion-laughs alias bomb.
        let bomb = "\
---
a: &a [\"lol\", \"lol\", \"lol\", \"lol\", \"lol\"]
b: &b [*a, *a, *a, *a, *a]
c: &c [*b, *b, *b, *b, *b]
d: &d [*c, *c, *c, *c, *c]
e: &e [*d, *d, *d, *d, *d]
f: &f [*e, *e, *e, *e, *e]
g: [*f, *f, *f, *f, *f]
---
";
        assert!(matches!(
            parse_frontmatter(bomb),
            Err(CodecError::YamlParse(_))
        ));
    }

    #[test]
    fn rejects_duplicate_keys() {
        let dup = "---\ntitle: First\ntitle: Second\n---\n";
        assert!(matches!(
            parse_frontmatter(dup),
            Err(CodecError::YamlParse(_))
        ));
    }

    #[test]
    fn rejects_nesting_deeper_than_32() {
        let mut yaml = String::from("---\n");
        for depth in 0..35 {
            yaml.push_str(&"  ".repeat(depth));
            yaml.push_str(&format!("k{depth}:\n"));
        }
        yaml.push_str(&"  ".repeat(35));
        yaml.push_str("leaf: 1\n---\n");

        assert!(matches!(
            parse_frontmatter(&yaml),
            Err(CodecError::YamlParse(_))
        ));
    }

    #[test]
    fn preserves_yaml11_boolean_traps_and_iso_dates_as_strings() {
        let raw = "\
---
country: NO
title: on
flag: yes
state: off
published_at: 2026-12-01
updated_at: 2026-12-01T14:30:00Z
postal_code: 02138
sku: 1_000
actual_bool: true
---
";
        let doc = parse_frontmatter(raw).unwrap();
        assert_eq!(doc.data.get("country"), Some(&json!("NO")));
        assert_eq!(doc.data.get("title"), Some(&json!("on")));
        assert_eq!(doc.data.get("flag"), Some(&json!("yes")));
        assert_eq!(doc.data.get("state"), Some(&json!("off")));
        assert_eq!(doc.data.get("published_at"), Some(&json!("2026-12-01")));
        assert_eq!(
            doc.data.get("updated_at"),
            Some(&json!("2026-12-01T14:30:00Z"))
        );
        assert_eq!(doc.data.get("postal_code"), Some(&json!("02138")));
        assert_eq!(doc.data.get("sku"), Some(&json!("1_000")));
        assert_eq!(doc.data.get("actual_bool"), Some(&json!(true)));
    }

    #[test]
    fn enforces_deterministic_key_ordering() {
        let mut data = IndexMap::new();
        data.insert("zebra".into(), json!("z"));
        data.insert("author".into(), json!("Jane"));
        data.insert("alpha".into(), json!("a"));
        data.insert("published_at".into(), json!("2026-12-01"));
        data.insert("summary".into(), json!("Short intro"));
        data.insert("title".into(), json!("Hello"));
        data.insert("id".into(), json!("01J00000000000000000000000"));
        data.insert("slug".into(), json!("hello"));
        data.insert("blueprint".into(), json!("article"));
        data.insert("status".into(), json!("published"));

        // Include duplicate & system key in blueprint order to verify deduplication.
        let blueprint_order = &["title", "summary", "author", "summary"];
        let serialized = serialize_frontmatter(&data, "Body\n", blueprint_order).unwrap();
        let reparsed = parse_frontmatter(&serialized).unwrap();

        let keys: Vec<&str> = reparsed.data.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            vec![
                "id",
                "blueprint",
                "title",
                "slug",
                "status",
                "published_at",
                "summary",
                "author",
                "alpha",
                "zebra",
            ]
        );
    }

    #[test]
    fn normalizes_crlf_to_lf() {
        let raw = "---\r\ntitle: Hello\r\nslug: hello\r\n---\r\n\r\nLine 1\r\nLine 2\r\n";
        let doc = parse_frontmatter(raw).unwrap();
        assert_eq!(doc.body, "Line 1\nLine 2\n");

        let serialized = serialize_frontmatter(&doc.data, "Line 1\r\nLine 2\r\n", &[]).unwrap();
        assert!(!serialized.contains('\r'));
        assert!(serialized.ends_with("Line 1\nLine 2\n"));
    }

    #[test]
    fn round_trip_is_byte_for_byte_idempotent() {
        let mut data = IndexMap::new();
        data.insert("id".into(), json!("01J9Z123456789ABCDEFGHJKMN"));
        data.insert("blueprint".into(), json!("article"));
        data.insert("title".into(), json!("on"));
        data.insert("slug".into(), json!("round-trip-test"));
        data.insert("status".into(), json!("published"));
        data.insert("published_at".into(), json!("2026-12-01"));
        data.insert("country".into(), json!("NO"));
        data.insert(
            "excerpt".into(),
            json!("First line of excerpt.\nSecond line of excerpt.\n\nThird paragraph."),
        );
        data.insert("tags".into(), json!(["rust", "cms", "yaml-1.2"]));
        data.insert(
            "seo".into(),
            json!({
                "meta_title": "Round Trip Test",
                "canonical_url": "https://example.com/articles/a-very-long-url-that-exceeds-eighty-characters-and-must-not-be-folded-by-yaml",
                "noindex": false
            }),
        );
        data.insert("custom_extra".into(), json!(42));

        let body = "# Heading\n\nFirst paragraph with **bold** text.\n\n- item 1\n- item 2\n";
        let blueprint_order = &["country", "excerpt", "tags", "seo"];

        let first = serialize_frontmatter(&data, body, blueprint_order).unwrap();
        let parsed = parse_frontmatter(&first).unwrap();
        let second = serialize_frontmatter(&parsed.data, &parsed.body, blueprint_order).unwrap();

        assert_eq!(first, second, "serialize -> parse -> serialize must be zero-diff");
        assert_eq!(parsed.data, data);
        assert_eq!(parsed.body, body);
        // Verify single-line long URL was not folded across lines.
        assert!(first.contains("https://example.com/articles/a-very-long-url-that-exceeds-eighty-characters-and-must-not-be-folded-by-yaml"));
    }

    #[test]
    fn strips_utf8_bom_and_round_trips_cleanly() {
        let raw = "\u{FEFF}---\r\ntitle: BOM Title\r\nslug: bom-title\r\n---\r\n\r\nHello BOM.\r\n";
        let doc = parse_frontmatter(raw).unwrap();
        assert_eq!(doc.data.get("title"), Some(&json!("BOM Title")));
        assert_eq!(doc.data.get("slug"), Some(&json!("bom-title")));
        assert_eq!(doc.body, "Hello BOM.\n");

        let serialized = serialize_frontmatter(&doc.data, &doc.body, &[]).unwrap();
        assert!(!serialized.starts_with('\u{FEFF}'));
        let reparsed = parse_frontmatter(&serialized).unwrap();
        assert_eq!(reparsed, doc);

        // Empty YAML containing only a BOM and comments should also parse cleanly.
        let empty_bom = "\u{FEFF}---\n\u{FEFF}# comment only\n---\n\nBody\n";
        let empty_doc = parse_frontmatter(empty_bom).unwrap();
        assert!(empty_doc.data.is_empty());
        assert_eq!(empty_doc.body, "Body\n");
    }

    #[test]
    fn fast_fails_on_oversized_unclosed_frontmatter() {
        // Multi-line unclosed frontmatter exceeding MAX_FRONTMATTER_BYTES.
        let line = "key: value_padding_0123456789abcdef\n";
        let repeats = (MAX_FRONTMATTER_BYTES / line.len()) + 100;
        let mut multiline_unclosed = String::with_capacity(4 + repeats * line.len());
        multiline_unclosed.push_str("---\n");
        for _ in 0..repeats {
            multiline_unclosed.push_str(line);
        }
        assert!(matches!(
            parse_frontmatter(&multiline_unclosed),
            Err(CodecError::FrontmatterTooLarge {
                limit: MAX_FRONTMATTER_BYTES,
                ..
            })
        ));

        // Single huge line with no closing fence or trailing newline.
        let single_line_unclosed = format!("---\nblob: {}", "x".repeat(MAX_FRONTMATTER_BYTES + 1024));
        assert!(matches!(
            parse_frontmatter(&single_line_unclosed),
            Err(CodecError::FrontmatterTooLarge {
                limit: MAX_FRONTMATTER_BYTES,
                ..
            })
        ));
    }

    #[test]
    fn normalize_newlines_borrows_lf_only_input_without_allocating() {
        let lf_only = "line one\nline two\n";
        assert!(matches!(normalize_newlines(lf_only), Cow::Borrowed(_)));

        let crlf = "line one\r\nline two\r\n";
        assert!(matches!(normalize_newlines(crlf), Cow::Owned(_)));
    }
}
