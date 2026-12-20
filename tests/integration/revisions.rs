//! Drafts vs. Revisions Manager & Provisional Auto-Save Integration Tests (`T5.5`).
//!
//! Verifies:
//! 1. 3 sequential explicit saves create 3 immutable revision snapshots (`Rev #1`, `Rev #2`, `Rev #3`)
//!    with deterministic serialized YAML/Markdown + BLAKE3 hashes and author metadata.
//! 2. Provisional draft auto-save (`PUT /cp/entries/{id}/autosave`) stores a per-`(entry_id, user_id)`
//!    scratchpad strictly in SQL without mutating the flat-file `.md` entry on disk, without
//!    creating a revision snapshot, and isolated from other users; `DELETE /cp/entries/{id}/autosave`
//!    discards it cleanly.
//! 3. Restoring Revision #1 (`POST /cp/entries/{id}/revisions/{rev_id}/restore`):
//!    - Restores Rev #1's content (`title`, `summary`, `body_markdown`) while keeping the entry's
//!      current `status` and `published_at` timestamp.
//!    - Writes deterministic YAML/Markdown to disk matching `ContentStore::serialize_entry_snapshot`.
//!    - Appends a new immutable restorative snapshot (`Rev #4`) without deleting Rev #1–#3.
//!    - Replaces/clears the restoring user's provisional auto-save, records an `AuditLog`, and
//!      broadcasts `EntrySaved` immediately (`queued == false`).
//! 4. Unauthorized users (no collection access, or `entries.edit` without `entries.publish`
//!    attempting to restore a Published entry) receive 403 Forbidden; cross-entry revision IDOR
//!    receives 404 Not Found.

use std::fs;
use std::path::Path;

use app::events::EntrySaved;
use app::models::{AuditLog, DraftAutosave, Revision, Role, User};
use app::state::AppState;
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

const ARTICLE_A_ID: &str = "01JREVART00000000000000001";
const ARTICLE_B_ID: &str = "01JREVART00000000000000002";

fn build_revisions_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();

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
        validate:
          - rule: min_length
            value: 3
      - handle: summary
        display: Summary
        type: textarea
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/field-types.md"),
        format!(
            r#"---
id: {ARTICLE_A_ID}
blueprint: collections/articles/article
title: Initial Seed Title
slug: field-types
status: draft
updated_at: 2026-12-18T10:00:00Z
summary: Seed summary.
---
Initial seed body.
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/other-article.md"),
        format!(
            r#"---
id: {ARTICLE_B_ID}
blueprint: collections/articles/article
title: Other Entry Title
slug: other-article
status: draft
updated_at: 2026-12-18T10:00:00Z
summary: Other entry summary.
---
Other entry body.
"#
        ),
    )
    .unwrap();

    dir
}

fn revisions_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-rev-test"),
            ("REVERB_APP_KEY", "stoke-rev-key"),
            ("REVERB_APP_SECRET", "stoke-rev-secret"),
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
async fn three_saves_create_three_immutable_snapshots_autosave_never_touches_disk_and_restore_preserves_status()
-> laravel::Result<()> {
    let workspace = build_revisions_workspace();
    let entry_path = workspace
        .path()
        .join("content/collections/articles/field-types.md");
    let app = revisions_app(workspace.path());

    app.scope(async || {
        let broadcasts = broadcast::fake();

        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "RevisionsAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let coworker = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "RevisionsCoworkerPass2026!",
            is_super_admin: false,
        })
        .await?;
        let editor_role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&coworker, &editor_role).await?;

        // --- 1. Perform 3 sequential explicit saves ---
        // Save #1 (Draft)
        app.put(format!("/cp/collections/articles/entries/{ARTICLE_A_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "draft",
                "data": {
                    "title": "Revision One Title",
                    "summary": "Revision one summary text."
                },
                "bodyMarkdown": "Revision one markdown body."
            }))
            .await
            .assert_ok();

        // Save #2 (In Review)
        app.put(format!("/cp/collections/articles/entries/{ARTICLE_A_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "in_review",
                "data": {
                    "title": "Revision Two Title",
                    "summary": "Revision two summary text."
                },
                "bodyMarkdown": "Revision two markdown body."
            }))
            .await
            .assert_ok();

        // Save #3 (Published with explicit publish date)
        let published_at = "2026-12-15T09:00:00Z";
        app.put(format!("/cp/collections/articles/entries/{ARTICLE_A_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "publishedAt": published_at,
                "data": {
                    "title": "Revision Three Published Title",
                    "summary": "Revision three published summary."
                },
                "bodyMarkdown": "Revision three published body."
            }))
            .await
            .assert_ok();

        let disk_after_rev3 = fs::read_to_string(&entry_path).expect("read disk after rev 3");
        assert!(disk_after_rev3.contains("Revision Three Published Title"));

        // Verify 3 immutable snapshots exist via `GET /cp/entries/{id}/revisions`.
        let list_resp = app
            .get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        list_resp.assert_ok();
        let list_json: Value = list_resp.json();
        assert_eq!(list_json["totalSnapshots"], 3);
        assert_eq!(list_json["nextRevisionNumber"], 4);
        let revs = list_json["revisions"].as_array().expect("revisions array");
        assert_eq!(revs.len(), 3);
        // Newest-first ordering: #3, #2, #1
        assert_eq!(revs[0]["number"], 3);
        assert_eq!(revs[0]["isCurrent"], true);
        assert_eq!(revs[0]["data"]["title"], "Revision Three Published Title");
        assert_eq!(revs[1]["number"], 2);
        assert_eq!(revs[1]["data"]["title"], "Revision Two Title");
        assert_eq!(revs[2]["number"], 1);
        assert_eq!(revs[2]["data"]["title"], "Revision One Title");
        assert!(list_json["autosave"].is_null());

        let rev1_id = revs[2]["id"].as_i64().expect("rev1 id");

        // --- 2. Provisional Draft Auto-Save (never touches disk, scoped per user) ---
        let autosave_resp = app
            .put(format!("/cp/entries/{ARTICLE_A_ID}/autosave"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "data": {
                    "title": "Provisional Scratchpad Title Never On Disk",
                    "summary": "Unpublished scratchpad edit."
                },
                "bodyMarkdown": "Auto-saved scratchpad body."
            }))
            .await;
        autosave_resp.assert_ok();
        let autosave_json: Value = autosave_resp.json();
        assert_eq!(autosave_json["ok"], true);
        assert_eq!(
            autosave_json["autosave"]["data"]["title"],
            "Provisional Scratchpad Title Never On Disk"
        );

        // Disk file MUST remain byte-for-byte identical after provisional auto-save!
        let disk_after_autosave = fs::read_to_string(&entry_path).expect("read disk after autosave");
        assert_eq!(
            disk_after_rev3, disk_after_autosave,
            "provisional auto-save MUST NEVER touch published flat files on disk"
        );

        // Admin sees their provisional auto-save; coworker does NOT see admin's scratchpad!
        let admin_list_with_autosave = app
            .get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(admin_list_with_autosave["totalSnapshots"], 3);
        assert_eq!(
            admin_list_with_autosave["autosave"]["data"]["title"],
            "Provisional Scratchpad Title Never On Disk"
        );

        let coworker_list = app
            .get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&coworker)
            .header("accept", "application/json")
            .await
            .json();
        assert!(
            coworker_list["autosave"].is_null(),
            "provisional auto-save must be strictly isolated per user_id"
        );

        // Verify explicit discard removes the scratchpad, then re-create it to test restore replacement.
        app.delete(format!("/cp/entries/{ARTICLE_A_ID}/autosave"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .assert_ok();
        let after_discard = app
            .get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        assert!(after_discard["autosave"].is_null());

        app.put(format!("/cp/entries/{ARTICLE_A_ID}/autosave"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "data": { "title": "Scratchpad About To Be Replaced" },
                "bodyMarkdown": "Temp scratchpad."
            }))
            .await
            .assert_ok();

        // --- 3. Restore Revision #1 ---
        let restore_resp = app
            .post(format!("/cp/entries/{ARTICLE_A_ID}/revisions/{rev1_id}/restore"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        restore_resp.assert_ok();
        let restored: Value = restore_resp.json();
        assert_eq!(restored["ok"], true);
        assert_eq!(restored["restoredFromRevisionId"], rev1_id);
        assert_eq!(restored["restoredFromNumber"], 1);
        assert_eq!(restored["newRevisionNumber"], 4);
        assert_eq!(restored["autosaveReplaced"], true);
        // Preserves current Published status & publish date while restoring Rev #1 content!
        assert_eq!(restored["status"], "published");
        assert_eq!(restored["publishedAt"], "2026-12-15T09:00:00+00:00");
        assert_eq!(restored["data"]["title"], "Revision One Title");
        assert_eq!(restored["data"]["summary"], "Revision one summary text.");
        assert_eq!(restored["bodyMarkdown"], "Revision one markdown body.\n");

        // Verify deterministic YAML output on disk matches `serialize_entry_snapshot` byte-for-byte!
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let live_entry = graph
            .entries_by_id
            .get(ARTICLE_A_ID)
            .expect("live entry in graph");
        let canonical = state.content_store.serialize_entry_snapshot(live_entry)?;
        let disk_after_restore = fs::read_to_string(&entry_path).expect("read disk after restore");
        assert_eq!(
            disk_after_restore, canonical,
            "restored flat file must match deterministic canonical YAML/Markdown serialization"
        );
        assert!(disk_after_restore.contains("title: Revision One Title"));
        assert!(disk_after_restore.contains("status: published"));
        assert!(disk_after_restore.contains("Revision one markdown body."));

        // Verify 4 immutable snapshots now exist (Rev #1–#3 preserved, Rev #4 appended) & autosave cleared.
        let final_list = app
            .get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        assert_eq!(final_list["totalSnapshots"], 4);
        assert!(final_list["autosave"].is_null());
        assert_eq!(final_list["revisions"][0]["number"], 4);
        assert_eq!(final_list["revisions"][0]["isCurrent"], true);
        assert_eq!(
            final_list["revisions"][0]["message"],
            "Restored from Rev #1"
        );

        // Verify AuditLog recorded `cp.entries.restore_revision` and immediate `EntrySaved` broadcast fired.
        let audit = AuditLog::query()
            .filter(AuditLog::action.eq("cp.entries.restore_revision"))
            .first()
            .await?;
        assert!(audit.is_some(), "expected AuditLog entry for revision restore");

        let saved_broadcasts = broadcasts.broadcasted::<EntrySaved>();
        assert!(
            saved_broadcasts.iter().any(|b| {
                !b.queued
                    && b.channels == ["private-cp.collection.articles"]
                    && b.payload["entryId"] == ARTICLE_A_ID
                    && b.payload["title"] == "Revision One Title"
                    && b.payload["status"] == "published"
            }),
            "expected immediate EntrySaved broadcast on restore, got: {saved_broadcasts:?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn revisions_enforce_rbac_publish_gate_and_cross_entry_idor_protection() -> laravel::Result<()> {
    let workspace = build_revisions_workspace();
    let app = revisions_app(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "RbacAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        // User with NO articles permission at all.
        let powerless = create!(User {
            name: "No Access",
            email: "noaccess@fieldnotes.dev",
            password: "NoAccessPass2026!",
            is_super_admin: false,
        })
        .await?;

        // Editor with `entries.view:articles` + `entries.edit:articles`, WITHOUT `entries.publish`.
        let draft_editor = create!(User {
            name: "Draft Editor",
            email: "draft@fieldnotes.dev",
            password: "DraftEditorPass2026!",
            is_super_admin: false,
        })
        .await?;
        let draft_role = create!(Role {
            handle: "draft_articles_editor",
            title: "Draft Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&draft_editor, &draft_role).await?;

        // Create revisions on Article A (Published) and Article B (Draft).
        app.put(format!("/cp/collections/articles/entries/{ARTICLE_A_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "data": { "title": "Published Article A v1" },
                "bodyMarkdown": "Body A v1."
            }))
            .await
            .assert_ok();

        app.put(format!("/cp/collections/articles/entries/{ARTICLE_B_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "other-article",
                "status": "draft",
                "data": { "title": "Draft Article B v1" },
                "bodyMarkdown": "Body B v1."
            }))
            .await
            .assert_ok();

        let rev_a = Revision::query()
            .filter(Revision::entry_id.eq(ARTICLE_A_ID))
            .first_or_fail()
            .await?;
        let rev_b = Revision::query()
            .filter(Revision::entry_id.eq(ARTICLE_B_ID))
            .first_or_fail()
            .await?;

        // 1. Powerless user receives 403 on list, autosave PUT, autosave DELETE, and restore POST.
        app.get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&powerless)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        app.put(format!("/cp/entries/{ARTICLE_A_ID}/autosave"))
            .acting_as(&powerless)
            .header("accept", "application/json")
            .json(json!({ "slug": "field-types", "data": { "title": "Sneaky" } }))
            .await
            .assert_forbidden();

        app.delete(format!("/cp/entries/{ARTICLE_A_ID}/autosave"))
            .acting_as(&powerless)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        app.post(format!(
            "/cp/entries/{ARTICLE_A_ID}/revisions/{}/restore",
            rev_a.id
        ))
        .acting_as(&powerless)
        .header("accept", "application/json")
        .json(json!({}))
        .await
        .assert_forbidden();

        // 2. Editor lacking `entries.publish` CANNOT restore a Published entry -> 403 Forbidden!
        app.post(format!(
            "/cp/entries/{ARTICLE_A_ID}/revisions/{}/restore",
            rev_a.id
        ))
        .acting_as(&draft_editor)
        .header("accept", "application/json")
        .json(json!({}))
        .await
        .assert_forbidden();

        // But that same editor CAN restore a Draft entry (`Article B`)!
        app.post(format!(
            "/cp/entries/{ARTICLE_B_ID}/revisions/{}/restore",
            rev_b.id
        ))
        .acting_as(&draft_editor)
        .header("accept", "application/json")
        .json(json!({}))
        .await
        .assert_ok();

        // 3. Cross-entry revision IDOR: restoring Article B's revision ID against Article A -> 404!
        app.post(format!(
            "/cp/entries/{ARTICLE_A_ID}/revisions/{}/restore",
            rev_b.id
        ))
        .acting_as(&admin)
        .header("accept", "application/json")
        .json(json!({}))
        .await
        .assert_not_found();

        // 4. Deleting an entry purges any provisional `draft_autosaves` rows for that entry.
        app.put(format!("/cp/entries/{ARTICLE_B_ID}/autosave"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "draft-b",
                "data": { "title": "Autosave To Clean Up On Delete" }
            }))
            .await
            .assert_ok();
        let before_delete = DraftAutosave::query()
            .filter(DraftAutosave::entry_id.eq(ARTICLE_B_ID))
            .first()
            .await?;
        assert!(before_delete.is_some());

        app.delete(format!("/cp/collections/articles/entries/{ARTICLE_B_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "force": true }))
            .await
            .assert_ok();

        let after_delete = DraftAutosave::query()
            .filter(DraftAutosave::entry_id.eq(ARTICLE_B_ID))
            .first()
            .await?;
        assert!(
            after_delete.is_none(),
            "deleting an entry must remove orphaned draft_autosaves rows"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn revisions_index_and_restore_stay_bounded_with_over_500_snapshots() -> laravel::Result<()> {
    use std::sync::{Arc, Mutex};

    let dir = build_revisions_workspace();
    let app = revisions_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;
        let coauthor = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;

        let state = laravel::resolve::<app::state::AppState>().await?;
        let base_entry = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_A_ID)
            .cloned()
            .expect("seed entry");
        let base_yaml = state
            .content_store
            .serialize_entry_snapshot(&base_entry)
            .expect("serialize snapshot");

        // Seed 520 revisions alternating across 2 authors inside a single transaction.
        let first_rev_id = db::transaction(async move |_tx| {
            let mut first_id = 0_i64;
            for i in 0..520 {
                let author_id = if i % 2 == 0 { admin.id } else { coauthor.id };
                let rev = create!(Revision {
                    entry_id: ARTICLE_A_ID,
                    collection: "articles",
                    site: "default",
                    content_hash: format!("hash-{i:04}"),
                    yaml_snapshot: base_yaml.clone(),
                    author_id: Some(author_id),
                    message: Some(format!("Snapshot #{i}")),
                })
                .await?;
                if i == 0 {
                    first_id = rev.id;
                }
            }
            Ok::<i64, laravel::Error>(first_id)
        })
        .await?;

        let executed_sql: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sql_log = Arc::clone(&executed_sql);
        db::listen(move |info| {
            sql_log.lock().unwrap().push(info.sql.clone());
        });

        let list_resp = app
            .get(format!("/cp/entries/{ARTICLE_A_ID}/revisions"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        list_resp.assert_ok();
        let list_json: Value = list_resp.json();

        let revisions = list_json["revisions"].as_array().unwrap();
        assert_eq!(revisions.len(), 200, "revisions index must cap at 200 rows");
        assert_eq!(list_json["totalSnapshots"], 520);
        assert_eq!(list_json["nextRevisionNumber"], 521);
        assert_eq!(revisions[0]["number"], 520);
        assert_eq!(revisions[0]["authorName"], "Elena Vance");
        assert_eq!(revisions[1]["number"], 519);
        assert_eq!(revisions[1]["authorName"], "Theo Brennan");
        assert_eq!(revisions[199]["number"], 321);

        let index_queries = executed_sql.lock().unwrap().clone();
        let rev_row_selects: Vec<&String> = index_queries
            .iter()
            .filter(|q| q.contains("revisions") && !q.to_ascii_uppercase().contains("COUNT("))
            .collect();
        assert!(
            rev_row_selects.len() == 1
                && rev_row_selects[0].to_ascii_uppercase().contains("LIMIT"),
            "revisions index must execute 1 LIMIT-bounded query: {rev_row_selects:#?}"
        );
        let user_selects: Vec<&String> = index_queries
            .iter()
            .filter(|q| q.contains("users"))
            .collect();
        assert!(
            user_selects.len() <= 2,
            "revision authors must be eager-loaded (no N+1 users queries): {user_selects:#?}"
        );

        // Restoring Rev #1 computes ordinals via COUNT(*) without loading all 520 YAML snapshots.
        executed_sql.lock().unwrap().clear();
        let restore_resp = app
            .post(format!(
                "/cp/entries/{ARTICLE_A_ID}/revisions/{first_rev_id}/restore"
            ))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        restore_resp.assert_ok();
        let restore_json: Value = restore_resp.json();
        assert_eq!(restore_json["restoredFromNumber"], 1);
        assert_eq!(restore_json["newRevisionNumber"], 521);

        let restore_queries = executed_sql.lock().unwrap().clone();
        let unbounded_rev_scans: Vec<&String> = restore_queries
            .iter()
            .filter(|q| {
                let upper = q.to_ascii_uppercase();
                q.contains("revisions")
                    && upper.starts_with("SELECT")
                    && !upper.contains("COUNT(")
                    && !upper.contains("LIMIT 1")
            })
            .collect();
        assert!(
            unbounded_rev_scans.is_empty(),
            "restore must not scan all revisions: {unbounded_rev_scans:#?}"
        );

        Ok(())
    })
    .await
}
