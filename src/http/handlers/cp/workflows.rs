//! Control Panel Editorial Approval & Scheduled Publishing Workflow Handlers (`T5.4`).
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + session + CSRF):
//! - `POST /cp/collections/{handle}/entries/{id}/publish`       — Publish now (`entries.publish`)
//! - `POST /cp/collections/{handle}/entries/{id}/schedule`      — Schedule or reschedule (`entries.publish`)
//! - `POST /cp/collections/{handle}/entries/{id}/draft`         — Revert to draft / cancel schedule & review (`entries.edit` or `entries.publish`)
//! - `POST /cp/collections/{handle}/entries/{id}/submit-review` — Assign reviewer & start `EditorialApprovalWorkflow` (`entries.edit`)
//! - `POST /cp/reviews/{id}/decide`                             — Approve & publish or request changes with required feedback (fail-closed reviewer/RBAC check)

use chrono::{DateTime, Utc};
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::Inertia;
use laravel::model::{create, update};
use laravel::routing::Params;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::schema::{CoercionOptions, EntryStatus};
use stoke_core::store::{StoreError, UpsertEntryInput};

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::compat::workflow::{
    WorkflowController, WorkflowRunStatus, chrono_to_jiff, jiff_to_chrono, review_token,
};
use crate::http::handlers::cp::entries::{
    broadcast_entry_saved, build_etag_conflict_response, entry_display_title, forbidden_response,
    format_relative_time, json_map_to_field_values, json_no_store, load_user_roles,
    map_store_error_to_field_errors, not_found_response, record_cp_audit, resolve_expected_etag,
    roles_allow_any, roles_allow_permission, status_slug, wants_json_api,
};
use crate::http::handlers::cp::revisions::{
    delete_user_autosave, record_entry_revision_best_effort,
};
use crate::http::handlers::cp::shared::initials_for_name;
use crate::http::handlers::cp::sites::sync_origin_entry_lineage;
use crate::models::{EditorialReview, EntrySchedule, Revision, Role, User};
use crate::state::AppState;
use crate::workflows::{
    EditorialApprovalWorkflow, ReviewDecision, ScheduledPublishWorkflow,
    apply_review_decision_idempotent, broadcast_review_updated, cancel_active_schedule_for_entry,
};

const MAX_NOTE_CHARS: usize = 500;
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
/// Requires `entries.publish` on `review.collection` (or super-admin), AND one of:
/// - `user` is the explicitly assigned reviewer (`review.reviewer_id == Some(user.id)`), OR
/// - `user` is a super-admin or holds `reviews.approve` / `reviews.manage`, OR
/// - the review has no specific assignee (`review.reviewer_id.is_none()`, e.g. MCP draft review).
pub(crate) fn user_can_decide_review(user: &User, roles: &[Role], review: &EditorialReview) -> bool {
    if user.is_super_admin {
        return true;
    }
    let can_publish = roles_allow_permission(user, roles, "entries.publish", Some(&review.collection));
    if !can_publish {
        return false;
    }
    let is_assigned = review.reviewer_id == Some(user.id);
    let can_approve_any = roles_allow_any(user, roles, &["reviews.approve", "reviews.manage"], None);
    is_assigned || can_approve_any || review.reviewer_id.is_none()
}

/// Checks whether a candidate reviewer user is permitted to review/publish entries in `collection`.
async fn user_is_eligible_reviewer(candidate: &User, collection: &str) -> bool {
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

async fn project_review_summary(
    review: &EditorialReview,
    current_user: &User,
    current_roles: &[Role],
) -> EditorialReviewSummaryDto {
    let now = Utc::now();
    let created_dt = jiff_to_chrono(review.created_at).unwrap_or(now);
    let decided_at = review
        .decided_at
        .and_then(|ts| jiff_to_chrono(ts).ok())
        .map(|dt| dt.to_rfc3339());

    let author_name = match review.author_id {
        Some(aid) => User::find(aid)
            .await
            .ok()
            .flatten()
            .map(|u| u.name)
            .unwrap_or_else(|| "Editor".to_owned()),
        None => "MCP Agent".to_owned(),
    };

    let reviewer_name = match review.reviewer_id {
        Some(rid) => User::find(rid).await.ok().flatten().map(|u| u.name),
        None => None,
    };

    let since_label = if let Some(rev_id) = review.base_revision_id
        && let Ok(Some(rev)) = Revision::find(rev_id).await
        && let Ok(dt) = jiff_to_chrono(rev.created_at)
    {
        Some(format!("since {} snapshot", dt.format("%b %d")))
    } else {
        None
    };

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

    let mut reviews = EditorialReview::query()
        .filter(EditorialReview::entry_id.eq(entry_id))
        .filter(EditorialReview::site.eq(site))
        .get()
        .await
        .unwrap_or_default();
    reviews.sort_by_key(|r| r.id);

    let active_review = match reviews.iter().rev().find(|r| r.status == "in_review") {
        Some(row) => Some(project_review_summary(row, user, roles).await),
        None => None,
    };

    let latest_feedback_review = match reviews
        .iter()
        .rev()
        .find(|r| r.status == "rejected" && r.feedback.as_deref().is_some_and(|f| !f.trim().is_empty()))
    {
        Some(row) => Some(project_review_summary(row, user, roles).await),
        None => None,
    };

    (active_schedule, active_review, latest_feedback_review)
}

/// Cancels any currently pending `in_review` rows for `(entry_id, site)` when an entry is
/// published directly, scheduled, reverted to draft, or superseded by a fresh review request.
pub(crate) async fn cancel_open_reviews_for_entry(
    entry_id: &str,
    site: &str,
    reason: &str,
) -> laravel::Result<usize> {
    let open_reviews = EditorialReview::query()
        .filter(EditorialReview::entry_id.eq(entry_id))
        .filter(EditorialReview::site.eq(site))
        .filter(EditorialReview::status.eq("in_review"))
        .get()
        .await?;

    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let mut cancelled_count = 0usize;

    for mut row in open_reviews {
        let run_id = row.workflow_run_id.clone();
        update!(row {
            status: "cancelled",
            decided_at: Some(now_ts),
        })
        .await?;

        let _ = WorkflowController::cancel_by_id_str(run_id.as_deref(), reason).await;
        broadcast_review_updated(
            row.id,
            &row.entry_id,
            &row.collection,
            &row.site,
            "cancelled",
            row.reviewer_id,
        )
        .await;
        cancelled_count += 1;
    }

    Ok(cancelled_count)
}

fn current_wall_utc() -> DateTime<Utc> {
    jiff_to_chrono(laravel::now().timestamp()).unwrap_or_else(|_| Utc::now())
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
    existing: &stoke_core::models::Entry,
    overrides: &OptionalEntryUpdateFields,
    next_status: EntryStatus,
    published_at: Option<DateTime<Utc>>,
    expected_etag: Option<String>,
    actor_name: &str,
) -> Result<UpsertEntryInput, Vec<FieldError>> {
    let slug = match overrides
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => s.to_owned(),
        None => existing.slug.clone(),
    };
    let data = match &overrides.data {
        Some(raw) => json_map_to_field_values(raw)?,
        None => existing.data.clone(),
    };
    let body_markdown = match &overrides.body_markdown {
        Some(body) => Some(body.clone()),
        None => existing.body_markdown.clone(),
    };

    Ok(UpsertEntryInput {
        id: Some(existing.id.clone()),
        collection: existing.collection.clone(),
        blueprint: overrides
            .blueprint
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some(existing.blueprint.clone())),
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

    // 2. Rotate `schedule_nonce` in `entry_schedules` and cancel any prior sleeping run.
    let new_nonce = ulid::Ulid::generate().to_string();
    let scheduled_ts = chrono_to_jiff(publish_dt)?;

    let previous_run_id = if let Some(mut prev_row) = EntrySchedule::query()
        .filter(EntrySchedule::entry_id.eq(&saved.id))
        .filter(EntrySchedule::site.eq(&saved.site))
        .first()
        .await?
    {
        let old_id = prev_row.workflow_run_id.clone();
        update!(prev_row {
            collection: saved.collection.clone(),
            schedule_nonce: new_nonce.clone(),
            workflow_run_id: None,
            scheduled_at: scheduled_ts,
            created_by: Some(user.id),
        })
        .await?;
        old_id
    } else {
        create!(EntrySchedule {
            entry_id: saved.id.clone(),
            collection: saved.collection.clone(),
            site: saved.site.clone(),
            schedule_nonce: new_nonce.clone(),
            workflow_run_id: None,
            scheduled_at: scheduled_ts,
            created_by: Some(user.id),
        })
        .await?;
        None
    };

    if let Err(err) = WorkflowController::cancel_by_id_str(previous_run_id.as_deref(), "rescheduled").await {
        tracing::warn!(
            target: "stoke::workflows",
            entry_id = %saved.id,
            error = %err,
            "best-effort cancel of previous ScheduledPublishWorkflow failed (nonce already rotated)"
        );
    }

    // Cancel any open `in_review` request when an authorized publisher schedules the entry.
    let _ = cancel_open_reviews_for_entry(&saved.id, &saved.site, "scheduled").await;

    // 3. Start new durable `ScheduledPublishWorkflow` and persist its `workflow_run_id`.
    let started = ScheduledPublishWorkflow {
        entry_id: saved.id.clone(),
        collection: saved.collection.clone(),
        site: saved.site.clone(),
        publish_at_rfc3339: publish_dt.to_rfc3339(),
        schedule_nonce: new_nonce.clone(),
    }
    .start()
    .attribute("entry_id", &saved.id)
    .attribute("schedule_nonce", &new_nonce)
    .await?;
    let run_id_str = started.to_string();

    let entry_id_ref = saved.id.as_str();
    let site_ref = saved.site.as_str();
    let nonce_ref = new_nonce.as_str();
    let run_id_ref = run_id_str.as_str();
    let _ = db::query!(
        "UPDATE entry_schedules SET workflow_run_id = {run_id_ref} WHERE entry_id = {entry_id_ref} AND site = {site_ref} AND schedule_nonce = {nonce_ref}"
    )
    .update()
    .await;

    let title = entry_display_title(&saved);
    let label = format_schedule_banner_label(publish_dt);
    let action_msg = if was_reschedule {
        format!("Updated schedule for \"{title}\" to {label}.")
    } else {
        format!("Scheduled \"{title}\" for {label}.")
    };

    record_entry_revision_best_effort(&state, &saved, Some(user.id), Some(action_msg.clone())).await;
    let _ = delete_user_autosave(&saved.id, user.id).await;
    let saved_rel = saved.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        if was_reschedule {
            "cp.entries.reschedule"
        } else {
            "cp.entries.schedule"
        },
        Some(saved_rel.clone()),
        Some(action_msg.clone()),
        Some(before_hash),
        Some(saved.content_hash.clone()),
    )
    .await;
    state
        .auto_commit_if_enabled(
            &[saved_rel],
            &saved.collection,
            if was_reschedule { "reschedule" } else { "schedule" },
            &saved.slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;
    broadcast_entry_saved(&saved, &title).await;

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

    // Cancel any active schedule or prior open review so at most one active review exists per entry.
    let _ = cancel_active_schedule_for_entry(&saved.id, &saved.site, "submitted_for_review").await;
    let _ = cancel_open_reviews_for_entry(&saved.id, &saved.site, "superseded").await;

    // Capture the latest prior revision ID as baseline for reviewer diff comparisons.
    let prior_rev_id = Revision::query()
        .filter(Revision::entry_id.eq(&saved.id))
        .filter(Revision::collection.eq(&saved.collection))
        .filter(Revision::site.eq(&saved.site))
        .get()
        .await
        .ok()
        .and_then(|mut list| {
            list.sort_by_key(|r| r.id);
            list.last().map(|r| r.id)
        });

    let mut review_row = create!(EditorialReview {
        entry_id: saved.id.clone(),
        collection: saved.collection.clone(),
        site: saved.site.clone(),
        status: "in_review",
        author_id: Some(user.id),
        reviewer_id: assigned_reviewer.as_ref().map(|r| r.id),
        notes: note.clone(),
        base_etag: Some(before_hash.clone()),
        base_revision_id: prior_rev_id,
    })
    .await?;

    // Start durable `EditorialApprovalWorkflow` claiming its typed resume token atomically
    // at start time (`R5.1 §2.3`) so immediate approvals buffer safely in `workflow_resumes`.
    let token = review_token::<ReviewDecision>(review_row.id);
    let started = EditorialApprovalWorkflow {
        review_id: review_row.id,
        entry_id: saved.id.clone(),
        collection: saved.collection.clone(),
        site: saved.site.clone(),
    }
    .start()
    .unique(format!("stoke.review.{}", review_row.id))
    .claim(token)
    .attribute("entry_id", &saved.id)
    .await?;
    let run_id_str = started.id().to_string();

    update!(review_row {
        workflow_run_id: Some(run_id_str.clone()),
    })
    .await?;

    let title = entry_display_title(&saved);
    let message = match assigned_reviewer.as_ref() {
        Some(reviewer) => format!("Submitted \"{title}\" to {} for review.", reviewer.name),
        None => format!("Submitted \"{title}\" for editorial review."),
    };

    record_entry_revision_best_effort(&state, &saved, Some(user.id), Some(message.clone())).await;
    let _ = delete_user_autosave(&saved.id, user.id).await;
    record_cp_audit(
        &user,
        "cp.entries.submit_review",
        Some(saved.source_path.to_string_lossy().replace('\\', "/")),
        Some(message.clone()),
        Some(before_hash),
        Some(saved.content_hash.clone()),
    )
    .await;

    broadcast_review_updated(
        review_row.id,
        &saved.id,
        &saved.collection,
        &saved.site,
        "in_review",
        review_row.reviewer_id,
    )
    .await;
    broadcast_entry_saved(&saved, &title).await;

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

    // Atomic guarded transition prevents duplicate approvals or racing double-clicks.
    let now_ts = chrono_to_jiff(current_wall_utc()).unwrap_or_else(|_| laravel::now().timestamp());
    let reviewer_id = user.id;
    let feedback_ref = feedback.as_deref();
    let updated_rows = db::query!(
        "UPDATE editorial_reviews SET status = {next_review_status}, reviewer_id = {reviewer_id}, feedback = {feedback_ref}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {review_id} AND status = 'in_review'"
    )
    .update()
    .await?;

    if updated_rows == 0 {
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "review_already_decided",
                "message": "This review has already been decided.",
            }),
        ));
    }

    // Resume durable `EditorialApprovalWorkflow` via `src/compat/workflow.rs`.
    let token = review_token::<ReviewDecision>(review_id);
    let resumed_workflow = WorkflowController::resume_typed(token, typed_decision.clone()).await?;

    // Apply the flat-file state transition idempotently if no synchronous worker has already
    // completed the workflow run (keeps single-process CP & MCP reviews instantaneous while
    // allowing async workers to complete idempotently later with zero duplicate revisions).
    let workflow_completed = WorkflowController::status_by_id_str(review.workflow_run_id.as_deref())
        .await
        .ok()
        .flatten()
        == Some(WorkflowRunStatus::Completed);

    let outcome = if !resumed_workflow || !workflow_completed {
        Some(apply_review_decision_idempotent(&state, review_id, Some(typed_decision)).await?)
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

/// Ensures active schedules and open reviews are cleaned up when an entry is deleted.
pub(crate) async fn cleanup_entry_workflows_on_delete(entry_id: &str, site: &str) {
    let _ = cancel_active_schedule_for_entry(entry_id, site, "entry_deleted").await;
    let _ = cancel_open_reviews_for_entry(entry_id, site, "entry_deleted").await;
    // Also catch any cross-site stragglers keyed by entry_id.
    let _ = db::query!("DELETE FROM entry_schedules WHERE entry_id = {entry_id}")
        .delete()
        .await;
}
