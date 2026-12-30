//! Transactional Form Submissions repository, atomic cap enforcement, spam rescue,
//! retention auto-pruning, and formula-safe CSV/JSON export (`T11.2`, `R11.1 §5`).

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use chrono::{DateTime, Datelike as _, Duration, TimeZone as _, Utc};
use hmac::{Hmac, KeyInit as _, Mac as _};
use indexmap::IndexMap;
use laravel::db;
use laravel::model::{create, update};
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue, json};
use sha2::Sha256;
use stoke_core::models::{FormCapMode, FormConfig, IpStorageMode};
use stoke_core::schema::{Blueprint, FieldType, FieldValue, ResolvedField};
use stoke_core::store::ContentGraph;
use thiserror::Error;
use ulid::Ulid;

use crate::compat::workflow::{chrono_to_jiff, jiff_to_chrono};
use crate::models::{FormDelivery, FormSubmission, FormSubmissionFile, FormSubmissionNote};
use crate::services::form_uploads::{FormUploadError, FormUploadService};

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

/// Computes a privacy-preserving IP representation according to [`IpStorageMode`].
#[must_use]
pub fn format_stored_ip(mode: IpStorageMode, raw_ip: Option<&str>, key: &[u8]) -> Option<String> {
    let ip = raw_ip.map(str::trim).filter(|s| !s.is_empty())?;
    match mode {
        IpStorageMode::None => None,
        IpStorageMode::Full => Some(ip.chars().take(64).collect()),
        IpStorageMode::Hashed => {
            let effective_key = if key.is_empty() {
                b"stoke-form-ip-hash-default".as_slice()
            } else {
                key
            };
            let mut mac = HmacSha256::new_from_slice(effective_key).expect("HMAC accepts any key");
            mac.update(b"stoke:form-ip:v1:");
            mac.update(ip.as_bytes());
            let hex_digest = hex::encode(mac.finalize().into_bytes());
            Some(hex_digest[..16].to_owned())
        }
    }
}

/// Neutralizes spreadsheet formula-injection payloads (`=`, `+`, `-`, `@`, `\t`, `\r`, including
/// after leading whitespace) by prefixing a single quote `'`, then applies RFC 4180 CSV quoting.
#[must_use]
pub fn escape_csv_cell(raw: &str) -> String {
    let trimmed_start = raw.trim_start();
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

/// Masks PII values (emails, phone numbers, IP addresses) when `redact_pii: true` is requested.
#[must_use]
pub fn redact_pii_string(raw: &str, looks_like_email: bool, looks_like_phone: bool) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if (looks_like_email || trimmed.contains('@'))
        && let Some((local, domain)) = trimmed.split_once('@')
    {
        let first = local.chars().next().unwrap_or('*');
        return format!("{first}***@{domain}");
    }
    if looks_like_phone {
        let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
        let tail = if digits.len() >= 4 {
            &digits[digits.len() - 4..]
        } else {
            digits.as_str()
        };
        return format!("***-***-{tail}");
    }
    trimmed.to_owned()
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

/// Stateless repository methods operating on Stoke's operational Forms SQL tables.
#[derive(Debug, Clone, Copy, Default)]
pub struct FormSubmissionService;

impl FormSubmissionService {
    /// Counts active (non-spam) submissions for `form` within its active cap window.
    pub async fn count_active_in_window(
        form: &FormConfig,
        entry_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<u64, FormSubmissionError> {
        let mut q = FormSubmission::query().filter(
            FormSubmission::form_handle.eq(form.handle.as_str())
                & FormSubmission::status.ne("spam"),
        );
        if form.limits.cap_mode == FormCapMode::PerEntry
            && let Some(eid) = entry_id
        {
            q = q.filter(FormSubmission::entry_id.eq(eid));
        }
        if let Some(start) = cap_window_start(form.limits.cap_mode, now) {
            let start_jiff = chrono_to_jiff(start)
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
            q = q.filter(FormSubmission::created_at.ge(start_jiff));
        }
        q.count()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Atomically checks submission caps (when non-spam), inserts a `form_submissions` row inside
    /// `db::transaction(...)`, and binds any uploaded `form_submission_files` to the new row.
    pub async fn create_submission(
        input: CreateSubmissionInput<'_>,
    ) -> Result<FormSubmission, FormSubmissionError> {
        let now_chrono = Utc::now();
        let now_jiff =
            chrono_to_jiff(now_chrono).map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let form_handle = input.form.handle.clone();
        let cap_mode = input.form.limits.cap_mode;
        let cap_count = input.form.limits.cap_count;
        let window_start_jiff = cap_window_start(cap_mode, now_chrono)
            .map(chrono_to_jiff)
            .transpose()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let status = if input.is_spam { "spam" } else { "unread" }.to_owned();
        let spam_reasons_json = if input.spam_reasons.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(&input.spam_reasons)
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?,
            )
        };
        let mut json_map = Map::with_capacity(input.data.len());
        for (k, v) in &input.data {
            let jv = v
                .to_json_value()
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
            json_map.insert(k.clone(), jv);
        }
        let data_json = serde_json::to_string(&JsonValue::Object(json_map))
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let search_text = build_search_text(&input.data);
        let ip_hash_or_addr = format_stored_ip(
            input.form.privacy.ip_storage,
            input.client_ip.as_deref(),
            input.ip_hash_key,
        );
        let user_agent = input
            .user_agent
            .map(|ua| ua.trim().chars().take(256).collect::<String>())
            .filter(|s| !s.is_empty());
        let connect_dispatched_at = if !input.is_spam && input.mark_connect_dispatched {
            Some(now_jiff)
        } else {
            None
        };
        let submission_id = format!("sub_{}", Ulid::generate());
        let entry_id = input.entry_id.clone();
        let site = input.site.clone();
        let origin_uri = input.origin_uri.clone();
        let user_id = input.user_id;
        let file_ids = input.file_ids.clone();
        let is_spam = input.is_spam;

        let cap_error = std::sync::Arc::new(std::sync::Mutex::new(None::<(String, u64)>));
        let cap_error_tx = std::sync::Arc::clone(&cap_error);

        let tx_result = db::transaction(async move |_tx| {
            // Enforce submission caps atomically inside the writable transaction for non-spam submissions.
            if !is_spam && cap_mode != FormCapMode::Unlimited
                && let Some(limit) = cap_count
            {
                let driver = db::default_connection()?.driver();
                if driver == laravel::db::Driver::Postgres {
                    let lock_key = match (cap_mode, entry_id.as_deref()) {
                        (FormCapMode::PerEntry, Some(eid)) => {
                            format!("stoke:form_cap:{form_handle}:{eid}")
                        }
                        _ => format!("stoke:form_cap:{form_handle}"),
                    };
                    let _locked: Option<i32> =
                        db::query!("SELECT pg_advisory_xact_lock(hashtext({lock_key}))::int")
                            .scalar()
                            .await?;
                }

                let active_count = count_active_submissions_inner(
                    &form_handle,
                    cap_mode,
                    entry_id.as_deref(),
                    window_start_jiff,
                )
                .await?;

                if active_count >= limit {
                    if let Ok(mut slot) = cap_error_tx.lock() {
                        *slot = Some((form_handle.clone(), limit));
                    }
                    return Err(laravel::Error::new(
                        422,
                        std::io::Error::other("form_limit_reached"),
                    ));
                }
            }

            let row = create!(FormSubmission {
                submission_id: submission_id,
                form_handle: form_handle.clone(),
                site: site,
                entry_id: entry_id,
                origin_uri: origin_uri,
                status: status,
                spam_reasons_json: spam_reasons_json,
                data_json: data_json,
                search_text: search_text,
                ip_hash_or_addr: ip_hash_or_addr,
                user_agent: user_agent,
                user_id: user_id,
                connect_dispatched_at: connect_dispatched_at,
            })
            .await?;

            for fid in &file_ids {
                // Only bind unbound uploads (`submission_id IS NULL`) so a caller can never
                // hijack or re-link another submission's private file by guessing/reusing a `file_id`.
                if let Some(mut file_row) = FormSubmissionFile::query()
                    .filter(
                        FormSubmissionFile::file_id.eq(fid.as_str())
                            & FormSubmissionFile::form_handle.eq(form_handle.as_str())
                            & FormSubmissionFile::submission_id.is_null(),
                    )
                    .first()
                    .await?
                {
                    let sub_pk = row.id;
                    update!(file_row {
                        submission_id: Some(sub_pk),
                    })
                    .await?;
                }
            }

            Ok(row)
        })
        .await;

        if let Some((form, cap)) = cap_error.lock().ok().and_then(|mut g| g.take()) {
            return Err(FormSubmissionError::LimitReached { form, cap });
        }

        tx_result.map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Counts active (non-spam) submissions in the form's active cap window.
    pub async fn active_count_for_form(
        form: &FormConfig,
        entry_id: Option<&str>,
    ) -> Result<u64, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(0);
        }
        let window_start = cap_window_start(form.limits.cap_mode, Utc::now())
            .map(chrono_to_jiff)
            .transpose()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        count_active_submissions_inner(
            &form.handle,
            form.limits.cap_mode,
            entry_id,
            window_start,
        )
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Computes aggregate counts across all forms (for the Forms index and Studio Rail unread badge).
    pub async fn counts_by_form() -> Result<HashMap<String, FormSubmissionCounts>, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(HashMap::new());
        }

        let rows = FormSubmission::query()
            .order_by(FormSubmission::id.desc())
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let mut map: HashMap<String, FormSubmissionCounts> = HashMap::new();
        for row in rows {
            let entry = map.entry(row.form_handle).or_default();
            let created = jiff_to_chrono(row.created_at).ok();
            match row.status.as_str() {
                "unread" => {
                    entry.unread += 1;
                    entry.total += 1;
                }
                "read" => {
                    entry.read += 1;
                    entry.total += 1;
                }
                "replied" => {
                    entry.replied += 1;
                    entry.total += 1;
                }
                "archived" => {
                    entry.archived += 1;
                    entry.total += 1;
                }
                "spam" => {
                    entry.spam += 1;
                }
                _ => {
                    entry.total += 1;
                }
            }
            if row.status != "spam"
                && let Some(ts) = created
                && entry.last_submitted_at.is_none_or(|prev| ts > prev)
            {
                entry.last_submitted_at = Some(ts);
            }
        }
        Ok(map)
    }

    /// Returns total non-spam unread submissions across all forms (for the Studio Rail pill).
    pub async fn total_unread_count() -> Result<u64, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(0);
        }
        FormSubmission::query()
            .filter(FormSubmission::status.eq("unread"))
            .count()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Queries paginated submissions for a form with status, search, entry, and date filtering.
    pub async fn query_submissions(
        params: SubmissionQueryParams,
    ) -> Result<SubmissionPage, FormSubmissionError> {
        let page = params.page.max(1);
        let per_page = params.per_page.clamp(1, 200);

        let all_for_form = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(params.form_handle.as_str()))
            .order_by(FormSubmission::id.desc())
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let mut counts = FormSubmissionCounts::default();
        for row in &all_for_form {
            let created = jiff_to_chrono(row.created_at).ok();
            match row.status.as_str() {
                "unread" => {
                    counts.unread += 1;
                    counts.total += 1;
                }
                "read" => {
                    counts.read += 1;
                    counts.total += 1;
                }
                "replied" => {
                    counts.replied += 1;
                    counts.total += 1;
                }
                "archived" => {
                    counts.archived += 1;
                    counts.total += 1;
                }
                "spam" => {
                    counts.spam += 1;
                }
                _ => {
                    counts.total += 1;
                }
            }
            if row.status != "spam"
                && let Some(ts) = created
                && counts.last_submitted_at.is_none_or(|prev| ts > prev)
            {
                counts.last_submitted_at = Some(ts);
            }
        }

        let search_needle = params
            .search
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let status_filter = params
            .status
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let entry_filter = params
            .entry_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let filtered: Vec<FormSubmission> = all_for_form
            .into_iter()
            .filter(|row| {
                if let Some(ids) = params.ids.as_ref()
                    && !ids.iter().any(|id| id == &row.submission_id)
                {
                    return false;
                }
                match status_filter.as_deref() {
                    None | Some("all") | Some("inbox") => {
                        if row.status == "spam" {
                            return false;
                        }
                    }
                    Some("all_including_spam") => {}
                    Some(st) => {
                        if row.status != st {
                            return false;
                        }
                    }
                }
                if let Some(eid) = entry_filter
                    && row.entry_id.as_deref() != Some(eid)
                {
                    return false;
                }
                if let Ok(created) = jiff_to_chrono(row.created_at) {
                    if let Some(from) = params.from
                        && created < from
                    {
                        return false;
                    }
                    if let Some(to) = params.to
                        && created > to
                    {
                        return false;
                    }
                }
                if let Some(needle) = search_needle.as_deref() {
                    let hay_id = row.submission_id.to_ascii_lowercase();
                    if !row.search_text.contains(needle) && !hay_id.contains(needle) {
                        return false;
                    }
                }
                true
            })
            .collect();

        let total = filtered.len() as u64;
        let offset = (page - 1).saturating_mul(per_page);
        let slice = filtered
            .into_iter()
            .skip(offset)
            .take(per_page)
            .collect::<Vec<_>>();

        let files = FormSubmissionFile::query()
            .filter(FormSubmissionFile::form_handle.eq(params.form_handle.as_str()))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let mut file_counts: HashMap<i64, usize> = HashMap::new();
        for f in files {
            if let Some(sid) = f.submission_id {
                *file_counts.entry(sid).or_default() += 1;
            }
        }

        let items = slice
            .iter()
            .map(|row| to_list_item(row, file_counts.get(&row.id).copied().unwrap_or(0)))
            .collect();

        Ok(SubmissionPage {
            items,
            total,
            page,
            per_page,
            counts,
        })
    }

    /// Loads one submission's complete detail including files, deliveries, notes, and prev/next IDs.
    pub async fn get_submission_detail(
        form_handle: &str,
        submission_id: &str,
    ) -> Result<Option<SubmissionDetail>, FormSubmissionError> {
        let Some(row) = FormSubmission::query()
            .filter(
                FormSubmission::form_handle.eq(form_handle)
                    & FormSubmission::submission_id.eq(submission_id),
            )
            .first()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        else {
            return Ok(None);
        };

        let files_raw = FormSubmissionFile::query()
            .filter(FormSubmissionFile::submission_id.eq(row.id))
            .order_by(FormSubmissionFile::id.asc())
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let deliveries_raw = FormDelivery::query()
            .filter(FormDelivery::submission_id.eq(row.id))
            .order_by(FormDelivery::id.asc())
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let notes_raw = FormSubmissionNote::query()
            .filter(FormSubmissionNote::submission_id.eq(row.id))
            .order_by(FormSubmissionNote::id.asc())
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        // Compute prev/next within same form & spam/non-spam partition.
        let is_spam = row.status == "spam";
        let siblings = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(form_handle))
            .order_by(FormSubmission::id.desc())
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let filtered_ids: Vec<String> = siblings
            .into_iter()
            .filter(|s| (s.status == "spam") == is_spam)
            .map(|s| s.submission_id)
            .collect();
        let pos = filtered_ids.iter().position(|id| id == submission_id);
        let prev_submission_id = pos.and_then(|i| i.checked_sub(1)).and_then(|i| filtered_ids.get(i).cloned());
        let next_submission_id = pos.and_then(|i| filtered_ids.get(i + 1).cloned());

        let files: Vec<SubmissionFileDto> = files_raw.iter().map(file_to_dto).collect();
        let deliveries: Vec<SubmissionDeliveryDto> = deliveries_raw.iter().map(delivery_to_dto).collect();
        let notes: Vec<SubmissionNoteDto> = notes_raw.iter().map(note_to_dto).collect();
        let submission = to_list_item(&row, files.len());

        Ok(Some(SubmissionDetail {
            submission,
            user_agent: row.user_agent,
            connect_dispatched_at: row.connect_dispatched_at.and_then(|ts| jiff_to_chrono(ts).ok()),
            files,
            deliveries,
            notes,
            prev_submission_id,
            next_submission_id,
        }))
    }

    /// Updates a single submission's status inside a SQL transaction.
    pub async fn update_status(
        form_handle: &str,
        submission_id: &str,
        next_status: &str,
    ) -> Result<FormSubmission, FormSubmissionError> {
        let normalized = next_status.trim().to_ascii_lowercase();
        if !VALID_SUBMISSION_STATUSES.contains(&normalized.as_str()) {
            return Err(FormSubmissionError::InvalidStatus { status: normalized });
        }
        let form_owned = form_handle.to_owned();
        let sub_owned = submission_id.to_owned();
        let not_found = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let nf = std::sync::Arc::clone(&not_found);

        let res = db::transaction(async move |_tx| {
            let Some(mut row) = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::submission_id.eq(sub_owned.as_str()),
                )
                .first()
                .await?
            else {
                nf.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(laravel::Error::new(404, std::io::Error::other("not_found")));
            };
            update!(row {
                status: normalized,
            })
            .await?;
            Ok(row)
        })
        .await;

        if not_found.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(FormSubmissionError::NotFound {
                id: submission_id.to_owned(),
            });
        }
        res.map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Updates the status of multiple submissions atomically inside a SQL transaction.
    pub async fn bulk_update_status(
        form_handle: &str,
        submission_ids: &[String],
        next_status: &str,
    ) -> Result<u64, FormSubmissionError> {
        let normalized = next_status.trim().to_ascii_lowercase();
        if !VALID_SUBMISSION_STATUSES.contains(&normalized.as_str()) {
            return Err(FormSubmissionError::InvalidStatus { status: normalized });
        }
        let form_owned = form_handle.to_owned();
        let ids = submission_ids.to_vec();
        db::transaction(async move |_tx| {
            let mut updated = 0u64;
            for sid in &ids {
                if let Some(mut row) = FormSubmission::query()
                    .filter(
                        FormSubmission::form_handle.eq(form_owned.as_str())
                            & FormSubmission::submission_id.eq(sid.as_str()),
                    )
                    .first()
                    .await?
                {
                    update!(row {
                        status: normalized.clone(),
                    })
                    .await?;
                    updated += 1;
                }
            }
            Ok(updated)
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Rescues a quarantined spam submission ("Not spam") inside a SQL transaction.
    ///
    /// Atomically transitions `status` from `"spam"` to `"unread"` and stamps
    /// `connect_dispatched_at = now` strictly once when `dispatch_notifications` is `true`
    /// and `connect_dispatched_at` was previously `NULL`, guaranteeing idempotent Connect dispatch.
    pub async fn rescue_spam(
        form_handle: &str,
        submission_id: &str,
        dispatch_notifications: bool,
    ) -> Result<SpamRescueOutcome, FormSubmissionError> {
        let form_owned = form_handle.to_owned();
        let sub_owned = submission_id.to_owned();
        let not_found = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let nf = std::sync::Arc::clone(&not_found);

        let res = db::transaction(async move |_tx| {
            let Some(mut row) = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::submission_id.eq(sub_owned.as_str()),
                )
                .first()
                .await?
            else {
                nf.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(laravel::Error::new(404, std::io::Error::other("not_found")));
            };

            let was_spam = row.status == "spam";
            let next_status = if was_spam {
                "unread".to_owned()
            } else {
                row.status.clone()
            };
            let should_dispatch =
                was_spam && dispatch_notifications && row.connect_dispatched_at.is_none();
            let next_dispatched = if should_dispatch {
                Some(laravel::now().timestamp())
            } else {
                row.connect_dispatched_at
            };

            if was_spam || next_dispatched != row.connect_dispatched_at {
                update!(row {
                    status: next_status,
                    connect_dispatched_at: next_dispatched,
                })
                .await?;
            }

            Ok(SpamRescueOutcome {
                submission: row,
                was_spam,
                should_dispatch_connect: should_dispatch,
            })
        })
        .await;

        if not_found.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(FormSubmissionError::NotFound {
                id: submission_id.to_owned(),
            });
        }
        res.map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Appends an internal editorial note to a submission inside a SQL transaction.
    pub async fn add_note(
        form_handle: &str,
        submission_id: &str,
        user_id: Option<i64>,
        author_name: &str,
        body: &str,
    ) -> Result<FormSubmissionNote, FormSubmissionError> {
        let form_owned = form_handle.to_owned();
        let sub_owned = submission_id.to_owned();
        let author_owned = author_name.trim().chars().take(120).collect::<String>();
        let body_owned = body.trim().chars().take(4000).collect::<String>();
        let not_found = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let nf = std::sync::Arc::clone(&not_found);

        let res = db::transaction(async move |_tx| {
            let Some(sub) = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::submission_id.eq(sub_owned.as_str()),
                )
                .first()
                .await?
            else {
                nf.store(true, std::sync::atomic::Ordering::SeqCst);
                return Err(laravel::Error::new(404, std::io::Error::other("not_found")));
            };

            create!(FormSubmissionNote {
                submission_id: sub.id,
                user_id: user_id,
                author_name: author_owned,
                body: body_owned,
            })
            .await
        })
        .await;

        if not_found.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(FormSubmissionError::NotFound {
                id: submission_id.to_owned(),
            });
        }
        res.map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Deletes a submission along with all its private upload files on disk.
    pub async fn delete_submission(
        workspace_root: &Path,
        form_handle: &str,
        submission_id: &str,
    ) -> Result<bool, FormSubmissionError> {
        let Some(row) = FormSubmission::query()
            .filter(
                FormSubmission::form_handle.eq(form_handle)
                    & FormSubmission::submission_id.eq(submission_id),
            )
            .first()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        else {
            return Ok(false);
        };

        let uploads = FormUploadService::new(workspace_root);
        let _ = uploads.delete_files_for_submission(row.id).await?;
        row.delete()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        Ok(true)
    }

    /// Deletes multiple submissions and their private upload files.
    pub async fn bulk_delete(
        workspace_root: &Path,
        form_handle: &str,
        submission_ids: &[String],
    ) -> Result<u64, FormSubmissionError> {
        let mut deleted = 0u64;
        for sid in submission_ids {
            if Self::delete_submission(workspace_root, form_handle, sid).await? {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    /// Empties all quarantined spam submissions for `form_handle` along with their private files.
    pub async fn empty_spam(
        workspace_root: &Path,
        form_handle: &str,
    ) -> Result<u64, FormSubmissionError> {
        let spam_rows = FormSubmission::query()
            .filter(
                FormSubmission::form_handle.eq(form_handle) & FormSubmission::status.eq("spam"),
            )
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let uploads = FormUploadService::new(workspace_root);
        let mut deleted = 0u64;
        for row in spam_rows {
            let _ = uploads.delete_files_for_submission(row.id).await?;
            row.delete()
                .await
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// Deletes ALL submissions, deliveries, notes, and private upload files belonging to `form_handle`.
    /// Called when deleting a form from the Control Panel or MCP.
    pub async fn delete_all_for_form(
        workspace_root: &Path,
        form_handle: &str,
    ) -> Result<u64, FormSubmissionError> {
        let uploads = FormUploadService::new(workspace_root);

        // Delete any standalone/orphaned file records attached to this form first.
        let all_files = FormSubmissionFile::query()
            .filter(FormSubmissionFile::form_handle.eq(form_handle))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        for f in &all_files {
            let _ = uploads.delete_upload_file(f).await;
            let _ = f.clone().delete().await;
        }

        // Delete pass-through deliveries without a submission row.
        let orphan_deliveries = FormDelivery::query()
            .filter(FormDelivery::form_handle.eq(form_handle))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        for d in orphan_deliveries {
            let _ = d.delete().await;
        }

        // Delete all submissions (cascades remaining files/deliveries/notes via FK).
        let rows = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(form_handle))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let mut deleted = 0u64;
        for row in rows {
            row.delete()
                .await
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
            deleted += 1;
        }
        Ok(deleted)
    }

    /// Returns the most recent [`SubmissionDeliveryDto`] per `(channel, rule_id)` for `form_handle`
    /// (used by the Connect tab to display last delivery status badges like `200 OK · 14m ago`).
    pub async fn latest_deliveries_by_rule(
        form_handle: &str,
    ) -> Result<HashMap<(String, String), SubmissionDeliveryDto>, FormSubmissionError> {
        let rows = FormDelivery::query()
            .filter(FormDelivery::form_handle.eq(form_handle))
            .order_by(FormDelivery::id.desc())
            .limit(200)
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let mut map = HashMap::new();
        for d in rows {
            let key = (d.channel.clone(), d.rule_id.clone());
            map.entry(key).or_insert_with(|| SubmissionDeliveryDto {
                delivery_id: d.delivery_id,
                channel: d.channel,
                rule_id: d.rule_id,
                rule_name: d.rule_name,
                target_summary: d.target_summary,
                status: d.status,
                attempts: d.attempts,
                http_status: d.http_status,
                provider_message_id: d.provider_message_id,
                error_message: d.error_message,
                dispatched_at: jiff_to_chrono(d.dispatched_at).unwrap_or_else(|_| Utc::now()),
                completed_at: d.completed_at.and_then(|t| jiff_to_chrono(t).ok()),
            });
        }
        Ok(map)
    }

    /// Counts unread submissions strictly across the given visible form handles.
    pub async fn unread_count_for_forms(form_handles: &[String]) -> Result<u64, FormSubmissionError> {
        if form_handles.is_empty() {
            return Ok(0);
        }
        FormSubmission::query()
            .filter(
                FormSubmission::form_handle.is_in(form_handles.to_vec())
                    & FormSubmission::status.eq("unread"),
            )
            .count()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Records a newly queued Connect delivery row inside a SQL transaction, honoring
    /// `idempotency_key` deduplication (returns `Ok(None)` when the key already exists).
    #[allow(clippy::too_many_arguments)]
    pub async fn record_delivery(
        submission_db_id: Option<i64>,
        form_handle: &str,
        channel: &str,
        rule_id: &str,
        rule_name: &str,
        target_summary: &str,
        idempotency_key: Option<&str>,
    ) -> Result<Option<FormDelivery>, FormSubmissionError> {
        let form_owned = form_handle.to_owned();
        let channel_owned = channel.to_owned();
        let rule_id_owned = rule_id.to_owned();
        let rule_name_owned = rule_name.to_owned();
        let target_owned = target_summary.chars().take(240).collect::<String>();
        let idem_owned = idempotency_key.map(str::to_owned);
        let delivery_id = format!("del_{}", Ulid::generate());

        db::transaction(async move |_tx| {
            if let Some(ref key) = idem_owned
                && FormDelivery::query()
                    .filter(FormDelivery::idempotency_key.eq(key.as_str()))
                    .exists()
                    .await?
            {
                return Ok(None);
            }
            let row = create!(FormDelivery {
                delivery_id: delivery_id,
                submission_id: submission_db_id,
                form_handle: form_owned,
                channel: channel_owned,
                rule_id: rule_id_owned,
                rule_name: rule_name_owned,
                target_summary: target_owned,
                status: "pending",
                attempts: 0_i32,
                idempotency_key: idem_owned,
                dispatched_at: laravel::now().timestamp(),
            })
            .await?;
            Ok(Some(row))
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Updates a `form_deliveries` row after an execution attempt settles.
    pub async fn update_delivery_result(
        delivery_id: &str,
        status: &str,
        attempts: i32,
        http_status: Option<i32>,
        provider_message_id: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<(), FormSubmissionError> {
        let delivery_owned = delivery_id.to_owned();
        let status_owned = status.to_owned();
        let provider_owned = provider_message_id.map(|s| s.chars().take(200).collect::<String>());
        let error_owned = error_message.map(|s| s.chars().take(512).collect::<String>());
        let completed = if matches!(status, "delivered" | "failed" | "skipped") {
            Some(laravel::now().timestamp())
        } else {
            None
        };

        db::transaction(async move |_tx| {
            if let Some(mut row) = FormDelivery::query()
                .filter(FormDelivery::delivery_id.eq(delivery_owned.as_str()))
                .first()
                .await?
            {
                update!(row {
                    status: status_owned,
                    attempts: attempts,
                    http_status: http_status,
                    provider_message_id: provider_owned,
                    error_message: error_owned,
                    completed_at: completed,
                })
                .await?;
            }
            Ok(())
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Builds a PII-safe aggregate summary for `form_handle` (counts by status, day, linked entry,
    /// and option histograms for `select`/`checkboxes`/`toggle`/rating `number` fields).
    pub async fn summarize_form(
        form_handle: &str,
        resolved_fields: &[ResolvedField],
    ) -> Result<FormSubmissionsSummary, FormSubmissionError> {
        let rows = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(form_handle))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let mut total_non_spam = 0u64;
        let mut by_status: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_day: BTreeMap<String, u64> = BTreeMap::new();
        let mut by_entry: BTreeMap<String, u64> = BTreeMap::new();
        let mut option_distributions: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();

        let aggregatable_fields: Vec<&ResolvedField> = resolved_fields
            .iter()
            .filter(|rf| {
                matches!(
                    rf.field.field_type,
                    FieldType::Select | FieldType::Checkboxes | FieldType::Toggle
                ) || (rf.field.field_type == FieldType::Number
                    && matches!(
                        rf.field
                            .config
                            .get("display")
                            .and_then(JsonValue::as_str),
                        Some("rating" | "scale")
                    ))
            })
            .collect();

        for row in rows {
            *by_status.entry(row.status.clone()).or_default() += 1;
            if row.status == "spam" {
                continue;
            }
            total_non_spam += 1;
            if let Ok(dt) = jiff_to_chrono(row.created_at) {
                *by_day.entry(dt.format("%Y-%m-%d").to_string()).or_default() += 1;
            }
            if let Some(eid) = row.entry_id.as_deref().filter(|s| !s.is_empty()) {
                *by_entry.entry(eid.to_owned()).or_default() += 1;
            }
            if let Ok(JsonValue::Object(map)) = serde_json::from_str::<JsonValue>(&row.data_json) {
                for rf in &aggregatable_fields {
                    let Some(val) = map.get(&rf.field.handle) else {
                        continue;
                    };
                    let bucket = option_distributions
                        .entry(rf.field.handle.clone())
                        .or_default();
                    match val {
                        JsonValue::String(s) if !s.is_empty() => {
                            *bucket.entry(s.clone()).or_default() += 1;
                        }
                        JsonValue::Bool(b) => {
                            *bucket.entry(b.to_string()).or_default() += 1;
                        }
                        JsonValue::Number(n) => {
                            *bucket.entry(n.to_string()).or_default() += 1;
                        }
                        JsonValue::Array(items) => {
                            for item in items {
                                if let Some(s) = item.as_str() {
                                    *bucket.entry(s.to_owned()).or_default() += 1;
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        Ok(FormSubmissionsSummary {
            form_handle: form_handle.to_owned(),
            total_non_spam,
            by_status,
            by_day,
            by_entry,
            option_distributions,
        })
    }

    /// Exports filtered submissions as a formula-injection-safe UTF-8 CSV string.
    pub async fn export_csv(
        form: &FormConfig,
        blueprint: Option<&Blueprint>,
        graph: &ContentGraph,
        params: SubmissionQueryParams,
    ) -> Result<String, FormSubmissionError> {
        Self::export_csv_with_options(form, blueprint, graph, params, false).await
    }

    /// Exports filtered submissions as a formula-injection-safe UTF-8 CSV string with optional PII redaction.
    pub async fn export_csv_with_options(
        form: &FormConfig,
        blueprint: Option<&Blueprint>,
        graph: &ContentGraph,
        mut params: SubmissionQueryParams,
        redact_pii: bool,
    ) -> Result<String, FormSubmissionError> {
        params.form_handle = form.handle.clone();
        params.page = 1;
        params.per_page = 100_000;
        let page = Self::query_submissions(params).await?;

        let field_handles: Vec<String> = blueprint
            .and_then(|bp| bp.resolve_fields(&graph.fieldsets, &graph.blocks).ok())
            .map(|rfs| rfs.into_iter().map(|rf| rf.field.handle).collect())
            .unwrap_or_default();

        let files = FormSubmissionFile::query()
            .filter(FormSubmissionFile::form_handle.eq(form.handle.as_str()))
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        let mut files_by_sub: HashMap<i64, Vec<FormSubmissionFile>> = HashMap::new();
        for f in files {
            if let Some(sid) = f.submission_id {
                files_by_sub.entry(sid).or_default().push(f);
            }
        }

        let mut headers = vec![
            "submission_id".to_owned(),
            "status".to_owned(),
            "created_at".to_owned(),
            "site".to_owned(),
            "entry_id".to_owned(),
            "origin_uri".to_owned(),
        ];
        headers.extend(field_handles.iter().cloned());

        let mut out = String::new();
        out.push_str(
            &headers
                .iter()
                .map(|h| escape_csv_cell(h))
                .collect::<Vec<_>>()
                .join(","),
        );
        out.push('\n');

        for item in &page.items {
            let mut cols = Vec::with_capacity(headers.len());
            cols.push(escape_csv_cell(&item.submission_id));
            cols.push(escape_csv_cell(&item.status));
            cols.push(escape_csv_cell(&item.created_at.to_rfc3339()));
            cols.push(escape_csv_cell(&item.site));
            cols.push(escape_csv_cell(item.entry_id.as_deref().unwrap_or("")));
            cols.push(escape_csv_cell(item.origin_uri.as_deref().unwrap_or("")));

            let sub_files = files_by_sub.get(&item.db_id);
            for handle in &field_handles {
                let lower_k = handle.to_ascii_lowercase();
                let is_email = lower_k.contains("email");
                let is_phone = lower_k.contains("phone") || lower_k.contains("tel");
                let mut cell = match item.data.get(handle) {
                    Some(JsonValue::String(s)) => {
                        // Replace file IDs with readable `original_name (file_id)` when matched.
                        if let Some(matched) = sub_files
                            .and_then(|list| list.iter().find(|f| f.file_id == *s))
                        {
                            format!("{} ({})", matched.original_name, matched.file_id)
                        } else {
                            s.clone()
                        }
                    }
                    Some(JsonValue::Bool(b)) => b.to_string(),
                    Some(JsonValue::Number(n)) => n.to_string(),
                    Some(JsonValue::Array(arr)) => arr
                        .iter()
                        .map(|v| match v {
                            JsonValue::String(s) => {
                                if let Some(matched) = sub_files
                                    .and_then(|list| list.iter().find(|f| f.file_id == *s))
                                {
                                    format!("{} ({})", matched.original_name, matched.file_id)
                                } else {
                                    s.clone()
                                }
                            }
                            other => other.to_string(),
                        })
                        .collect::<Vec<_>>()
                        .join("; "),
                    Some(JsonValue::Object(obj)) => serde_json::to_string(obj).unwrap_or_default(),
                    Some(JsonValue::Null) | None => String::new(),
                };
                if redact_pii && (is_email || is_phone || cell.contains('@')) {
                    cell = redact_pii_string(&cell, is_email, is_phone);
                }
                cols.push(escape_csv_cell(&cell));
            }
            out.push_str(&cols.join(","));
            out.push('\n');
        }

        Ok(out)
    }

    /// Exports filtered submissions as pretty JSON (with optional PII masking).
    pub async fn export_json(
        form: &FormConfig,
        mut params: SubmissionQueryParams,
        redact_pii: bool,
    ) -> Result<String, FormSubmissionError> {
        params.form_handle = form.handle.clone();
        params.page = 1;
        params.per_page = 100_000;
        let mut page = Self::query_submissions(params).await?;

        if redact_pii {
            for item in &mut page.items {
                item.ip_hash_or_addr = item.ip_hash_or_addr.as_ref().map(|_| "[redacted]".to_owned());
                for (k, v) in item.data.iter_mut() {
                    let lower_k = k.to_ascii_lowercase();
                    let is_email = lower_k.contains("email");
                    let is_phone = lower_k.contains("phone") || lower_k.contains("tel");
                    if let JsonValue::String(s) = v
                        && (is_email || is_phone || s.contains('@'))
                    {
                        *v = JsonValue::String(redact_pii_string(s, is_email, is_phone));
                    }
                }
            }
        }

        serde_json::to_string_pretty(&json!({
            "form": form.handle,
            "exported_at": Utc::now().to_rfc3339(),
            "total": page.total,
            "submissions": page.items,
        }))
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Prunes aged form submissions, expired spam rows, and orphaned ephemeral upload files
    /// according to each configured form's `privacy.retention_days` and `privacy.spam_retention_days`.
    pub async fn prune_retention(
        workspace_root: &Path,
        graph: &ContentGraph,
        dry_run: bool,
    ) -> Result<FormPruneSummary, FormSubmissionError> {
        Self::prune_retention_for_form(workspace_root, graph, None, dry_run).await
    }

    /// Prunes aged form submissions, optionally restricted to a single `form_handle_filter`.
    pub async fn prune_retention_for_form(
        workspace_root: &Path,
        graph: &ContentGraph,
        form_handle_filter: Option<&str>,
        dry_run: bool,
    ) -> Result<FormPruneSummary, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(FormPruneSummary {
                table_present: false,
                ..FormPruneSummary::default()
            });
        }

        let now = Utc::now();
        let uploads = FormUploadService::new(workspace_root);
        let mut summary = FormPruneSummary {
            table_present: true,
            ..FormPruneSummary::default()
        };

        for (handle, form) in &graph.forms {
            if let Some(target) = form_handle_filter
                && handle != target
            {
                continue;
            }
            // 1. Prune non-spam submissions past `privacy.retention_days`.
            if let Some(days) = form.privacy.retention_days
                && days > 0
            {
                let cutoff = chrono_to_jiff(now - Duration::days(i64::from(days)))
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
                let candidates = FormSubmission::query()
                    .filter(
                        FormSubmission::form_handle.eq(handle.as_str())
                            & FormSubmission::status.ne("spam")
                            & FormSubmission::created_at.lt(cutoff),
                    )
                    .get()
                    .await
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

                for row in candidates {
                    if dry_run {
                        summary.submissions_deleted += 1;
                    } else {
                        summary.files_deleted += uploads.delete_files_for_submission(row.id).await?;
                        row.delete()
                            .await
                            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
                        summary.submissions_deleted += 1;
                    }
                }
            }

            // 2. Prune spam submissions past `privacy.spam_retention_days`.
            if form.privacy.spam_retention_days > 0 {
                let spam_cutoff = chrono_to_jiff(
                    now - Duration::days(i64::from(form.privacy.spam_retention_days)),
                )
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
                let spam_candidates = FormSubmission::query()
                    .filter(
                        FormSubmission::form_handle.eq(handle.as_str())
                            & FormSubmission::status.eq("spam")
                            & FormSubmission::created_at.lt(spam_cutoff),
                    )
                    .get()
                    .await
                    .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

                for row in spam_candidates {
                    if dry_run {
                        summary.spam_deleted += 1;
                    } else {
                        summary.files_deleted += uploads.delete_files_for_submission(row.id).await?;
                        row.delete()
                            .await
                            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
                        summary.spam_deleted += 1;
                    }
                }
            }
        }

        // 3. Sweep expired/orphaned ephemeral email attachments.
        summary.ephemeral_files_deleted = uploads.prune_expired_ephemeral(dry_run).await?;
        Ok(summary)
    }
}

async fn count_active_submissions_inner(
    form_handle: &str,
    cap_mode: FormCapMode,
    entry_id: Option<&str>,
    window_start: Option<Timestamp>,
) -> laravel::Result<u64> {
    let mut query = FormSubmission::query().filter(
        FormSubmission::form_handle.eq(form_handle) & FormSubmission::status.ne("spam"),
    );

    if cap_mode == FormCapMode::PerEntry
        && let Some(eid) = entry_id
    {
        query = query.filter(FormSubmission::entry_id.eq(eid));
    }

    if let Some(start) = window_start {
        query = query.filter(FormSubmission::created_at.ge(start));
    }

    query.count().await
}

fn to_list_item(row: &FormSubmission, file_count: usize) -> SubmissionListItem {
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

fn file_to_dto(f: &FormSubmissionFile) -> SubmissionFileDto {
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

fn delivery_to_dto(d: &FormDelivery) -> SubmissionDeliveryDto {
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
        completed_at: d.completed_at.and_then(|ts| jiff_to_chrono(ts).ok()),
    }
}

fn note_to_dto(n: &FormSubmissionNote) -> SubmissionNoteDto {
    SubmissionNoteDto {
        id: n.id,
        user_id: n.user_id,
        author_name: n.author_name.clone(),
        body: n.body.clone(),
        created_at: jiff_to_chrono(n.created_at).unwrap_or_else(|_| Utc::now()),
    }
}
