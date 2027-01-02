//! SQL-backed Form Submissions repository (zero full-table RAM scans, atomic cap enforcement,
//! PostgreSQL-safe advisory locks & row locking, set-based mutations).

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use laravel::db::{self, FromRow};
use laravel::model::{create, update};
use laravel::time::Timestamp;
use serde_json::{Map, Value as JsonValue};
use stoke_core::models::{FormCapMode, FormConfig};
use ulid::Ulid;

use crate::compat::workflow::{chrono_to_jiff, jiff_to_chrono};
use crate::models::{FormDelivery, FormSubmission, FormSubmissionFile, FormSubmissionNote};
use crate::services::form_submissions::{
    CreateSubmissionInput, FormSubmissionCounts, FormSubmissionError, FormSubmissionService,
    SpamRescueOutcome, SubmissionDeliveryDto, SubmissionDetail, SubmissionPage,
    SubmissionQueryParams, VALID_SUBMISSION_STATUSES, build_search_text, cap_window_start,
    delivery_to_dto, file_to_dto, format_stored_ip, note_to_dto, to_list_item,
};
use crate::services::form_uploads::FormUploadService;

#[derive(Debug, FromRow)]
struct FormStatusCountRow {
    form_handle: String,
    status: String,
    cnt: i64,
    last_created_at: Option<Timestamp>,
}

#[derive(Debug, FromRow)]
struct StatusCountRow {
    status: String,
    cnt: i64,
    last_created_at: Option<Timestamp>,
}

#[derive(Debug, FromRow)]
struct DistinctEntryRow {
    entry_id: String,
}

fn apply_status_count(
    counts: &mut FormSubmissionCounts,
    status: &str,
    cnt: u64,
    last_created: Option<DateTime<Utc>>,
) {
    match status {
        "unread" => {
            counts.unread += cnt;
            counts.total += cnt;
        }
        "read" => {
            counts.read += cnt;
            counts.total += cnt;
        }
        "replied" => {
            counts.replied += cnt;
            counts.total += cnt;
        }
        "archived" => {
            counts.archived += cnt;
            counts.total += cnt;
        }
        "spam" => {
            counts.spam += cnt;
        }
        _ => {
            counts.total += cnt;
        }
    }
    if status != "spam"
        && let Some(ts) = last_created
        && counts.last_submitted_at.is_none_or(|prev| ts > prev)
    {
        counts.last_submitted_at = Some(ts);
    }
}

macro_rules! filtered_submission_query {
    ($params:expr) => {{
        let params: &SubmissionQueryParams = $params;
        let mut query = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(params.form_handle.as_str()));

        if let Some(ids) = params.ids.as_ref() {
            if ids.is_empty() {
                query = query.filter(FormSubmission::id.lt(0));
            } else {
                query = query.filter(FormSubmission::submission_id.is_in(ids.clone()));
            }
        }

        let status_filter = params
            .status
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        match status_filter.as_deref() {
            None | Some("all") | Some("inbox") => {
                query = query.filter(FormSubmission::status.ne("spam"));
            }
            Some("all_including_spam") => {}
            Some(st) => {
                query = query.filter(FormSubmission::status.eq(st));
            }
        }

        if let Some(eid) = params
            .entry_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query = query.filter(FormSubmission::entry_id.eq(eid));
        }

        if let Some(from) = params.from {
            let from_ts = chrono_to_jiff(from)
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
            query = query.filter(FormSubmission::created_at.ge(from_ts));
        }

        if let Some(to) = params.to {
            let to_ts = chrono_to_jiff(to)
                .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
            query = query.filter(FormSubmission::created_at.le(to_ts));
        }

        if let Some(needle) = params
            .search
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
        {
            query = query.filter(
                FormSubmission::search_text.contains(needle.as_str())
                    | FormSubmission::submission_id.contains(needle.as_str()),
            );
        }

        query
    }};
}

/// Fetches a keyset-paginated SQL chunk matching `params` strictly below `last_id` (descending).
pub(crate) async fn fetch_export_chunk(
    params: &SubmissionQueryParams,
    last_id: Option<i64>,
    chunk_size: u64,
) -> Result<Vec<FormSubmission>, FormSubmissionError> {
    let mut query = filtered_submission_query!(params);
    if let Some(cursor) = last_id {
        query = query.filter(FormSubmission::id.lt(cursor));
    }
    query
        .order_by(FormSubmission::id.desc())
        .limit(chunk_size)
        .get()
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
}

pub(crate) async fn count_files_for_submission_ids(
    submission_db_ids: &[i64],
) -> Result<HashMap<i64, usize>, FormSubmissionError> {
    if submission_db_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let files = FormSubmissionFile::query()
        .filter(FormSubmissionFile::submission_id.is_in(submission_db_ids.to_vec()))
        .get()
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
    let mut counts: HashMap<i64, usize> = HashMap::with_capacity(submission_db_ids.len());
    for f in files {
        if let Some(sid) = f.submission_id {
            *counts.entry(sid).or_default() += 1;
        }
    }
    Ok(counts)
}

impl FormSubmissionService {
    /// Counts active (non-spam) submissions for `form` within its active cap window.
    pub async fn count_active_in_window(
        form: &FormConfig,
        entry_id: Option<&str>,
        now: DateTime<Utc>,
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
        let window_start = cap_window_start(form.limits.cap_mode, now)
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
            .map(|ua| ua.trim().chars().take(255).collect::<String>())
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

        let tx_result = db::transaction(async move |tx| {
            // Enforce submission caps atomically inside the writable transaction for non-spam submissions.
            if !is_spam
                && cap_mode != FormCapMode::Unlimited
                && let Some(limit) = cap_count
            {
                if tx.driver() == laravel::db::Driver::Postgres {
                    let lock_key = match (cap_mode, entry_id.as_deref()) {
                        (FormCapMode::PerEntry, Some(eid)) => {
                            format!("stoke:form_cap:{form_handle}:{eid}")
                        }
                        _ => format!("stoke:form_cap:{form_handle}"),
                    };
                    // `pg_advisory_xact_lock` returns `void` — execute via `.statement()` (never `::int`).
                    db::query!(
                        tx,
                        "SELECT pg_advisory_xact_lock(hashtextextended({lock_key}, 0))"
                    )
                    .statement()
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
                    .lock_for_update()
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

    /// Computes aggregate counts across all forms via SQL `GROUP BY` (zero full-table RAM scan).
    pub async fn counts_by_form() -> Result<HashMap<String, FormSubmissionCounts>, FormSubmissionError>
    {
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

        let rows: Vec<FormStatusCountRow> = db::query!(
            "SELECT form_handle, status, COUNT(*) AS cnt, MAX(created_at) AS last_created_at \
             FROM form_submissions \
             GROUP BY form_handle, status"
        )
        .select_as::<FormStatusCountRow>()
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let mut map: HashMap<String, FormSubmissionCounts> = HashMap::new();
        for row in rows {
            let cnt = u64::try_from(row.cnt.max(0)).unwrap_or(0);
            let last_ts = row.last_created_at.and_then(|ts| jiff_to_chrono(ts).ok());
            let entry = map.entry(row.form_handle).or_default();
            apply_status_count(entry, &row.status, cnt, last_ts);
        }
        Ok(map)
    }

    /// Computes aggregate counts for a single form via SQL `GROUP BY`.
    pub async fn counts_for_form(
        form_handle: &str,
    ) -> Result<FormSubmissionCounts, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(FormSubmissionCounts::default());
        }

        let handle = form_handle.to_owned();
        let rows: Vec<StatusCountRow> = db::query!(
            "SELECT status, COUNT(*) AS cnt, MAX(created_at) AS last_created_at \
             FROM form_submissions \
             WHERE form_handle = {handle} \
             GROUP BY status"
        )
        .select_as::<StatusCountRow>()
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let mut counts = FormSubmissionCounts::default();
        for row in rows {
            let cnt = u64::try_from(row.cnt.max(0)).unwrap_or(0);
            let last_ts = row.last_created_at.and_then(|ts| jiff_to_chrono(ts).ok());
            apply_status_count(&mut counts, &row.status, cnt, last_ts);
        }
        Ok(counts)
    }

    /// Returns distinct non-null `entry_id` values present on submissions for `form_handle`.
    pub async fn distinct_entry_ids_for_form(
        form_handle: &str,
    ) -> Result<Vec<String>, FormSubmissionError> {
        let conn = db::default_connection()
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        if !conn
            .schema()
            .has_table("form_submissions")
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
        {
            return Ok(Vec::new());
        }
        let handle = form_handle.to_owned();
        let rows: Vec<DistinctEntryRow> = db::query!(
            "SELECT DISTINCT entry_id \
             FROM form_submissions \
             WHERE form_handle = {handle} AND entry_id IS NOT NULL AND entry_id <> '' \
             ORDER BY entry_id ASC \
             LIMIT 500"
        )
        .select_as::<DistinctEntryRow>()
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;
        Ok(rows.into_iter().map(|r| r.entry_id).collect())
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

    /// Queries paginated submissions for a form using indexed SQL `WHERE` + `LIMIT`/`OFFSET`
    /// and SQL `GROUP BY` status counts (zero full-table RAM scan).
    pub async fn query_submissions(
        params: SubmissionQueryParams,
    ) -> Result<SubmissionPage, FormSubmissionError> {
        let page = params.page.max(1);
        let per_page = params.per_page.clamp(1, 200);
        let offset = params
            .offset
            .unwrap_or_else(|| (page - 1).saturating_mul(per_page));

        let counts = Self::counts_for_form(&params.form_handle).await?;
        let total = filtered_submission_query!(&params)
            .count()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let slice = filtered_submission_query!(&params)
            .order_by(FormSubmission::id.desc())
            .limit(per_page as u64)
            .offset(offset as u64)
            .get()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let db_ids: Vec<i64> = slice.iter().map(|r| r.id).collect();
        let file_counts = count_files_for_submission_ids(&db_ids).await?;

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

    /// Loads one submission's complete detail including files, deliveries, notes, and indexed
    /// `prev`/`next` neighbor IDs (two `LIMIT 1` queries, zero full-table scan).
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

        // List order is `id DESC`, so:
        // - `prev` (newer item above in list) has `id > row.id ORDER BY id ASC LIMIT 1`
        // - `next` (older item below in list) has `id < row.id ORDER BY id DESC LIMIT 1`
        let is_spam = row.status == "spam";
        let mut prev_q = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(form_handle) & FormSubmission::id.gt(row.id));
        let mut next_q = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq(form_handle) & FormSubmission::id.lt(row.id));
        if is_spam {
            prev_q = prev_q.filter(FormSubmission::status.eq("spam"));
            next_q = next_q.filter(FormSubmission::status.eq("spam"));
        } else {
            prev_q = prev_q.filter(FormSubmission::status.ne("spam"));
            next_q = next_q.filter(FormSubmission::status.ne("spam"));
        }

        let prev_submission_id = prev_q
            .order_by(FormSubmission::id.asc())
            .limit(1)
            .first()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
            .map(|r| r.submission_id);
        let next_submission_id = next_q
            .order_by(FormSubmission::id.desc())
            .limit(1)
            .first()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))?
            .map(|r| r.submission_id);

        let files = files_raw.iter().map(file_to_dto).collect::<Vec<_>>();
        let deliveries = deliveries_raw.iter().map(delivery_to_dto).collect();
        let notes = notes_raw.iter().map(note_to_dto).collect();
        let submission = to_list_item(&row, files.len());

        Ok(Some(SubmissionDetail {
            submission,
            user_agent: row.user_agent,
            connect_dispatched_at: row
                .connect_dispatched_at
                .and_then(|ts| jiff_to_chrono(ts).ok()),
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
                .lock_for_update()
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

    /// Updates the status of multiple submissions in a single set-based SQL transaction (deduplicated).
    pub async fn bulk_update_status(
        form_handle: &str,
        submission_ids: &[String],
        next_status: &str,
    ) -> Result<u64, FormSubmissionError> {
        let normalized = next_status.trim().to_ascii_lowercase();
        if !VALID_SUBMISSION_STATUSES.contains(&normalized.as_str()) {
            return Err(FormSubmissionError::InvalidStatus { status: normalized });
        }
        let mut unique_ids: Vec<String> = Vec::with_capacity(submission_ids.len());
        let mut seen = std::collections::HashSet::with_capacity(submission_ids.len());
        for raw in submission_ids {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                unique_ids.push(trimmed.to_owned());
            }
        }
        if unique_ids.is_empty() {
            return Ok(0);
        }

        let form_owned = form_handle.to_owned();
        db::transaction(async move |_tx| {
            let rows = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::submission_id.is_in(unique_ids),
                )
                .lock_for_update()
                .get()
                .await?;
            let mut updated = 0u64;
            for mut row in rows {
                update!(row {
                    status: normalized.clone(),
                })
                .await?;
                updated += 1;
            }
            Ok(updated)
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Rescues a quarantined spam submission ("Not spam") inside a locked SQL transaction.
    ///
    /// Uses `.lock_for_update()` (PostgreSQL row lock; `BEGIN IMMEDIATE` on SQLite) so concurrent
    /// rescue clicks can never both claim `connect_dispatched_at: None -> Some(now)`.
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
                .lock_for_update()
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

    /// Deletes a submission inside a SQL transaction FIRST, then removes its physical upload
    /// files after commit (so a DB failure never destroys active attachment bytes).
    pub async fn delete_submission(
        uploads: &FormUploadService,
        form_handle: &str,
        submission_id: &str,
    ) -> Result<bool, FormSubmissionError> {
        let form_owned = form_handle.to_owned();
        let sub_owned = submission_id.to_owned();

        let deleted_paths: Option<Vec<String>> = db::transaction(async move |_tx| {
            let Some(row) = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::submission_id.eq(sub_owned.as_str()),
                )
                .lock_for_update()
                .first()
                .await?
            else {
                return Ok(None);
            };
            let files = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::submission_id.eq(row.id)
                        & FormSubmissionFile::deleted_at.is_null(),
                )
                .get()
                .await?;
            let paths: Vec<String> = files.into_iter().map(|f| f.stored_path).collect();
            row.delete().await?;
            Ok(Some(paths))
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        let Some(paths) = deleted_paths else {
            return Ok(false);
        };
        if !paths.is_empty()
            && let Err(err) = uploads.remove_physical_files_batch(&paths).await
        {
            tracing::warn!(error = %err, count = paths.len(), "failed removing physical form uploads after submission delete");
        }
        Ok(true)
    }

    /// Deletes multiple submissions inside a single transaction (deduplicated) and then cleans up
    /// their physical upload files.
    pub async fn bulk_delete(
        uploads: &FormUploadService,
        form_handle: &str,
        submission_ids: &[String],
    ) -> Result<u64, FormSubmissionError> {
        let mut unique_ids: Vec<String> = Vec::with_capacity(submission_ids.len());
        let mut seen = std::collections::HashSet::with_capacity(submission_ids.len());
        for raw in submission_ids {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                unique_ids.push(trimmed.to_owned());
            }
        }
        if unique_ids.is_empty() {
            return Ok(0);
        }

        let form_owned = form_handle.to_owned();
        let (deleted_count, stored_paths): (u64, Vec<String>) = db::transaction(async move |_tx| {
            let rows = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::submission_id.is_in(unique_ids),
                )
                .lock_for_update()
                .get()
                .await?;
            if rows.is_empty() {
                return Ok((0, Vec::new()));
            }
            let db_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
            let files = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::submission_id.is_in(db_ids.clone())
                        & FormSubmissionFile::deleted_at.is_null(),
                )
                .get()
                .await?;
            let paths: Vec<String> = files.into_iter().map(|f| f.stored_path).collect();
            let deleted_count = db_ids.len() as u64;
            let _ = FormSubmission::query()
                .filter(FormSubmission::id.is_in(db_ids))
                .delete()
                .await?;
            Ok((deleted_count, paths))
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        if !stored_paths.is_empty()
            && let Err(err) = uploads.remove_physical_files_batch(&stored_paths).await
        {
            tracing::warn!(error = %err, count = stored_paths.len(), "failed removing physical form uploads after bulk delete");
        }
        Ok(deleted_count)
    }

    /// Empties all quarantined spam submissions for `form_handle` transactionally, then cleans up
    /// their physical files.
    pub async fn empty_spam(
        uploads: &FormUploadService,
        form_handle: &str,
    ) -> Result<u64, FormSubmissionError> {
        let form_owned = form_handle.to_owned();
        let (deleted_count, stored_paths): (u64, Vec<String>) = db::transaction(async move |_tx| {
            let spam_rows = FormSubmission::query()
                .filter(
                    FormSubmission::form_handle.eq(form_owned.as_str())
                        & FormSubmission::status.eq("spam"),
                )
                .lock_for_update()
                .get()
                .await?;
            if spam_rows.is_empty() {
                return Ok((0, Vec::new()));
            }
            let db_ids: Vec<i64> = spam_rows.iter().map(|r| r.id).collect();
            let files = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::submission_id.is_in(db_ids.clone())
                        & FormSubmissionFile::deleted_at.is_null(),
                )
                .get()
                .await?;
            let paths: Vec<String> = files.into_iter().map(|f| f.stored_path).collect();
            let deleted_count = db_ids.len() as u64;
            let _ = FormSubmission::query()
                .filter(
                    FormSubmission::id.is_in(db_ids) & FormSubmission::status.eq("spam"),
                )
                .delete()
                .await?;
            Ok((deleted_count, paths))
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        if !stored_paths.is_empty()
            && let Err(err) = uploads.remove_physical_files_batch(&stored_paths).await
        {
            tracing::warn!(error = %err, count = stored_paths.len(), "failed removing physical spam uploads");
        }
        Ok(deleted_count)
    }

    /// Deletes ALL submissions, deliveries, notes, and private upload files belonging to `form_handle`.
    pub async fn delete_all_for_form(
        uploads: &FormUploadService,
        form_handle: &str,
    ) -> Result<u64, FormSubmissionError> {
        let form_owned = form_handle.to_owned();
        let (deleted_subs, stored_paths): (u64, Vec<String>) = db::transaction(async move |_tx| {
            let files = FormSubmissionFile::query()
                .filter(
                    FormSubmissionFile::form_handle.eq(form_owned.as_str())
                        & FormSubmissionFile::deleted_at.is_null(),
                )
                .get()
                .await?;
            let paths: Vec<String> = files.into_iter().map(|f| f.stored_path).collect();

            let submission_count = FormSubmission::query()
                .filter(FormSubmission::form_handle.eq(form_owned.as_str()))
                .count()
                .await?;
            let _ = FormSubmissionFile::query()
                .filter(FormSubmissionFile::form_handle.eq(form_owned.as_str()))
                .delete()
                .await?;
            let _ = FormDelivery::query()
                .filter(FormDelivery::form_handle.eq(form_owned.as_str()))
                .delete()
                .await?;
            let _ = FormSubmission::query()
                .filter(FormSubmission::form_handle.eq(form_owned.as_str()))
                .delete()
                .await?;
            Ok((submission_count, paths))
        })
        .await
        .map_err(|e| FormSubmissionError::Database(e.to_string()))?;

        if !stored_paths.is_empty()
            && let Err(err) = uploads.remove_physical_files_batch(&stored_paths).await
        {
            tracing::warn!(error = %err, count = stored_paths.len(), "failed removing physical form uploads on form delete");
        }
        Ok(deleted_subs)
    }

    /// Returns the most recent [`SubmissionDeliveryDto`] per `(channel, rule_id)` for `form_handle`.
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
            map.entry(key).or_insert_with(|| delivery_to_dto(&d));
        }
        Ok(map)
    }

    /// Counts unread submissions strictly across the given visible form handles.
    pub async fn unread_count_for_forms(form_handles: &[String]) -> Result<u64, FormSubmissionError> {
        if form_handles.is_empty() {
            return Ok(0);
        }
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
            .filter(
                FormSubmission::form_handle.is_in(form_handles.to_vec())
                    & FormSubmission::status.eq("unread"),
            )
            .count()
            .await
            .map_err(|e| FormSubmissionError::Database(e.to_string()))
    }

    /// Records a newly queued Connect delivery row inside a SQL transaction, honoring
    /// `idempotency_key` deduplication (returns `Ok(None)` on duplicate key or PG unique violation).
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

        let res = db::transaction(async move |_tx| {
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
        .await;

        match res {
            Ok(opt) => Ok(opt),
            Err(err) if db::is_unique_violation(&err) => Ok(None),
            Err(err) => Err(FormSubmissionError::Database(err.to_string())),
        }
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
                .lock_for_update()
                .first()
                .await?
            {
                if row.status == "delivered" && status_owned != "delivered" {
                    return Ok(());
                }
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
