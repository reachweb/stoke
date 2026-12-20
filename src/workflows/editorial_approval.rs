//! Durable Editorial Approval Workflow (`T5.4`, `R5.1 §2.3`).
//!
//! Coordinates the `In Review` lifecycle:
//! 1. Broadcasts `EditorialReviewUpdated` immediately over `private-cp.ai.inbox`.
//! 2. Suspends durably via `run.wait_for(review_token::<ReviewDecision>(self.review_id))`.
//! 3. Upon reviewer decision (`Approved` or `ChangesRequested`), idempotently publishes the entry
//!    or returns it to `Draft` with reviewer feedback, recording a revision snapshot, audit log,
//!    HTML cache invalidation, origin lineage sync, and immediate `EntrySaved` +
//!    `EditorialReviewUpdated` broadcasts.

use std::sync::Arc;

use chrono::Utc;
use laravel::container::Inject;
use laravel::event;
use laravel::model::{create, update};
use laravel::queue::Queueable;
use laravel::time::ToSpan;
use laravel::workflow::{Run, workflow};
use stoke_core::schema::{CoercionOptions, EntryStatus};
use stoke_core::store::UpsertEntryInput;

use crate::compat::workflow::{WorkflowController, chrono_to_jiff, review_token};
use crate::events::EditorialReviewUpdated;
use crate::http::handlers::cp::entries::{broadcast_entry_saved, entry_display_title};
use crate::http::handlers::cp::revisions::record_entry_revision_best_effort;
use crate::http::handlers::cp::sites::sync_origin_entry_lineage;
use crate::http::handlers::cp::workflows::run_observed_transaction;
use crate::models::{AuditLog, EditorialReview, User};
use crate::state::AppState;
use crate::workflows::scheduled_publish::delete_active_schedule_in_tx;

/// Typed reviewer decision signal delivered through `src/compat/workflow.rs`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ReviewDecision {
    Approved {
        reviewer_id: i64,
        feedback: Option<String>,
    },
    ChangesRequested {
        reviewer_id: i64,
        feedback: String,
    },
}

/// Deterministic completion outcome returned by [`EditorialApprovalWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize, laravel::Enum)]
#[serde(rename_all = "snake_case")]
pub enum EditorialApprovalOutcome {
    Published,
    ReturnedToDraft,
    TimedOut,
    Cancelled,
    SkippedMissingEntry,
}

/// Durable workflow managing a single `editorial_reviews` approval request.
#[derive(Debug, Clone, Queueable)]
pub struct EditorialApprovalWorkflow {
    pub review_id: i64,
    pub entry_id: String,
    pub collection: String,
    pub site: String,
}

#[workflow(name = "stoke.editorial_approval", queue = "workflows")]
impl EditorialApprovalWorkflow {
    async fn handle(
        self,
        run: &Run,
        state: Inject<AppState>,
    ) -> laravel::Result<EditorialApprovalOutcome> {
        run.step("broadcast_submitted", async {
            broadcast_review_updated(
                self.review_id,
                &self.entry_id,
                &self.collection,
                &self.site,
                "in_review",
                None,
            )
            .await;
            Ok::<_, laravel::Error>(())
        })
        .await?;

        let decision = run
            .wait_for(review_token::<ReviewDecision>(self.review_id))
            .timeout(30.days())
            .await?;

        run.step("apply_review_decision", async {
            Box::pin(apply_review_decision_idempotent(&state, self.review_id, decision)).await
        })
        .tries(3)
        .await
    }
}

/// Broadcasts [`EditorialReviewUpdated`] immediately over `private-cp.ai.inbox` (best-effort).
pub async fn broadcast_review_updated(
    review_id: i64,
    entry_id: &str,
    collection: &str,
    site: &str,
    status: &str,
    reviewer_id: Option<i64>,
) {
    let payload = EditorialReviewUpdated {
        review_id,
        entry_id: entry_id.to_owned(),
        collection: collection.to_owned(),
        site: site.to_owned(),
        status: status.to_owned(),
        reviewer_id,
        updated_at: Utc::now().to_rfc3339(),
    };

    if let Err(err) = event::dispatch(payload).await {
        tracing::warn!(
            target: "stoke::broadcast",
            review_id,
            entry_id = %entry_id,
            error = %err,
            "failed to broadcast EditorialReviewUpdated event"
        );
    }
}

/// Applies an editorial approval or request-changes decision idempotently.
///
/// Safe to execute either from [`EditorialApprovalWorkflow`]'s `apply_review_decision` step or
/// synchronously from `POST /cp/reviews/{id}/decide` when running without a background worker
/// (or for MCP-created reviews without an attached workflow run).
pub async fn apply_review_decision_idempotent(
    state: &AppState,
    review_id: i64,
    decision: Option<ReviewDecision>,
) -> laravel::Result<EditorialApprovalOutcome> {
    let Some(mut review) = EditorialReview::find(review_id).await? else {
        return Ok(EditorialApprovalOutcome::Cancelled);
    };

    if review.status == "cancelled" {
        return Ok(EditorialApprovalOutcome::Cancelled);
    }

    let now = Utc::now();
    let now_ts = chrono_to_jiff(now).unwrap_or_else(|_| laravel::now().timestamp());

    let Some(decision) = decision else {
        // Review wait timed out after 30 days -> expire review and return entry to Draft.
        if review.status == "in_review" {
            update!(review {
                status: "expired",
                decided_at: Some(now_ts),
            })
            .await?;
        }
        let graph = state.content_store.load();
        if let Some(entry) = graph.entries_by_id.get(&review.entry_id).cloned()
            && entry.collection == review.collection
            && entry.site == review.site
            && entry.status == EntryStatus::InReview
        {
            let _ = state
                .content_store
                .upsert_entry(UpsertEntryInput {
                    id: Some(entry.id.clone()),
                    collection: entry.collection.clone(),
                    blueprint: Some(entry.blueprint.clone()),
                    site: Some(entry.site.clone()),
                    origin_id: entry.origin_id.clone(),
                    slug: entry.slug.clone(),
                    status: EntryStatus::Draft,
                    published_at: entry.published_at,
                    updated_at: None,
                    updated_by: Some("Stoke Workflow".to_owned()),
                    data: entry.data.clone(),
                    body_markdown: entry.body_markdown.clone(),
                    expected_etag: Some(entry.content_hash.clone()),
                    coercion_options: CoercionOptions::default(),
                })
                .await;
        }
        broadcast_review_updated(
            review.id,
            &review.entry_id,
            &review.collection,
            &review.site,
            "expired",
            review.reviewer_id,
        )
        .await;
        return Ok(EditorialApprovalOutcome::TimedOut);
    };

    let (target_review_status, target_entry_status, reviewer_id, feedback_opt) = match &decision {
        ReviewDecision::Approved {
            reviewer_id,
            feedback,
        } => ("approved", EntryStatus::Published, *reviewer_id, feedback.clone()),
        ReviewDecision::ChangesRequested {
            reviewer_id,
            feedback,
        } => (
            "rejected",
            EntryStatus::Draft,
            *reviewer_id,
            Some(feedback.clone()),
        ),
    };

    // Ensure SQL review row reflects the final decision and clear any leftover schedule inside an
    // observed transaction, firing cache invalidations, workflow cancellations, auto-commit, and
    // Reverb broadcasts strictly after `TransactionOutcome::Committed`.
    let graph = state.content_store.load();
    let Some(existing) = graph
        .entries_by_id
        .get(&review.entry_id)
        .filter(|entry| entry.collection == review.collection && entry.site == review.site)
        .cloned()
    else {
        let rev_id = review.id;
        let entry_id = review.entry_id.clone();
        let collection = review.collection.clone();
        let site = review.site.clone();
        let need_update = review.status == "in_review";
        run_observed_transaction(
            async move |_tx| {
                if need_update {
                    update!(review {
                        status: target_review_status,
                        reviewer_id: Some(reviewer_id),
                        feedback: feedback_opt.clone(),
                        decided_at: Some(now_ts),
                    })
                    .await?;
                }
                Ok(((), (rev_id, entry_id, collection, site)))
            },
            move |(rev_id, entry_id, collection, site)| async move {
                broadcast_review_updated(
                    rev_id,
                    &entry_id,
                    &collection,
                    &site,
                    target_review_status,
                    Some(reviewer_id),
                )
                .await;
            },
        )
        .await?;
        return Ok(EditorialApprovalOutcome::SkippedMissingEntry);
    };

    // Idempotency guard: if the target entry status has already been persisted on disk (e.g.
    // applied synchronously by the HTTP decision endpoint before a background worker ran), ensure
    // SQL review status is synced and return without writing duplicate revisions/audit/broadcasts.
    if existing.status == target_entry_status {
        if review.status == "in_review" {
            update!(review {
                status: target_review_status,
                reviewer_id: Some(reviewer_id),
                feedback: feedback_opt.clone(),
                decided_at: Some(now_ts),
            })
            .await?;
        }
        return Ok(match decision {
            ReviewDecision::Approved { .. } => EditorialApprovalOutcome::Published,
            ReviewDecision::ChangesRequested { .. } => EditorialApprovalOutcome::ReturnedToDraft,
        });
    }

    let (reviewer_name, reviewer_email) = User::find(reviewer_id)
        .await
        .ok()
        .flatten()
        .map(|u| (u.name, u.email))
        .unwrap_or_else(|| ("Reviewer".to_owned(), "cms@stoke.local".to_owned()));

    let before_hash = existing.content_hash.clone();
    let published_at = if target_entry_status == EntryStatus::Published {
        existing.published_at.or(Some(now))
    } else {
        existing.published_at
    };

    let input = UpsertEntryInput {
        id: Some(existing.id.clone()),
        collection: existing.collection.clone(),
        blueprint: Some(existing.blueprint.clone()),
        site: Some(existing.site.clone()),
        origin_id: existing.origin_id.clone(),
        slug: existing.slug.clone(),
        status: target_entry_status,
        published_at,
        updated_at: None,
        updated_by: Some(reviewer_name.clone()),
        data: existing.data.clone(),
        body_markdown: existing.body_markdown.clone(),
        expected_etag: Some(before_hash.clone()),
        coercion_options: CoercionOptions::default(),
    };

    let saved = state
        .content_store
        .upsert_entry(input)
        .await
        .map_err(|err| laravel::Error::msg(format!("failed to apply review decision: {err}")))?;

    let title = entry_display_title(&saved);
    let rev_msg = match &decision {
        ReviewDecision::Approved { .. } => {
            format!("Approved and published by {reviewer_name}")
        }
        ReviewDecision::ChangesRequested { .. } => {
            format!("Returned to draft — changes requested by {reviewer_name}")
        }
    };
    let audit_action = match &decision {
        ReviewDecision::Approved { .. } => "workflow.review_approved",
        ReviewDecision::ChangesRequested { .. } => "workflow.review_changes_requested",
    };
    let cancel_reason = match &decision {
        ReviewDecision::Approved { .. } => "approved_and_published",
        ReviewDecision::ChangesRequested { .. } => "changes_requested",
    };
    let git_action = match &decision {
        ReviewDecision::Approved { .. } => "approve-publish",
        ReviewDecision::ChangesRequested { .. } => "request-changes",
    };
    let outcome = match &decision {
        ReviewDecision::Approved { .. } => EditorialApprovalOutcome::Published,
        ReviewDecision::ChangesRequested { .. } => EditorialApprovalOutcome::ReturnedToDraft,
    };

    struct DecisionPostCommit {
        state: AppState,
        existing: Arc<stoke_core::models::Entry>,
        saved: Arc<stoke_core::models::Entry>,
        title: String,
        review_id: i64,
        reviewer_id: i64,
        reviewer_name: String,
        reviewer_email: String,
        rev_msg: String,
        audit_action: &'static str,
        before_hash: String,
        target_review_status: &'static str,
        cancel_reason: &'static str,
        git_action: &'static str,
        superseded_schedule_run_id: Option<String>,
    }

    let tx_state = state.clone();
    let tx_existing = existing.clone();
    let tx_saved = saved.clone();
    let tx_title = title.clone();
    let tx_reviewer_name = reviewer_name.clone();
    let tx_reviewer_email = reviewer_email.clone();
    let review_id_val = review.id;

    run_observed_transaction(
        async move |_tx| {
            if review.status == "in_review" {
                update!(review {
                    status: target_review_status,
                    reviewer_id: Some(reviewer_id),
                    feedback: feedback_opt.clone(),
                    decided_at: Some(now_ts),
                })
                .await?;
            }

            let superseded_schedule_run_id =
                delete_active_schedule_in_tx(&tx_existing.id, &tx_existing.site)
                    .await?
                    .flatten();

            let post = DecisionPostCommit {
                state: tx_state,
                existing: tx_existing,
                saved: tx_saved,
                title: tx_title,
                review_id: review_id_val,
                reviewer_id,
                reviewer_name: tx_reviewer_name,
                reviewer_email: tx_reviewer_email,
                rev_msg,
                audit_action,
                before_hash,
                target_review_status,
                cancel_reason,
                git_action,
                superseded_schedule_run_id,
            };
            Ok(((), post))
        },
        |post| async move {
            // Best-effort revision & audit writes run post-commit so a secondary-table error
            // can never abort the primary PostgreSQL transaction (`SQLSTATE 25P02`).
            record_entry_revision_best_effort(
                &post.state,
                &post.saved,
                Some(post.reviewer_id),
                Some(post.rev_msg.clone()),
            )
            .await;

            let _ = create!(AuditLog {
                actor_type: "human",
                actor_id: Some(post.reviewer_id.to_string()),
                transport: Some("workflow".to_owned()),
                action: post.audit_action,
                target_path: Some(post.saved.source_path.to_string_lossy().replace('\\', "/")),
                diff_summary: Some(format!("{} ('{}')", post.rev_msg, post.title)),
                before_hash: Some(post.before_hash),
                after_hash: Some(post.saved.content_hash.clone()),
                outcome: "ok",
                duration_ms: None,
            })
            .await;

            let _ = WorkflowController::cancel_by_id_str(
                post.superseded_schedule_run_id.as_deref(),
                post.cancel_reason,
            )
            .await;

            // Invalidate static HTML & sitemap caches on publish.
            if post.saved.status == EntryStatus::Published {
                post.state
                    .html_cache
                    .invalidate_tag(&format!("entry:{}", post.saved.id));
                post.state
                    .html_cache
                    .invalidate_tag(&format!("collection:{}", post.saved.collection));
                if let Ok(mut guard) = post.state.sitemap_cache.write() {
                    guard.clear();
                }
            }

            Box::pin(sync_origin_entry_lineage(
                &post.state,
                &post.existing,
                &post.saved,
                Some(&post.reviewer_name),
            ))
            .await;
            let saved_rel = post.saved.source_path.to_string_lossy().replace('\\', "/");
            post.state
                .auto_commit_if_enabled(
                    &[saved_rel],
                    &post.saved.collection,
                    post.git_action,
                    &post.saved.slug,
                    &stoke_git::GitAuthor::new(&post.reviewer_name, &post.reviewer_email),
                )
                .await;
            broadcast_entry_saved(&post.saved, &post.title).await;
            broadcast_review_updated(
                post.review_id,
                &post.saved.id,
                &post.saved.collection,
                &post.saved.site,
                post.target_review_status,
                Some(post.reviewer_id),
            )
            .await;
        },
    )
    .await?;

    Ok(outcome)
}
