//! Multi-User Presence & Optimistic Concurrency (409 Conflict) Integration Tests (`T5.3`).
//!
//! Verifies:
//! 1. Two concurrent editors opening the same entry receive its BLAKE3 `etag`; Editor A's save
//!    succeeds and rotates the ETag while Editor B's stale save (via `If-Match` header and/or
//!    `expectedEtag` body, across BOTH JSON and Inertia requests) fails closed with HTTP `409
//!    Conflict` returning `error: "etag_mismatch"`, `expected`, `actual`, and the full remote
//!    `latest` snapshot (including `hydratedRelations`), without modifying disk.
//! 2. Merging / refreshing ETag allows Editor B's subsequent save to succeed cleanly (`200 OK`).
//! 3. Conflicting `If-Match` vs. `expectedEtag` headers fail closed (`409`), while RFC 9110
//!    quoted / weak (`W/"..."`) ETags normalize accurately.
//! 4. Presence channel authorization (`presence-cp.entry.{collection}.{id}`) succeeds with
//!    user identity payload for authorized editors and rejects unauthorized users (`403`).
//! 5. Revision restore enforces `If-Match` optimistic locking fail-closed (`409`).

use std::fs;
use std::path::Path;

use app::models::{Role, User};
use app::state::AppState;
use laravel::Application;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_core::schema::FieldValue;
use tempfile::TempDir;

const ARTICLE_ID: &str = "01JLOCKART0000000000000001";
const AUTHOR_ID: &str = "01JLOCKAUT0000000000000001";

fn build_locking_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/authors")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/authors")).unwrap();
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
        root.join("blueprints/collections/authors/author.yaml"),
        r#"
handle: author
namespace: collections/authors
title: Author
sections:
  main:
    display: Profile
    placement: main
    fields:
      - handle: title
        display: Name
        type: text
        required: true
"#,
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
  sidebar:
    display: Meta
    placement: sidebar
    fields:
      - handle: author
        display: Author
        type: entries
        config:
          max_items: 1
          collections:
            - authors
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/authors/collection.yaml"),
        "title: Authors\nroute: /authors/{slug}\ndefault_blueprint: collections/authors/author\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/authors/elena-vance.md"),
        format!(
            r#"---
id: {AUTHOR_ID}
blueprint: collections/authors/author
title: Elena Vance
slug: elena-vance
status: published
updated_at: 2026-12-18T10:00:00Z
---
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/field-types.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: Field Types & Content Modeling
slug: field-types
status: in_review
updated_at: 2026-12-18T10:00:00Z
summary: Original seed summary.
author: {AUTHOR_ID}
---
Original seed body paragraph.
"#
        ),
    )
    .unwrap();

    dir
}

fn locking_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-lock-test"),
            ("REVERB_APP_KEY", "stoke-lock-key"),
            ("REVERB_APP_SECRET", "stoke-lock-secret"),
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
async fn concurrent_editors_stale_etag_returns_409_with_full_remote_payload_and_preserves_disk()
-> laravel::Result<()> {
    let dir = build_locking_workspace();
    let app = locking_app(dir.path());

    app.scope(async || {
        let editor_role = create!(Role {
            handle: "editor",
            title: "Editor",
            permissions: json!(["entries.view", "entries.edit", "entries.publish"]),
        })
        .await?;

        let elena = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let sam = create!(User {
            name: "Samira Malik",
            email: "sam@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&elena, &editor_role).await?;
        assign_role(&sam, &editor_role).await?;

        // Both Elena and Sam open the entry simultaneously and observe the same initial ETag.
        let elena_get = app
            .get(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&elena)
            .header("accept", "application/json")
            .await;
        elena_get.assert_ok();
        let elena_initial: Value = elena_get.json();
        let initial_etag = elena_initial["entry"]["etag"]
            .as_str()
            .expect("initial etag")
            .to_owned();

        let sam_get = app
            .get(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&sam)
            .header("accept", "application/json")
            .await;
        sam_get.assert_ok();
        assert_eq!(sam_get.json()["entry"]["etag"], initial_etag);

        // Elena saves first using `If-Match` -> succeeds (200 OK) and rotates the ETag.
        let elena_put = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&elena)
            .header("accept", "application/json")
            .header("if-match", format!("\"{initial_etag}\""))
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "blueprint": "collections/articles/article",
                "site": "default",
                "data": {
                    "title": "Field Types — Elena's Revision",
                    "summary": "Elena tightened the field summary.",
                    "author": AUTHOR_ID
                },
                "bodyMarkdown": "Elena's updated markdown body."
            }))
            .await;
        elena_put.assert_ok();
        let elena_saved: Value = elena_put.json();
        let etag_after_elena = elena_saved["etag"]
            .as_str()
            .expect("new etag after Elena save")
            .to_owned();
        assert_ne!(etag_after_elena, initial_etag);

        let disk_after_elena =
            fs::read_to_string(dir.path().join("content/collections/articles/field-types.md"))
                .expect("read entry file");
        assert!(disk_after_elena.contains("Field Types — Elena's Revision"));

        // Sam tries to save via JSON API with stale `If-Match` -> MUST return HTTP 409 Conflict
        // with full remote snapshot and leave disk untouched.
        let sam_json_conflict = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&sam)
            .header("accept", "application/json")
            .header("if-match", format!("\"{initial_etag}\""))
            .json(json!({
                "slug": "field-types",
                "status": "in_review",
                "blueprint": "collections/articles/article",
                "site": "default",
                "data": {
                    "title": "Field Types — Sam's Stale Edit",
                    "summary": "Sam's conflicting summary.",
                    "author": AUTHOR_ID
                },
                "bodyMarkdown": "Sam's stale markdown body."
            }))
            .await;
        sam_json_conflict.assert_status(409);
        let conflict_body: Value = sam_json_conflict.json();
        assert_eq!(conflict_body["error"], "etag_mismatch");
        assert_eq!(conflict_body["expected"], initial_etag);
        assert_eq!(conflict_body["actual"], etag_after_elena);
        assert_eq!(conflict_body["latest"]["etag"], etag_after_elena);
        assert_eq!(conflict_body["latest"]["slug"], "field-types");
        assert_eq!(conflict_body["latest"]["status"], "published");
        assert_eq!(conflict_body["latest"]["updatedBy"], "Elena Vance");
        assert_eq!(
            conflict_body["latest"]["data"]["title"],
            "Field Types — Elena's Revision"
        );
        assert_eq!(
            conflict_body["latest"]["data"]["summary"],
            "Elena tightened the field summary."
        );
        assert_eq!(
            conflict_body["latest"]["bodyMarkdown"]
                .as_str()
                .map(str::trim),
            Some("Elena's updated markdown body.")
        );
        assert_eq!(
            conflict_body["latest"]["hydratedRelations"]["entries"][AUTHOR_ID]["title"],
            "Elena Vance"
        );

        // Sam tries via Inertia (`X-Inertia: true`) with stale `expectedEtag` -> STILL HTTP 409!
        let sam_inertia_conflict = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&sam)
            .header("x-inertia", "true")
            .header("if-match", format!("\"{initial_etag}\""))
            .json(json!({
                "slug": "field-types",
                "status": "in_review",
                "blueprint": "collections/articles/article",
                "site": "default",
                "expectedEtag": initial_etag,
                "data": {
                    "title": "Sam Inertia Stale Save",
                    "summary": "Should not overwrite disk.",
                    "author": AUTHOR_ID
                },
                "bodyMarkdown": "Should never hit disk."
            }))
            .await;
        sam_inertia_conflict.assert_status(409);
        let inertia_conflict_json: Value = sam_inertia_conflict.json();
        assert_eq!(inertia_conflict_json["error"], "etag_mismatch");
        assert_eq!(inertia_conflict_json["latest"]["etag"], etag_after_elena);

        // Verify disk was NOT silently overwritten by either stale request.
        let disk_still_elena =
            fs::read_to_string(dir.path().join("content/collections/articles/field-types.md"))
                .expect("read entry file");
        assert_eq!(disk_still_elena, disk_after_elena);

        // Sam resolves the conflict and submits merged content against `etag_after_elena` -> 200 OK.
        let sam_merged = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&sam)
            .header("accept", "application/json")
            .header("if-match", format!("\"{etag_after_elena}\""))
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "blueprint": "collections/articles/article",
                "site": "default",
                "expectedEtag": etag_after_elena,
                "data": {
                    "title": "Field Types — Elena's Revision",
                    "summary": "Sam's merged summary.",
                    "author": AUTHOR_ID
                },
                "bodyMarkdown": "Elena's updated markdown body."
            }))
            .await;
        sam_merged.assert_ok();
        let merged_body: Value = sam_merged.json();
        assert_ne!(merged_body["etag"], etag_after_elena);

        let state = laravel::resolve::<AppState>().await?;
        let final_entry = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .expect("entry in graph");
        assert_eq!(
            final_entry.data.get("title"),
            Some(&FieldValue::String("Field Types — Elena's Revision".to_owned()))
        );
        assert_eq!(
            final_entry.data.get("summary"),
            Some(&FieldValue::String("Sam's merged summary.".to_owned()))
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn mismatched_if_match_vs_expected_etag_fails_closed_and_weak_etags_normalize()
-> laravel::Result<()> {
    let dir = build_locking_workspace();
    let app = locking_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Admin User",
            email: "admin@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        let state = laravel::resolve::<AppState>().await?;
        let current_etag = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .expect("entry exists")
            .content_hash
            .clone();

        // Conflicting header vs. body ETag MUST fail closed with 409 without touching disk.
        let mismatch = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .header("if-match", format!("\"{current_etag}\""))
            .json(json!({
                "slug": "field-types",
                "status": "draft",
                "blueprint": "collections/articles/article",
                "site": "default",
                "expectedEtag": "stale-body-etag",
                "data": { "title": "Should Fail Closed" },
                "bodyMarkdown": ""
            }))
            .await;
        mismatch.assert_status(409);
        assert_eq!(mismatch.json()["error"], "etag_mismatch");

        // Weak RFC 9110 ETag `W/"<hash>"` normalizes cleanly and succeeds when matching.
        let weak_ok = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .header("if-match", format!("W/\"{current_etag}\""))
            .json(json!({
                "slug": "field-types",
                "status": "draft",
                "blueprint": "collections/articles/article",
                "site": "default",
                "data": { "title": "Weak ETag Accepted" },
                "bodyMarkdown": "Updated via weak ETag."
            }))
            .await;
        weak_ok.assert_ok();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn presence_channel_authorizes_coeditors_and_revision_restore_checks_if_match()
-> laravel::Result<()> {
    let dir = build_locking_workspace();
    let app = locking_app(dir.path());

    app.scope(async || {
        let articles_role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let pages_only_role = create!(Role {
            handle: "pages_only",
            title: "Pages Only",
            permissions: json!(["entries.view:pages"]),
        })
        .await?;

        let elena = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let outsider = create!(User {
            name: "Outsider User",
            email: "outsider@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        assign_role(&elena, &articles_role).await?;
        assign_role(&outsider, &pages_only_role).await?;

        let channel_name = format!("presence-cp.entry.articles.{ARTICLE_ID}");

        // Authorized editor receives presence channel auth token + member info.
        let ok_auth = app
            .post("/broadcasting/auth")
            .acting_as(&elena)
            .json(json!({
                "socket_id": "12345.67890",
                "channel_name": channel_name,
            }))
            .await;
        ok_auth.assert_ok();
        let auth_json: Value = ok_auth.json();
        assert!(auth_json["auth"].as_str().is_some());
        let channel_data: Value = serde_json::from_str(
            auth_json["channel_data"]
                .as_str()
                .expect("presence channel_data JSON"),
        )?;
        assert_eq!(channel_data["user_info"]["name"], "Elena Vance");
        assert_eq!(channel_data["user_info"]["initials"], "EV");

        // Unauthorized user cannot join presence channel.
        let denied_auth = app
            .post("/broadcasting/auth")
            .acting_as(&outsider)
            .json(json!({
                "socket_id": "12345.67891",
                "channel_name": channel_name,
            }))
            .await;
        denied_auth.assert_forbidden();

        // Save once to produce a revision, then verify stale `If-Match` on restore returns 409.
        let save_res = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&elena)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types",
                "status": "draft",
                "blueprint": "collections/articles/article",
                "site": "default",
                "data": { "title": "Rev 1 Title" },
                "bodyMarkdown": "Rev 1 body."
            }))
            .await;
        save_res.assert_ok();

        let revs_res = app
            .get(format!("/cp/entries/{ARTICLE_ID}/revisions"))
            .acting_as(&elena)
            .header("accept", "application/json")
            .await;
        revs_res.assert_ok();
        let rev_id = revs_res.json()["revisions"][0]["id"]
            .as_i64()
            .expect("revision id");

        let stale_restore = app
            .post(format!("/cp/entries/{ARTICLE_ID}/revisions/{rev_id}/restore"))
            .acting_as(&elena)
            .header("accept", "application/json")
            .header("if-match", "\"stale-restore-etag\"")
            .json(json!({}))
            .await;
        stale_restore.assert_status(409);
        assert_eq!(stale_restore.json()["error"], "etag_mismatch");

        Ok(())
    })
    .await
}
