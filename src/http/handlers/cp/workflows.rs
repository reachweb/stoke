//! Control Panel Editorial Approval & Scheduled Publishing Workflow Handlers (`T5.4`).
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + session + CSRF):
//! - `POST /cp/collections/{handle}/entries/{id}/publish`       — Publish now (`entries.publish`)
//! - `POST /cp/collections/{handle}/entries/{id}/schedule`      — Schedule or reschedule (`entries.publish`)
//! - `POST /cp/collections/{handle}/entries/{id}/draft`         — Revert to draft / cancel schedule & review (`entries.edit` or `entries.publish`)
//! - `POST /cp/collections/{handle}/entries/{id}/submit-review` — Assign reviewer & start `EditorialApprovalWorkflow` (`entries.edit`)
//! - `POST /cp/reviews/{id}/decide`                             — Approve & publish or request changes with required feedback (fail-closed reviewer/RBAC check)
//! - `POST /cp/workflows/{run_id}/retry`                        — Requeue a failed durable workflow run (fail-closed RBAC + `AuditLog`)

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use chrono::{DateTime, Utc};
use laravel::auth::Authenticated;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::Inertia;
use laravel::model::{create, update};
use laravel::routing::Params;
use laravel::time::Timestamp;
use laravel::workflow::RunId;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::schema::{CoercionOptions, EntryStatus};
use stoke_core::store::{ContentGraph, StoreError, UpsertEntryInput};

use crate::ai::ensure_daily_budget_available;
use crate::compat::ai::{
    AiCapability, ensure_ai_alt_text_enabled, ensure_ai_capability, resolve_live_ai_config,
};
use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::compat::workflow::{
    WorkflowController, WorkflowRunStatus, chrono_to_jiff, jiff_to_chrono, review_token,
};
use crate::http::handlers::cp::ai_inbox::AI_INBOX_VIEW_PERMISSIONS;
use crate::http::handlers::cp::ai_proposals::{user_can_view_assets, user_can_view_collection};
use crate::http::handlers::cp::ai_shared::{
    AI_BULK_RATE_LIMIT_ACTION, bulk_ai_rate_limit_rpm, enforce_ai_rate_limit,
};
use crate::http::handlers::cp::entries::{
    broadcast_entry_saved, build_etag_conflict_response, entry_display_title, forbidden_response,
    format_relative_time, json_map_to_field_values, json_no_store, load_user_roles,
    map_store_error_to_field_errors, not_found_response, record_cp_audit, resolve_expected_etag,
    resolve_explicit_blueprint_for_collection, roles_allow_any, roles_allow_permission,
    status_slug, wants_json_api,
};
use crate::http::handlers::cp::revisions::{
    delete_user_autosave, record_entry_revision_best_effort,
};
use crate::http::handlers::cp::shared::initials_for_name;
use crate::http::handlers::cp::sites::sync_origin_entry_lineage;
use crate::models::{EditorialReview, EntrySchedule, Revision, Role, User};
use crate::state::AppState;
use crate::workflows::{
    AI_BULK_ALT_TEXT_WORKFLOW_NAME, AI_BULK_SEO_WORKFLOW_NAME, AI_EDITORIAL_TASK_WORKFLOW_NAME,
    AI_TASK_ADMIN_PERMISSIONS, EditorialApprovalWorkflow, ReviewDecision, ScheduledPublishWorkflow,
    apply_review_decision_idempotent, broadcast_review_updated, cancel_active_schedule_for_entry,
    delete_active_schedule_in_tx,
};

pub(crate) const MAX_NOTE_CHARS: usize = 500;
const MAX_FEEDBACK_CHARS: usize = 4_000;

// ============================================================================
// Wire DTOs (shared with `Entries/Edit.tsx` & `PublishPopover.tsx`)
// ============================================================================

/// Active schedule summary projected onto `EntryEditorPayloadDto`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryScheduleDto {
    pub schedule_nonce: String,
    pub scheduled_at: String,
    pub scheduled_label: String,
    pub workflow_run_id: Option<String>,
}

/// Editorial review card & reviewer-decision metadata projected onto `EntryEditorPayloadDto`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EditorialReviewSummaryDto {
    pub id: i64,
    pub status: String,
    pub workflow_run_id: Option<String>,
    pub author_id: Option<i64>,
    pub author_name: String,
    pub author_initials: String,
    pub reviewer_id: Option<i64>,
    pub reviewer_name: Option<String>,
    pub reviewer_initials: Option<String>,
    pub note: Option<String>,
    pub feedback: Option<String>,
    pub created_at: String,
    pub created_relative: String,
    pub decided_at: Option<String>,
    pub is_current_user_reviewer: bool,
    pub can_decide: bool,
    pub base_etag: Option<String>,
    pub base_revision_id: Option<i64>,
    pub since_label: Option<String>,
}

/// Candidate reviewer option shown in `PublishPopover.tsx` (`frame:qiawk7eah0`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewerOptionDto {
    pub id: i64,
    pub name: String,
    pub email: String,
    pub initials: String,
    pub role: String,
}

// ============================================================================
// Request Payloads
// ============================================================================

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct OptionalEntryUpdateFields {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    blueprint: Option<String>,
    #[serde(default)]
    data: Option<Map<String, Value>>,
    #[serde(default, alias = "body_markdown")]
    body_markdown: Option<String>,
    #[serde(default, alias = "expected_etag")]
    expected_etag: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PublishNowPayload {
    #[serde(flatten)]
    entry_fields: OptionalEntryUpdateFields,
    #[serde(default, alias = "published_at")]
    published_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScheduleEntryPayload {
    #[serde(alias = "publish_at", alias = "scheduledAt", alias = "scheduled_at")]
    publish_at: String,
    #[serde(flatten)]
    entry_fields: OptionalEntryUpdateFields,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RevertToDraftPayload {
    #[serde(flatten)]
    entry_fields: OptionalEntryUpdateFields,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SubmitReviewPayload {
    #[serde(default, alias = "reviewer_id")]
    reviewer_id: Option<i64>,
    #[serde(default, alias = "notes")]
    note: Option<String>,
    #[serde(flatten)]
    entry_fields: OptionalEntryUpdateFields,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecideReviewPayload {
    decision: String,
    #[serde(default, alias = "notes")]
    feedback: Option<String>,
}

// ============================================================================
// Editor Projection & Shared Helpers
// ============================================================================

/// Formats a scheduled UTC timestamp for the popover banner (`"Dec 24, 09:00 UTC"`).
#[must_use]
pub(crate) fn format_schedule_banner_label(dt: DateTime<Utc>) -> String {
    format!("{} UTC", dt.format("%b %d, %H:%M"))
}

/// Checks whether `user` (with `roles`) is authorized to decide `review` fail-closed.
///
/// Requires super-admin, OR `entries.publish` on `review.collection` PLUS:
/// - For MCP-authored reviews (`review.author_id.is_none()`): explicit assignment
///   (`review.reviewer_id == Some(user.id)`) OR one of `reviews.approve`, `reviews.manage`,
///   `ai.manage`, `settings.manage` (matching `user_can_decide_ai_review` in `ai_inbox.rs`).
/// - For human-authored reviews (`review.author_id.is_some()`): explicit assignment
///   (`review.reviewer_id == Some(user.id)`), OR `reviews.approve` / `reviews.manage`, OR no
///   specific assignee (`review.reviewer_id.is_none()`).
pub(crate) fn user_can_decide_review(user: &User, roles: &[Role], review: &EditorialReview) -> bool {
    if user.is_super_admin {
        return true;
    }
    let can_publish = roles_allow_permission(user, roles, "entries.publish", Some(&review.collection));
    if !can_publish {
        return false;
    }
    let is_assigned = review.reviewer_id == Some(user.id);
    if review.author_id.is_none() || review.workflow_run_id.is_none() {
        let can_decide_ai = roles_allow_any(
            user,
            roles,
            &["reviews.approve", "reviews.manage", "ai.manage", "settings.manage"],
            None,
        );
        return is_assigned || can_decide_ai;
    }
    let can_approve_any = roles_allow_any(user, roles, &["reviews.approve", "reviews.manage"], None);
    is_assigned || can_approve_any || review.reviewer_id.is_none()
}

/// Checks whether a candidate reviewer user is permitted to review/publish entries in `collection`.
pub(crate) async fn user_is_eligible_reviewer(candidate: &User, collection: &str) -> bool {
    if candidate.is_super_admin {
        return true;
    }
    let roles = load_user_roles(candidate).await;
    roles_allow_permission(candidate, &roles, "entries.publish", Some(collection))
        || roles_allow_any(candidate, &roles, &["reviews.approve", "reviews.manage"], None)
}

/// Lists eligible reviewers for `collection` (sanitized: zero credentials or secret fields).
pub(crate) async fn load_eligible_reviewers(collection: &str) -> Vec<ReviewerOptionDto> {
    let Ok(users) = User::query().with(User::roles).get().await else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for candidate in users {
        let roles = candidate
            .roles
            .try_loaded()
            .map(<[Role]>::to_vec)
            .unwrap_or_default();
        let eligible = candidate.is_super_admin
            || roles_allow_permission(&candidate, &roles, "entries.publish", Some(collection))
            || roles_allow_any(&candidate, &roles, &["reviews.approve", "reviews.manage"], None);
        if !eligible {
            continue;
        }
        let role_label = if candidate.is_super_admin {
            "Admin".to_owned()
        } else {
            roles
                .first()
                .map(|r| r.title.clone())
                .unwrap_or_else(|| "Editor".to_owned())
        };
        out.push(ReviewerOptionDto {
            id: candidate.id,
            initials: initials_for_name(&candidate.name),
            name: candidate.name,
            email: candidate.email,
            role: role_label,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
    out
}

#[derive(db::FromRow)]
struct RevisionCreatedAtRow {
    id: i64,
    created_at: Timestamp,
}

fn entry_reviews_query(
    entry_id: &str,
    site: &str,
    status: Option<&str>,
    statuses: Option<&[&str]>,
) -> laravel::db::Builder<EditorialReview> {
    let status_filter = db::any_present([
        EditorialReview::status.eq_if_some(status),
        statuses.map(|list| EditorialReview::status.is_in(list.iter().copied())),
    ]);

    EditorialReview::query()
        .filter(EditorialReview::entry_id.eq(entry_id))
        .filter(EditorialReview::site.eq(site))
        .filter(status_filter)
        .with(EditorialReview::author)
        .with(EditorialReview::reviewer)
        .order_by(EditorialReview::id.desc())
}

async fn load_revision_timestamps(ids: &[i64]) -> HashMap<i64, Timestamp> {
    let unique: Vec<i64> = ids.iter().copied().collect::<HashSet<i64>>().into_iter().collect();
    if unique.is_empty() {
        return HashMap::new();
    }

    db::table("revisions")
        .select((Revision::id, Revision::created_at))
        .filter(Revision::id.is_in(unique))
        .get::<RevisionCreatedAtRow>()
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|row| (row.id, row.created_at))
        .collect()
}

fn project_review_summary(
    review: &EditorialReview,
    current_user: &User,
    current_roles: &[Role],
    revision_timestamps: &HashMap<i64, Timestamp>,
) -> EditorialReviewSummaryDto {
    let now = Utc::now();
    let created_dt = jiff_to_chrono(review.created_at).unwrap_or(now);
    let decided_at = review
        .decided_at
        .and_then(|ts| jiff_to_chrono(ts).ok())
        .map(|dt| dt.to_rfc3339());

    let author_name = match review.author_id {
        Some(_) => review
            .author
            .try_loaded()
            .and_then(|u| u.as_ref())
            .map(|u| u.name.clone())
            .unwrap_or_else(|| "Editor".to_owned()),
        None => "MCP Agent".to_owned(),
    };

    let reviewer_name = review
        .reviewer_id
        .and_then(|_| review.reviewer.try_loaded().and_then(|u| u.as_ref()))
        .map(|u| u.name.clone());

    let since_label = review
        .base_revision_id
        .and_then(|rev_id| revision_timestamps.get(&rev_id).copied())
        .and_then(|ts| jiff_to_chrono(ts).ok())
        .map(|dt| format!("since {} snapshot", dt.format("%b %d")));

    EditorialReviewSummaryDto {
        id: review.id,
        status: review.status.clone(),
        workflow_run_id: review.workflow_run_id.clone(),
        author_id: review.author_id,
        author_initials: initials_for_name(&author_name),
        author_name,
        reviewer_id: review.reviewer_id,
        reviewer_initials: reviewer_name.as_deref().map(initials_for_name),
        reviewer_name,
        note: review.notes.clone(),
        feedback: review.feedback.clone(),
        created_at: created_dt.to_rfc3339(),
        created_relative: format_relative_time(created_dt, now),
        decided_at,
        is_current_user_reviewer: review.reviewer_id == Some(current_user.id),
        can_decide: review.status == "in_review"
            && user_can_decide_review(current_user, current_roles, review),
        base_etag: review.base_etag.clone(),
        base_revision_id: review.base_revision_id,
        since_label,
    }
}

/// Loads active schedule, active `in_review` editorial review, and latest feedback review for
/// `Entries/Edit.tsx` (`T5.4`).
pub(crate) async fn load_entry_workflow_context(
    entry_id: &str,
    site: &str,
    user: &User,
    roles: &[Role],
) -> (
    Option<EntryScheduleDto>,
    Option<EditorialReviewSummaryDto>,
    Option<EditorialReviewSummaryDto>,
) {
    let active_schedule = EntrySchedule::query()
        .filter(EntrySchedule::entry_id.eq(entry_id))
        .filter(EntrySchedule::site.eq(site))
        .first()
        .await
        .ok()
        .flatten()
        .map(|row| {
            let dt = jiff_to_chrono(row.scheduled_at).unwrap_or_else(|_| Utc::now());
            EntryScheduleDto {
                schedule_nonce: row.schedule_nonce,
                scheduled_at: dt.to_rfc3339(),
                scheduled_label: format_schedule_banner_label(dt),
                workflow_run_id: row.workflow_run_id,
            }
        });

    // Push `in_review` and `rejected` + non-empty feedback filtering, ordering, limits, and
    // eager-loaded `author`/`reviewer` relations directly into SQL (zero full scans or N+1s).
    let active_row = entry_reviews_query(entry_id, site, Some("in_review"), None)
        .first()
        .await
        .ok()
        .flatten();

    let feedback_row = entry_reviews_query(entry_id, site, Some("rejected"), None)
        .filter(EditorialReview::feedback.is_not_null() & EditorialReview::feedback.ne(""))
        .limit(10)
        .get()
        .await
        .ok()
        .and_then(|rows| {
            rows.into_iter()
                .find(|r| r.feedback.as_deref().is_some_and(|f| !f.trim().is_empty()))
        });

    let rev_ids: Vec<i64> = [active_row.as_ref(), feedback_row.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|row| row.base_revision_id)
        .collect();
    let revision_timestamps = load_revision_timestamps(&rev_ids).await;

    let active_review = active_row
        .as_ref()
        .map(|row| project_review_summary(row, user, roles, &revision_timestamps));
    let latest_feedback_review = feedback_row
        .as_ref()
        .map(|row| project_review_summary(row, user, roles, &revision_timestamps));

    (active_schedule, active_review, latest_feedback_review)
}

/// Metadata for an `editorial_reviews` row cancelled inside a database transaction so workflow
/// cancellation and Reverb broadcast run strictly after commit.
#[derive(Debug, Clone)]
pub(crate) struct CancelledReviewNotice {
    pub review_id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub reviewer_id: Option<i64>,
    pub workflow_run_id: Option<String>,
}

/// Executes `tx_body` inside a `BEGIN IMMEDIATE` transaction (on SQLite) observed via
/// [`db::observe_transaction`] / [`db::Transaction::observe`], returning both the closure output
/// and the observed [`db::TransactionOutcome`] (`None` only when nested inside an outer savepoint).
pub async fn execute_observed_transaction<T, F>(
    tx_body: F,
) -> laravel::Result<(T, Option<db::TransactionOutcome>)>
where
    F: AsyncFnOnce(&mut db::Transaction<'_>) -> laravel::Result<T>,
{
    let observer_slot: Arc<Mutex<Option<db::TransactionObserver>>> = Arc::new(Mutex::new(None));
    let slot_for_tx = Arc::clone(&observer_slot);

    let result = Box::pin(db::transaction(async move |tx| {
        let observer = db::observe_transaction().unwrap_or_else(|| tx.observe());
        *slot_for_tx.lock().unwrap_or_else(PoisonError::into_inner) = Some(observer);
        Box::pin(tx_body(tx)).await
    }))
    .await?;

    let outcome = observer_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .and_then(|observer| observer.outcome());

    Ok((result, outcome))
}

/// Runs `tx_body` inside a `BEGIN IMMEDIATE` transaction (on SQLite) observed via
/// [`db::observe_transaction`] / [`db::Transaction::observe`], invoking `on_commit` strictly
/// after [`db::TransactionOutcome::Committed`].
///
/// - For root transactions (including `refresh_database()` test runs), `observer.outcome()` is
///   already `Some(Committed)` when `db::transaction` returns, so `on_commit` completes
///   synchronously before the caller returns.
/// - When nested inside an enclosing transaction savepoint (`observer.outcome()` is `None`),
///   defers `on_commit` through [`db::after_commit`] gated on
///   `observer.wait().await == TransactionOutcome::Committed` so it never deadlocks and is
///   discarded cleanly if the outer transaction rolls back.
/// - On rollback or error, `on_commit` is never called.
pub async fn run_observed_transaction<T, P, F, C, CFut>(
    tx_body: F,
    on_commit: C,
) -> laravel::Result<T>
where
    P: Send + 'static,
    F: AsyncFnOnce(&mut db::Transaction<'_>) -> laravel::Result<(T, P)>,
    C: FnOnce(P) -> CFut + Send + 'static,
    CFut: Future<Output = ()> + Send + 'static,
{
    let observer_slot: Arc<Mutex<Option<db::TransactionObserver>>> = Arc::new(Mutex::new(None));
    let payload_slot: Arc<Mutex<Option<P>>> = Arc::new(Mutex::new(None));
    let slot_for_tx = Arc::clone(&observer_slot);
    let payload_for_tx = Arc::clone(&payload_slot);

    let tx_result = Box::pin(db::transaction(async move |tx| {
        let observer = db::observe_transaction().unwrap_or_else(|| tx.observe());
        *slot_for_tx.lock().unwrap_or_else(PoisonError::into_inner) = Some(observer);
        let (value, post_commit_payload) = Box::pin(tx_body(tx)).await?;
        *payload_for_tx
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(post_commit_payload);
        Ok::<T, laravel::Error>(value)
    }))
    .await;

    let observer = observer_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    let post_commit_payload = payload_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();

    match tx_result {
        Ok(result) => {
            if let Some(payload) = post_commit_payload {
                match observer.as_ref().and_then(db::TransactionObserver::outcome) {
                    Some(db::TransactionOutcome::Committed) => {
                        Box::pin(on_commit(payload)).await;
                    }
                    None => {
                        if let Some(observer) = observer {
                            db::after_commit(move || async move {
                                if observer.wait().await == db::TransactionOutcome::Committed {
                                    Box::pin(on_commit(payload)).await;
                                }
                                Ok(())
                            })
                            .await?;
                        }
                    }
                    Some(db::TransactionOutcome::RolledBack | db::TransactionOutcome::Unknown) => {}
                }
            }
            Ok(result)
        }
        Err(err) => {
            // If `db::transaction` returned an error AFTER the underlying SQL transaction already
            // committed (for example `db::AfterCommitError` from a registered `after_commit` hook),
            // still execute `on_commit` before propagating `err`.
            if observer.as_ref().and_then(db::TransactionObserver::outcome)
                == Some(db::TransactionOutcome::Committed)
                && let Some(payload) = post_commit_payload
            {
                Box::pin(on_commit(payload)).await;
            }
            Err(err)
        }
    }
}

/// Marks all currently open `in_review` rows for `(entry_id, site)` as `cancelled` inside the
/// active database transaction, returning notices for post-commit workflow cancel and broadcast.
pub(crate) async fn cancel_open_reviews_in_tx(
    entry_id: &str,
    site: &str,
) -> laravel::Result<Vec<CancelledReviewNotice>> {
    let open_reviews = EditorialReview::query()
        .filter(EditorialReview::entry_id.eq(entry_id))
        .filter(EditorialReview::site.eq(site))
        .filter(EditorialReview::status.eq("in_review"))
        .get()
        .await?;

    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let mut cancelled = Vec::with_capacity(open_reviews.len());

    for mut row in open_reviews {
        let notice = CancelledReviewNotice {
            review_id: row.id,
            entry_id: row.entry_id.clone(),
            collection: row.collection.clone(),
            site: row.site.clone(),
            reviewer_id: row.reviewer_id,
            workflow_run_id: row.workflow_run_id.clone(),
        };
        update!(row {
            status: "cancelled",
            decided_at: Some(now_ts),
        })
        .await?;
        cancelled.push(notice);
    }

    Ok(cancelled)
}

/// Best-effort cancels superseded workflow runs and broadcasts `EditorialReviewUpdated` strictly
/// after a transaction commits.
pub(crate) async fn finalize_cancelled_reviews_post_commit(
    notices: Vec<CancelledReviewNotice>,
    reason: &str,
) {
    for notice in notices {
        let _ =
            WorkflowController::cancel_by_id_str(notice.workflow_run_id.as_deref(), reason).await;
        broadcast_review_updated(
            notice.review_id,
            &notice.entry_id,
            &notice.collection,
            &notice.site,
            "cancelled",
            notice.reviewer_id,
        )
        .await;
    }
}

/// Cancels any currently pending `in_review` rows for `(entry_id, site)` inside an observed
/// transaction so broadcasts and workflow cancellations run strictly after commit.
pub(crate) async fn cancel_open_reviews_for_entry(
    entry_id: &str,
    site: &str,
    reason: &str,
) -> laravel::Result<usize> {
    let entry_id_owned = entry_id.to_owned();
    let site_owned = site.to_owned();
    let reason_owned = reason.to_owned();

    run_observed_transaction(
        async move |_tx| {
            let notices = cancel_open_reviews_in_tx(&entry_id_owned, &site_owned).await?;
            let count = notices.len();
            Ok((count, notices))
        },
        move |notices| async move {
            finalize_cancelled_reviews_post_commit(notices, &reason_owned).await;
        },
    )
    .await
}

pub(crate) fn current_wall_utc() -> DateTime<Utc> {
    jiff_to_chrono(laravel::now().timestamp()).unwrap_or_else(|_| Utc::now())
}

/// Metadata returned when creating an `EntrySchedule` + `ScheduledPublishWorkflow` for a newly
/// created `Scheduled` entry (`POST /cp/collections/{handle}`).
#[derive(Debug, Clone)]
pub(crate) struct CreatedScheduleSummary {
    pub schedule_nonce: String,
    pub workflow_run_id: String,
    pub scheduled_label: String,
}

/// Atomically creates an `EntrySchedule` row and starts a durable [`ScheduledPublishWorkflow`]
/// for a freshly created entry persisted in `EntryStatus::Scheduled`.
///
/// If the SQL transaction fails before commit, compensates by removing the freshly written entry
/// from disk (guarded by its exact `content_hash`) so no unscheduled orphan file remains.
pub(crate) async fn create_schedule_for_new_entry(
    state: &AppState,
    user: &User,
    saved: &stoke_core::models::Entry,
    publish_dt: DateTime<Utc>,
) -> laravel::Result<CreatedScheduleSummary> {
    let new_nonce = ulid::Ulid::generate().to_string();
    let scheduled_ts = chrono_to_jiff(publish_dt)?;
    let label = format_schedule_banner_label(publish_dt);

    let entry_id = saved.id.clone();
    let collection = saved.collection.clone();
    let site = saved.site.clone();
    let user_id = user.id;
    let tx_nonce = new_nonce.clone();
    let tx_committed = Arc::new(AtomicBool::new(false));
    let committed_for_post = Arc::clone(&tx_committed);

    let run_id_str = match run_observed_transaction(
        async move |_tx| {
            let started = ScheduledPublishWorkflow {
                entry_id: entry_id.clone(),
                collection: collection.clone(),
                site: site.clone(),
                publish_at_rfc3339: publish_dt.to_rfc3339(),
                schedule_nonce: tx_nonce.clone(),
            }
            .start()
            .attribute("entry_id", &entry_id)
            .attribute("schedule_nonce", &tx_nonce)
            .await?;
            let run_id_str = started.to_string();

            create!(EntrySchedule {
                entry_id: entry_id,
                collection: collection,
                site: site,
                schedule_nonce: tx_nonce,
                workflow_run_id: Some(run_id_str.clone()),
                scheduled_at: scheduled_ts,
                created_by: Some(user_id),
            })
            .await?;

            Ok((run_id_str, ()))
        },
        move |()| async move {
            committed_for_post.store(true, Ordering::SeqCst);
        },
    )
    .await
    {
        Ok(id) => id,
        Err(err) => {
            if !tx_committed.load(Ordering::SeqCst) {
                let _ = state
                    .content_store
                    .delete_entry(&saved.id, Some(&saved.content_hash))
                    .await;
            }
            return Err(err);
        }
    };

    Ok(CreatedScheduleSummary {
        schedule_nonce: new_nonce,
        workflow_run_id: run_id_str,
        scheduled_label: label,
    })
}

/// Starts a [`ScheduledPublishWorkflow`] for `saved` and points its `entry_schedules` row at the new
/// run, inside the caller's transaction. Returns the new run ID and the superseded run ID (if any),
/// which the caller must cancel after commit.
async fn rotate_entry_schedule_in_tx(
    tx: &mut db::Transaction<'_>,
    saved: &stoke_core::models::Entry,
    publish_dt: DateTime<Utc>,
    nonce: &str,
    created_by: i64,
) -> laravel::Result<(String, Option<String>)> {
    let scheduled_ts = chrono_to_jiff(publish_dt)?;
    let started = ScheduledPublishWorkflow {
        entry_id: saved.id.clone(),
        collection: saved.collection.clone(),
        site: saved.site.clone(),
        publish_at_rfc3339: publish_dt.to_rfc3339(),
        schedule_nonce: nonce.to_owned(),
    }
    .start()
    .attribute("entry_id", &saved.id)
    .attribute("schedule_nonce", nonce)
    .await?;
    let run_id_str = started.to_string();

    let previous_run_id = if let Some(mut prev_row) = EntrySchedule::query()
        .filter(EntrySchedule::entry_id.eq(&saved.id))
        .filter(EntrySchedule::site.eq(&saved.site))
        .lock_for_update()
        .first()
        .await?
    {
        let old_id = prev_row.workflow_run_id.clone();
        update!(prev_row {
            collection: saved.collection.clone(),
            schedule_nonce: nonce.to_owned(),
            workflow_run_id: Some(run_id_str.clone()),
            scheduled_at: scheduled_ts,
            created_by: Some(created_by),
        })
        .await?;
        old_id
    } else {
        // Run insert inside a savepoint so a PostgreSQL concurrent-insert unique
        // violation on `(entry_id, site)` rolls back only the savepoint
        // (preventing SQLSTATE 25P02) and converges via locked update.
        let insert_result = {
            let mut savepoint = tx.begin().await?;
            let res = savepoint
                .scope(async |_sp| {
                    create!(EntrySchedule {
                        entry_id: saved.id.clone(),
                        collection: saved.collection.clone(),
                        site: saved.site.clone(),
                        schedule_nonce: nonce.to_owned(),
                        workflow_run_id: Some(run_id_str.clone()),
                        scheduled_at: scheduled_ts,
                        created_by: Some(created_by),
                    })
                    .await
                })
                .await;
            match res {
                Ok(_) => {
                    savepoint.commit().await?;
                    Ok(())
                }
                Err(err) => {
                    savepoint.rollback().await?;
                    Err(err)
                }
            }
        };

        match insert_result {
            Ok(()) => None,
            Err(err) => {
                if !db::is_unique_violation(&err) {
                    return Err(err);
                }
                if let Some(mut prev_row) = EntrySchedule::query()
                    .filter(EntrySchedule::entry_id.eq(&saved.id))
                    .filter(EntrySchedule::site.eq(&saved.site))
                    .lock_for_update()
                    .first()
                    .await?
                {
                    let old_id = prev_row.workflow_run_id.clone();
                    update!(prev_row {
                        collection: saved.collection.clone(),
                        schedule_nonce: nonce.to_owned(),
                        workflow_run_id: Some(run_id_str.clone()),
                        scheduled_at: scheduled_ts,
                        created_by: Some(created_by),
                    })
                    .await?;
                    old_id
                } else {
                    return Err(err);
                }
            }
        }
    };

    Ok((run_id_str, previous_run_id))
}

/// Creates or replaces the publish schedule of an entry already saved as `Scheduled`, cancelling
/// any superseded workflow run after commit.
pub(crate) async fn replace_entry_schedule(
    saved: &stoke_core::models::Entry,
    publish_dt: DateTime<Utc>,
    created_by: i64,
) -> laravel::Result<()> {
    let nonce = ulid::Ulid::generate().to_string();
    let saved = saved.clone();
    let committed = Arc::new(AtomicBool::new(false));
    let committed_for_post = Arc::clone(&committed);

    let result = run_observed_transaction(
        async move |tx| {
            let (_, previous_run_id) =
                rotate_entry_schedule_in_tx(tx, &saved, publish_dt, &nonce, created_by).await?;
            Ok(((), previous_run_id))
        },
        move |previous_run_id| async move {
            committed_for_post.store(true, Ordering::SeqCst);
            if let Err(err) =
                WorkflowController::cancel_by_id_str(previous_run_id.as_deref(), "rescheduled").await
            {
                tracing::warn!(
                    target: "stoke::workflows",
                    error = %err,
                    "best-effort cancel of previous ScheduledPublishWorkflow failed (nonce already rotated)"
                );
            }
        },
    )
    .await;

    match result {
        Err(err) if committed.load(Ordering::SeqCst) => {
            tracing::warn!(
                target: "stoke::workflows",
                error = %err,
                "publish schedule committed, but an after-commit hook failed"
            );
            Ok(())
        }
        other => other,
    }
}

/// Metadata returned when creating an `EditorialReview` + `EditorialApprovalWorkflow` for a newly
/// created `InReview` entry (`POST /cp/collections/{handle}`).
#[derive(Debug, Clone)]
pub(crate) struct CreatedReviewSummary {
    pub review_id: i64,
    pub workflow_run_id: String,
    pub reviewer_id: Option<i64>,
}

/// Atomically creates an `EditorialReview` row, starts a durable [`EditorialApprovalWorkflow`]
/// claiming its typed resume token, and broadcasts `EditorialReviewUpdated` after commit.
///
/// If the SQL transaction fails before commit, compensates by removing the freshly written entry
/// from disk (guarded by its exact `content_hash`) so no unreviewed orphan file remains.
pub(crate) async fn create_review_for_new_entry(
    state: &AppState,
    user: &User,
    saved: &stoke_core::models::Entry,
    reviewer_id: Option<i64>,
    note: Option<String>,
) -> laravel::Result<CreatedReviewSummary> {
    struct NewReviewPostCommit {
        review_id: i64,
        entry_id: String,
        collection: String,
        site: String,
        reviewer_id: Option<i64>,
    }

    let entry_id = saved.id.clone();
    let collection = saved.collection.clone();
    let site = saved.site.clone();
    let author_id = user.id;
    let tx_committed = Arc::new(AtomicBool::new(false));
    let committed_for_post = Arc::clone(&tx_committed);

    match run_observed_transaction(
        async move |_tx| {
            let mut review_row = create!(EditorialReview {
                entry_id: entry_id.clone(),
                collection: collection.clone(),
                site: site.clone(),
                status: "in_review",
                author_id: Some(author_id),
                reviewer_id: reviewer_id,
                notes: note,
                base_etag: None,
                base_revision_id: None,
            })
            .await?;

            let token = review_token::<ReviewDecision>(review_row.id);
            let started = EditorialApprovalWorkflow {
                review_id: review_row.id,
                entry_id: entry_id.clone(),
                collection: collection.clone(),
                site: site.clone(),
            }
            .start()
            .unique(format!("stoke.review.{}", review_row.id))
            .claim(token)
            .attribute("entry_id", &entry_id)
            .await?;
            let run_id_str = started.id().to_string();

            update!(review_row {
                workflow_run_id: Some(run_id_str.clone()),
            })
            .await?;

            let summary = CreatedReviewSummary {
                review_id: review_row.id,
                workflow_run_id: run_id_str,
                reviewer_id: review_row.reviewer_id,
            };
            let post = NewReviewPostCommit {
                review_id: review_row.id,
                entry_id,
                collection,
                site,
                reviewer_id: review_row.reviewer_id,
            };
            Ok((summary, post))
        },
        move |post| async move {
            committed_for_post.store(true, Ordering::SeqCst);
            broadcast_review_updated(
                post.review_id,
                &post.entry_id,
                &post.collection,
                &post.site,
                "in_review",
                post.reviewer_id,
            )
            .await;
        },
    )
    .await
    {
        Ok(summary) => Ok(summary),
        Err(err) => {
            if !tx_committed.load(Ordering::SeqCst) {
                let _ = state
                    .content_store
                    .delete_entry(&saved.id, Some(&saved.content_hash))
                    .await;
            }
            Err(err)
        }
    }
}

fn read_optional_json_body<T: for<'de> Deserialize<'de> + Default>(
    request: &Request,
) -> Result<T, laravel::Error> {
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new("payload", format!("Invalid JSON payload: {err}"))],
            None,
        )
        .into()
    })
}

fn build_transition_upsert(
    graph: &ContentGraph,
    existing: &stoke_core::models::Entry,
    overrides: &OptionalEntryUpdateFields,
    next_status: EntryStatus,
    published_at: Option<DateTime<Utc>>,
    expected_etag: Option<String>,
    actor_name: &str,
) -> Result<UpsertEntryInput, Vec<FieldError>> {
    let mut errors = Vec::new();
    let slug = match overrides
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => s.to_owned(),
        None => existing.slug.clone(),
    };
    let blueprint = match graph.collections.get(&existing.collection) {
        Some(collection_cfg) => match resolve_explicit_blueprint_for_collection(
            graph,
            collection_cfg,
            overrides.blueprint.as_deref(),
            Some(&existing.blueprint),
        ) {
            Ok(Some(bp_key)) => bp_key,
            Ok(None) => existing.blueprint.clone(),
            Err(fe) => {
                errors.push(fe);
                existing.blueprint.clone()
            }
        },
        None => existing.blueprint.clone(),
    };
    let data = match &overrides.data {
        Some(raw) => match json_map_to_field_values(raw) {
            Ok(values) => values,
            Err(errs) => {
                errors.extend(errs);
                existing.data.clone()
            }
        },
        None => existing.data.clone(),
    };
    if !errors.is_empty() {
        return Err(errors);
    }
    let body_markdown = match &overrides.body_markdown {
        Some(body) => Some(body.clone()),
        None => existing.body_markdown.clone(),
    };

    Ok(UpsertEntryInput {
        id: Some(existing.id.clone()),
        collection: existing.collection.clone(),
        blueprint: Some(blueprint),
        site: Some(existing.site.clone()),
        origin_id: existing.origin_id.clone(),
        slug,
        status: next_status,
        published_at,
        updated_at: None,
        updated_by: Some(actor_name.to_owned()),
        data,
        body_markdown,
        expected_etag,
        coercion_options: CoercionOptions::default(),
    })
}

/// Best-effort compensating restore of an entry's prior on-disk state if the follow-up SQL
/// transaction rolls back after `upsert_entry` already wrote to disk.
///
/// Guarded by `expected_etag: Some(written_etag)` so a concurrent legitimate edit made after our
/// disk write is never overwritten.
pub(crate) async fn restore_entry_after_tx_failure(
    state: &AppState,
    prior: &stoke_core::models::Entry,
    written_etag: &str,
    operation: &str,
) {
    let restore_input = UpsertEntryInput {
        id: Some(prior.id.clone()),
        collection: prior.collection.clone(),
        blueprint: Some(prior.blueprint.clone()),
        site: Some(prior.site.clone()),
        origin_id: prior.origin_id.clone(),
        slug: prior.slug.clone(),
        status: prior.status,
        published_at: prior.published_at,
        updated_at: Some(prior.updated_at),
        updated_by: prior.updated_by.clone(),
        data: prior.data.clone(),
        body_markdown: prior.body_markdown.clone(),
        expected_etag: Some(written_etag.to_owned()),
        coercion_options: CoercionOptions::default(),
    };

    if let Err(restore_err) = state.content_store.upsert_entry(restore_input).await {
        tracing::error!(
            target: "stoke::workflows",
            entry_id = %prior.id,
            operation = %operation,
            error = %restore_err,
            "failed compensating disk restore after workflow database transaction failure"
        );
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `POST /cp/collections/{handle}/entries/{id}/publish` — Publish entry immediately (`entries.publish`).
pub async fn publish_now(
    Params((handle, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };
    let Some(existing) = graph.entries_by_id.get(&id).cloned() else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' not found."),
        ));
    };
    if existing.collection != handle {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' does not belong to collection '{handle}'."),
        ));
    }

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.publish", Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&handle),
            &collection_cfg.title,
            &format!("publish entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: PublishNowPayload = read_optional_json_body(&request)?;

    let expected_etag = match resolve_expected_etag(
        &request,
        payload.entry_fields.expected_etag.as_deref(),
    ) {
        Ok(tag) => tag,
        Err(conflicting) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                conflicting,
                Some(existing.content_hash.clone()),
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
    };

    let now = current_wall_utc();
    let published_at = match payload
        .published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => DateTime::parse_from_rfc3339(raw)
            .map(|dt| Some(dt.with_timezone(&Utc)))
            .map_err(|_| {
                laravel::Error::from(to_invalid_input(
                    &[FieldError::new(
                        "publishedAt",
                        "Publish date must be a valid RFC 3339 timestamp.",
                    )],
                    None,
                ))
            })?,
        None => existing.published_at.or(Some(now)),
    };

    let input = build_transition_upsert(
        &graph,
        &existing,
        &payload.entry_fields,
        EntryStatus::Published,
        published_at,
        expected_etag,
        &user.name,
    )
    .map_err(|errs| laravel::Error::from(to_invalid_input(&errs, None)))?;

    let slug_for_err = input.slug.clone();
    let before_hash = existing.content_hash.clone();

    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                expected,
                actual,
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_cfg.title, &slug_for_err)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    // Cancel any active schedule or open review now that the entry is published live.
    let _ = cancel_active_schedule_for_entry(&saved.id, &saved.site, "published_manually").await;
    let _ = cancel_open_reviews_for_entry(&saved.id, &saved.site, "published_manually").await;

    let title = entry_display_title(&saved);
    record_entry_revision_best_effort(
        &state,
        &saved,
        Some(user.id),
        Some("Published via Control Panel".to_owned()),
    )
    .await;
    let _ = delete_user_autosave(&saved.id, user.id).await;
    let saved_rel = saved.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.entries.publish",
        Some(saved_rel.clone()),
        Some(format!("Published '{title}' ({})", saved.slug)),
        Some(before_hash),
        Some(saved.content_hash.clone()),
    )
    .await;
    state
        .auto_commit_if_enabled(
            &[saved_rel],
            &saved.collection,
            "publish",
            &saved.slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    state.html_cache.invalidate_tag(&format!("entry:{}", saved.id));
    state
        .html_cache
        .invalidate_tag(&format!("collection:{}", saved.collection));
    if let Ok(mut guard) = state.sitemap_cache.write() {
        guard.clear();
    }

    sync_origin_entry_lineage(&state, &existing, &saved, Some(&user.name)).await;
    broadcast_entry_saved(&saved, &title).await;

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "id": saved.id,
                "status": status_slug(saved.status),
                "publishedAt": saved.published_at.map(|dt| dt.to_rfc3339()),
                "etag": saved.content_hash,
                "uri": saved.uri,
                "message": format!("Published \"{title}\"."),
            }),
        ));
    }

    inertia.flash("success", format!("Published \"{title}\"."));
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{handle}/entries/{}",
        saved.id
    ))
    .into_response())
}

/// `POST /cp/collections/{handle}/entries/{id}/schedule` — Schedule or reschedule publishing (`entries.publish`).
///
/// Generates a fresh ULID `schedule_nonce`, upserts `entry_schedules`, best-effort cancels any
/// previous workflow run, persists the entry as `Scheduled`, and launches a durable
/// [`ScheduledPublishWorkflow`].
pub async fn schedule_entry(
    Params((handle, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };
    let Some(existing) = graph.entries_by_id.get(&id).cloned() else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' not found."),
        ));
    };
    if existing.collection != handle {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' does not belong to collection '{handle}'."),
        ));
    }

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.publish", Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&handle),
            &collection_cfg.title,
            &format!("schedule entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    let payload: ScheduleEntryPayload = serde_json::from_slice(bytes).map_err(|err| {
        laravel::Error::from(to_invalid_input(
            &[FieldError::new(
                "publishAt",
                format!("Invalid schedule payload: {err}"),
            )],
            None,
        ))
    })?;

    let publish_dt = DateTime::parse_from_rfc3339(payload.publish_at.trim())
        .map_err(|_| {
            laravel::Error::from(to_invalid_input(
                &[FieldError::new(
                    "publishAt",
                    "Scheduled publish time must be a valid RFC 3339 UTC timestamp.",
                )],
                None,
            ))
        })?
        .with_timezone(&Utc);

    let now = current_wall_utc();
    if publish_dt <= now {
        return Err(to_invalid_input(
            &[FieldError::new(
                "publishAt",
                "Scheduled publish time must be in the future.",
            )],
            None,
        )
        .into());
    }

    let expected_etag = match resolve_expected_etag(
        &request,
        payload.entry_fields.expected_etag.as_deref(),
    ) {
        Ok(tag) => tag,
        Err(conflicting) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                conflicting,
                Some(existing.content_hash.clone()),
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
    };

    let input = build_transition_upsert(
        &graph,
        &existing,
        &payload.entry_fields,
        EntryStatus::Scheduled,
        Some(publish_dt),
        expected_etag,
        &user.name,
    )
    .map_err(|errs| laravel::Error::from(to_invalid_input(&errs, None)))?;

    let slug_for_err = input.slug.clone();
    let before_hash = existing.content_hash.clone();
    let was_reschedule = existing.status == EntryStatus::Scheduled;

    // 1. Persist flat-file entry as `Scheduled` first (verifying Blueprint validation & ETag).
    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                expected,
                actual,
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_cfg.title, &slug_for_err)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    // 2. Atomically rotate `schedule_nonce` in `entry_schedules`, supersede open reviews, enqueue
    //    `ScheduledPublishWorkflow` (deferred to after-commit by `laravel::workflow`), and record
    //    revision + audit inside a `BEGIN IMMEDIATE` transaction. Post-commit cancellations,
    //    auto-commit, and Reverb broadcasts execute strictly after `TransactionOutcome::Committed`.
    let new_nonce = ulid::Ulid::generate().to_string();
    let title = entry_display_title(&saved);
    let label = format_schedule_banner_label(publish_dt);
    let action_msg = if was_reschedule {
        format!("Updated schedule for \"{title}\" to {label}.")
    } else {
        format!("Scheduled \"{title}\" for {label}.")
    };
    let saved_rel = saved.source_path.to_string_lossy().replace('\\', "/");

    struct SchedulePostCommit {
        state: AppState,
        user: User,
        saved: Arc<stoke_core::models::Entry>,
        saved_rel: String,
        title: String,
        action_msg: String,
        before_hash: String,
        was_reschedule: bool,
        previous_run_id: Option<String>,
        cancelled_reviews: Vec<CancelledReviewNotice>,
    }

    let tx_state = (*state).clone();
    let tx_saved = saved.clone();
    let tx_user = user.clone();
    let tx_nonce = new_nonce.clone();
    let tx_action_msg = action_msg.clone();
    let tx_saved_rel = saved_rel.clone();
    let tx_title = title.clone();
    let tx_before_hash = before_hash.clone();
    let tx_committed = Arc::new(AtomicBool::new(false));
    let committed_for_post = Arc::clone(&tx_committed);

    let run_id_str = match run_observed_transaction(
        async move |tx| {
            let (run_id_str, previous_run_id) =
                rotate_entry_schedule_in_tx(tx, &tx_saved, publish_dt, &tx_nonce, tx_user.id)
                    .await?;

            let cancelled_reviews =
                cancel_open_reviews_in_tx(&tx_saved.id, &tx_saved.site).await?;

            let post = SchedulePostCommit {
                state: tx_state,
                user: tx_user,
                saved: tx_saved,
                saved_rel: tx_saved_rel,
                title: tx_title,
                action_msg: tx_action_msg,
                before_hash: tx_before_hash,
                was_reschedule,
                previous_run_id,
                cancelled_reviews,
            };
            Ok((run_id_str, post))
        },
        move |post| async move {
            committed_for_post.store(true, Ordering::SeqCst);
            // Best-effort revision, autosave cleanup, and audit writes run post-commit so a
            // secondary-table error can never abort the primary PostgreSQL transaction (`25P02`).
            record_entry_revision_best_effort(
                &post.state,
                &post.saved,
                Some(post.user.id),
                Some(post.action_msg.clone()),
            )
            .await;
            let _ = delete_user_autosave(&post.saved.id, post.user.id).await;
            record_cp_audit(
                &post.user,
                if post.was_reschedule {
                    "cp.entries.reschedule"
                } else {
                    "cp.entries.schedule"
                },
                Some(post.saved_rel.clone()),
                Some(post.action_msg),
                Some(post.before_hash),
                Some(post.saved.content_hash.clone()),
            )
            .await;

            if let Err(err) =
                WorkflowController::cancel_by_id_str(post.previous_run_id.as_deref(), "rescheduled")
                    .await
            {
                tracing::warn!(
                    target: "stoke::workflows",
                    entry_id = %post.saved.id,
                    error = %err,
                    "best-effort cancel of previous ScheduledPublishWorkflow failed (nonce already rotated)"
                );
            }
            finalize_cancelled_reviews_post_commit(post.cancelled_reviews, "scheduled").await;
            post.state
                .auto_commit_if_enabled(
                    &[post.saved_rel],
                    &post.saved.collection,
                    if post.was_reschedule {
                        "reschedule"
                    } else {
                        "schedule"
                    },
                    &post.saved.slug,
                    &stoke_git::GitAuthor::new(&post.user.name, &post.user.email),
                )
                .await;
            post.state
                .html_cache
                .invalidate_tag(&format!("entry:{}", post.saved.id));
            post.state
                .html_cache
                .invalidate_tag(&format!("collection:{}", post.saved.collection));
            if let Ok(mut guard) = post.state.sitemap_cache.write() {
                guard.clear();
            }
            broadcast_entry_saved(&post.saved, &post.title).await;
        },
    )
    .await
    {
        Ok(id) => id,
        Err(err) => {
            if !tx_committed.load(Ordering::SeqCst) {
                restore_entry_after_tx_failure(
                    &state,
                    &existing,
                    &saved.content_hash,
                    "schedule_entry",
                )
                .await;
            }
            return Err(err);
        }
    };

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "id": saved.id,
                "status": status_slug(saved.status),
                "publishedAt": publish_dt.to_rfc3339(),
                "scheduledLabel": label,
                "scheduleNonce": new_nonce,
                "workflowRunId": run_id_str,
                "rescheduled": was_reschedule,
                "etag": saved.content_hash,
                "message": action_msg,
            }),
        ));
    }

    inertia.flash("success", action_msg);
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{handle}/entries/{}",
        saved.id
    ))
    .into_response())
}

/// `POST /cp/collections/{handle}/entries/{id}/draft` — Revert entry to `Draft` and cancel any
/// active schedule or open editorial review.
pub async fn revert_to_draft(
    Params((handle, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };
    let Some(existing) = graph.entries_by_id.get(&id).cloned() else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' not found."),
        ));
    };
    if existing.collection != handle {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' does not belong to collection '{handle}'."),
        ));
    }

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["entries.edit", "entries.publish"], Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.edit",
            Some(&handle),
            &collection_cfg.title,
            &format!("revert entries in {} to draft", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    // Unpublishing a live entry or cancelling a publisher's schedule requires `entries.publish`.
    if matches!(existing.status, EntryStatus::Published | EntryStatus::Scheduled)
        && !roles_allow_permission(&user, &roles, "entries.publish", Some(&handle))
    {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&handle),
            &collection_cfg.title,
            &format!("unpublish or cancel schedules in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: RevertToDraftPayload = read_optional_json_body(&request)?;
    let expected_etag = match resolve_expected_etag(
        &request,
        payload.entry_fields.expected_etag.as_deref(),
    ) {
        Ok(tag) => tag,
        Err(conflicting) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                conflicting,
                Some(existing.content_hash.clone()),
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
    };

    let next_published_at = if existing.status == EntryStatus::Scheduled {
        None
    } else {
        existing.published_at
    };

    let input = build_transition_upsert(
        &graph,
        &existing,
        &payload.entry_fields,
        EntryStatus::Draft,
        next_published_at,
        expected_etag,
        &user.name,
    )
    .map_err(|errs| laravel::Error::from(to_invalid_input(&errs, None)))?;

    let slug_for_err = input.slug.clone();
    let before_hash = existing.content_hash.clone();
    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                expected,
                actual,
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_cfg.title, &slug_for_err)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    // Cancel active schedule and open reviews ONLY AFTER atomic ETag-guarded disk revert succeeds,
    // so a rejected 409 request never destroys a live schedule or review (`ScheduledPublishWorkflow`
    // also verifies `status == Scheduled` + `expected_etag`, eliminating any publish race).
    let had_schedule =
        cancel_active_schedule_for_entry(&saved.id, &saved.site, "reverted_to_draft")
            .await
            .unwrap_or(false);
    let cancelled_reviews =
        cancel_open_reviews_for_entry(&saved.id, &saved.site, "reverted_to_draft")
            .await
            .unwrap_or(0);

    let title = entry_display_title(&saved);
    let message = if had_schedule {
        format!("Reverted \"{title}\" to Draft and cancelled its schedule.")
    } else if cancelled_reviews > 0 {
        format!("Reverted \"{title}\" to Draft and withdrew review.")
    } else {
        format!("Saved \"{title}\" as Draft.")
    };

    record_entry_revision_best_effort(&state, &saved, Some(user.id), Some(message.clone())).await;
    let _ = delete_user_autosave(&saved.id, user.id).await;
    let saved_rel = saved.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.entries.revert_draft",
        Some(saved_rel.clone()),
        Some(message.clone()),
        Some(before_hash),
        Some(saved.content_hash.clone()),
    )
    .await;
    state
        .auto_commit_if_enabled(
            &[saved_rel],
            &saved.collection,
            "revert-draft",
            &saved.slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    state.html_cache.invalidate_tag(&format!("entry:{}", saved.id));
    state
        .html_cache
        .invalidate_tag(&format!("collection:{}", saved.collection));
    if let Ok(mut guard) = state.sitemap_cache.write() {
        guard.clear();
    }

    sync_origin_entry_lineage(&state, &existing, &saved, Some(&user.name)).await;
    broadcast_entry_saved(&saved, &title).await;

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "id": saved.id,
                "status": status_slug(saved.status),
                "etag": saved.content_hash,
                "scheduleCancelled": had_schedule,
                "reviewsCancelled": cancelled_reviews,
                "message": message,
            }),
        ));
    }

    inertia.flash("success", message);
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{handle}/entries/{}",
        saved.id
    ))
    .into_response())
}

/// `POST /cp/collections/{handle}/entries/{id}/submit-review` — Submit entry for editorial review
/// and launch a durable [`EditorialApprovalWorkflow`] (`entries.edit`).
pub async fn submit_for_review(
    Params((handle, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };
    let Some(existing) = graph.entries_by_id.get(&id).cloned() else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' not found."),
        ));
    };
    if existing.collection != handle {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' does not belong to collection '{handle}'."),
        ));
    }

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.edit", Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.edit",
            Some(&handle),
            &collection_cfg.title,
            &format!("submit entries in {} for review", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    // Moving an already-Published, Scheduled, or live-inherited origin entry to `InReview` takes it
    // offline / cancels its scheduled publish or mutates live inherited fields and requires
    // `entries.publish:{handle}`.
    if crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(&graph, &existing)
        && !roles_allow_permission(&user, &roles, "entries.publish", Some(&handle))
    {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&handle),
            &collection_cfg.title,
            &format!(
                "move published or scheduled entries in {} into review",
                collection_cfg.title
            ),
            Some("collections"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: SubmitReviewPayload = read_optional_json_body(&request)?;

    let note = payload
        .note
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    if let Some(ref n) = note
        && n.chars().count() > MAX_NOTE_CHARS
    {
        return Err(to_invalid_input(
            &[FieldError::new(
                "note",
                format!("Review note must be at most {MAX_NOTE_CHARS} characters."),
            )],
            None,
        )
        .into());
    }

    let assigned_reviewer = if let Some(rid) = payload.reviewer_id {
        let Some(candidate) = User::find(rid).await? else {
            return Err(to_invalid_input(
                &[FieldError::new("reviewerId", "Selected reviewer was not found.")],
                None,
            )
            .into());
        };
        if !user_is_eligible_reviewer(&candidate, &handle).await {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "reviewerId",
                    "Selected user does not have permission to review or publish in this collection.",
                )],
                None,
            )
            .into());
        }
        Some(candidate)
    } else {
        None
    };

    let expected_etag = match resolve_expected_etag(
        &request,
        payload.entry_fields.expected_etag.as_deref(),
    ) {
        Ok(tag) => tag,
        Err(conflicting) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                conflicting,
                Some(existing.content_hash.clone()),
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
    };

    let input = build_transition_upsert(
        &graph,
        &existing,
        &payload.entry_fields,
        EntryStatus::InReview,
        existing.published_at,
        expected_etag,
        &user.name,
    )
    .map_err(|errs| laravel::Error::from(to_invalid_input(&errs, None)))?;

    let slug_for_err = input.slug.clone();
    let before_hash = existing.content_hash.clone();

    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                expected,
                actual,
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_cfg.title, &slug_for_err)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    let title = entry_display_title(&saved);
    let message = match assigned_reviewer.as_ref() {
        Some(reviewer) => format!("Submitted \"{title}\" to {} for review.", reviewer.name),
        None => format!("Submitted \"{title}\" for editorial review."),
    };
    let assigned_reviewer_id = assigned_reviewer.as_ref().map(|r| r.id);

    struct SubmitReviewPostCommit {
        state: AppState,
        user: User,
        saved: Arc<stoke_core::models::Entry>,
        title: String,
        message: String,
        before_hash: String,
        review_id: i64,
        reviewer_id: Option<i64>,
        superseded_schedule_run_id: Option<String>,
        cancelled_reviews: Vec<CancelledReviewNotice>,
    }

    let tx_state = (*state).clone();
    let tx_saved = saved.clone();
    let tx_user = user.clone();
    let tx_title = title.clone();
    let tx_message = message.clone();
    let tx_note = note.clone();
    let tx_before_hash = before_hash.clone();
    let tx_committed = Arc::new(AtomicBool::new(false));
    let committed_for_post = Arc::clone(&tx_committed);

    let (review_row, run_id_str) = match run_observed_transaction(
        async move |_tx| {
            // Atomically clear any active schedule and supersede prior open reviews inside the
            // `BEGIN IMMEDIATE` transaction so at most one active review exists per entry.
            let superseded_schedule_run_id =
                delete_active_schedule_in_tx(&tx_saved.id, &tx_saved.site)
                    .await?
                    .flatten();
            let cancelled_reviews =
                cancel_open_reviews_in_tx(&tx_saved.id, &tx_saved.site).await?;

            // Capture the latest prior revision ID via SQL `ORDER BY id DESC LIMIT 1` without
            // scanning historical revision YAML snapshots into RAM.
            let prior_rev_id: Option<i64> = db::table("revisions")
                .select([Revision::id])
                .filter(Revision::entry_id.eq(&tx_saved.id))
                .filter(Revision::collection.eq(&tx_saved.collection))
                .filter(Revision::site.eq(&tx_saved.site))
                .order_by(Revision::id.desc())
                .first::<i64>()
                .await?;

            let mut review_row = create!(EditorialReview {
                entry_id: tx_saved.id.clone(),
                collection: tx_saved.collection.clone(),
                site: tx_saved.site.clone(),
                status: "in_review",
                author_id: Some(tx_user.id),
                reviewer_id: assigned_reviewer_id,
                notes: tx_note,
                base_etag: Some(tx_before_hash.clone()),
                base_revision_id: prior_rev_id,
            })
            .await?;

            // Start durable `EditorialApprovalWorkflow` claiming its typed resume token atomically
            // at start time (`R5.1 §2.3`); `laravel::workflow` defers creation to after-commit.
            let token = review_token::<ReviewDecision>(review_row.id);
            let started = EditorialApprovalWorkflow {
                review_id: review_row.id,
                entry_id: tx_saved.id.clone(),
                collection: tx_saved.collection.clone(),
                site: tx_saved.site.clone(),
            }
            .start()
            .unique(format!("stoke.review.{}", review_row.id))
            .claim(token)
            .attribute("entry_id", &tx_saved.id)
            .await?;
            let run_id_str = started.id().to_string();

            update!(review_row {
                workflow_run_id: Some(run_id_str.clone()),
            })
            .await?;

            let post = SubmitReviewPostCommit {
                state: tx_state,
                user: tx_user,
                saved: tx_saved,
                title: tx_title,
                message: tx_message,
                before_hash: tx_before_hash,
                review_id: review_row.id,
                reviewer_id: review_row.reviewer_id,
                superseded_schedule_run_id,
                cancelled_reviews,
            };
            Ok(((review_row, run_id_str), post))
        },
        move |post| async move {
            committed_for_post.store(true, Ordering::SeqCst);
            // Best-effort revision, autosave cleanup, and audit writes run post-commit so a
            // secondary-table error can never abort the primary PostgreSQL transaction (`25P02`).
            record_entry_revision_best_effort(
                &post.state,
                &post.saved,
                Some(post.user.id),
                Some(post.message.clone()),
            )
            .await;
            let _ = delete_user_autosave(&post.saved.id, post.user.id).await;
            record_cp_audit(
                &post.user,
                "cp.entries.submit_review",
                Some(post.saved.source_path.to_string_lossy().replace('\\', "/")),
                Some(post.message),
                Some(post.before_hash),
                Some(post.saved.content_hash.clone()),
            )
            .await;

            let _ = WorkflowController::cancel_by_id_str(
                post.superseded_schedule_run_id.as_deref(),
                "submitted_for_review",
            )
            .await;
            finalize_cancelled_reviews_post_commit(post.cancelled_reviews, "superseded").await;
            broadcast_review_updated(
                post.review_id,
                &post.saved.id,
                &post.saved.collection,
                &post.saved.site,
                "in_review",
                post.reviewer_id,
            )
            .await;
            post.state
                .html_cache
                .invalidate_tag(&format!("entry:{}", post.saved.id));
            post.state
                .html_cache
                .invalidate_tag(&format!("collection:{}", post.saved.collection));
            if let Ok(mut guard) = post.state.sitemap_cache.write() {
                guard.clear();
            }
            broadcast_entry_saved(&post.saved, &post.title).await;
        },
    )
    .await
    {
        Ok(res) => res,
        Err(err) => {
            if !tx_committed.load(Ordering::SeqCst) {
                restore_entry_after_tx_failure(
                    &state,
                    &existing,
                    &saved.content_hash,
                    "submit_for_review",
                )
                .await;
            }
            return Err(err);
        }
    };

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "reviewId": review_row.id,
                "workflowRunId": run_id_str,
                "entryId": saved.id,
                "status": status_slug(saved.status),
                "reviewerId": review_row.reviewer_id,
                "etag": saved.content_hash,
                "message": message,
            }),
        ));
    }

    inertia.flash("success", message);
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{handle}/entries/{}",
        saved.id
    ))
    .into_response())
}

/// `POST /cp/reviews/{id}/decide` — Approve & publish OR request changes with required feedback.
///
/// Enforces:
/// 1. Fail-closed reviewer & publish RBAC (`entries.publish` + assigned reviewer OR
///    super-admin/`reviews.approve`/`reviews.manage`).
/// 2. Required non-empty feedback when requesting changes (`422` otherwise).
/// 3. Atomic SQL transition `WHERE id = ? AND status = 'in_review'` (`409 Conflict` if already decided).
/// 4. Durable workflow resumption via `WorkflowController::resume_typed(review_token(id), decision)`
///    with synchronous idempotent application when running in single-process / zero-worker mode.
pub async fn decide_review(
    Params(raw_review_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');

    let Ok(review_id) = raw_review_id.trim().parse::<i64>() else {
        return Ok(not_found_response(
            &request,
            &format!("Review '{raw_review_id}' not found."),
        ));
    };

    let Some(review) = EditorialReview::find(review_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("Review '{review_id}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    let has_global_review_access = user.is_super_admin
        || roles_allow_any(&user, &roles, &["reviews.manage", "settings.manage"], None);
    if !has_global_review_access && !user_can_view_collection(&user, &roles, &review.collection) {
        return Ok(not_found_response(
            &request,
            &format!("Review '{review_id}' not found."),
        ));
    }
    if !user_can_decide_review(&user, &roles, &review) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&review.collection),
            "Editorial Review",
            "approve or request changes on this review",
            Some("ai-inbox"),
        )
        .await);
    }

    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    let payload: DecideReviewPayload = serde_json::from_slice(bytes).map_err(|err| {
        laravel::Error::from(to_invalid_input(
            &[FieldError::new(
                "decision",
                format!("Invalid review decision payload: {err}"),
            )],
            None,
        ))
    })?;

    let normalized_decision = payload.decision.trim().to_ascii_lowercase();
    let feedback = payload
        .feedback
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    if let Some(ref fb) = feedback
        && fb.chars().count() > MAX_FEEDBACK_CHARS
    {
        return Err(to_invalid_input(
            &[FieldError::new(
                "feedback",
                format!("Feedback must be at most {MAX_FEEDBACK_CHARS} characters."),
            )],
            None,
        )
        .into());
    }

    let (next_review_status, typed_decision) = match normalized_decision.as_str() {
        "approve" | "approved" => (
            "approved",
            ReviewDecision::Approved {
                reviewer_id: user.id,
                feedback: feedback.clone(),
            },
        ),
        "request_changes" | "changes_requested" | "reject" | "rejected" => {
            let Some(required_feedback) = feedback.clone() else {
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "feedback",
                        "Feedback is required when requesting changes.",
                    )],
                    None,
                )
                .into());
            };
            (
                "rejected",
                ReviewDecision::ChangesRequested {
                    reviewer_id: user.id,
                    feedback: required_feedback,
                },
            )
        }
        _ => {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "decision",
                    "Decision must be 'approve' or 'request_changes'.",
                )],
                None,
            )
            .into());
        }
    };

    if review.status != "in_review" {
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "review_already_decided",
                "message": "This review has already been decided.",
            }),
        ));
    }

    // Pre-validate the target entry against its Blueprint before claiming `editorial_reviews` on
    // approval so validation errors return `422` cleanly without leaving the review committed as
    // `'approved'` while the flat file stays unpublished.
    if next_review_status == "approved" {
        let graph = state.content_store.load();
        if let Some(existing) = graph
            .entries_by_id
            .get(&review.entry_id)
            .filter(|e| e.collection == review.collection && e.site == review.site)
            && existing.status != EntryStatus::Published
        {
            let collection_title = graph
                .collections
                .get(&existing.collection)
                .map_or(existing.collection.as_str(), |c| c.title.as_str());
            let validate_input = UpsertEntryInput {
                id: Some(existing.id.clone()),
                collection: existing.collection.clone(),
                blueprint: Some(existing.blueprint.clone()),
                site: Some(existing.site.clone()),
                origin_id: existing.origin_id.clone(),
                slug: existing.slug.clone(),
                status: EntryStatus::Published,
                published_at: existing.published_at.or_else(|| Some(current_wall_utc())),
                updated_at: None,
                updated_by: Some(user.name.clone()),
                data: existing.data.clone(),
                body_markdown: existing.body_markdown.clone(),
                expected_etag: None,
                coercion_options: CoercionOptions::default(),
            };
            match state.content_store.validate_entry_input(&validate_input) {
                Ok(diagnostics) if !diagnostics.is_empty() => {
                    let errs = map_store_error_to_field_errors(
                        &StoreError::ValidationFailed { diagnostics },
                        collection_title,
                        &existing.slug,
                    )
                    .unwrap_or_else(|| {
                        vec![FieldError::new(
                            "data",
                            "Entry failed blueprint validation.",
                        )]
                    });
                    return Err(to_invalid_input(&errs, None).into());
                }
                Ok(_) => {}
                Err(err) => {
                    if let Some(errs) =
                        map_store_error_to_field_errors(&err, collection_title, &existing.slug)
                    {
                        return Err(to_invalid_input(&errs, None).into());
                    }
                    return Err(std::io::Error::other(err.to_string()).into());
                }
            }
        }
    }

    // Atomic guarded transition inside a `BEGIN IMMEDIATE` transaction observed via
    // `db::observe_transaction` prevents duplicate approvals or racing double-clicks and defers
    // workflow resume & post-commit disk/cache/broadcast effects strictly until commit.
    let now_ts = chrono_to_jiff(current_wall_utc()).unwrap_or_else(|_| laravel::now().timestamp());
    let reviewer_id = user.id;
    let feedback_for_tx = feedback.clone();
    let decision_for_tx = typed_decision.clone();

    let (claimed_resumed, tx_outcome) = execute_observed_transaction(async move |_tx| {
        let feedback_ref = feedback_for_tx.as_deref();
        let updated_rows = db::query!(
            "UPDATE editorial_reviews SET status = {next_review_status}, reviewer_id = {reviewer_id}, feedback = {feedback_ref}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {review_id} AND status = 'in_review'"
        )
        .update()
        .await?;

        if updated_rows == 0 {
            return Ok(None);
        }

        // Resume durable `EditorialApprovalWorkflow` via `src/compat/workflow.rs`
        // (automatically deferred to after-commit by `laravel::workflow`).
        let token = review_token::<ReviewDecision>(review_id);
        let resumed_workflow = WorkflowController::resume_typed(token, decision_for_tx).await?;
        Ok(Some(resumed_workflow))
    })
    .await?;

    let committed = tx_outcome == Some(db::TransactionOutcome::Committed);

    let Some(resumed_workflow) = claimed_resumed else {
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "review_already_decided",
                "message": "This review has already been decided.",
            }),
        ));
    };

    // Apply the flat-file state transition, cache invalidations, and Reverb broadcasts strictly
    // after `TransactionOutcome::Committed` if a synchronous worker hasn't already completed it.
    let workflow_completed = WorkflowController::status_by_id_str(review.workflow_run_id.as_deref())
        .await
        .ok()
        .flatten()
        == Some(WorkflowRunStatus::Completed);

    let outcome = if committed && (!resumed_workflow || !workflow_completed) {
        Some(
            Box::pin(apply_review_decision_idempotent(
                &state,
                review_id,
                Some(typed_decision),
            ))
            .await?,
        )
    } else {
        None
    };

    let updated_graph = state.content_store.load();
    let updated_entry = updated_graph.entries_by_id.get(&review.entry_id);
    let entry_status = updated_entry
        .map(|e| status_slug(e.status))
        .unwrap_or(if next_review_status == "approved" {
            "published"
        } else {
            "draft"
        });
    let entry_etag = updated_entry.map(|e| e.content_hash.clone());
    let entry_title = updated_entry
        .map(|e| entry_display_title(e))
        .unwrap_or_else(|| review.entry_id.clone());

    let message = if next_review_status == "approved" {
        format!("Approved and published \"{entry_title}\".")
    } else {
        format!("Requested changes on \"{entry_title}\" and returned it to Draft.")
    };

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "reviewId": review_id,
                "reviewStatus": next_review_status,
                "entryId": review.entry_id,
                "entryStatus": entry_status,
                "etag": entry_etag,
                "workflowResumed": resumed_workflow,
                "outcome": outcome,
                "message": message,
            }),
        ));
    }

    inertia.flash("success", message);
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{}/entries/{}",
        review.collection, review.entry_id
    ))
    .into_response())
}

/// Global permissions authorizing retry of any failed workflow run.
pub const WORKFLOW_RETRY_GLOBAL_PERMISSIONS: &[&str] =
    &["workflows.manage", "settings.manage", "reviews.manage"];

async fn resolve_workflow_run_collection(
    state: &AppState,
    run_info: &laravel::workflow::RunInfo,
    run_id_str: &str,
) -> Option<String> {
    if let Some(entry_id) = run_info.attributes().get("entry_id")
        && let Some(entry) = state.content_store.load().entries_by_id.get(entry_id)
    {
        return Some(entry.collection.clone());
    }

    if let Ok(Some(schedule)) = EntrySchedule::query()
        .filter(EntrySchedule::workflow_run_id.eq(run_id_str))
        .first()
        .await
    {
        return Some(schedule.collection);
    }

    if let Ok(Some(review)) = EditorialReview::query()
        .filter(EditorialReview::workflow_run_id.eq(run_id_str))
        .first()
        .await
    {
        return Some(review.collection);
    }

    None
}

/// `POST /cp/workflows/{run_id}/retry` — Requeue a failed durable workflow run (`workflow::retry`).
///
/// Enforces fail-closed RBAC (global `workflows.manage` / `settings.manage` / `reviews.manage`, or
/// collection-scoped `entries.publish` for entry workflows), returns `404` for missing/malformed
/// run IDs, `409 Conflict` if the run is not in `Failed` status or has been purged, and records
/// an `AuditLog` entry upon requeue.
pub async fn retry_run(
    Params(raw_run_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();
    let roles = load_user_roles(&user).await;
    let has_global_access =
        roles_allow_any(&user, &roles, WORKFLOW_RETRY_GLOBAL_PERMISSIONS, None);
    let is_ai_admin =
        user.is_super_admin || roles_allow_any(&user, &roles, AI_TASK_ADMIN_PERMISSIONS, None);
    let can_view_ai_inbox =
        user.is_super_admin || roles_allow_any(&user, &roles, AI_INBOX_VIEW_PERMISSIONS, None);

    let trimmed = raw_run_id.trim();
    let parsed_run_id = trimmed.parse::<RunId>().ok();
    let run_info_opt = match parsed_run_id {
        Some(run_id) => WorkflowController::find(run_id).await?,
        None => None,
    };

    // Inspect AI workflows first with strict live ownership / asset-edit / collection-edit RBAC
    // plus live AI config, capability, daily token budget, and rate-limit enforcement so
    // `reviews.manage` / `workflows.manage` or revoked-permission owners can never requeue
    // unauthorized AI tasks or bypass AI guardrails.
    if let (Some(run_id), Some(run_info)) = (parsed_run_id, run_info_opt.as_ref()) {
        let wf_name = run_info.workflow();
        if wf_name == AI_EDITORIAL_TASK_WORKFLOW_NAME
            || wf_name == "stoke.ai_translate"
            || wf_name == AI_BULK_ALT_TEXT_WORKFLOW_NAME
            || wf_name == AI_BULK_SEO_WORKFLOW_NAME
        {
            let owner_id = run_info
                .attributes()
                .get("owner_user_id")
                .and_then(|s| s.parse::<i64>().ok());
            let is_owner = owner_id == Some(user.id);

            match wf_name {
                AI_EDITORIAL_TASK_WORKFLOW_NAME => {
                    if !is_owner && !is_ai_admin {
                        if !has_global_access {
                            return Ok(forbidden_response(
                                &user,
                                &request,
                                &cp_prefix,
                                "workflows.manage",
                                None,
                                "Workflows",
                                "retry failed workflow runs",
                                Some("ai-inbox"),
                            )
                            .await);
                        }
                        return Ok(not_found_response(
                            &request,
                            &format!("Workflow run '{run_id}' not found."),
                        ));
                    }
                }
                AI_BULK_ALT_TEXT_WORKFLOW_NAME => {
                    let can_edit_assets =
                        roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None);
                    if !is_ai_admin && !can_edit_assets {
                        if !can_view_ai_inbox || !user_can_view_assets(&user, &roles) {
                            if !has_global_access {
                                return Ok(forbidden_response(
                                    &user,
                                    &request,
                                    &cp_prefix,
                                    "workflows.manage",
                                    None,
                                    "Workflows",
                                    "retry failed workflow runs",
                                    Some("ai-inbox"),
                                )
                                .await);
                            }
                            return Ok(not_found_response(
                                &request,
                                &format!("Workflow run '{run_id}' not found."),
                            ));
                        }
                        return Ok(forbidden_response(
                            &user,
                            &request,
                            &cp_prefix,
                            "assets.edit",
                            None,
                            "Workflows",
                            "retry AI bulk alt-text workflow runs",
                            Some("ai-inbox"),
                        )
                        .await);
                    }
                }
                AI_BULK_SEO_WORKFLOW_NAME => {
                    if !is_ai_admin {
                        let collection = run_info
                            .attributes()
                            .get("collection")
                            .map(String::as_str)
                            .filter(|c| !c.is_empty());
                        let can_edit_col = collection.is_some_and(|col| {
                            roles_allow_permission(&user, &roles, "entries.edit", Some(col))
                        });
                        if !can_edit_col {
                            let can_see_in_inbox = can_view_ai_inbox
                                && collection
                                    .is_some_and(|col| user_can_view_collection(&user, &roles, col));
                            if !can_see_in_inbox {
                                if !has_global_access {
                                    return Ok(forbidden_response(
                                        &user,
                                        &request,
                                        &cp_prefix,
                                        "workflows.manage",
                                        None,
                                        "Workflows",
                                        "retry failed workflow runs",
                                        Some("ai-inbox"),
                                    )
                                    .await);
                                }
                                return Ok(not_found_response(
                                    &request,
                                    &format!("Workflow run '{run_id}' not found."),
                                ));
                            }
                            return Ok(forbidden_response(
                                &user,
                                &request,
                                &cp_prefix,
                                "entries.edit",
                                collection,
                                "Workflows",
                                "retry AI bulk SEO workflow runs",
                                Some("ai-inbox"),
                            )
                            .await);
                        }
                    }
                }
                _ => {
                    if !is_ai_admin {
                        let run_id_str = run_id.to_string();
                        let collection = run_info
                            .attributes()
                            .get("collection")
                            .cloned()
                            .or(resolve_workflow_run_collection(&state, run_info, &run_id_str).await);
                        let col_ref = collection.as_deref().filter(|c| !c.is_empty());
                        let can_edit_col = col_ref.is_some_and(|col| {
                            roles_allow_permission(&user, &roles, "entries.edit", Some(col))
                        });
                        if !(is_owner && can_edit_col) {
                            let can_see_in_inbox = can_view_ai_inbox
                                && col_ref
                                    .is_some_and(|col| user_can_view_collection(&user, &roles, col));
                            if !can_see_in_inbox {
                                if !has_global_access {
                                    return Ok(forbidden_response(
                                        &user,
                                        &request,
                                        &cp_prefix,
                                        "workflows.manage",
                                        None,
                                        "Workflows",
                                        "retry failed workflow runs",
                                        Some("ai-inbox"),
                                    )
                                    .await);
                                }
                                return Ok(not_found_response(
                                    &request,
                                    &format!("Workflow run '{run_id}' not found."),
                                ));
                            }
                            return Ok(forbidden_response(
                                &user,
                                &request,
                                &cp_prefix,
                                "entries.edit",
                                col_ref,
                                "Workflows",
                                "retry AI translation workflow runs",
                                Some("ai-inbox"),
                            )
                            .await);
                        }
                    }
                }
            }

            let live_config = state.content_store.config();
            let app_cfg = laravel::config();
            let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
                Ok(ai) => ai,
                Err(err) => return Ok(err.into_cp_response()),
            };
            if wf_name == AI_BULK_ALT_TEXT_WORKFLOW_NAME {
                if let Err(err) = ensure_ai_alt_text_enabled(&live_config, &effective_ai) {
                    return Ok(err.into_cp_response());
                }
            } else if let Err(err) =
                ensure_ai_capability(&live_config, &effective_ai, AiCapability::Text)
            {
                return Ok(err.into_cp_response());
            }
            if let Err(err) = ensure_daily_budget_available(&live_config.ai).await {
                return Ok(err.into_cp_response());
            }
            let (rate_limit_action, rpm) = match wf_name {
                AI_EDITORIAL_TASK_WORKFLOW_NAME => (
                    "workflows.retry.ai_editorial_task",
                    live_config.ai.rate_limit_rpm,
                ),
                AI_BULK_ALT_TEXT_WORKFLOW_NAME | AI_BULK_SEO_WORKFLOW_NAME => (
                    AI_BULK_RATE_LIMIT_ACTION,
                    bulk_ai_rate_limit_rpm(live_config.ai.rate_limit_rpm),
                ),
                _ => (
                    "workflows.retry.ai_translate",
                    live_config.ai.rate_limit_rpm,
                ),
            };
            if let Err(resp) = enforce_ai_rate_limit(user.id, rate_limit_action, rpm).await {
                return Ok(resp);
            }
        } else if !has_global_access {
            let run_id_str = run_id.to_string();
            let authorized_run = resolve_workflow_run_collection(&state, run_info, &run_id_str)
                .await
                .as_deref()
                .is_some_and(|collection| {
                    roles_allow_permission(&user, &roles, "entries.publish", Some(collection))
                });
            if !authorized_run {
                // `is_ai_admin` lacking global workflow access receives `404` on missing runs;
                // return matching `404` on unauthorized non-AI runs to prevent existence oracles.
                if is_ai_admin {
                    return Ok(not_found_response(
                        &request,
                        &format!("Workflow run '{run_id}' not found."),
                    ));
                }
                return Ok(forbidden_response(
                    &user,
                    &request,
                    &cp_prefix,
                    "workflows.manage",
                    None,
                    "Workflows",
                    "retry failed workflow runs",
                    Some("ai-inbox"),
                )
                .await);
            }
        }
    } else if !has_global_access && !is_ai_admin {
        // Fail closed with uniform 403 for non-global callers on missing or malformed run IDs so
        // they cannot distinguish missing runs from unauthorized runs (`404` vs `403` oracle).
        return Ok(forbidden_response(
            &user,
            &request,
            &cp_prefix,
            "workflows.manage",
            None,
            "Workflows",
            "retry failed workflow runs",
            Some("ai-inbox"),
        )
        .await);
    }

    let Some(run_id) = parsed_run_id else {
        return Ok(not_found_response(
            &request,
            &format!("Workflow run '{trimmed}' not found."),
        ));
    };

    let Some(run_info) = run_info_opt else {
        return Ok(not_found_response(
            &request,
            &format!("Workflow run '{run_id}' not found."),
        ));
    };

    let run_id_str = run_id.to_string();

    let current_status = WorkflowRunStatus::from(run_info.status());
    if current_status != WorkflowRunStatus::Failed || run_info.purged() {
        let message = if run_info.purged() {
            "This workflow run's payload was purged and cannot be retried."
        } else {
            "Only failed workflow runs can be retried."
        };
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "workflow_not_retryable",
                "runId": run_id_str,
                "workflow": run_info.workflow(),
                "status": current_status.as_str(),
                "purged": run_info.purged(),
                "message": message,
            }),
        ));
    }

    let retried = WorkflowController::retry(run_id).await?;
    if !retried {
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "workflow_not_retryable",
                "runId": run_id_str,
                "workflow": run_info.workflow(),
                "status": current_status.as_str(),
                "purged": run_info.purged(),
                "message": "This workflow run can no longer be retried.",
            }),
        ));
    }

    let next_status = WorkflowController::status(run_id)
        .await
        .ok()
        .flatten()
        .unwrap_or(WorkflowRunStatus::Pending);

    record_cp_audit(
        &user,
        "cp.workflows.retry",
        Some(format!("workflow:{run_id_str}")),
        Some(format!(
            "Retried failed workflow '{}' ({run_id_str})",
            run_info.workflow()
        )),
        None,
        None,
    )
    .await;

    let message = format!("Requeued failed workflow run {run_id_str}.");
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "runId": run_id_str,
                "workflow": run_info.workflow(),
                "previousStatus": current_status.as_str(),
                "status": next_status.as_str(),
                "message": message,
            }),
        ));
    }

    inertia.flash("success", message);
    Ok(Redirect::back().into_response())
}

/// Ensures active schedules and open reviews are cleaned up when an entry is deleted.
pub(crate) async fn cleanup_entry_workflows_on_delete(entry_id: &str, site: &str) {
    let _ = cancel_active_schedule_for_entry(entry_id, site, "entry_deleted").await;
    let _ = cancel_open_reviews_for_entry(entry_id, site, "entry_deleted").await;
    // Also catch any cross-site stragglers keyed by entry_id.
    let _ = db::query!("DELETE FROM entry_schedules WHERE entry_id = {entry_id}")
        .delete()
        .await;
}
