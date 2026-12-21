//! Durable Scheduled Publishing Workflow (`T5.4`, `R5.1 §2.2`).
//!
//! Combines native `WorkflowController::cancel(prev_run_id, reason)` with a deterministic SQL
//! `schedule_nonce` guard stored in `entry_schedules`:
//! - Rescheduling generates a fresh ULID nonce, updates `entry_schedules`, cancels the previous
//!   workflow run best-effort, and launches a new [`ScheduledPublishWorkflow`].
//! - Reverting to draft, publishing manually, or deleting the entry removes the `entry_schedules`
//!   row BEFORE mutating disk and cancels the active workflow run.
//! - If a stale sleeping run ever wakes up (due to a cancel-vs-step race or restart replay),
//!   its `schedule_nonce` check inside `run.step("publish_entry", ...)` immediately exits cleanly
//!   with [`ScheduledPublishOutcome::SkippedStaleNonce`] without touching disk!

use chrono::{DateTime, Utc};
use laravel::container::Inject;
use laravel::db;
use laravel::model::create;
use laravel::queue::Queueable;
use laravel::workflow::{Run, fatal, workflow};
use stoke_core::schema::{CoercionOptions, EntryStatus};
use stoke_core::store::UpsertEntryInput;

use crate::compat::workflow::{WorkflowController, chrono_to_jiff};
use crate::http::handlers::cp::entries::{broadcast_entry_saved, entry_display_title};
use crate::http::handlers::cp::revisions::record_entry_revision_best_effort;
use crate::http::handlers::cp::sites::sync_origin_entry_lineage;
use crate::models::{AuditLog, EntrySchedule};
use crate::state::AppState;

/// Deterministic completion outcome recorded by [`ScheduledPublishWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum ScheduledPublishOutcome {
    /// Entry matched the active `schedule_nonce` and was atomically published.
    Published,
    /// Schedule row was removed or superseded by a newer `schedule_nonce` (safe no-op).
    SkippedStaleNonce,
    /// Target entry no longer exists on disk (safe no-op).
    SkippedEntryMissing,
    /// Target entry is no longer in `Scheduled` status (safe no-op).
    SkippedStatusChanged,
}

/// Durable workflow that sleeps until `publish_at_rfc3339` and atomically publishes `entry_id`
/// only if `schedule_nonce` still matches the active `entry_schedules` SQL row.
#[derive(Debug, Clone, Queueable)]
pub struct ScheduledPublishWorkflow {
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub publish_at_rfc3339: String,
    pub schedule_nonce: String,
}

#[workflow(name = "stoke.scheduled_publish", queue = "workflows")]
impl ScheduledPublishWorkflow {
    async fn handle(
        self,
        run: &Run,
        state: Inject<AppState>,
    ) -> laravel::Result<ScheduledPublishOutcome> {
        // Pure deterministic parse from workflow input (zero I/O or wall-clock reads outside steps).
        let publish_dt = DateTime::parse_from_rfc3339(&self.publish_at_rfc3339)
            .map_err(|err| {
                fatal(laravel::Error::msg(format!(
                    "invalid scheduled publish_at timestamp '{}': {err}",
                    self.publish_at_rfc3339
                )))
            })?
            .with_timezone(&Utc);
        let wake_ts = chrono_to_jiff(publish_dt)?;

        run.sleep_until(wake_ts)
            .named("wait_until_publish_at")
            .await?;

        run.step("publish_entry", async {
            execute_scheduled_publish_step(
                &state,
                &self.entry_id,
                &self.collection,
                &self.site,
                &self.schedule_nonce,
            )
            .await
        })
        .tries(3)
        .await
    }
}

/// Executes the idempotent `publish_entry` step guarded by `entry_schedules.schedule_nonce`.
async fn execute_scheduled_publish_step(
    state: &AppState,
    entry_id: &str,
    collection: &str,
    site: &str,
    schedule_nonce: &str,
) -> laravel::Result<ScheduledPublishOutcome> {
    // 1. Deterministic SQL nonce guard (defeats cancel-vs-step races and restart replays).
    let Some(active_schedule) = EntrySchedule::query()
        .filter(EntrySchedule::entry_id.eq(entry_id))
        .filter(EntrySchedule::site.eq(site))
        .first()
        .await?
    else {
        return Ok(ScheduledPublishOutcome::SkippedStaleNonce);
    };

    if active_schedule.schedule_nonce != schedule_nonce {
        return Ok(ScheduledPublishOutcome::SkippedStaleNonce);
    }

    // 2. Verify flat-file entry still exists in the expected collection/site and stays `Scheduled`.
    let graph = state.content_store.load();
    let Some(existing) = graph.entries_by_id.get(entry_id).cloned() else {
        let _ = db::query!(
            "DELETE FROM entry_schedules WHERE entry_id = {entry_id} AND site = {site} AND schedule_nonce = {schedule_nonce}"
        )
        .delete()
        .await;
        return Ok(ScheduledPublishOutcome::SkippedEntryMissing);
    };

    if existing.collection != collection || existing.site != site {
        return Ok(ScheduledPublishOutcome::SkippedEntryMissing);
    }

    // If the entry was already published (e.g. benign concurrent edit or step replay after a
    // previous attempt wrote disk before deleting the schedule row) or transitioned away from
    // `Scheduled`, clean up the stale schedule row and exit cleanly.
    if existing.status != EntryStatus::Scheduled {
        let _ = db::query!(
            "DELETE FROM entry_schedules WHERE entry_id = {entry_id} AND site = {site} AND schedule_nonce = {schedule_nonce}"
        )
        .delete()
        .await;
        return Ok(ScheduledPublishOutcome::SkippedStatusChanged);
    }

    // 3. Re-verify active `schedule_nonce` immediately before mutating disk, run `upsert_entry`
    //    first, and ONLY THEN delete the `entry_schedules` row. Leaving the row intact on
    //    transient or `EtagMismatch` errors ensures step retries and manual workflow retries
    //    succeed instead of falsely returning `SkippedStaleNonce` and stranding the entry.
    let nonce_still_active = EntrySchedule::query()
        .filter(EntrySchedule::entry_id.eq(entry_id))
        .filter(EntrySchedule::site.eq(site))
        .filter(EntrySchedule::schedule_nonce.eq(schedule_nonce))
        .first()
        .await?
        .is_some();
    if !nonce_still_active {
        return Ok(ScheduledPublishOutcome::SkippedStaleNonce);
    }

    let before_hash = existing.content_hash.clone();
    let input = UpsertEntryInput {
        id: Some(existing.id.clone()),
        collection: existing.collection.clone(),
        blueprint: Some(existing.blueprint.clone()),
        site: Some(existing.site.clone()),
        origin_id: existing.origin_id.clone(),
        slug: existing.slug.clone(),
        status: EntryStatus::Published,
        published_at: existing.published_at.or_else(|| Some(Utc::now())),
        updated_at: None,
        updated_by: Some("Stoke Scheduler".to_owned()),
        data: existing.data.clone(),
        body_markdown: existing.body_markdown.clone(),
        expected_etag: Some(before_hash.clone()),
        coercion_options: CoercionOptions::default(),
    };

    let saved = state
        .content_store
        .upsert_entry(input)
        .await
        .map_err(|err| laravel::Error::msg(format!("failed to publish scheduled entry: {err}")))?;

    db::query!(
        "DELETE FROM entry_schedules WHERE entry_id = {entry_id} AND site = {site} AND schedule_nonce = {schedule_nonce}"
    )
    .delete()
    .await?;

    // 4. Record immutable revision + audit log + lineage sync + cache invalidation + broadcast.
    let title = entry_display_title(&saved);
    record_entry_revision_best_effort(
        state,
        &saved,
        active_schedule.created_by,
        Some("Published automatically via scheduled workflow".to_owned()),
    )
    .await;

    let _ = create!(AuditLog {
        actor_type: "system",
        actor_id: active_schedule.created_by.map(|id| id.to_string()),
        transport: Some("workflow".to_owned()),
        action: "workflow.scheduled_publish",
        target_path: Some(saved.source_path.to_string_lossy().replace('\\', "/")),
        diff_summary: Some(format!("Scheduled publish completed for '{title}' ({})", saved.slug)),
        before_hash: Some(before_hash),
        after_hash: Some(saved.content_hash.clone()),
        outcome: "ok",
        duration_ms: None,
    })
    .await;

    // Static HTML cache & sitemap invalidation (alongside ContentStore's StoreEvent + Webhook listener).
    state.html_cache.invalidate_tag(&format!("entry:{}", saved.id));
    state
        .html_cache
        .invalidate_tag(&format!("collection:{}", saved.collection));
    if let Ok(mut guard) = state.sitemap_cache.write() {
        guard.clear();
    }

    sync_origin_entry_lineage(state, &existing, &saved, Some("Stoke Scheduler")).await;
    broadcast_entry_saved(&saved, &title).await;

    Ok(ScheduledPublishOutcome::Published)
}

/// Deletes any active `entry_schedules` row for `(entry_id, site)` inside the caller's active
/// database transaction and returns its prior `workflow_run_id` (if any) so the caller can
/// best-effort cancel the workflow strictly after [`laravel::db::TransactionOutcome::Committed`].
pub async fn delete_active_schedule_in_tx(
    entry_id: &str,
    site: &str,
) -> laravel::Result<Option<Option<String>>> {
    let existing = EntrySchedule::query()
        .filter(EntrySchedule::entry_id.eq(entry_id))
        .filter(EntrySchedule::site.eq(site))
        .first()
        .await?;

    let Some(row) = existing else {
        return Ok(None);
    };

    let run_id = row.workflow_run_id.clone();
    row.delete().await?;
    Ok(Some(run_id))
}

/// Removes any active `entry_schedules` row for `(entry_id, site)` BEFORE status changes and
/// best-effort cancels its linked workflow run via [`WorkflowController`].
pub async fn cancel_active_schedule_for_entry(
    entry_id: &str,
    site: &str,
    reason: &str,
) -> laravel::Result<bool> {
    let Some(run_id) = delete_active_schedule_in_tx(entry_id, site).await? else {
        return Ok(false);
    };

    if let Err(err) = WorkflowController::cancel_by_id_str(run_id.as_deref(), reason).await {
        tracing::warn!(
            target: "stoke::workflows",
            entry_id = %entry_id,
            site = %site,
            reason = %reason,
            error = %err,
            "best-effort scheduled workflow cancellation failed (schedule_nonce already invalidated)"
        );
    }

    Ok(true)
}
