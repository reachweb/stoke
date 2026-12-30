//! Structured field-path validation diagnostics and path/summary formatting helpers.
//!
//! Aligns with `R1.1` §3 (Astro Content Layer ergonomics) and `Fixture F` so CLI output,
//! Control Panel forms, and MCP `BLUEPRINT_VALIDATION_FAILED` payloads share one canonical shape.

use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};

use crate::schema::field_value::{CoercionError, FieldValue};

/// Maximum Unicode scalar characters preserved in [`ValidationDiagnostic::actual`].
pub const MAX_ACTUAL_SUMMARY_CHARS: usize = 120;

/// Severity level for a [`ValidationDiagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    /// Blocking failure that prevents publishing or fails strict validation.
    Error,
    /// Non-blocking informational warning (e.g. `hidden_field_has_value` in strict mode).
    Warning,
}

/// High-level subsystem category for a [`ValidationDiagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCategory {
    /// Blueprint, fieldset, or block schema parse / resolution / depth error.
    Schema,
    /// Field type, required, bounds, regex, url, email, enum, or unknown field/block error.
    Validation,
    /// Broken entry, term, or asset reference, or `UniqueInCollection` conflict.
    Reference,
    /// Multi-site `origin_id` lineage cycle, dangling origin, or non-localizable override.
    Lineage,
    /// MiniJinja template compile or missing partial error.
    Template,
    /// Broken internal link or missing image alt text.
    Link,
}

/// Structured, self-healing validation diagnostic emitted by the Stoke runtime validator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationDiagnostic {
    /// Error or warning severity.
    pub severity: DiagnosticSeverity,
    /// Diagnostic subsystem category.
    pub category: DiagnosticCategory,
    /// Workspace-relative POSIX path (e.g., `"content/collections/articles/2026-12-01.hello-stoke.md"`).
    pub file: String,
    /// Canonical dot/bracket path (e.g., `Some("data.blocks[1].cta_url")`); `None` for file-level errors.
    pub field_path: Option<String>,
    /// Machine-readable rule identifier (e.g., `"url"`, `"required"`, `"type"`, `"enum"`, `"reference_not_found"`).
    pub rule: String,
    /// Concise description of what was expected.
    pub expected: String,
    /// Sanitized summary of the actual value (truncated to `<= 120` chars).
    pub actual: String,
    /// Complete human-readable diagnostic message.
    pub message: String,
    /// Direct, actionable repair instruction for editors and AI agents.
    pub fix_hint: String,
}

impl ValidationDiagnostic {
    /// Converts a Tier-2 [`CoercionError`] into a [`ValidationDiagnostic`] with
    /// [`DiagnosticSeverity::Error`], [`DiagnosticCategory::Validation`], and `Some(err.field_path)`.
    #[must_use]
    pub fn from_coercion_error(file: impl Into<String>, err: &CoercionError) -> Self {
        Self {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file: file.into(),
            field_path: Some(err.field_path.clone()),
            rule: err.rule.clone(),
            expected: err.expected.clone(),
            actual: truncate_actual(&err.actual),
            message: err.message.clone(),
            fix_hint: err.fix_hint.clone(),
        }
    }
}

/// Truncates `raw` safely at a UTF-8 scalar boundary to at most [`MAX_ACTUAL_SUMMARY_CHARS`]
/// characters, appending `"..."` when truncated.
#[must_use]
pub fn truncate_actual(raw: &str) -> String {
    let char_count = raw.chars().count();
    if char_count <= MAX_ACTUAL_SUMMARY_CHARS {
        return raw.to_owned();
    }
    let mut out: String = raw.chars().take(MAX_ACTUAL_SUMMARY_CHARS - 3).collect();
    out.push_str("...");
    out
}

/// Produces a sanitized, `<= 120`-character summary of a [`FieldValue`] suitable for
/// [`ValidationDiagnostic::actual`].
#[must_use]
pub fn summarize_field_value(value: &FieldValue) -> String {
    match value {
        FieldValue::Null => "null".to_owned(),
        FieldValue::Bool(b) => b.to_string(),
        FieldValue::Integer(n) => n.to_string(),
        FieldValue::Float(f) => f.to_string(),
        FieldValue::Date(d) => d.format("%Y-%m-%d").to_string(),
        FieldValue::DateTime(dt) => dt.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        FieldValue::String(s) => truncate_actual(s),
        FieldValue::Aesop(nodes) => format!("[{} nodes]", nodes.len()),
        FieldValue::Replicator(blocks) => format!("[{} blocks]", blocks.len()),
        FieldValue::List(items) => format!("[{} items]", items.len()),
        FieldValue::Map(map) => format!("{{{} keys}}", map.len()),
    }
}

/// Joins a property `key` onto `prefix` using canonical Stoke field-path grammar (`R1.1` §3.2).
///
/// Keys that are empty or contain `.`, `[`, `]`, or whitespace are bracket-escaped as
/// `prefix["escaped"]`.
#[must_use]
pub fn join_field_path(prefix: &str, key: &str) -> String {
    let needs_escape = key.is_empty()
        || key
            .chars()
            .any(|c| c == '.' || c == '[' || c == ']' || c.is_whitespace());

    if needs_escape {
        let escaped = key.replace('\\', "\\\\").replace('"', "\\\"");
        if prefix.is_empty() {
            format!("[\"{escaped}\"]")
        } else {
            format!("{prefix}[\"{escaped}\"]")
        }
    } else if prefix.is_empty() {
        key.to_owned()
    } else {
        format!("{prefix}.{key}")
    }
}

/// Joins a 0-based array/block `index` directly onto `prefix` with no preceding dot
/// (e.g. `join_index_path("data.blocks", 1)` -> `"data.blocks[1]"`).
#[must_use]
pub fn join_index_path(prefix: &str, index: usize) -> String {
    format!("{prefix}[{index}]")
}

// ============================================================================
// Internal template builders matching R1.1 §3.3 & Fixture F verbatim
// ============================================================================

pub(crate) fn schema_error(
    file: &str,
    field_path: Option<String>,
    actual: &str,
    message: String,
    fix_hint: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Schema,
        file: file.to_owned(),
        field_path,
        rule: "schema".to_owned(),
        expected: "Valid resolved blueprint schema".to_owned(),
        actual: truncate_actual(actual),
        message,
        fix_hint,
    }
}

pub(crate) fn required_error(
    file: &str,
    field_path: &str,
    handle: &str,
    expected_type: &str,
    actual: &str,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "required".to_owned(),
        expected: format!("Non-empty {expected_type} value"),
        actual: truncate_actual(actual),
        message: format!(
            "Field '{field_path}' failed rule 'required': expected non-empty {expected_type} value, got '{}'.",
            truncate_actual(actual)
        ),
        fix_hint: format!(
            "Provide a value for '{handle}' (or omit only if its show_when condition is false)."
        ),
    }
}

pub(crate) fn type_error(
    file: &str,
    field_path: &str,
    expected_type: &str,
    actual_type: &str,
    actual_summary: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "type".to_owned(),
        expected: expected_type.to_owned(),
        actual: truncate_actual(&actual_summary),
        message: format!(
            "Field '{field_path}' failed rule 'type': expected {expected_type}, got {actual_type}."
        ),
        fix_hint: format!("Change '{field_path}' from {actual_type} to {expected_type}."),
    }
}

pub(crate) fn url_error(file: &str, field_path: &str, actual_raw: &str) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "url".to_owned(),
        expected: "Absolute https:// URL or site-relative /path".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'url': expected absolute https:// URL or site-relative /path, got '{actual}'."
        ),
        fix_hint:
            "Prefix with 'https://' for an external URL or start with '/' (not '//') for an internal route."
                .to_owned(),
    }
}

pub(crate) fn email_error(file: &str, field_path: &str, actual_raw: &str) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "email".to_owned(),
        expected: "Valid email address (e.g. name@example.com)".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'email': expected valid email address, got '{actual}'."
        ),
        fix_hint: "Provide a valid email address with '@' and a domain name.".to_owned(),
    }
}

pub(crate) fn enum_error(
    file: &str,
    field_path: &str,
    allowed: &[String],
    actual_raw: &str,
) -> ValidationDiagnostic {
    let allowed_csv = allowed.join(", ");
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "enum".to_owned(),
        expected: format!("One of: [{allowed_csv}]"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'enum': expected one of [{allowed_csv}], got '{actual}'."
        ),
        fix_hint: format!(
            "Replace '{actual}' with one of the allowed options: [{allowed_csv}]."
        ),
    }
}

pub(crate) fn min_length_error(
    file: &str,
    field_path: &str,
    min: usize,
    actual_len: usize,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "min_length".to_owned(),
        expected: format!("String with at least {min} characters"),
        actual,
        message: format!(
            "Field '{field_path}' failed rule 'min_length': expected at least {min} characters, got {actual_len}."
        ),
        fix_hint: format!(
            "Adjust text length to be at least {min} characters (currently {actual_len})."
        ),
    }
}

pub(crate) fn max_length_error(
    file: &str,
    field_path: &str,
    max: usize,
    actual_len: usize,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "max_length".to_owned(),
        expected: format!("String with at most {max} characters"),
        actual,
        message: format!(
            "Field '{field_path}' failed rule 'max_length': expected at most {max} characters, got {actual_len}."
        ),
        fix_hint: format!(
            "Adjust text length to be at most {max} characters (currently {actual_len})."
        ),
    }
}

pub(crate) fn min_value_error(
    file: &str,
    field_path: &str,
    min: f64,
    actual_summary: String,
) -> ValidationDiagnostic {
    let actual = truncate_actual(&actual_summary);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "min".to_owned(),
        expected: format!("Number >= {min}"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'min': expected number >= {min}, got {actual}."
        ),
        fix_hint: "Provide a numeric value within the allowed range.".to_owned(),
    }
}

pub(crate) fn max_value_error(
    file: &str,
    field_path: &str,
    max: f64,
    actual_summary: String,
) -> ValidationDiagnostic {
    let actual = truncate_actual(&actual_summary);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "max".to_owned(),
        expected: format!("Number <= {max}"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'max': expected number <= {max}, got {actual}."
        ),
        fix_hint: "Provide a numeric value within the allowed range.".to_owned(),
    }
}

pub(crate) fn multiple_of_error(
    file: &str,
    field_path: &str,
    step: f64,
    actual_summary: String,
) -> ValidationDiagnostic {
    let actual = truncate_actual(&actual_summary);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "multiple_of".to_owned(),
        expected: format!("Number that is a multiple of {step}"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'multiple_of': expected number that is a multiple of {step}, got {actual}."
        ),
        fix_hint: format!("Provide a number that is an exact multiple of {step}."),
    }
}

pub(crate) fn unique_items_error(
    file: &str,
    field_path: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "unique_items".to_owned(),
        expected: "Unique array items (no duplicates)".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'unique_items': duplicate item '{actual}'."
        ),
        fix_hint: format!("Remove duplicate item '{actual}'."),
    }
}

pub(crate) fn min_items_error(
    file: &str,
    field_path: &str,
    min: usize,
    max_bound: Option<usize>,
    actual_len: usize,
    actual_summary: String,
) -> ValidationDiagnostic {
    let fix_hint = match max_bound {
        Some(max) => format!("Add or remove items so the list has between {min} and {max} entries."),
        None => format!("Add or remove items so the list has between {min} and unbounded entries."),
    };
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "min_items".to_owned(),
        expected: format!("Array with at least {min} items"),
        actual: truncate_actual(&actual_summary),
        message: format!(
            "Field '{field_path}' failed rule 'min_items': expected at least {min} items, got {actual_len}."
        ),
        fix_hint,
    }
}

pub(crate) fn max_items_error(
    file: &str,
    field_path: &str,
    min_bound: Option<usize>,
    max: usize,
    actual_len: usize,
    actual_summary: String,
) -> ValidationDiagnostic {
    let min_str = min_bound.unwrap_or(0);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "max_items".to_owned(),
        expected: format!("Array with at most {max} items"),
        actual: truncate_actual(&actual_summary),
        message: format!(
            "Field '{field_path}' failed rule 'max_items': expected at most {max} items, got {actual_len}."
        ),
        fix_hint: format!(
            "Add or remove items so the list has between {min_str} and {max} entries."
        ),
    }
}

pub(crate) fn regex_error(
    file: &str,
    field_path: &str,
    pattern: &str,
    custom_message: Option<&str>,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    let fix_hint = match custom_message {
        Some(msg) => msg.to_owned(),
        None => format!("Update the value to match pattern /{pattern}/."),
    };
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "regex".to_owned(),
        expected: format!("String matching /{pattern}/"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'regex': expected string matching /{pattern}/, got '{actual}'."
        ),
        fix_hint,
    }
}

pub(crate) fn slug_format_error(
    file: &str,
    field_path: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "slug_format".to_owned(),
        expected: "URL-safe slug matching ^[a-z0-9]+(?:-[a-z0-9]+)*$".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'slug_format': expected URL-safe slug matching ^[a-z0-9]+(?:-[a-z0-9]+)*$, got '{actual}'."
        ),
        fix_hint: "Use lowercase letters, digits, and single hyphens (e.g. 'hello-stoke')."
            .to_owned(),
    }
}

pub(crate) fn date_format_error(
    file: &str,
    field_path: &str,
    time_enabled: bool,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    let (expected, fix_hint) = if time_enabled {
        (
            "RFC 3339 date-time",
            "Format as 'YYYY-MM-DDTHH:MM:SSZ' (RFC 3339).",
        )
    } else {
        (
            "ISO date YYYY-MM-DD",
            "Format as 'YYYY-MM-DD' (e.g. '2026-12-01').",
        )
    };
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "date_format".to_owned(),
        expected: expected.to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'date_format': expected {expected}, got '{actual}'."
        ),
        fix_hint: fix_hint.to_owned(),
    }
}

pub(crate) fn color_format_error(
    file: &str,
    field_path: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "color_format".to_owned(),
        expected: "Hex color #RGB, #RRGGBB, or #RRGGBBAA".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'color_format': expected hex color #RGB, #RRGGBB, or #RRGGBBAA, got '{actual}'."
        ),
        fix_hint: "Use a hex color starting with '#', e.g. '#C84E1D'.".to_owned(),
    }
}

pub(crate) fn accepted_error(
    file: &str,
    field_path: &str,
    actual_summary: String,
) -> ValidationDiagnostic {
    let actual = truncate_actual(&actual_summary);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "accepted".to_owned(),
        expected: "Boolean true (explicit consent/acceptance)".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'accepted': must be accepted (true), got '{actual}'."
        ),
        fix_hint: format!("Set '{field_path}' to true to confirm acceptance."),
    }
}

pub(crate) fn phone_error(
    file: &str,
    field_path: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "phone".to_owned(),
        expected: "Valid phone number (7-15 digits, optional leading '+')".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'phone': expected a valid phone number, got '{actual}'."
        ),
        fix_hint: "Provide a phone number with 7-15 digits, e.g. '+1-555-010-9999'.".to_owned(),
    }
}

pub(crate) fn time_format_error(
    file: &str,
    field_path: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "time_format".to_owned(),
        expected: "24-hour wall-clock time HH:MM or HH:MM:SS".to_owned(),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'time_format': expected HH:MM or HH:MM:SS, got '{actual}'."
        ),
        fix_hint: "Provide a valid 24-hour time such as '09:30' or '14:15:00'.".to_owned(),
    }
}

pub(crate) fn time_range_error(
    file: &str,
    field_path: &str,
    bound_kind: &str,
    bound: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: bound_kind.to_owned(),
        expected: format!("Time {bound_kind} {bound}"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule '{bound_kind}': expected time {bound_kind} '{bound}', got '{actual}'."
        ),
        fix_hint: format!("Choose a time {bound_kind} '{bound}'."),
    }
}

pub(crate) fn unknown_block_type_error(
    file: &str,
    field_path: &str,
    allowed_blocks: &[String],
    actual_raw: &str,
) -> ValidationDiagnostic {
    let allowed_csv = allowed_blocks.join(", ");
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "unknown_block_type".to_owned(),
        expected: format!("One of allowed blocks: [{allowed_csv}]"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'unknown_block_type': expected one of [{allowed_csv}], got '{actual}'."
        ),
        fix_hint: format!(
            "Set 'type' to an allowed block handle ([{allowed_csv}]) or register a new block in blocks/."
        ),
    }
}

pub(crate) fn unknown_field_error(
    file: &str,
    field_path: &str,
    key: &str,
    scope: &str,
    actual_summary: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "unknown_field".to_owned(),
        expected: format!("Only fields declared in '{scope}'"),
        actual: truncate_actual(&actual_summary),
        message: format!(
            "Field '{field_path}' failed rule 'unknown_field': key '{key}' is not declared in '{scope}'."
        ),
        fix_hint: format!("Remove unknown key '{key}' or add it to the blueprint/block schema."),
    }
}

pub(crate) fn reserved_key_error(
    file: &str,
    field_path: &str,
    key: &str,
    actual_summary: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "reserved_key".to_owned(),
        expected: "Field handle other than reserved block envelope keys [id, type, enabled]"
            .to_owned(),
        actual: truncate_actual(&actual_summary),
        message: format!(
            "Field '{field_path}' failed rule 'reserved_key': '{key}' is reserved for the block envelope."
        ),
        fix_hint: format!(
            "Remove '{key}' from block values or rename the block field in blocks/."
        ),
    }
}

pub(crate) fn reference_not_found_error(
    file: &str,
    field_path: &str,
    kind: &str,
    targets_csv: &str,
    actual_raw: &str,
) -> ValidationDiagnostic {
    let actual = truncate_actual(actual_raw);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Reference,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "reference_not_found".to_owned(),
        expected: format!("Existing {kind} in [{targets_csv}]"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'reference_not_found': {kind} '{actual}' was not found in [{targets_csv}]."
        ),
        fix_hint: format!(
            "Use a valid ID/slug from [{targets_csv}] (call query_entries or list_assets to discover valid values)."
        ),
    }
}

pub(crate) fn allowed_mime_types_error(
    file: &str,
    field_path: &str,
    allowed_mimes: &[String],
    actual_mime: &str,
) -> ValidationDiagnostic {
    let mimes_csv = allowed_mimes.join(", ");
    let actual = truncate_actual(actual_mime);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "allowed_mime_types".to_owned(),
        expected: format!("Asset with MIME in [{mimes_csv}]"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'allowed_mime_types': asset MIME '{actual}' does not match [{mimes_csv}]."
        ),
        fix_hint: format!(
            "Select an asset whose MIME type matches [{mimes_csv}] (found '{actual}')."
        ),
    }
}

pub(crate) fn unique_in_collection_error(
    file: &str,
    field_path: &str,
    handle: &str,
    collection: &str,
    conflicting_id: &str,
    actual_summary: String,
) -> ValidationDiagnostic {
    let actual = truncate_actual(&actual_summary);
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Reference,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "unique_in_collection".to_owned(),
        expected: format!("Unique '{handle}' in collection '{collection}'"),
        actual: actual.clone(),
        message: format!(
            "Field '{field_path}' failed rule 'unique_in_collection': value '{actual}' is already used by entry '{conflicting_id}'."
        ),
        fix_hint: format!(
            "Choose a different value; '{actual}' is already used by entry '{conflicting_id}'."
        ),
    }
}

pub(crate) fn hidden_field_has_value_warning(
    file: &str,
    field_path: &str,
    actual_summary: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Warning,
        category: DiagnosticCategory::Validation,
        file: file.to_owned(),
        field_path: Some(field_path.to_owned()),
        rule: "hidden_field_has_value".to_owned(),
        expected: "Omitted or null value while field is hidden".to_owned(),
        actual: truncate_actual(&actual_summary),
        message: format!(
            "Field '{field_path}' has a value while its visibility condition is false."
        ),
        fix_hint: format!(
            "Clear or omit '{field_path}' because its visibility condition evaluates to false."
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{NaiveDate, TimeZone, Utc};
    use indexmap::IndexMap;
    use serde_json::json;

    #[test]
    fn truncate_actual_respects_utf8_boundaries_and_max_chars() {
        let short = "hello";
        assert_eq!(truncate_actual(short), "hello");

        let exact = "a".repeat(MAX_ACTUAL_SUMMARY_CHARS);
        assert_eq!(truncate_actual(&exact).chars().count(), MAX_ACTUAL_SUMMARY_CHARS);
        assert_eq!(truncate_actual(&exact), exact);

        // Multi-byte UTF-8 emojis (4 bytes each, 1 Unicode scalar each).
        let emojis = "🦀".repeat(150);
        let truncated = truncate_actual(&emojis);
        assert_eq!(truncated.chars().count(), MAX_ACTUAL_SUMMARY_CHARS);
        assert!(truncated.ends_with("..."));
        assert_eq!(truncated, format!("{}...", "🦀".repeat(117)));
    }

    #[test]
    fn summarize_field_value_handles_all_variants() {
        assert_eq!(summarize_field_value(&FieldValue::Null), "null");
        assert_eq!(summarize_field_value(&FieldValue::Bool(true)), "true");
        assert_eq!(summarize_field_value(&FieldValue::Integer(42)), "42");
        assert_eq!(summarize_field_value(&FieldValue::Float(3.5)), "3.5");
        assert_eq!(
            summarize_field_value(&FieldValue::Date(
                NaiveDate::from_ymd_opt(2026, 12, 1).unwrap()
            )),
            "2026-12-01"
        );
        assert_eq!(
            summarize_field_value(&FieldValue::DateTime(
                Utc.with_ymd_and_hms(2026, 12, 1, 14, 30, 0).unwrap()
            )),
            "2026-12-01T14:30:00Z"
        );
        assert_eq!(
            summarize_field_value(&FieldValue::String("x".repeat(200))).chars().count(),
            MAX_ACTUAL_SUMMARY_CHARS
        );
        assert_eq!(
            summarize_field_value(&FieldValue::List(vec![
                FieldValue::Integer(1),
                FieldValue::Integer(2),
                FieldValue::Integer(3),
            ])),
            "[3 items]"
        );

        let mut map = IndexMap::new();
        map.insert("a".into(), FieldValue::Null);
        map.insert("b".into(), FieldValue::Bool(false));
        assert_eq!(summarize_field_value(&FieldValue::Map(map)), "{2 keys}");
        assert_eq!(summarize_field_value(&FieldValue::Aesop(vec![])), "[0 nodes]");
        assert_eq!(
            summarize_field_value(&FieldValue::Replicator(vec![])),
            "[0 blocks]"
        );
    }

    #[test]
    fn join_paths_match_canonical_grammar() {
        assert_eq!(join_field_path("", "title"), "title");
        assert_eq!(join_field_path("data", "title"), "data.title");
        assert_eq!(
            join_field_path("data.seo", "canonical_url"),
            "data.seo.canonical_url"
        );
        assert_eq!(join_index_path("data.blocks", 1), "data.blocks[1]");
        assert_eq!(
            join_field_path(&join_index_path("data.blocks", 1), "cta_url"),
            "data.blocks[1].cta_url"
        );
        assert_eq!(join_field_path("data", "bad.key"), "data[\"bad.key\"]");
        assert_eq!(join_field_path("data", "has space"), "data[\"has space\"]");
        assert_eq!(join_field_path("data", ""), "data[\"\"]");
        assert_eq!(join_field_path("", "bad[0]"), "[\"bad[0]\"]");
    }

    #[test]
    fn from_coercion_error_maps_fields_and_truncates_actual() {
        let coercion = CoercionError {
            field_path: "data.publish_date".to_owned(),
            rule: "date_format".to_owned(),
            expected: "ISO date YYYY-MM-DD".to_owned(),
            actual: "x".repeat(200),
            message: "Field 'data.publish_date' failed rule 'date_format'.".to_owned(),
            fix_hint: "Format as 'YYYY-MM-DD'.".to_owned(),
        };
        let diag = ValidationDiagnostic::from_coercion_error(
            "content/collections/articles/hello.md",
            &coercion,
        );
        assert_eq!(diag.severity, DiagnosticSeverity::Error);
        assert_eq!(diag.category, DiagnosticCategory::Validation);
        assert_eq!(diag.file, "content/collections/articles/hello.md");
        assert_eq!(diag.field_path.as_deref(), Some("data.publish_date"));
        assert_eq!(diag.rule, "date_format");
        assert_eq!(diag.actual.chars().count(), MAX_ACTUAL_SUMMARY_CHARS);
    }

    #[test]
    fn fixture_f_url_diagnostic_matches_r1_1_json_verbatim() {
        let diag = url_error(
            "content/collections/articles/2026-12-01.hello-stoke.md",
            "data.blocks[1].cta_url",
            "not-a-url",
        );
        let serialized = serde_json::to_value(&diag).unwrap();
        let expected = json!({
            "severity": "error",
            "category": "validation",
            "file": "content/collections/articles/2026-12-01.hello-stoke.md",
            "field_path": "data.blocks[1].cta_url",
            "rule": "url",
            "expected": "Absolute https:// URL or site-relative /path",
            "actual": "not-a-url",
            "message": "Field 'data.blocks[1].cta_url' failed rule 'url': expected absolute https:// URL or site-relative /path, got 'not-a-url'.",
            "fix_hint": "Prefix with 'https://' for an external URL or start with '/' (not '//') for an internal route."
        });
        assert_eq!(serialized, expected);
    }
}
