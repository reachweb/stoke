//! Transactional Form Submissions repository, atomic cap enforcement, spam rescue,
//! retention auto-pruning, analytics, and formula-safe CSV/JSON export (`T11.2`, `R11.1 §5`).

mod analytics;
mod export;
mod prune;
mod repository;

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike as _, Duration, TimeZone as _, Utc};
use hmac::{Hmac, KeyInit as _, Mac as _};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use sha2::Sha256;
use stoke_core::models::{FormCapMode, FormConfig, IpStorageMode};
use stoke_core::schema::FieldValue;
use thiserror::Error;

use crate::compat::workflow::jiff_to_chrono;
use crate::models::{FormDelivery, FormSubmission, FormSubmissionFile, FormSubmissionNote};
use crate::services::form_uploads::FormUploadError;

type HmacSha256 = Hmac<Sha256>;

/// Valid lifecycle status values for a stored [`FormSubmission`].
pub const VALID_SUBMISSION_STATUSES: [&str; 5] = ["unread", "read", "replied", "archived", "spam"];

/// Structured reason explaining why a submission was flagged by the 5-layer anti-spam pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpamReason {
    /// Hidden honeypot field was populated.
    Honeypot,
    /// Submission arrived faster than `spam.min_fill_seconds`.
    TooFast { elapsed_ms: u64, min_seconds: u32 },
    /// Field content matched a configured blocked keyword.
    BlockedKeyword { keyword: String },
    /// Submitted email address matched a blocked address or domain wildcard.
    BlockedEmail,
    /// Client IP matched a blocked IP address or CIDR range.
    BlockedIp,
    /// Server-side CAPTCHA verification failed (when `quarantine_on_failure: true`).
    CaptchaFailed { provider: String, detail: String },
}

impl SpamReason {
    /// Short human-readable pill label shown in the CP Spam tab (`F10`).
    #[must_use]
    pub fn pill_label(&self) -> String {
        match self {
            Self::Honeypot => "Honeypot".to_owned(),
            Self::TooFast { elapsed_ms, .. } => {
                let secs = (*elapsed_ms as f64) / 1000.0;
                format!("Too fast · {secs:.1}s")
            }
            Self::BlockedKeyword { .. } => "Blocked keyword".to_owned(),
            Self::BlockedEmail => "Blocked email".to_owned(),
            Self::BlockedIp => "Blocked IP".to_owned(),
            Self::CaptchaFailed { provider, .. } => format!("{provider} failed"),
        }
    }

    /// Redacts potentially sensitive detail strings inside structured spam reasons for PII-safe exports.
    pub fn redact_pii(&mut self) {
        match self {
            Self::BlockedKeyword { keyword } => {
                *keyword = redact_pii_string(keyword, false, false);
            }
            Self::CaptchaFailed { detail, .. } => {
                *detail = redact_pii_string(detail, false, false);
            }
            Self::Honeypot | Self::TooFast { .. } | Self::BlockedEmail | Self::BlockedIp => {}
        }
    }
}

/// Errors returned by [`FormSubmissionService`].
#[derive(Debug, Error)]
pub enum FormSubmissionError {
    /// Form reached its configured submission cap inside the atomic transaction.
    #[error("form '{form}' has reached its submission limit ({cap})")]
    LimitReached { form: String, cap: u64 },

    /// Requested submission was not found.
    #[error("submission '{id}' not found")]
    NotFound { id: String },

    /// Requested status transition or filter value was invalid.
    #[error("invalid submission status '{status}'")]
    InvalidStatus { status: String },

    /// Export exceeded the safe in-memory row cap.
    #[error(
        "export exceeds maximum of {max_rows} submissions per request; narrow the date range or status filter"
    )]
    ExportLimitExceeded { max_rows: usize },

    /// File storage error while deleting or reading attached files.
    #[error("upload error: {0}")]
    Upload(#[from] FormUploadError),

    /// Database execution error.
    #[error("database error: {0}")]
    Database(String),
}

/// Input parameters for creating a new persisted submission inside an atomic SQL transaction.
#[derive(Debug, Clone)]
pub struct CreateSubmissionInput<'a> {
    pub form: &'a FormConfig,
    pub site: String,
    pub entry_id: Option<String>,
    pub origin_uri: Option<String>,
    pub is_spam: bool,
    pub spam_reasons: Vec<SpamReason>,
    pub data: IndexMap<String, FieldValue>,
    pub client_ip: Option<String>,
    pub ip_hash_key: &'a [u8],
    pub user_agent: Option<String>,
    pub user_id: Option<i64>,
    pub file_ids: Vec<String>,
    pub mark_connect_dispatched: bool,
}

/// Query filters and pagination for listing submissions.
#[derive(Debug, Clone, Default)]
pub struct SubmissionQueryParams {
    pub form_handle: String,
    /// Optional status filter (`all` | `inbox` | `unread` | `read` | `replied` | `archived` | `spam`).
    pub status: Option<String>,
    pub entry_id: Option<String>,
    pub search: Option<String>,
    pub from: Option<DateTime<Utc>>,
    pub to: Option<DateTime<Utc>>,
    pub page: usize,
    pub per_page: usize,
    /// Optional explicit zero-based row offset (overrides `(page - 1) * per_page` when set, e.g. for MCP).
    pub offset: Option<usize>,
    pub ids: Option<Vec<String>>,
}

/// Enriched submission list row with parsed fields, spam reasons, and attachment count.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionListItem {
    pub db_id: i64,
    pub submission_id: String,
    pub form_handle: String,
    pub site: String,
    pub entry_id: Option<String>,
    pub origin_uri: Option<String>,
    pub status: String,
    pub spam_reasons: Vec<SpamReason>,
    pub data: Map<String, JsonValue>,
    pub ip_hash_or_addr: Option<String>,
    pub file_count: usize,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Paginated list result returned by [`FormSubmissionService::query_submissions`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionPage {
    pub items: Vec<SubmissionListItem>,
    pub total: u64,
    pub page: usize,
    pub per_page: usize,
    pub counts: FormSubmissionCounts,
}

/// Aggregate per-form counts for the Forms Index, Studio Rail badge, and Inbox filter tabs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormSubmissionCounts {
    /// Non-spam submissions (`unread + read + replied + archived`).
    pub total: u64,
    pub unread: u64,
    pub read: u64,
    pub replied: u64,
    pub archived: u64,
    pub spam: u64,
    pub last_submitted_at: Option<DateTime<Utc>>,
}

/// Full submission detail including files, Connect delivery receipts, internal notes, and neighbor IDs.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionDetail {
    pub submission: SubmissionListItem,
    pub user_agent: Option<String>,
    pub connect_dispatched_at: Option<DateTime<Utc>>,
    pub files: Vec<SubmissionFileDto>,
    pub deliveries: Vec<SubmissionDeliveryDto>,
    pub notes: Vec<SubmissionNoteDto>,
    pub prev_submission_id: Option<String>,
    pub next_submission_id: Option<String>,
}

/// Metadata-only attachment DTO (never exposes raw disk paths or bytes).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionFileDto {
    pub file_id: String,
    pub field_handle: String,
    pub original_name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub storage_mode: String,
    pub deleted: bool,
    pub created_at: DateTime<Utc>,
}

/// Delivery receipt DTO surfaced in Submission Detail and MCP `get_submission`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionDeliveryDto {
    pub delivery_id: String,
    pub channel: String,
    pub rule_id: String,
    pub rule_name: String,
    pub target_summary: String,
    pub status: String,
    pub attempts: i32,
    pub http_status: Option<i32>,
    pub provider_message_id: Option<String>,
    pub error_message: Option<String>,
    pub dispatched_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

/// Internal editorial note DTO.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmissionNoteDto {
    pub id: i64,
    pub user_id: Option<i64>,
    pub author_name: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

/// Outcome of rescuing a quarantined spam submission ("Not spam").
#[derive(Debug, Clone)]
pub struct SpamRescueOutcome {
    pub submission: FormSubmission,
    /// `true` iff the submission actually transitioned out of `"spam"` status.
    pub was_spam: bool,
    /// `true` iff this call atomically claimed Connect dispatch (`connect_dispatched_at` transitioned `NULL -> now`).
    pub should_dispatch_connect: bool,
}

/// PII-safe aggregate summary returned by `summarize_form_submissions` (`T11.9`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormSubmissionsSummary {
    pub form_handle: String,
    pub total_non_spam: u64,
    pub by_status: BTreeMap<String, u64>,
    pub by_day: BTreeMap<String, u64>,
    pub by_entry: BTreeMap<String, u64>,
    /// Distribution histograms strictly for choice/toggle/rating/scale fields (zero free-text PII).
    pub option_distributions: BTreeMap<String, BTreeMap<String, u64>>,
}

/// Retention pruning summary for `stoke maintenance:prune` and `stoke forms:prune`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormPruneSummary {
    pub table_present: bool,
    pub submissions_deleted: u64,
    pub spam_deleted: u64,
    pub files_deleted: u64,
    pub ephemeral_files_deleted: u64,
}

/// Stateless repository methods operating on Stoke's operational Forms SQL tables.
#[derive(Debug, Clone, Copy, Default)]
pub struct FormSubmissionService;

/// Computes a privacy-preserving IP representation according to [`IpStorageMode`].
///
/// Fails closed (returns `None`) for [`IpStorageMode::Hashed`] if `key` is empty so hashed IP
/// addresses never degrade to an offline-reversible static key.
#[must_use]
pub fn format_stored_ip(mode: IpStorageMode, raw_ip: Option<&str>, key: &[u8]) -> Option<String> {
    let ip = raw_ip.map(str::trim).filter(|s| !s.is_empty())?;
    match mode {
        IpStorageMode::None => None,
        IpStorageMode::Full => Some(ip.chars().take(64).collect()),
        IpStorageMode::Hashed => {
            if key.is_empty() {
                return None;
            }
            let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key");
            mac.update(b"stoke:form-ip:v1:");
            mac.update(ip.as_bytes());
            let hex_digest = hex::encode(mac.finalize().into_bytes());
            Some(hex_digest[..16].to_owned())
        }
    }
}

/// Neutralizes spreadsheet formula-injection payloads (`=`, `+`, `-`, `@`, `\t`, `\r`, including
/// after leading whitespace or UTF-8 BOM `\u{feff}`) by prefixing a single quote `'`, then
/// applies RFC 4180 CSV quoting.
#[must_use]
pub fn escape_csv_cell(raw: &str) -> String {
    let without_bom = raw.trim_start_matches('\u{feff}');
    let trimmed_start = without_bom.trim_start();
    let needs_formula_guard = raw
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'))
        || trimmed_start
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@'));

    let guarded = if needs_formula_guard {
        format!("'{raw}")
    } else {
        raw.to_owned()
    };

    if guarded.contains([',', '"', '\n', '\r']) {
        let escaped = guarded.replace('"', "\"\"");
        format!("\"{escaped}\"")
    } else {
        guarded
    }
}

/// Masks PII values (all email addresses, IPv4 literals, and phone numbers) when `redact_pii` is enabled.
#[must_use]
pub fn redact_pii_string(raw: &str, looks_like_email: bool, looks_like_phone: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if looks_like_phone && !trimmed.contains('@') {
        let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
        let tail = if digits.len() >= 4 {
            &digits[digits.len() - 4..]
        } else {
            digits.as_str()
        };
        return format!("***-***-{tail}");
    }
    let mut out = redact_emails_in_text(trimmed);
    if looks_like_email
        && out == trimmed
        && let Some((local, domain)) = trimmed.split_once('@')
    {
        let first = local.chars().next().unwrap_or('*');
        out = format!("{first}***@{domain}");
    }
    out = redact_ipv6_in_text(&out);
    out = redact_ipv4_in_text(&out);
    out = redact_phones_in_text(&out);
    out
}

fn is_email_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn redact_emails_in_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copied_until = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut local_start = i;
            while local_start > copied_until && is_email_local_byte(bytes[local_start - 1]) {
                local_start -= 1;
            }
            let mut domain_end = i + 1;
            while domain_end < bytes.len() && is_email_domain_byte(bytes[domain_end]) {
                domain_end += 1;
            }
            while domain_end > i + 1 && bytes[domain_end - 1] == b'.' {
                domain_end -= 1;
            }
            let local = &input[local_start..i];
            let domain = &input[i + 1..domain_end];
            let valid_domain = domain
                .rsplit_once('.')
                .is_some_and(|(head, tld)| {
                    !head.is_empty()
                        && tld.len() >= 2
                        && tld.bytes().all(|b| b.is_ascii_alphabetic())
                });
            if !local.is_empty() && valid_domain {
                out.push_str(&input[copied_until..local_start]);
                let first = local.chars().next().unwrap_or('*');
                out.push(first);
                out.push_str("***@");
                out.push_str(domain);
                copied_until = domain_end;
                i = domain_end;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&input[copied_until..]);
    out
}

fn redact_ipv4_in_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copied_until = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'.'))
        {
            let mut end = i;
            while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
                end += 1;
            }
            let boundary_ok = end == bytes.len()
                || (!bytes[end].is_ascii_alphanumeric() && bytes[end] != b'.');
            let token = &input[i..end];
            let is_ipv4 = boundary_ok
                && token.split('.').count() == 4
                && token
                    .split('.')
                    .all(|part| !part.is_empty() && part.len() <= 3 && part.parse::<u8>().is_ok());
            if is_ipv4 {
                out.push_str(&input[copied_until..i]);
                out.push_str("[redacted-ip]");
                copied_until = end;
                i = end;
                continue;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out.push_str(&input[copied_until..]);
    out
}

fn redact_ipv6_in_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copied_until = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let is_v6_char = |b: u8| b.is_ascii_hexdigit() || b == b':' || b == b'.';
        // Valid IPv6 literals start with an ASCII hex digit or `::` (never `.` or a single `:`).
        let can_start_v6 = bytes[i].is_ascii_hexdigit()
            || (bytes[i] == b':' && bytes.get(i + 1) == Some(&b':'));
        if can_start_v6 && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric()) {
            let mut end = i;
            let mut colons = 0usize;
            while end < bytes.len() && is_v6_char(bytes[end]) {
                if bytes[end] == b':' {
                    colons += 1;
                }
                end += 1;
            }
            if colons >= 2 {
                // Trim trailing sentence punctuation (`.`) and, if parsing fails on a trailing
                // punctuation `:` (e.g. `2001:db8::1: rejected` or `2001:db8::: blocked`), retry
                // without the trailing colon.
                let mut trimmed_end = end;
                while trimmed_end > i && bytes[trimmed_end - 1] == b'.' {
                    trimmed_end -= 1;
                }
                let mut candidate_end = trimmed_end;
                let mut matched = false;
                if candidate_end > i
                    && (candidate_end == bytes.len()
                        || !bytes[candidate_end].is_ascii_alphanumeric())
                    && input[i..candidate_end].parse::<std::net::Ipv6Addr>().is_ok()
                {
                    matched = true;
                } else if candidate_end > i + 1 && bytes[candidate_end - 1] == b':' {
                    candidate_end -= 1;
                    if input[i..candidate_end].parse::<std::net::Ipv6Addr>().is_ok() {
                        matched = true;
                    }
                }
                if matched {
                    out.push_str(&input[copied_until..i]);
                    out.push_str("[redacted-ip]");
                    copied_until = candidate_end;
                    i = candidate_end;
                    continue;
                }
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out.push_str(&input[copied_until..]);
    out
}

fn is_iso_date_literal(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[8..10].iter().all(u8::is_ascii_digit)
}

fn redact_phones_in_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut copied_until = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let starts_phone = (bytes[i] == b'+'
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit())
            || bytes[i].is_ascii_digit();
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if starts_phone && prev_ok {
            let mut end = i + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_digit()
                    || matches!(bytes[end], b' ' | b'-' | b'(' | b')' | b'.'))
            {
                end += 1;
            }
            // Trim trailing non-digit punctuation.
            while end > i && !bytes[end - 1].is_ascii_digit() {
                end -= 1;
            }
            let next_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            let candidate = &input[i..end];
            let digits: String = candidate.chars().filter(char::is_ascii_digit).collect();
            if next_ok && (7..=15).contains(&digits.len()) && !is_iso_date_literal(candidate) {
                let tail = &digits[digits.len() - 4..];
                out.push_str(&input[copied_until..i]);
                out.push_str("***-***-");
                out.push_str(tail);
                copied_until = end;
                i = end;
                continue;
            }
            i = end.max(i + 1);
            continue;
        }
        i += 1;
    }
    out.push_str(&input[copied_until..]);
    out
}

/// Strips query parameters from `origin_uri` when PII redaction is active.
#[must_use]
pub fn redact_origin_uri(raw: &str) -> String {
    match raw.split_once('?') {
        Some((path, _)) => format!("{path}?[redacted]"),
        None => raw.to_owned(),
    }
}

/// Flattens a submission's `data` map into lowercase plain text for fast SQL filtering.
#[must_use]
pub fn build_search_text(data: &IndexMap<String, FieldValue>) -> String {
    let mut parts = Vec::new();
    fn collect(val: &FieldValue, out: &mut Vec<String>) {
        match val {
            FieldValue::Null => {}
            FieldValue::Bool(b) => out.push(b.to_string()),
            FieldValue::Integer(n) => out.push(n.to_string()),
            FieldValue::Float(f) => out.push(f.to_string()),
            FieldValue::Date(d) => out.push(d.format("%Y-%m-%d").to_string()),
            FieldValue::DateTime(dt) => out.push(dt.to_rfc3339()),
            FieldValue::String(s) => {
                let t = s.trim();
                if !t.is_empty() {
                    out.push(t.to_owned());
                }
            }
            FieldValue::List(items) => {
                for item in items {
                    collect(item, out);
                }
            }
            FieldValue::Map(map) => {
                for v in map.values() {
                    collect(v, out);
                }
            }
            FieldValue::Aesop(_) | FieldValue::Replicator(_) => {}
        }
    }
    for v in data.values() {
        collect(v, &mut parts);
    }
    parts.join(" ").to_lowercase().chars().take(8_000).collect()
}

/// Formats a [`FieldValue`] as deterministic human-readable plain text (for Connect emails,
/// Slack cards, CSV cells, and anti-spam scanning).
#[must_use]
pub fn field_value_to_plain_text(val: &FieldValue) -> String {
    match val {
        FieldValue::Null => String::new(),
        FieldValue::Bool(b) => if *b { "true" } else { "false" }.to_owned(),
        FieldValue::Integer(i) => i.to_string(),
        FieldValue::Float(f) => f.to_string(),
        FieldValue::Date(d) => d.format("%Y-%m-%d").to_string(),
        FieldValue::DateTime(dt) => dt.to_rfc3339(),
        FieldValue::String(s) => s.clone(),
        FieldValue::List(items) => items
            .iter()
            .map(field_value_to_plain_text)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        FieldValue::Map(map) => map
            .iter()
            .map(|(k, v)| format!("{k}: {}", field_value_to_plain_text(v)))
            .collect::<Vec<_>>()
            .join("; "),
        FieldValue::Aesop(_) | FieldValue::Replicator(_) => val.as_plain_text(),
    }
}

/// Computes the inclusive UTC window start for a [`FormCapMode`].
#[must_use]
pub fn cap_window_start(mode: FormCapMode, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    match mode {
        FormCapMode::Unlimited | FormCapMode::Total | FormCapMode::PerEntry => None,
        FormCapMode::Daily => Utc
            .with_ymd_and_hms(now.year(), now.month(), now.day(), 0, 0, 0)
            .single(),
        FormCapMode::Weekly => {
            let days_since_monday = i64::from(now.weekday().num_days_from_monday());
            let monday = now - Duration::days(days_since_monday);
            Utc.with_ymd_and_hms(monday.year(), monday.month(), monday.day(), 0, 0, 0)
                .single()
        }
        FormCapMode::Monthly => Utc
            .with_ymd_and_hms(now.year(), now.month(), 1, 0, 0, 0)
            .single(),
    }
}

pub(crate) fn to_list_item(row: &FormSubmission, file_count: usize) -> SubmissionListItem {
    let data = serde_json::from_str::<JsonValue>(&row.data_json)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let spam_reasons = row
        .spam_reasons_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<SpamReason>>(raw).ok())
        .unwrap_or_default();
    let created_at = jiff_to_chrono(row.created_at).unwrap_or_else(|_| Utc::now());
    let updated_at = jiff_to_chrono(row.updated_at).unwrap_or(created_at);

    SubmissionListItem {
        db_id: row.id,
        submission_id: row.submission_id.clone(),
        form_handle: row.form_handle.clone(),
        site: row.site.clone(),
        entry_id: row.entry_id.clone(),
        origin_uri: row.origin_uri.clone(),
        status: row.status.clone(),
        spam_reasons,
        data,
        ip_hash_or_addr: row.ip_hash_or_addr.clone(),
        file_count,
        created_at,
        updated_at,
    }
}

pub(crate) fn file_to_dto(f: &FormSubmissionFile) -> SubmissionFileDto {
    SubmissionFileDto {
        file_id: f.file_id.clone(),
        field_handle: f.field_handle.clone(),
        original_name: f.original_name.clone(),
        mime_type: f.mime_type.clone(),
        size_bytes: f.size_bytes,
        storage_mode: f.storage_mode.clone(),
        deleted: f.deleted_at.is_some(),
        created_at: jiff_to_chrono(f.created_at).unwrap_or_else(|_| Utc::now()),
    }
}

pub(crate) fn delivery_to_dto(d: &FormDelivery) -> SubmissionDeliveryDto {
    SubmissionDeliveryDto {
        delivery_id: d.delivery_id.clone(),
        channel: d.channel.clone(),
        rule_id: d.rule_id.clone(),
        rule_name: d.rule_name.clone(),
        target_summary: d.target_summary.clone(),
        status: d.status.clone(),
        attempts: d.attempts,
        http_status: d.http_status,
        provider_message_id: d.provider_message_id.clone(),
        error_message: d.error_message.clone(),
        dispatched_at: jiff_to_chrono(d.dispatched_at).unwrap_or_else(|_| Utc::now()),
        completed_at: d.completed_at.and_then(|t| jiff_to_chrono(t).ok()),
    }
}

pub(crate) fn note_to_dto(n: &FormSubmissionNote) -> SubmissionNoteDto {
    SubmissionNoteDto {
        id: n.id,
        user_id: n.user_id,
        author_name: n.author_name.clone(),
        body: n.body.clone(),
        created_at: jiff_to_chrono(n.created_at).unwrap_or_else(|_| Utc::now()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_pii_string_masks_ipv6_literals_and_spam_reasons() {
        let masked = redact_pii_string(
            "Contact alice@example.com from 2001:db8:85a3::8a2e:370:7334, ::ffff:192.0.2.42, 2001:db8::1: blocked, ...2001:db8::2, ip=:2001:db8::3, 2001:db8::: denied, or 192.0.2.42.",
            false,
            false,
        );
        assert!(!masked.contains("alice@example.com"), "email leaked: {masked}");
        assert!(
            !masked.contains("2001:db8:85a3::8a2e:370:7334"),
            "ipv6 leaked: {masked}"
        );
        assert!(!masked.contains("::ffff:"), "v4-mapped ipv6 leaked: {masked}");
        assert!(!masked.contains("2001:db8::1"), "colon-suffixed ipv6 leaked: {masked}");
        assert!(!masked.contains("2001:db8::2"), "dot-prefixed ipv6 leaked: {masked}");
        assert!(!masked.contains("2001:db8::3"), "colon-prefixed ipv6 leaked: {masked}");
        assert!(!masked.contains("2001:db8::"), "double-colon-terminated ipv6 leaked: {masked}");
        assert!(!masked.contains("192.0.2.42"), "ipv4 leaked: {masked}");
        assert!(masked.contains("[redacted-ip]"), "missing marker: {masked}");

        let mut reason = SpamReason::CaptchaFailed {
            provider: "turnstile".to_owned(),
            detail: "rejected alice@example.com from 2001:db8::1".to_owned(),
        };
        reason.redact_pii();
        match reason {
            SpamReason::CaptchaFailed { detail, .. } => {
                assert!(!detail.contains("alice@example.com"));
                assert!(!detail.contains("2001:db8::1"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }
}
