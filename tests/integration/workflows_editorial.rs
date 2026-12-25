//! Durable Editorial Approval & Scheduled Publishing Workflows Integration Tests (`T5.4`).
//!
//! Verifies:
//! 1. `ScheduledPublishWorkflow`: scheduling via `POST /cp/collections/{handle}/entries/{id}/schedule`
//!    persists an `entry_schedules` row (zero operational keys in the `.md` flat file), sleeps
//!    durably (`app.travel(...)`), and upon wakeup atomically publishes the entry, appends a
//!    `Revision`, records an `AuditLog`, invalidates static HTML cache, broadcasts `EntrySaved`,
//!    and makes the public URL return 200 OK.
//! 2. Rescheduling rotates `schedule_nonce` and cancels the previous workflow run; replaying a
//!    stale-nonce run across a simulated restart exits safely with `SkippedStaleNonce` without
//!    publishing early, while the latest nonce publishes on time.
//! 3. Reverting to Draft (`POST .../draft`) cancels the active schedule and prevents stale runs
//!    from publishing.
//! 4. `EditorialApprovalWorkflow`: submitting for review (`POST .../submit-review`) broadcasts
//!    `EditorialReviewUpdated` immediately and suspends waiting on the durable typed review token.
//!    Requesting changes requires feedback (`422` when empty), reverts entry to Draft, records
//!    feedback in SQL (never in `.md`), and completes the workflow with `ChangesRequested`.
//!    Approving publishes idempotently (`ApprovedAndPublished`) and rejects duplicate decisions
//!    with `409 Conflict`.
//! 5. Fail-closed RBAC: users without `entries.publish` receive `403 Forbidden` on `/publish`,
//!    `/schedule`, and `/reviews/{id}/decide`; unassigned publishers without `reviews.approve`
//!    cannot decide another reviewer's review (`403`).
//! 6. An MCP caller without publish rights can't change an entry that waits for its schedule.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use app::compat::workflow::{WorkflowController, WorkflowRunStatus, review_token};
use app::events::{EditorialReviewUpdated, EntrySaved};
use app::http::middleware::html_cache::CachedHtmlResponse;
use app::models::{AuditLog, EditorialReview, EntrySchedule, Revision, Role, User};
use app::state::AppState;
use app::workflows::{
    EditorialApprovalOutcome, EditorialApprovalWorkflow, ReviewDecision, ScheduledPublishOutcome,
    ScheduledPublishWorkflow,
};
use chrono::{Duration as ChronoDuration, Utc};
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::{Value, json};
use stoke_core::schema::EntryStatus;
use tempfile::TempDir;

const ARTICLE_ID: &str = "01JWFLWART0000000000000001";

fn build_workflows_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("templates/articles")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
"##,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/collections/articles/article.yaml"),
        r#"
handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    fs::write(
        root.join("templates/articles/show.html"),
        "<!doctype html><html><body><h1>{{ entry.title }}</h1><p>{{ entry.summary }}</p></body></html>",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/winter-notes.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: Winter Notes on Flat Files
slug: winter-notes
status: draft
updated_at: 2026-12-18T10:00:00Z
summary: Early draft notes.
---
Draft body content.
"#
        ),
    )
    .unwrap();

    dir
}

fn workflows_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-wf-test"),
            ("REVERB_APP_KEY", "stoke-wf-key"),
            ("REVERB_APP_SECRET", "stoke-wf-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
        ])
        .refresh_database()
        .create()
}

async fn assign_role(user: &User, role: &Role) -> laravel::Result<()> {
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(())
}

#[laravel::test]
async fn scheduled_publish_workflow_sleeps_durably_and_publishes_cleanly() -> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let publisher_role = create!(Role {
            handle: "publisher",
            title: "Publisher",
            permissions: json!(["entries.view", "entries.edit", "entries.publish"]),
        })
        .await?;
        let publisher = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&publisher, &publisher_role).await?;

        let broadcasts = broadcast::fake();

        // Prime static HTML cache so we can verify invalidation upon scheduled publish.
        let state = laravel::resolve::<AppState>().await?;
        let now_real = Utc::now();
        let tags: HashSet<String> = [format!("entry:{ARTICLE_ID}"), "collection:articles".to_owned()]
            .into_iter()
            .collect();
        state.html_cache.insert(
            "default",
            "/articles/winter-notes",
            CachedHtmlResponse::new(
                Arc::from(b"<html>stale-cached-placeholder</html>".as_slice()),
                Arc::from("etag-stale"),
                Arc::from("text/html; charset=utf-8"),
                now_real,
                now_real + ChronoDuration::hours(24),
                tags,
            ),
        );
        assert!(
            state
                .html_cache
                .get("default", "/articles/winter-notes")
                .is_some()
        );

        // Schedule publish 2 hours in the future (relative to `laravel::now()`).
        let now_chrono =
            app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let publish_at = now_chrono + ChronoDuration::hours(2);

        let sched_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&publisher)
            .header("accept", "application/json")
            .json(json!({
                "publishAt": publish_at.to_rfc3339(),
                "slug": "winter-notes",
                "data": {
                    "title": "Winter Notes on Flat Files",
                    "summary": "Scheduled summary ready for morning drop."
                }
            }))
            .await;
        sched_res.assert_ok();
        let sched_json: Value = sched_res.json();
        assert_eq!(sched_json["status"], "scheduled");
        let nonce = sched_json["scheduleNonce"]
            .as_str()
            .expect("scheduleNonce")
            .to_owned();
        assert!(sched_json["workflowRunId"].as_str().is_some());

        // Flat file MUST stay clean: status=scheduled, zero operational nonce/workflow keys.
        let raw_md =
            fs::read_to_string(dir.path().join("content/collections/articles/winter-notes.md"))?;
        assert!(raw_md.contains("status: scheduled"));
        assert!(!raw_md.contains("schedule_nonce"));
        assert!(!raw_md.contains("workflow_run_id"));

        // Entry is still unpublished before `publish_at` elapses.
        let before_public = app.get("/articles/winter-notes").await;
        before_public.assert_not_found();

        // Execute the durable `ScheduledPublishWorkflow` via `app.workflow(...)`.
        let run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: publish_at.to_rfc3339(),
                schedule_nonce: nonce.clone(),
            })
            .await;
        run.assert_sleeping();

        // Still scheduled after only 1 hour.
        app.travel(1.hours());
        run.advance().await.assert_sleeping();
        assert_eq!(
            state
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .unwrap()
                .status,
            EntryStatus::Scheduled
        );

        // Travel past `publish_at` (+2 more hours = +3 hours total) -> wakes and publishes!
        app.travel(2.hours());
        run.advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::Published);

        let after = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .expect("published entry");
        assert_eq!(after.status, EntryStatus::Published);

        // Schedule row cleaned up, revision + audit log persisted, cache invalidated, EntrySaved emitted.
        assert_eq!(EntrySchedule::query().count().await?, 0);
        assert!(
            Revision::query()
                .filter(Revision::entry_id.eq(ARTICLE_ID))
                .count()
                .await?
                >= 2
        );
        let audit_count = AuditLog::query()
            .filter(AuditLog::action.eq("workflow.scheduled_publish"))
            .count()
            .await?;
        assert_eq!(audit_count, 1);
        assert!(
            state
                .html_cache
                .get("default", "/articles/winter-notes")
                .is_none()
        );
        broadcasts.assert_broadcasted::<EntrySaved>();

        // Public route now renders live HTML (200 OK).
        let after_public = app.get("/articles/winter-notes").await;
        after_public.assert_ok();
        assert!(
            after_public
                .text()
                .contains("Scheduled summary ready for morning drop.")
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn reschedule_rotates_nonce_and_cancels_previous_run_so_stale_replay_is_noop()
-> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let now_chrono =
            app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let first_time = now_chrono + ChronoDuration::hours(1);
        let second_time = now_chrono + ChronoDuration::hours(5);

        // 1. Initial schedule (+1h).
        let first_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "publishAt": first_time.to_rfc3339() }))
            .await;
        first_res.assert_ok();
        let first_json: Value = first_res.json();
        let nonce_1 = first_json["scheduleNonce"].as_str().unwrap().to_owned();
        let run_id_1 = first_json["workflowRunId"].as_str().unwrap().to_owned();

        // 2. Reschedule to +5h -> rotates nonce and cancels `run_id_1`.
        let second_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "publishAt": second_time.to_rfc3339() }))
            .await;
        second_res.assert_ok();
        let second_json: Value = second_res.json();
        let nonce_2 = second_json["scheduleNonce"].as_str().unwrap().to_owned();
        assert_ne!(nonce_1, nonce_2);
        assert_eq!(second_json["rescheduled"], true);

        assert_eq!(
            WorkflowController::status_by_id_str(Some(&run_id_1)).await?,
            Some(WorkflowRunStatus::Cancelled)
        );

        // 3. Simulate a restart / cancel-vs-step race where the old `nonce_1` run wakes at +2h.
        let stale_run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: first_time.to_rfc3339(),
                schedule_nonce: nonce_1,
            })
            .await;
        app.travel(2.hours());
        stale_run
            .advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::SkippedStaleNonce);

        // Entry MUST remain `Scheduled` (NOT published early!) and `entry_schedules` still holds `nonce_2`.
        let state = laravel::resolve::<AppState>().await?;
        assert_eq!(
            state
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .unwrap()
                .status,
            EntryStatus::Scheduled
        );
        let active_row = EntrySchedule::query().first_or_fail().await?;
        assert_eq!(active_row.schedule_nonce, nonce_2);

        // 4. Advance past `second_time` (+4h more = +6h total) -> `nonce_2` run publishes cleanly.
        let current_run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: second_time.to_rfc3339(),
                schedule_nonce: nonce_2,
            })
            .await;
        app.travel(4.hours());
        current_run
            .advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::Published);
        assert_eq!(
            state
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .unwrap()
                .status,
            EntryStatus::Published
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn revert_to_draft_cancels_active_schedule_and_makes_stale_run_noop() -> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let now_chrono =
            app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let publish_at = now_chrono + ChronoDuration::hours(2);

        let sched_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "publishAt": publish_at.to_rfc3339() }))
            .await;
        sched_res.assert_ok();
        let sched_json: Value = sched_res.json();
        let nonce = sched_json["scheduleNonce"].as_str().unwrap().to_owned();
        let run_id = sched_json["workflowRunId"].as_str().unwrap().to_owned();

        // Stale ETag on `/draft` MUST return 409 Conflict and preserve the active schedule!
        let stale_draft = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/draft"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .header("if-match", "\"stale-draft-etag\"")
            .json(json!({}))
            .await;
        stale_draft.assert_status(409);
        assert_eq!(EntrySchedule::query().count().await?, 1);

        // Revert to Draft cancels the schedule and deletes `entry_schedules`.
        let draft_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/draft"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        draft_res.assert_ok();
        assert_eq!(draft_res.json()["status"], "draft");
        assert_eq!(EntrySchedule::query().count().await?, 0);
        assert_eq!(
            WorkflowController::status_by_id_str(Some(&run_id)).await?,
            Some(WorkflowRunStatus::Cancelled)
        );

        // Even if an old run replays after publish_at, it safely no-ops.
        let replayed = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: publish_at.to_rfc3339(),
                schedule_nonce: nonce,
            })
            .await;
        app.travel(3.hours());
        replayed
            .advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::SkippedStaleNonce);

        let state = laravel::resolve::<AppState>().await?;
        assert_eq!(
            state
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .unwrap()
                .status,
            EntryStatus::Draft
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn editorial_approval_workflow_request_changes_and_approve_publish_across_restarts()
-> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let author_role = create!(Role {
            handle: "author",
            title: "Author",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let reviewer_role = create!(Role {
            handle: "editor",
            title: "Managing Editor",
            permissions: json!([
                "entries.view:articles",
                "entries.edit:articles",
                "entries.publish:articles"
            ]),
        })
        .await?;

        let author = create!(User {
            name: "Samira Malik",
            email: "sam@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let reviewer = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&author, &author_role).await?;
        assign_role(&reviewer, &reviewer_role).await?;

        let broadcasts = broadcast::fake();

        // 1. Author submits for review assigning Elena with a one-line note.
        let submit_res = app
            .post(format!(
                "/cp/collections/articles/entries/{ARTICLE_ID}/submit-review"
            ))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({
                "reviewerId": reviewer.id,
                "note": "Ready for copy-edit before Friday issue."
            }))
            .await;
        submit_res.assert_created();
        let submit_json: Value = submit_res.json();
        let review_id_1 = submit_json["reviewId"].as_i64().expect("reviewId");
        assert_eq!(submit_json["status"], "in_review");

        broadcasts.assert_broadcasted::<EditorialReviewUpdated>();

        // Flat file has `status: in_review` and ZERO operational review metadata.
        let raw_md =
            fs::read_to_string(dir.path().join("content/collections/articles/winter-notes.md"))?;
        assert!(raw_md.contains("status: in_review"));
        assert!(!raw_md.contains("reviewer_id"));
        assert!(!raw_md.contains("feedback"));

        // 2. Requesting changes without feedback fails closed with 422.
        let empty_feedback = app
            .post(format!("/cp/reviews/{review_id_1}/decide"))
            .acting_as(&reviewer)
            .header("accept", "application/json")
            .json(json!({
                "decision": "changes_requested",
                "feedback": "   "
            }))
            .await;
        empty_feedback.assert_unprocessable();

        // 3. Assigned reviewer requests changes with feedback -> reverts to Draft + stores feedback in SQL.
        let req_changes = app
            .post(format!("/cp/reviews/{review_id_1}/decide"))
            .acting_as(&reviewer)
            .header("accept", "application/json")
            .json(json!({
                "decision": "changes_requested",
                "feedback": "Please tighten the opening paragraph and verify metrics."
            }))
            .await;
        req_changes.assert_ok();
        assert_eq!(req_changes.json()["entryStatus"], "draft");

        let review_1_row = EditorialReview::find_or_fail(review_id_1).await?;
        assert_eq!(review_1_row.status, "rejected");
        assert_eq!(
            review_1_row.feedback.as_deref(),
            Some("Please tighten the opening paragraph and verify metrics.")
        );
        assert!(review_1_row.decided_at.is_some());

        // Double decision on already-decided review fails closed with 409 Conflict.
        let double_decide = app
            .post(format!("/cp/reviews/{review_id_1}/decide"))
            .acting_as(&reviewer)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await;
        double_decide.assert_status(409);

        // 4. Author revises and re-submits; verify durable `EditorialApprovalWorkflow` token wait/resume
        //    across a simulated restart (`app.workflow` + `WorkflowController::resume_typed`).
        let submit_2 = app
            .post(format!(
                "/cp/collections/articles/entries/{ARTICLE_ID}/submit-review"
            ))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({
                "reviewerId": reviewer.id,
                "note": "Tightened intro per feedback.",
                "data": {
                    "title": "Winter Notes on Flat Files",
                    "summary": "Crisp tightened opening summary."
                }
            }))
            .await;
        submit_2.assert_created();
        let review_id_2 = submit_2.json()["reviewId"].as_i64().unwrap();

        // Create a standalone durable workflow instance to exercise the wait_for -> resume_typed
        // state machine directly (simulating a worker waking up after process restart).
        let synthetic_review = create!(EditorialReview {
            entry_id: ARTICLE_ID,
            collection: "articles",
            site: "default",
            status: "in_review",
            author_id: Some(author.id),
            reviewer_id: Some(reviewer.id),
            notes: "Durable restart simulation.",
        })
        .await?;
        let token = review_token::<ReviewDecision>(synthetic_review.id);
        let wf_run = app
            .workflow(EditorialApprovalWorkflow {
                review_id: synthetic_review.id,
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
            })
            .await;
        wf_run.assert_waiting_for(&token);

        let delivered = WorkflowController::resume_typed(
            token,
            ReviewDecision::Approved {
                reviewer_id: reviewer.id,
                feedback: None,
            },
        )
        .await?;
        assert!(delivered);

        wf_run
            .advance()
            .await
            .assert_completed_with(EditorialApprovalOutcome::Published);

        let state = laravel::resolve::<AppState>().await?;
        let published_entry = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .expect("entry published");
        assert_eq!(published_entry.status, EntryStatus::Published);

        // Also test direct HTTP approval path after returning entry to in_review.
        let revert = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/draft"))
            .acting_as(&reviewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        revert.assert_ok();

        let submit_3 = app
            .post(format!(
                "/cp/collections/articles/entries/{ARTICLE_ID}/submit-review"
            ))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({ "reviewerId": reviewer.id }))
            .await;
        submit_3.assert_created();
        let review_id_3 = submit_3.json()["reviewId"].as_i64().unwrap();
        assert_ne!(review_id_3, review_id_2);

        let approve_http = app
            .post(format!("/cp/reviews/{review_id_3}/decide"))
            .acting_as(&reviewer)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await;
        approve_http.assert_ok();
        assert_eq!(approve_http.json()["entryStatus"], "published");

        let review_3_row = EditorialReview::find_or_fail(review_id_3).await?;
        assert_eq!(review_3_row.status, "approved");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn workflow_rbac_and_validation_enforced_fail_closed() -> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let author_role = create!(Role {
            handle: "author_only",
            title: "Author Only",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let publisher_role = create!(Role {
            handle: "publisher",
            title: "Publisher",
            permissions: json!([
                "entries.view:articles",
                "entries.edit:articles",
                "entries.publish:articles"
            ]),
        })
        .await?;

        let author = create!(User {
            name: "Author NoPublish",
            email: "author@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let assigned_reviewer = create!(User {
            name: "Assigned Reviewer",
            email: "assigned@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let other_publisher = create!(User {
            name: "Other Publisher",
            email: "other@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&author, &author_role).await?;
        assign_role(&assigned_reviewer, &publisher_role).await?;
        assign_role(&other_publisher, &publisher_role).await?;

        // 1. Author without `entries.publish` is rejected on `/publish` and `/schedule`.
        let pub_denied = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/publish"))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        pub_denied.assert_forbidden();

        let future = (app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?
            + ChronoDuration::hours(3))
        .to_rfc3339();
        let sched_denied = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({ "publishAt": future }))
            .await;
        sched_denied.assert_forbidden();

        // Author cannot bypass `/schedule` via `PUT /cp/collections/articles/entries/{id}` with `status: "scheduled"`.
        let put_schedule_bypass = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({
                "slug": "winter-notes",
                "status": "scheduled",
                "blueprint": "collections/articles/article",
                "site": "default",
                "data": { "title": "Bypass Schedule" },
                "bodyMarkdown": ""
            }))
            .await;
        put_schedule_bypass.assert_forbidden();

        // 2. Scheduling a timestamp in the past returns 422 Unprocessable Entity.
        let past = (app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?
            - ChronoDuration::hours(1))
        .to_rfc3339();
        let past_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&assigned_reviewer)
            .header("accept", "application/json")
            .json(json!({ "publishAt": past }))
            .await;
        past_res.assert_unprocessable();

        // 3. Author submits for review assigned specifically to `assigned_reviewer`.
        let submit = app
            .post(format!(
                "/cp/collections/articles/entries/{ARTICLE_ID}/submit-review"
            ))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({ "reviewerId": assigned_reviewer.id }))
            .await;
        submit.assert_created();
        let review_id = submit.json()["reviewId"].as_i64().unwrap();

        // Author cannot approve their own review (no `entries.publish`).
        let author_decide = app
            .post(format!("/cp/reviews/{review_id}/decide"))
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await;
        author_decide.assert_forbidden();

        // Another publisher NOT assigned to this review (and without `reviews.approve`) is rejected!
        let unassigned_decide = app
            .post(format!("/cp/reviews/{review_id}/decide"))
            .acting_as(&other_publisher)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await;
        unassigned_decide.assert_forbidden();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn observed_transaction_runs_post_commit_hooks_strictly_on_commit_and_skips_on_rollback()
-> laravel::Result<()> {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let committed_hits = Arc::new(AtomicUsize::new(0));
        let rolled_back_hits = Arc::new(AtomicUsize::new(0));
        let nested_rolled_back_hits = Arc::new(AtomicUsize::new(0));

        // 1. Committed transaction runs `on_commit` strictly after commit and persists SQL.
        let hits_ok = Arc::clone(&committed_hits);
        app::http::handlers::cp::workflows::run_observed_transaction(
            async |_tx| {
                create!(AuditLog {
                    actor_type: "system",
                    actor_id: None,
                    transport: Some("test".to_owned()),
                    action: "test.tx.committed",
                    target_path: None,
                    diff_summary: None,
                    before_hash: None,
                    after_hash: None,
                    outcome: "ok",
                    duration_ms: None,
                })
                .await?;
                Ok(((), ()))
            },
            move |()| async move {
                hits_ok.fetch_add(1, Ordering::SeqCst);
            },
        )
        .await?;
        assert_eq!(committed_hits.load(Ordering::SeqCst), 1);
        assert_eq!(
            AuditLog::query()
                .filter(AuditLog::action.eq("test.tx.committed"))
                .count()
                .await?,
            1
        );

        // 2. Rolled-back transaction discards SQL writes AND never invokes `on_commit`.
        let hits_err = Arc::clone(&rolled_back_hits);
        let err_res: laravel::Result<()> =
            app::http::handlers::cp::workflows::run_observed_transaction(
                async |_tx| {
                    create!(AuditLog {
                        actor_type: "system",
                        actor_id: None,
                        transport: Some("test".to_owned()),
                        action: "test.tx.rolled_back",
                        target_path: None,
                        diff_summary: None,
                        before_hash: None,
                        after_hash: None,
                        outcome: "ok",
                        duration_ms: None,
                    })
                    .await?;
                    Err::<((), ()), _>(laravel::Error::msg("intentional rollback"))
                },
                move |()| async move {
                    hits_err.fetch_add(1, Ordering::SeqCst);
                },
            )
            .await;
        assert!(err_res.is_err());
        assert_eq!(rolled_back_hits.load(Ordering::SeqCst), 0);
        assert_eq!(
            AuditLog::query()
                .filter(AuditLog::action.eq("test.tx.rolled_back"))
                .count()
                .await?,
            0
        );

        // 3. Savepoint nested inside an outer transaction that rolls back MUST NOT deadlock and
        //    MUST NOT fire `on_commit`.
        let hits_nested = Arc::clone(&nested_rolled_back_hits);
        let nested_res: laravel::Result<()> = db::transaction(async move |_outer_tx| {
            app::http::handlers::cp::workflows::run_observed_transaction(
                async |_inner_tx| {
                    create!(AuditLog {
                        actor_type: "system",
                        actor_id: None,
                        transport: Some("test".to_owned()),
                        action: "test.tx.nested_rolled_back",
                        target_path: None,
                        diff_summary: None,
                        before_hash: None,
                        after_hash: None,
                        outcome: "ok",
                        duration_ms: None,
                    })
                    .await?;
                    Ok(((), ()))
                },
                move |()| async move {
                    hits_nested.fetch_add(1, Ordering::SeqCst);
                },
            )
            .await?;

            Err(laravel::Error::msg("outer rollback"))
        })
        .await;
        assert!(nested_res.is_err());
        assert_eq!(nested_rolled_back_hits.load(Ordering::SeqCst), 0);
        assert_eq!(
            AuditLog::query()
                .filter(AuditLog::action.eq("test.tx.nested_rolled_back"))
                .count()
                .await?,
            0
        );

        // 4. When `db::transaction` returns an `AfterCommitError` AFTER SQL committed,
        //    `run_observed_transaction` MUST still run `on_commit` before propagating `Err`.
        let after_commit_err_hits = Arc::new(AtomicUsize::new(0));
        let hits_ac = Arc::clone(&after_commit_err_hits);
        let ac_res: laravel::Result<()> =
            app::http::handlers::cp::workflows::run_observed_transaction(
                async |_tx| {
                    create!(AuditLog {
                        actor_type: "system",
                        actor_id: None,
                        transport: Some("test".to_owned()),
                        action: "test.tx.after_commit_err",
                        target_path: None,
                        diff_summary: None,
                        before_hash: None,
                        after_hash: None,
                        outcome: "ok",
                        duration_ms: None,
                    })
                    .await?;
                    db::after_commit(|| async {
                        Err::<(), _>(laravel::Error::msg("simulated after_commit hook failure"))
                    })
                    .await?;
                    Ok(((), ()))
                },
                move |()| async move {
                    hits_ac.fetch_add(1, Ordering::SeqCst);
                },
            )
            .await;
        assert!(ac_res.is_err());
        assert_eq!(
            after_commit_err_hits.load(Ordering::SeqCst),
            1,
            "on_commit must still run when SQL committed prior to AfterCommitError"
        );
        assert_eq!(
            AuditLog::query()
                .filter(AuditLog::action.eq("test.tx.after_commit_err"))
                .count()
                .await?,
            1
        );

        Ok(())
    })
    .await
}

static FAIL_RECOVERABLE_WORKFLOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

#[derive(Debug, Clone, laravel::queue::Queueable)]
struct RecoverableTestWorkflow {
    entry_id: String,
}

#[laravel::workflow::workflow(name = "stoke.test.recoverable", queue = "workflows")]
impl RecoverableTestWorkflow {
    async fn handle(self, run: &laravel::workflow::Run) -> laravel::Result<String> {
        run.step("recoverable_step", async {
            if FAIL_RECOVERABLE_WORKFLOW.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(laravel::workflow::fatal(laravel::Error::msg(
                    "simulated transient failure",
                )));
            }
            Ok(format!("recovered:{}", self.entry_id))
        })
        .await
    }
}

#[laravel::test]
async fn workflow_runs_introspection_and_retry_endpoint_recover_failed_runs_with_rbac_and_audit()
-> laravel::Result<()> {
    use std::sync::atomic::Ordering;
    use app::compat::workflow::WorkflowRunFilter;

    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Admin Operator",
            email: "admin-retry@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;
        let author_role = create!(Role {
            handle: "author_only",
            title: "Author",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let pages_pub_role = create!(Role {
            handle: "pages_publisher",
            title: "Pages Publisher",
            permissions: json!(["entries.publish:pages"]),
        })
        .await?;
        let articles_pub_role = create!(Role {
            handle: "articles_publisher",
            title: "Articles Publisher",
            permissions: json!(["entries.publish:articles"]),
        })
        .await?;

        let author = create!(User {
            name: "Author Only",
            email: "author-retry@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let pages_pub = create!(User {
            name: "Pages Publisher",
            email: "pages-pub@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let articles_pub = create!(User {
            name: "Articles Publisher",
            email: "articles-pub@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&author, &author_role).await?;
        assign_role(&pages_pub, &pages_pub_role).await?;
        assign_role(&articles_pub, &articles_pub_role).await?;

        // 1. Start a recoverable workflow that fails on its first advance.
        FAIL_RECOVERABLE_WORKFLOW.store(true, Ordering::SeqCst);
        let failed_run_id = RecoverableTestWorkflow {
            entry_id: ARTICLE_ID.to_owned(),
        }
        .start()
        .attribute("entry_id", ARTICLE_ID)
        .await?;
        assert_eq!(
            WorkflowController::status(failed_run_id).await?,
            Some(WorkflowRunStatus::Failed)
        );

        // Also start a purged failed run to verify 409 rejection for purged payloads.
        let purged_run_id = RecoverableTestWorkflow {
            entry_id: ARTICLE_ID.to_owned(),
        }
        .start()
        .attribute("entry_id", ARTICLE_ID)
        .purge_when_finished()
        .await?;
        assert_eq!(
            WorkflowController::status(purged_run_id).await?,
            Some(WorkflowRunStatus::Failed)
        );

        // 2. Verify `WorkflowController::list_runs` filters by workflow, status, attribute, limit.
        let failed_runs = WorkflowController::list_runs(
            WorkflowRunFilter::new()
                .workflow("stoke.test.recoverable")
                .status(WorkflowRunStatus::Failed)
                .attribute("entry_id", ARTICLE_ID)
                .limit(10),
        )
        .await?;
        assert!(
            failed_runs.iter().any(|r| r.id == failed_run_id.to_string()),
            "expected failed run {failed_run_id} in list_runs: {failed_runs:#?}"
        );
        assert!(
            failed_runs
                .iter()
                .all(|r| r.status == WorkflowRunStatus::Failed && r.workflow == "stoke.test.recoverable")
        );

        // 3. Fail-closed RBAC: unprivileged author gets 403 even on a bogus run ID (no enumeration).
        app.post("/cp/workflows/not-a-real-run-id/retry")
            .acting_as(&author)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        // Publisher scoped only to `pages` cannot retry an `articles` entry workflow run -> 403,
        // and MUST NOT receive the target collection handle (`articles`) or a 404 existence oracle
        // when probing missing or malformed run IDs.
        let cross_scope_resp = app
            .post(format!("/cp/workflows/{failed_run_id}/retry"))
            .acting_as(&pages_pub)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        cross_scope_resp.assert_forbidden();
        let cross_scope_body = cross_scope_resp.text();
        assert!(
            !cross_scope_body.contains("articles"),
            "cross-collection 403 must not disclose target collection scope: {cross_scope_body}"
        );

        app.post("/cp/workflows/00000000-0000-0000-0000-000000000000/retry")
            .acting_as(&pages_pub)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();
        app.post("/cp/workflows/not-a-real-run-id/retry")
            .acting_as(&pages_pub)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        // 4. Malformed & missing run IDs return 404 for authorized operators.
        app.post("/cp/workflows/not-a-valid-run-id/retry")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();

        // 5. Purged failed run cannot be retried -> 409 Conflict.
        let purged_resp = app
            .post(format!("/cp/workflows/{purged_run_id}/retry"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        purged_resp.assert_status(409);
        assert_eq!(purged_resp.json()["error"], "workflow_not_retryable");
        assert_eq!(purged_resp.json()["purged"], true);

        // 6. Flip failure condition to false and retry via collection-scoped publisher -> 200 OK,
        //    run completes cleanly, and an `AuditLog` entry is recorded!
        FAIL_RECOVERABLE_WORKFLOW.store(false, Ordering::SeqCst);
        let retry_resp = app
            .post(format!("/cp/workflows/{failed_run_id}/retry"))
            .acting_as(&articles_pub)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        retry_resp.assert_ok();
        let retry_json: Value = retry_resp.json();
        assert_eq!(retry_json["ok"], true);
        assert_eq!(retry_json["runId"], failed_run_id.to_string());
        assert_eq!(retry_json["previousStatus"], "failed");
        assert_eq!(
            WorkflowController::status(failed_run_id).await?,
            Some(WorkflowRunStatus::Completed)
        );

        let audit = AuditLog::query()
            .filter(AuditLog::action.eq("cp.workflows.retry"))
            .filter(AuditLog::target_path.eq(format!("workflow:{failed_run_id}")))
            .first()
            .await?
            .expect("cp.workflows.retry audit log recorded");
        assert_eq!(audit.actor_id.as_deref(), Some(articles_pub.id.to_string().as_str()));

        // 7. Retrying the now-Completed run returns 409 Conflict (`workflow_not_retryable`).
        let completed_retry = app
            .post(format!("/cp/workflows/{failed_run_id}/retry"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        completed_retry.assert_status(409);
        assert_eq!(completed_retry.json()["error"], "workflow_not_retryable");
        assert_eq!(completed_retry.json()["status"], "completed");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn scheduled_publish_preserves_schedule_row_until_upsert_succeeds_and_handles_published_replay()
-> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Elena Vance",
            email: "elena-sched-order@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let state = laravel::resolve::<AppState>().await?;
        let now_chrono = app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let publish_at = now_chrono + ChronoDuration::hours(2);

        // 1. Schedule the article.
        let sched_res = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "publishAt": publish_at.to_rfc3339() }))
            .await;
        sched_res.assert_ok();
        let nonce = sched_res.json()["scheduleNonce"]
            .as_str()
            .expect("scheduleNonce")
            .to_owned();

        let run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: publish_at.to_rfc3339(),
                schedule_nonce: nonce.clone(),
            })
            .await;
        run.assert_sleeping();

        // 2. Corrupt the required `title` on disk while leaving `status: scheduled` so
        //    `upsert_entry` fails during the scheduled publish step.
        fs::write(
            dir.path().join("content/collections/articles/winter-notes.md"),
            format!(
                r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: ""
slug: winter-notes
status: scheduled
published_at: {}
updated_at: 2026-12-18T10:00:00Z
summary: Temporarily broken required field.
---
Draft body content.
"#,
                publish_at.to_rfc3339()
            ),
        )?;
        state.content_store.reload_full().await?;

        // Wake the workflow past `publish_at`: `upsert_entry` fails, so `entry_schedules` MUST
        // remain intact (NOT prematurely deleted before `upsert_entry`).
        app.travel(3.hours());
        let _ = run.advance().await;

        let intact_row = EntrySchedule::query()
            .filter(EntrySchedule::entry_id.eq(ARTICLE_ID))
            .filter(EntrySchedule::site.eq("default"))
            .first()
            .await?
            .expect("entry_schedules row must remain intact when upsert_entry fails");
        assert_eq!(intact_row.schedule_nonce, nonce);
        assert_eq!(
            state
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .unwrap()
                .status,
            EntryStatus::Scheduled
        );

        // 3. Fix the entry on disk and retry -> publishes cleanly and ONLY THEN deletes row.
        fs::write(
            dir.path().join("content/collections/articles/winter-notes.md"),
            format!(
                r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: Recovered Scheduled Notes
slug: winter-notes
status: scheduled
published_at: {}
updated_at: 2026-12-18T10:00:00Z
summary: Fixed before retry.
---
Draft body content.
"#,
                publish_at.to_rfc3339()
            ),
        )?;
        state.content_store.reload_full().await?;

        match WorkflowController::status(run.id()).await? {
            Some(WorkflowRunStatus::Failed) => {
                assert!(WorkflowController::retry(run.id()).await?);
                if WorkflowController::status(run.id()).await? != Some(WorkflowRunStatus::Completed)
                {
                    let _ = run.advance().await;
                }
            }
            _ => {
                app.travel(2.minutes());
                run.advance()
                    .await
                    .assert_completed_with(ScheduledPublishOutcome::Published);
            }
        }

        assert_eq!(
            WorkflowController::status(run.id()).await?,
            Some(WorkflowRunStatus::Completed)
        );
        assert_eq!(
            state
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .unwrap()
                .status,
            EntryStatus::Published
        );
        assert_eq!(EntrySchedule::query().count().await?, 0);

        // 4. Benign concurrent-edit / replay case: if a stale schedule row exists for an entry
        //    that is already `Published`, replay deletes the stale row and returns
        //    `SkippedStatusChanged`.
        let replay_now = app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let replay_at = replay_now + ChronoDuration::hours(1);
        let replay_ts = app::compat::workflow::chrono_to_jiff(replay_at)?;
        create!(EntrySchedule {
            entry_id: ARTICLE_ID,
            collection: "articles",
            site: "default",
            schedule_nonce: "stale-published-replay-nonce",
            workflow_run_id: None::<String>,
            scheduled_at: replay_ts,
            created_by: Some(admin.id),
        })
        .await?;

        let replay_run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: replay_at.to_rfc3339(),
                schedule_nonce: "stale-published-replay-nonce".to_owned(),
            })
            .await;
        app.travel(2.hours());
        replay_run
            .advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::SkippedStatusChanged);
        assert_eq!(EntrySchedule::query().count().await?, 0);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn decide_review_prevalidates_before_claim_and_idempotent_retry_cleans_up_side_effects()
-> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Elena Vance",
            email: "elena-approval-fix@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let state = laravel::resolve::<AppState>().await?;

        // 1. Submit entry for review.
        let submit = app
            .post(format!(
                "/cp/collections/articles/entries/{ARTICLE_ID}/submit-review"
            ))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reviewerId": admin.id }))
            .await;
        submit.assert_created();
        let review_id = submit.json()["reviewId"].as_i64().unwrap();

        // 2. Corrupt required `title` on disk -> `POST /cp/reviews/{id}/decide` MUST return 422
        //    WITHOUT claiming `editorial_reviews` as `approved`.
        fs::write(
            dir.path().join("content/collections/articles/winter-notes.md"),
            format!(
                r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: ""
slug: winter-notes
status: in_review
updated_at: 2026-12-18T10:00:00Z
summary: Missing title.
---
Draft body content.
"#
            ),
        )?;
        state.content_store.reload_full().await?;

        app.post(format!("/cp/reviews/{review_id}/decide"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "decision": "approved" }))
            .await
            .assert_unprocessable();
        assert_eq!(
            EditorialReview::find_or_fail(review_id).await?.status,
            "in_review",
            "blueprint validation failure must not commit editorial_reviews as approved"
        );

        // 3. Simulate a step retry where disk is already `Published`, `editorial_reviews` is still
        //    `in_review`, and a lingering schedule + cached HTML still exist -> idempotent replay
        //    MUST still sync review status, delete the schedule, invalidate cache, and broadcast!
        fs::write(
            dir.path().join("content/collections/articles/winter-notes.md"),
            format!(
                r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: Published Before Step Retry
slug: winter-notes
status: published
published_at: 2026-12-18T12:00:00Z
updated_at: 2026-12-18T12:00:00Z
summary: Already persisted to disk.
---
Published body.
"#
            ),
        )?;
        state.content_store.reload_full().await?;

        let future_ts = app::compat::workflow::chrono_to_jiff(Utc::now() + ChronoDuration::hours(4))?;
        create!(EntrySchedule {
            entry_id: ARTICLE_ID,
            collection: "articles",
            site: "default",
            schedule_nonce: "lingering-schedule-before-retry",
            workflow_run_id: None::<String>,
            scheduled_at: future_ts,
            created_by: Some(admin.id),
        })
        .await?;

        let now_real = Utc::now();
        let tags: HashSet<String> = [format!("entry:{ARTICLE_ID}"), "collection:articles".to_owned()]
            .into_iter()
            .collect();
        state.html_cache.insert(
            "default",
            "/articles/winter-notes",
            CachedHtmlResponse::new(
                Arc::from(b"<html>stale-before-retry</html>".as_slice()),
                Arc::from("etag-stale-retry"),
                Arc::from("text/html; charset=utf-8"),
                now_real,
                now_real + ChronoDuration::hours(24),
                tags,
            ),
        );

        let broadcasts = broadcast::fake();
        let outcome = app::workflows::apply_review_decision_idempotent(
            &state,
            review_id,
            Some(ReviewDecision::Approved {
                reviewer_id: admin.id,
                feedback: None,
            }),
        )
        .await?;
        assert_eq!(outcome, EditorialApprovalOutcome::Published);
        assert_eq!(EditorialReview::find_or_fail(review_id).await?.status, "approved");
        assert_eq!(EntrySchedule::query().count().await?, 0);
        assert!(
            state
                .html_cache
                .get("default", "/articles/winter-notes")
                .is_none(),
            "idempotent retry must still invalidate html_cache"
        );
        broadcasts.assert_broadcasted::<EditorialReviewUpdated>();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn plain_queue_work_without_queue_flag_publishes_scheduled_entry() -> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "database"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let admin = create!(User {
            name: "Queue Admin",
            email: "queue-admin@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let now_chrono = app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let publish_at = now_chrono + ChronoDuration::seconds(10);

        let resp = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "publishAt": publish_at.to_rfc3339() }))
            .await;
        resp.assert_ok();

        let state = laravel::resolve::<AppState>().await?;
        let scheduled_entry = state
            .content_store
            .load()
            .entry(ARTICLE_ID)
            .expect("scheduled entry exists")
            .clone();
        assert_eq!(scheduled_entry.status, EntryStatus::Scheduled);

        // Travel past the scheduled publish time and run the plain default worker (no `--queue`).
        app.travel(15.seconds());
        app.command("queue:work --stop-when-empty")
            .await
            .assert_successful();

        let published_entry = state
            .content_store
            .load()
            .entry(ARTICLE_ID)
            .expect("entry exists after worker")
            .clone();
        assert_eq!(
            published_entry.status,
            EntryStatus::Published,
            "plain `stoke queue:work` must process ScheduledPublishWorkflow without a `--queue` flag"
        );
        assert_eq!(EntrySchedule::query().count().await?, 0);

        // Verify docker-compose worker includes workflows alongside default & webhooks for upgrades.
        let compose = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("docker-compose.yml"))?;
        assert!(
            compose.contains("--queue=default,workflows,webhooks"),
            "docker-compose.yml worker command must cover default, workflows, and webhooks queues"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn create_entry_supports_scheduled_and_in_review_workflows_atomically() -> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Elena Vance",
            email: "elena-create-wf@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let viewer_role = create!(Role {
            handle: "viewer_only",
            title: "Viewer",
            permissions: json!(["entries.view"]),
        })
        .await?;
        let viewer = create!(User {
            name: "Viewer Person",
            email: "viewer-create-wf@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: false,
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        let state = laravel::resolve::<AppState>().await?;
        let now_chrono = app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let past_at = (now_chrono - ChronoDuration::hours(2)).to_rfc3339();
        let future_at = (now_chrono + ChronoDuration::hours(6)).to_rfc3339();

        // 1. Scheduling a new entry with missing or past publish time fails 422 without writing to disk.
        app.post("/cp/collections/articles")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "bad-past-schedule",
                "status": "scheduled",
                "publishedAt": past_at,
                "data": { "title": "Past Schedule" }
            }))
            .await
            .assert_unprocessable();
        assert!(
            !dir.path()
                .join("content/collections/articles/bad-past-schedule.md")
                .exists(),
            "failed scheduled create must not write an orphan entry to disk"
        );

        // 2. Scheduling a new entry with a future timestamp persists entry + EntrySchedule + workflow.
        let sched_resp = app
            .post("/cp/collections/articles")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "future-launch",
                "status": "scheduled",
                "publishedAt": future_at,
                "data": { "title": "Future Launch" }
            }))
            .await;
        sched_resp.assert_created();
        let sched_json = sched_resp.json();
        let sched_id = sched_json["id"].as_str().expect("scheduled entry id").to_owned();
        assert_eq!(sched_json["status"], "scheduled");
        assert!(sched_json["scheduleNonce"].is_string());
        assert!(sched_json["workflowRunId"].is_string());

        let saved_sched = state
            .content_store
            .load()
            .entry(&sched_id)
            .expect("scheduled entry in graph")
            .clone();
        assert_eq!(saved_sched.status, EntryStatus::Scheduled);
        assert!(saved_sched.published_at.is_some());

        let schedule_row = EntrySchedule::query()
            .filter(EntrySchedule::entry_id.eq(&sched_id))
            .first()
            .await?
            .expect("EntrySchedule row persisted for newly created scheduled entry");
        assert!(schedule_row.workflow_run_id.is_some());

        // Editor GET immediately exposes `activeSchedule`.
        let edit_sched = app
            .get(format!("/cp/collections/articles/entries/{sched_id}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        edit_sched.assert_ok();
        assert!(edit_sched.json()["activeSchedule"].is_object());

        // 3. Submitting a new entry for review with an ineligible reviewer fails 422 without writing to disk.
        app.post("/cp/collections/articles")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "bad-reviewer-entry",
                "status": "in_review",
                "reviewerId": viewer.id,
                "note": "Please look",
                "data": { "title": "Bad Reviewer" }
            }))
            .await
            .assert_unprocessable();
        assert!(
            !dir.path()
                .join("content/collections/articles/bad-reviewer-entry.md")
                .exists(),
            "failed in_review create must not write an orphan entry to disk"
        );

        // 4. Submitting a new entry for review with an eligible reviewer & note persists entry + EditorialReview + workflow.
        let review_resp = app
            .post("/cp/collections/articles")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "fresh-review-piece",
                "status": "in_review",
                "reviewerId": admin.id,
                "note": "  Double check figures.  ",
                "data": { "title": "Fresh Review Piece" }
            }))
            .await;
        review_resp.assert_created();
        let review_json = review_resp.json();
        let review_entry_id = review_json["id"].as_str().expect("review entry id").to_owned();
        let review_id = review_json["reviewId"].as_i64().expect("review id");
        assert_eq!(review_json["status"], "in_review");
        assert_eq!(review_json["reviewerId"], admin.id);
        assert!(review_json["workflowRunId"].is_string());

        let review_row = EditorialReview::find_or_fail(review_id).await?;
        assert_eq!(review_row.entry_id, review_entry_id);
        assert_eq!(review_row.status, "in_review");
        assert_eq!(review_row.reviewer_id, Some(admin.id));
        assert_eq!(review_row.notes.as_deref(), Some("Double check figures."));
        assert!(review_row.workflow_run_id.is_some());

        // Editor GET immediately exposes `activeReview` with reviewer and note.
        let edit_review = app
            .get(format!("/cp/collections/articles/entries/{review_entry_id}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        edit_review.assert_ok();
        let edit_review_json = edit_review.json();
        assert_eq!(edit_review_json["activeReview"]["reviewerId"], admin.id);
        assert_eq!(
            edit_review_json["activeReview"]["note"],
            "Double check figures."
        );

        Ok(())
    })
    .await
}

/// Calls one MCP tool in process as a token holding `scopes`; returns `(is_error, payload)`.
async fn call_mcp_tool(
    state: &AppState,
    scopes: &[&str],
    tool: &str,
    arguments: Value,
) -> (bool, Value) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let scopes = scopes.iter().map(|s| (*s).to_owned()).collect();
    let caller = stoke_mcp::McpCallerContext::from_token(7, None, "mcp_token:7", scopes, false);
    let server = app::services::mcp_sinks::build_http_mcp_server_with_policy_flag(state, None)
        .await
        .expect("build MCP server")
        .with_default_caller(caller);
    let (client, transport) = tokio::io::duplex(256 * 1024);
    let task = tokio::spawn(async move { server.serve_transport(transport).await.expect("serve") });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let messages = [
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25", "capabilities": {},
                "clientInfo": { "name": "workflow-test", "version": "0" }
            }
        }),
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": tool, "arguments": arguments }
        }),
    ];
    for message in &messages {
        write.write_all(format!("{message}\n").as_bytes()).await.expect("write message");
        if message["id"] == 1 {
            lines.next_line().await.expect("read initialize").expect("initialize response");
        }
    }
    let line = lines.next_line().await.expect("read result").expect("tool response");
    let response: Value = serde_json::from_str(&line).expect("JSON-RPC response");
    let text = response["result"]["content"][0]["text"].as_str().expect("tool text");
    let payload = serde_json::from_str(text).expect("tool JSON");
    drop((lines, write));
    task.await.expect("server task");
    (response["result"]["isError"] == true, payload)
}

#[laravel::test]
async fn mcp_caller_without_publish_cannot_change_what_a_schedule_will_publish() -> laravel::Result<()>
{
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let role = create!(Role {
            handle: "publisher",
            title: "Publisher",
            permissions: json!(["entries.view", "entries.edit", "entries.publish"]),
        })
        .await?;
        let publisher = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&publisher, &role).await?;

        let state = laravel::resolve::<AppState>().await?;
        let now = app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let publish_at = now + ChronoDuration::hours(2);
        let scheduled = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&publisher)
            .header("accept", "application/json")
            .json(json!({
                "publishAt": publish_at.to_rfc3339(),
                "slug": "winter-notes",
                "data": { "title": "Winter Notes", "summary": "Approved by a person." }
            }))
            .await;
        scheduled.assert_ok();
        let nonce = scheduled.json()["scheduleNonce"].as_str().expect("nonce").to_owned();
        let file = dir.path().join("content/collections/articles/winter-notes.md");
        let before = fs::read_to_string(&file)?;

        let (is_error, result) = call_mcp_tool(
            &state,
            &["mcp:read", "mcp:write"],
            "upsert_entry",
            json!({
                "id": ARTICLE_ID, "collection": "articles", "slug": "winter-notes",
                "status": "scheduled", "published_at": publish_at.to_rfc3339(),
                "data": { "title": "Winter Notes", "summary": "Written by the agent." }
            }),
        )
        .await;
        let after = fs::read_to_string(&file)?;

        let run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: publish_at.to_rfc3339(),
                schedule_nonce: nonce,
            })
            .await;
        run.assert_sleeping();
        app.travel(3.hours());
        run.advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::Published);
        let public = app.get("/articles/winter-notes").await;
        public.assert_ok();
        let html = public.text();
        assert!(html.contains("Approved by a person."), "the schedule published: {html}");

        assert!(is_error, "the edit should have been refused: {result}");
        assert_eq!(result["error"]["code"], "DRAFT_POLICY_ENFORCED");
        assert_eq!(after, before);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn mcp_caller_without_publish_cannot_revive_a_leftover_schedule() -> laravel::Result<()> {
    let dir = build_workflows_workspace();
    let app = workflows_app(dir.path());

    app.scope(async || {
        let role = create!(Role {
            handle: "publisher",
            title: "Publisher",
            permissions: json!(["entries.view", "entries.edit", "entries.publish"]),
        })
        .await?;
        let publisher = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&publisher, &role).await?;

        let state = laravel::resolve::<AppState>().await?;
        let now = app::compat::workflow::jiff_to_chrono(laravel::now().timestamp())?;
        let publish_at = now + ChronoDuration::hours(2);
        let scheduled = app
            .post(format!("/cp/collections/articles/entries/{ARTICLE_ID}/schedule"))
            .acting_as(&publisher)
            .header("accept", "application/json")
            .json(json!({
                "publishAt": publish_at.to_rfc3339(),
                "slug": "winter-notes",
                "data": { "title": "Winter Notes", "summary": "Approved by a person." }
            }))
            .await;
        scheduled.assert_ok();
        let nonce = scheduled.json()["scheduleNonce"].as_str().expect("nonce").to_owned();

        // Moving the entry back to draft outside the Control Panel leaves its schedule behind.
        let entry = |status: &str, summary: &str| {
            json!({
                "id": ARTICLE_ID, "collection": "articles", "slug": "winter-notes", "status": status,
                "data": { "title": "Winter Notes", "summary": summary }
            })
        };
        let draft = entry("draft", "Approved by a person.");
        let (is_error, result) = call_mcp_tool(&state, &["mcp:*"], "upsert_entry", draft).await;
        assert!(!is_error, "{result}");
        assert_eq!(EntrySchedule::query().count().await?, 1);

        let writer = ["mcp:read", "mcp:write"];
        let revive = entry("scheduled", "Written by the agent.");
        let (is_error, result) = call_mcp_tool(&state, &writer, "upsert_entry", revive).await;
        assert!(!is_error, "{result}");
        assert_eq!(result["status"], "in_review");
        assert_eq!(result["policy_downgraded_to_draft"], true);
        let review = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq(ARTICLE_ID))
            .first()
            .await?
            .expect("editorial review");
        assert_eq!(review.status, "in_review");

        let run = app
            .workflow(ScheduledPublishWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                publish_at_rfc3339: publish_at.to_rfc3339(),
                schedule_nonce: nonce,
            })
            .await;
        run.assert_sleeping();
        app.travel(3.hours());
        run.advance()
            .await
            .assert_completed_with(ScheduledPublishOutcome::SkippedStatusChanged);
        app.get("/articles/winter-notes").await.assert_not_found();
        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_workflow_retry_ai_hardening_and_decide_review_non_enumeration()
-> laravel::Result<()> {
    use app::ai::agents::StokeEditorialAgent;
    use app::compat::ai::record_daily_token_usage;
    use app::workflows::{AiEditorialTaskWorkflow, AiTranslateEntryWorkflow};
    use laravel::ai::{Agent as _, Reply};

    let dir = build_workflows_workspace();
    let root = dir.path();

    // Add a second collection (`pages`) and second site (`fr`) plus config-driven AI settings
    // (no `STOKE_AI_ENABLED` env var so we can toggle `ai.enabled` live in `config/stoke.yaml`).
    fs::create_dir_all(root.join("blueprints/collections/pages")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages")).unwrap();
    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
ai:
  enabled: false
  provider: openai
  daily_token_budget: 5000
  rate_limit_rpm: 120
sites:
  - handle: default
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: default
"##,
    )
    .unwrap();
    fs::write(
        root.join("content/collections/pages/collection.yaml"),
        "title: Pages\nroute: /{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    let app = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("WORKFLOW_STORE", "database"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-wf-w2"),
            ("REVERB_APP_KEY", "stoke-wf-w2-key"),
            ("REVERB_APP_SECRET", "stoke-wf-w2-secret"),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
            ("OPENAI_API_KEY", "sk-test-fake-wf-w2-key"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;

        let owner_role = create!(Role {
            handle: "ai_task_owner_w2",
            title: "Task Owner",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let reviews_mgr_role = create!(Role {
            handle: "reviews_mgr_w2",
            title: "Reviews Manager",
            permissions: json!(["reviews.manage", "workflows.manage"]),
        })
        .await?;
        let pages_viewer_role = create!(Role {
            handle: "pages_viewer_w2",
            title: "Pages Viewer",
            permissions: json!(["entries.view:pages"]),
        })
        .await?;
        let articles_viewer_role = create!(Role {
            handle: "articles_viewer_w2",
            title: "Articles Viewer",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;

        let owner = create!(User {
            name: "Task Owner",
            email: "owner-wf-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let reviews_mgr = create!(User {
            name: "Reviews Manager",
            email: "rev-mgr-wf-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let pages_viewer = create!(User {
            name: "Pages Viewer",
            email: "pages-viewer-wf-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let articles_viewer = create!(User {
            name: "Articles Viewer",
            email: "art-viewer-wf-w2@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&owner, &owner_role).await?;
        assign_role(&reviews_mgr, &reviews_mgr_role).await?;
        assign_role(&pages_viewer, &pages_viewer_role).await?;
        assign_role(&articles_viewer, &articles_viewer_role).await?;

        // 1. Trigger a failed `stoke.ai_editorial_task` owned by `owner` (fails because `ai.enabled: false`).
        let ai_task_run_id = AiEditorialTaskWorkflow {
            task_id: "01JW2RETRYTASK000000000001".to_owned(),
            user_id: owner.id,
            active_site: "default".to_owned(),
            prompt: "Summarize winter notes".to_owned(),
        }
        .start()
        .attribute("task_id", "01JW2RETRYTASK000000000001")
        .attribute("owner_user_id", owner.id.to_string())
        .await?;
        assert_eq!(
            WorkflowController::status(ai_task_run_id).await?,
            Some(WorkflowRunStatus::Failed)
        );

        // Trigger a failed `stoke.ai_translate` on `articles` (also fails while `ai.enabled: false`).
        let ai_translate_run_id = AiTranslateEntryWorkflow {
            entry_id: ARTICLE_ID.to_owned(),
            collection: "articles".to_owned(),
            target_site: "fr".to_owned(),
            requested_by_user_id: Some(owner.id),
            requested_by_name: Some(owner.name.clone()),
            overwrite_existing: false,
        }
        .start()
        .attribute("entry_id", ARTICLE_ID)
        .attribute("collection", "articles")
        .attribute("target_site", "fr")
        .attribute("owner_user_id", owner.id.to_string())
        .await?;
        assert_eq!(
            WorkflowController::status(ai_translate_run_id).await?,
            Some(WorkflowRunStatus::Failed)
        );

        // Re-enable AI live in `config/stoke.yaml` so `resolve_live_ai_config` sees `enabled: true`.
        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.enabled = true;
                Ok(())
            })
            .await
            .expect("enable AI live");

        // 2. Non-owner with `reviews.manage` + `workflows.manage` (`has_global_access && !is_ai_admin`)
        //    MUST receive uniform `404` on missing run IDs, another user's `stoke.ai_editorial_task`,
        //    and unviewable `stoke.ai_translate` runs (never requeuing them!).
        app.post("/cp/workflows/00000000-0000-0000-0000-000000000000/retry")
            .acting_as(&reviews_mgr)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        app.post(format!("/cp/workflows/{ai_task_run_id}/retry"))
            .acting_as(&reviews_mgr)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        assert_eq!(
            WorkflowController::status(ai_task_run_id).await?,
            Some(WorkflowRunStatus::Failed),
            "reviews.manage must never requeue another user's AI editorial task"
        );
        app.post(format!("/cp/workflows/{ai_translate_run_id}/retry"))
            .acting_as(&reviews_mgr)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();

        // 3. Non-global caller (`!has_global_access && !is_ai_admin`, e.g. `pages_viewer`) MUST
        //    receive identical generic `403 Forbidden` (no `404` vs `403` existence oracle and zero
        //    target-collection disclosure) across missing/malformed IDs, unauthorized
        //    `stoke.ai_editorial_task`, and unviewable `stoke.ai_translate` runs!
        let missing_resp = app
            .post("/cp/workflows/00000000-0000-0000-0000-000000000000/retry")
            .acting_as(&pages_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        missing_resp.assert_forbidden();

        let malformed_resp = app
            .post("/cp/workflows/not-a-valid-run-id/retry")
            .acting_as(&pages_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        malformed_resp.assert_forbidden();

        let unauth_ai_task_resp = app
            .post(format!("/cp/workflows/{ai_task_run_id}/retry"))
            .acting_as(&pages_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        unauth_ai_task_resp.assert_forbidden();

        let unviewable_translate_resp = app
            .post(format!("/cp/workflows/{ai_translate_run_id}/retry"))
            .acting_as(&pages_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        unviewable_translate_resp.assert_forbidden();
        let unviewable_body = unviewable_translate_resp.text();
        assert!(
            !unviewable_body.contains("articles"),
            "403 on unviewable ai_translate run must not disclose collection handle: {unviewable_body}"
        );
        assert_eq!(
            unviewable_body,
            missing_resp.text(),
            "non-global 403 on unviewable ai_translate run must match missing-ID 403 body identically"
        );
        assert_eq!(
            unauth_ai_task_resp.text(),
            missing_resp.text(),
            "non-global 403 on unauthorized ai_editorial_task run must match missing-ID 403 body identically"
        );

        //    - Caller able to view `articles` but lacking `entries.edit:articles` -> `403`.
        app.post(format!("/cp/workflows/{ai_translate_run_id}/retry"))
            .acting_as(&articles_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        // 4. Budget guardrail on AI workflow retries: exhausted daily budget -> `429`.
        record_daily_token_usage(5_000).await?;
        let budget_task_retry = app
            .post(format!("/cp/workflows/{ai_task_run_id}/retry"))
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        budget_task_retry.assert_status(429);
        assert_eq!(budget_task_retry.json()["error"], "ai_budget_exhausted");

        let budget_tr_retry = app
            .post(format!("/cp/workflows/{ai_translate_run_id}/retry"))
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        budget_tr_retry.assert_status(429);
        assert_eq!(budget_tr_retry.json()["error"], "ai_budget_exhausted");

        // Travel +1 day to reset daily budget, and verify owner can retry their own failed AI task!
        app.travel(25.hours());
        let retry_fake = StokeEditorialAgent::fake()
            .script([Reply::text("Retried and completed.")])
            .prevent_stray_prompts();
        let owner_retry = app
            .post(format!("/cp/workflows/{ai_task_run_id}/retry"))
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        owner_retry.assert_ok();
        assert_eq!(owner_retry.json()["ok"], true);
        drop(retry_fake);

        // 5. `decide_review` non-enumeration: user who cannot view `articles` gets `404` (NOT `403`
        //    leaking `"articles"`), whereas a viewer lacking `entries.publish` gets `403`.
        let review = create!(EditorialReview {
            entry_id: ARTICLE_ID,
            collection: "articles",
            site: "default",
            status: "in_review",
            notes: Some("Ready for editorial review".to_owned()),
        })
        .await?;

        let hidden_decide = app
            .post(format!("/cp/reviews/{}/decide", review.id))
            .acting_as(&pages_viewer)
            .header("accept", "application/json")
            .json(json!({ "decision": "approve" }))
            .await;
        hidden_decide.assert_not_found();
        assert!(
            !hidden_decide.text().contains("articles"),
            "404 on invisible collection review must not disclose collection handle"
        );

        let viewer_decide = app
            .post(format!("/cp/reviews/{}/decide", review.id))
            .acting_as(&articles_viewer)
            .header("accept", "application/json")
            .json(json!({ "decision": "approve" }))
            .await;
        viewer_decide.assert_forbidden();

        Ok(())
    })
    .await
}
