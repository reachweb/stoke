//! Laravel Reverb Broadcast Events, Fail-Closed Channel Auth & Shared Config Tests (`T5.1`).
//!
//! Verifies:
//! 1. All Phase 5 interactive broadcast events (`PreviewUpdated`, `EntrySaved`,
//!    `McpActionLogged`, `EditorialReviewUpdated`) broadcast **immediately** (`queued == false`)
//!    over their canonical private channels with exact event names and payloads.
//! 2. `POST /broadcasting/auth` enforces fail-closed authentication, RBAC permissions, preview
//!    token ownership isolation (preventing cross-user eavesdropping even by super-admins),
//!    presence member payload sanitization (`{ id, name, email, initials }` only), valid
//!    Pusher/Reverb HMAC-SHA256 signing, `Cache-Control: no-store, private`, and CSRF protection.
//! 3. Shared Inertia `props.reverb` exposes only public connection parameters to authenticated CP
//!    users, NEVER leaks `REVERB_APP_SECRET` or `REVERB_APP_ID`, and degrades cleanly to
//!    `enabled: false` for guests or when `BROADCAST_CONNECTION=discard`.

use std::fs;
use std::path::Path;

use app::events::{
    EditorialReviewUpdated, EntrySaved, GitSyncUpdated, McpActionLogged, PreviewUpdated,
};
use app::http::middleware::reverb_hardening::{ReverbHardeningEnv, ReverbHardeningMiddleware};
use app::models::{Role, User};
use app::state::{AppState, PreviewOverlay};
use chrono::{Duration, Utc};
use hmac::{Hmac, KeyInit, Mac};
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::inertia::AssertablePage;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use sha2::Sha256;
use tempfile::TempDir;

type HmacSha256 = Hmac<Sha256>;

const TEST_REVERB_APP_ID: &str = "stoke-test-app-id";
const TEST_REVERB_APP_KEY: &str = "stoke-test-public-key";
const TEST_REVERB_APP_SECRET: &str = "stoke-test-super-secret-never-expose";
const TEST_SOCKET_ID: &str = "42109.88317";

const ARTICLE_ID: &str = "01JART00000000000000000001";
const PAGE_ID: &str = "01JPAG00000000000000000001";

fn compute_pusher_auth(secret: &str, key: &str, string_to_sign: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC-SHA256 accepts any key");
    mac.update(string_to_sign.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    format!("{key}:{sig}")
}

fn percent_decode_cookie_value(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(decoded) = u8::from_str_radix(hex_str, 16)
        {
            out.push(decoded);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_owned())
}

fn build_realtime_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/pages")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages")).unwrap();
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
"#,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/collections/pages/page.yaml"),
        r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/collection.yaml"),
        "title: Pages\nroute: /{slug}\ndefault_blueprint: collections/pages/page\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/field-types.md"),
        format!(
            "---\nid: {ARTICLE_ID}\nblueprint: collections/articles/article\nslug: field-types\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-18T10:00:00Z\ntitle: Field types we use every day\n---\nBody copy.\n"
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/about.md"),
        format!(
            "---\nid: {PAGE_ID}\nblueprint: collections/pages/page\nslug: about\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-18T10:00:00Z\ntitle: About Fieldnotes\n---\nAbout page.\n"
        ),
    )
    .unwrap();

    dir
}

fn reverb_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", TEST_REVERB_APP_ID),
            ("REVERB_APP_KEY", TEST_REVERB_APP_KEY),
            ("REVERB_APP_SECRET", TEST_REVERB_APP_SECRET),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
        ])
        .refresh_database()
        .create()
}

fn discard_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "discard"),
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

// ---------------------------------------------------------------------------
// 1. Immediate Broadcast Events Contract & Entry Save `.to_others()` Dispatch
// ---------------------------------------------------------------------------

#[laravel::test]
async fn broadcast_events_fire_immediately_on_expected_channels_and_honor_socket_exclusion()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();
    let app = reverb_app(workspace.path());

    app.scope(async || {
        let broadcasts = broadcast::fake();

        PreviewUpdated {
            token: "01JPREV0000000000000000001".to_owned(),
            version: 7,
            render_us: 842,
            has_errors: false,
            updated_at: "2026-12-19T01:00:00Z".to_owned(),
        }
        .dispatch()
        .await?;

        EntrySaved {
            handle: "articles".to_owned(),
            entry_id: ARTICLE_ID.to_owned(),
            site: "default".to_owned(),
            slug: "field-types".to_owned(),
            title: "Field types we use every day".to_owned(),
            status: "published".to_owned(),
            etag: "hash-abc".to_owned(),
            updated_by: Some("Theo Brennan".to_owned()),
            updated_at: "2026-12-19T01:00:01Z".to_owned(),
        }
        .dispatch()
        .await?;

        McpActionLogged {
            actor_type: "mcp_agent".to_owned(),
            actor_id: Some("mcp_token:1".to_owned()),
            transport: Some("streamable_http".to_owned()),
            action: "mcp.tool.upsert_entry".to_owned(),
            target_path: Some("content/collections/articles/field-types.md".to_owned()),
            outcome: "ok".to_owned(),
            duration_ms: Some(14),
            created_at: "2026-12-19T01:00:02Z".to_owned(),
        }
        .dispatch()
        .await?;

        EditorialReviewUpdated {
            review_id: 42,
            entry_id: ARTICLE_ID.to_owned(),
            collection: "articles".to_owned(),
            site: "default".to_owned(),
            status: "in_review".to_owned(),
            reviewer_id: None,
            updated_at: "2026-12-19T01:00:03Z".to_owned(),
        }
        .dispatch()
        .await?;

        broadcasts.assert_broadcasted_where::<PreviewUpdated>(|b| {
            !b.queued
                && b.name == "preview.updated"
                && b.channels == ["private-cp.preview.01JPREV0000000000000000001"]
                && b.payload["version"] == 7
                && b.payload["renderUs"] == 842
                && b.payload["hasErrors"] == false
        });

        broadcasts.assert_broadcasted_where::<EntrySaved>(|b| {
            !b.queued
                && b.name == "entry.saved"
                && b.channels == ["private-cp.collection.articles"]
                && b.payload["entryId"] == ARTICLE_ID
                && b.payload["updatedBy"] == "Theo Brennan"
        });

        broadcasts.assert_broadcasted_where::<McpActionLogged>(|b| {
            !b.queued
                && b.name == "mcp.action.logged"
                && b.channels == ["private-cp.ai.inbox"]
                && b.payload["actor_type"] == "mcp_agent"
                && b.payload["transport"] == "streamable_http"
                && b.payload["action"] == "mcp.tool.upsert_entry"
                && b.payload["outcome"] == "ok"
                && b.payload["duration_ms"] == 14
                && b.payload["created_at"] == "2026-12-19T01:00:02Z"
                && b.payload.get("actor_id").is_none()
                && b.payload.get("target_path").is_none()
        });

        broadcasts.assert_broadcasted_where::<EditorialReviewUpdated>(|b| {
            !b.queued
                && b.name == "editorial.review.updated"
                && b.channels == ["private-cp.ai.inbox"]
                && b.payload["status"] == "in_review"
                && b.payload["updatedAt"] == "2026-12-19T01:00:03Z"
                && b.payload.get("reviewId").is_none()
                && b.payload.get("review_id").is_none()
                && b.payload.get("entryId").is_none()
                && b.payload.get("entry_id").is_none()
                && b.payload.get("collection").is_none()
                && b.payload.get("site").is_none()
                && b.payload.get("reviewerId").is_none()
                && b.payload.get("reviewer_id").is_none()
        });

        // Saving an entry via the CP HTTP handler broadcasts `EntrySaved` immediately and
        // forwards `X-Socket-ID` via `.to_others()` so the saving browser tab is excluded.
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "ChannelsAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let save_resp = app
            .put(format!("/cp/collections/articles/entries/{ARTICLE_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .header("x-socket-id", TEST_SOCKET_ID)
            .json(json!({
                "slug": "field-types",
                "status": "published",
                "data": { "title": "Field types updated live" },
                "bodyMarkdown": "Updated body."
            }))
            .await;
        save_resp.assert_ok();

        let saved_records = broadcasts.broadcasted::<EntrySaved>();
        assert!(
            saved_records.iter().any(|b| {
                !b.queued
                    && b.channels == ["private-cp.collection.articles"]
                    && b.socket.as_deref() == Some(TEST_SOCKET_ID)
                    && b.payload["title"] == "Field types updated live"
            }),
            "expected immediate EntrySaved with X-Socket-ID exclusion, got: {saved_records:?}"
        );

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 2. Fail-Closed Channel Auth Matrix (Private + Presence + Ownership Isolation)
// ---------------------------------------------------------------------------

#[laravel::test]
async fn channel_auth_enforces_rbac_token_ownership_hmac_and_sanitized_presence()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();
    let app = reverb_app(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "ChannelsAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let articles_editor = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "ChannelsEditorPass2026!",
            is_super_admin: false,
        })
        .await?;
        let articles_role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&articles_editor, &articles_role).await?;

        let scoped_publisher = create!(User {
            name: "Hugo Martin",
            email: "hugo@fieldnotes.dev",
            password: "ChannelsPublisherPass2026!",
            is_super_admin: false,
        })
        .await?;
        let scoped_pub_role = create!(Role {
            handle: "articles_publisher",
            title: "Articles Publisher",
            permissions: json!(["entries.view:articles", "entries.publish:articles"]),
        })
        .await?;
        assign_role(&scoped_publisher, &scoped_pub_role).await?;

        let reviewer = create!(User {
            name: "Sofia Marchetti",
            email: "sofia@fieldnotes.dev",
            password: "ChannelsReviewerPass2026!",
            is_super_admin: false,
        })
        .await?;
        let reviewer_role = create!(Role {
            handle: "reviewer",
            title: "Editorial Reviewer",
            permissions: json!(["reviews.view"]),
        })
        .await?;
        assign_role(&reviewer, &reviewer_role).await?;

        let powerless = create!(User {
            name: "Guest Member",
            email: "member@fieldnotes.dev",
            password: "ChannelsMemberPass2026!",
            is_super_admin: false,
        })
        .await?;

        let state = laravel::resolve::<AppState>().await?;
        let now = Utc::now();

        // Mint preview tokens bound to specific users and collections.
        let elena_preview_token = state.preview_store.mint_cp_session(
            articles_editor.id,
            None,
            Some("articles".to_owned()),
            Some("default".to_owned()),
            Some("/articles/field-types".to_owned()),
            None,
            Duration::minutes(15),
        );
        let elena_forbidden_collection_token = state.preview_store.mint_cp_session(
            articles_editor.id,
            None,
            Some("pages".to_owned()),
            Some("default".to_owned()),
            Some("/about".to_owned()),
            None,
            Duration::minutes(15),
        );
        let expired_preview_token = state.preview_store.mint_cp_session(
            articles_editor.id,
            None,
            Some("articles".to_owned()),
            Some("default".to_owned()),
            Some("/articles/field-types".to_owned()),
            None,
            Duration::seconds(-5),
        );
        let unowned_public_token = "01JPUB00000000000000000001".to_owned();
        state.preview_store.insert(PreviewOverlay {
            token_id: unowned_public_token.clone(),
            owner_user_id: None,
            owner_session_hash: None,
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            uri: Some("/articles/field-types".to_owned()),
            entry: None,
            expires_at: now + Duration::minutes(15),
        });

        // Contradictory overlay: declares `collection: articles` while embedding a `pages` entry.
        let page_entry = state
            .content_store
            .load()
            .entries_by_id
            .get(PAGE_ID)
            .cloned()
            .expect("seeded page entry");
        let mismatched_overlay_token = "01JMISMATCH000000000000001".to_owned();
        state.preview_store.insert(PreviewOverlay {
            token_id: mismatched_overlay_token.clone(),
            owner_user_id: Some(articles_editor.id),
            owner_session_hash: None,
            collection: Some("articles".to_owned()),
            site: Some("default".to_owned()),
            uri: Some("/about".to_owned()),
            entry: Some(page_entry),
            expires_at: now + Duration::minutes(15),
        });

        // --- A. Guests are rejected (403) on EVERY private & presence channel ---
        for channel in [
            format!("private-cp.preview.{elena_preview_token}"),
            "private-cp.collection.articles".to_owned(),
            "private-cp.ai.inbox".to_owned(),
            format!("presence-cp.entry.articles.{ARTICLE_ID}"),
        ] {
            let resp = app
                .post("/broadcasting/auth")
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": channel,
                }))
                .await;
            resp.assert_forbidden();
            assert_eq!(
                resp.header("cache-control"),
                Some("no-store, private"),
                "channel auth responses must never be cached"
            );
        }

        // --- B. Private preview channel: strict owner binding + live RBAC re-check ---
        let elena_preview_channel = format!("private-cp.preview.{elena_preview_token}");
        let ok_preview = app
            .post("/broadcasting/auth")
            .acting_as(&articles_editor)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": elena_preview_channel,
            }))
            .await;
        ok_preview.assert_ok();
        assert_eq!(ok_preview.header("cache-control"), Some("no-store, private"));
        let preview_body: Value = ok_preview.json();
        let expected_preview_auth = compute_pusher_auth(
            TEST_REVERB_APP_SECRET,
            TEST_REVERB_APP_KEY,
            &format!("{TEST_SOCKET_ID}:{elena_preview_channel}"),
        );
        assert_eq!(preview_body["auth"], expected_preview_auth);
        assert!(preview_body.get("channel_data").is_none());

        // Cross-user eavesdropping MUST fail even for a super-admin!
        app.post("/broadcasting/auth")
            .acting_as(&admin)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": elena_preview_channel,
            }))
            .await
            .assert_forbidden();

        // Owner whose RBAC no longer permits the target collection MUST fail.
        app.post("/broadcasting/auth")
            .acting_as(&articles_editor)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": format!("private-cp.preview.{elena_forbidden_collection_token}"),
            }))
            .await
            .assert_forbidden();

        // Expired preview token, unowned public preview overlay, mismatched overlay, unknown token, dotted token -> 403.
        for rejected in [
            format!("private-cp.preview.{expired_preview_token}"),
            format!("private-cp.preview.{unowned_public_token}"),
            format!("private-cp.preview.{mismatched_overlay_token}"),
            "private-cp.preview.01JUNKNOWN0000000000000000".to_owned(),
            "private-cp.preview.token.with.dots".to_owned(),
        ] {
            app.post("/broadcasting/auth")
                .acting_as(&articles_editor)
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": rejected,
                }))
                .await
                .assert_forbidden();
        }

        // --- C. Private collection channel: RBAC scoped to collection handle ---
        let ok_collection = app
            .post("/broadcasting/auth")
            .acting_as(&articles_editor)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.collection.articles",
            }))
            .await;
        ok_collection.assert_ok();
        let col_body: Value = ok_collection.json();
        assert_eq!(
            col_body["auth"],
            compute_pusher_auth(
                TEST_REVERB_APP_SECRET,
                TEST_REVERB_APP_KEY,
                &format!("{TEST_SOCKET_ID}:private-cp.collection.articles"),
            )
        );

        // Unauthorized collection, nonexistent collection, zero-permission user -> 403.
        app.post("/broadcasting/auth")
            .acting_as(&articles_editor)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.collection.pages",
            }))
            .await
            .assert_forbidden();
        app.post("/broadcasting/auth")
            .acting_as(&admin)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.collection.does-not-exist",
            }))
            .await
            .assert_forbidden();
        app.post("/broadcasting/auth")
            .acting_as(&powerless)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.collection.articles",
            }))
            .await
            .assert_forbidden();

        // --- D. Private AI/MCP inbox channel: super-admin & review/AI/global-publish only ---
        for allowed_user in [&admin, &reviewer] {
            let ok_inbox = app
                .post("/broadcasting/auth")
                .acting_as(allowed_user)
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": "private-cp.ai.inbox",
                }))
                .await;
            ok_inbox.assert_ok();
            let body: Value = ok_inbox.json();
            assert_eq!(
                body["auth"],
                compute_pusher_auth(
                    TEST_REVERB_APP_SECRET,
                    TEST_REVERB_APP_KEY,
                    &format!("{TEST_SOCKET_ID}:private-cp.ai.inbox"),
                )
            );
        }

        // Collection-only editor, collection-scoped publisher, and zero-permission user -> 403.
        for denied_user in [&articles_editor, &scoped_publisher, &powerless] {
            app.post("/broadcasting/auth")
                .acting_as(denied_user)
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": "private-cp.ai.inbox",
                }))
                .await
                .assert_forbidden();
        }

        // --- E. Presence entry channel: sanitized member info + valid presence HMAC ---
        let presence_channel = format!("presence-cp.entry.articles.{ARTICLE_ID}");
        let ok_presence = app
            .post("/broadcasting/auth")
            .acting_as(&articles_editor)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": presence_channel,
            }))
            .await;
        ok_presence.assert_ok();
        let presence_body: Value = ok_presence.json();
        let channel_data_raw = presence_body["channel_data"]
            .as_str()
            .expect("presence response includes channel_data string");

        // Verify exact Pusher presence HMAC signature over `socket_id:channel_name:channel_data`.
        assert_eq!(
            presence_body["auth"],
            compute_pusher_auth(
                TEST_REVERB_APP_SECRET,
                TEST_REVERB_APP_KEY,
                &format!("{TEST_SOCKET_ID}:{presence_channel}:{channel_data_raw}"),
            )
        );

        // Verify presence payload exposes ONLY `{ id, name, email, initials }` — zero secrets/RBAC!
        let channel_data: Value = serde_json::from_str(channel_data_raw).expect("valid JSON");
        assert_eq!(channel_data["user_id"], articles_editor.id.to_string());
        let user_info = channel_data["user_info"]
            .as_object()
            .expect("user_info JSON object");
        assert_eq!(user_info.len(), 4, "unexpected keys in user_info: {user_info:?}");
        assert_eq!(user_info["id"], articles_editor.id);
        assert_eq!(user_info["name"], "Elena Vance");
        assert_eq!(user_info["email"], "elena@fieldnotes.dev");
        assert_eq!(user_info["initials"], "EV");
        for forbidden_key in [
            "password",
            "remember_token",
            "rememberToken",
            "isSuperAdmin",
            "is_super_admin",
            "roles",
            "permissions",
        ] {
            assert!(
                !user_info.contains_key(forbidden_key),
                "presence user_info must never expose `{forbidden_key}`"
            );
        }

        // Cross-collection mismatch, unauthorized collection, missing entry -> 403.
        for denied_presence in [
            format!("presence-cp.entry.pages.{ARTICLE_ID}"),
            format!("presence-cp.entry.pages.{PAGE_ID}"),
            "presence-cp.entry.articles.01JMISSING0000000000000000".to_owned(),
        ] {
            app.post("/broadcasting/auth")
                .acting_as(&articles_editor)
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": denied_presence,
                }))
                .await
                .assert_forbidden();
        }

        // --- F. Unregistered channels, encrypted channels, and malformed socket_id ---
        for bad_channel in [
            "private-unregistered.channel",
            "private-encrypted-cp.ai.inbox",
            "public-channel",
        ] {
            app.post("/broadcasting/auth")
                .acting_as(&admin)
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": bad_channel,
                }))
                .await
                .assert_forbidden();
        }

        let bad_socket = app
            .post("/broadcasting/auth")
            .acting_as(&admin)
            .json(json!({
                "socket_id": "fake-socket-id",
                "channel_name": "private-cp.ai.inbox",
            }))
            .await;
        assert_eq!(bad_socket.status(), 400);

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 3. CSRF Enforcement on `POST /broadcasting/auth`
// ---------------------------------------------------------------------------

#[laravel::test]
async fn broadcasting_auth_enforces_csrf_on_cross_site_requests_and_accepts_xsrf_header()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();
    let app = reverb_app(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "ChannelsCsrfPass2026!",
            is_super_admin: true,
        })
        .await?;

        // Sign in through the real login flow so we get live session + XSRF-TOKEN cookies.
        let login_page = app.get("/cp/login").await;
        login_page.assert_ok();

        let login_resp = app
            .post("/cp/login")
            .with_cookies_from(&login_page)
            .form([
                ("email", admin.email.as_str()),
                ("password", "ChannelsCsrfPass2026!"),
            ])
            .await;
        login_resp.assert_redirect();

        // A cross-site POST without any CSRF token MUST fail with 403 + X-CSRF-Error: token-mismatch.
        let csrf_rejected = app
            .post("/broadcasting/auth")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.ai.inbox",
            }))
            .await;
        assert_eq!(
            csrf_rejected.status(),
            403,
            "expected 403 CSRF rejection on /broadcasting/auth without token"
        );
        assert_eq!(csrf_rejected.header("x-csrf-error"), Some("token-mismatch"));

        // 1. Plaintext session CSRF token (e.g. `<meta name="csrf-token">`) passes via `X-CSRF-TOKEN`.
        let plaintext_csrf_token = login_resp
            .cookie("XSRF-TOKEN")
            .expect("login response sets XSRF-TOKEN cookie");
        let csrf_token_accepted = app
            .post("/broadcasting/auth")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-csrf-token", &plaintext_csrf_token)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.ai.inbox",
            }))
            .await;
        csrf_token_accepted.assert_ok();

        // 2. Encrypted `XSRF-TOKEN` cookie value (read from `document.cookie` in JS) passes via
        //    `X-XSRF-TOKEN` even when `Sec-Fetch-Site` is not `same-origin`.
        let encrypted_xsrf_cookie = login_resp
            .headers()
            .get_all("set-cookie")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .filter_map(|raw| raw.split(';').next()?.trim().strip_prefix("XSRF-TOKEN="))
            .map(percent_decode_cookie_value)
            .next()
            .expect("Set-Cookie header includes encrypted XSRF-TOKEN");
        assert_ne!(
            encrypted_xsrf_cookie, plaintext_csrf_token,
            "XSRF-TOKEN cookie must be encrypted on the wire"
        );
        let xsrf_header_accepted = app
            .post("/broadcasting/auth")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-xsrf-token", &encrypted_xsrf_cookie)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.ai.inbox",
            }))
            .await;
        xsrf_header_accepted.assert_ok();

        // 3. Stale `X-CSRF-TOKEN` takes precedence over `X-XSRF-TOKEN` in PreventRequestForgery
        //    (confirming why JS clients must prefer `X-XSRF-TOKEN` over `<meta name="csrf-token">`).
        let stale_meta_rejected = app
            .post("/broadcasting/auth")
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("x-csrf-token", "stale-pre-login-token")
            .header("x-xsrf-token", &encrypted_xsrf_cookie)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.ai.inbox",
            }))
            .await;
        assert_eq!(stale_meta_rejected.status(), 403);
        assert_eq!(
            stale_meta_rejected.header("x-csrf-error"),
            Some("token-mismatch")
        );

        // 4. Session-bound preview tokens authorize ONLY inside the session that minted them,
        //    failing closed even for the same user in a second distinct login session.
        let session_a_id = login_resp
            .cookie("laravel_session")
            .expect("login response sets session cookie");
        let state = laravel::resolve::<AppState>().await?;
        let session_bound_token = state.preview_store.mint_cp_session(
            admin.id,
            Some(session_a_id.as_str()),
            Some("articles".to_owned()),
            Some("default".to_owned()),
            Some("/articles/field-types".to_owned()),
            None,
            Duration::minutes(15),
        );
        let preview_channel = format!("private-cp.preview.{session_bound_token}");

        // Session A succeeds.
        app.post("/broadcasting/auth")
            .with_cookies_from(&login_resp)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": preview_channel,
            }))
            .await
            .assert_ok();

        // A second independent login session (Session B) for the SAME user is rejected (403).
        let login_page_b = app.get("/cp/login").await;
        let login_resp_b = app
            .post("/cp/login")
            .with_cookies_from(&login_page_b)
            .form([
                ("email", admin.email.as_str()),
                ("password", "ChannelsCsrfPass2026!"),
            ])
            .await;
        login_resp_b.assert_redirect();
        assert_ne!(
            login_resp_b.cookie("laravel_session").as_deref(),
            Some(session_a_id.as_str()),
            "distinct logins must produce distinct session IDs"
        );

        app.post("/broadcasting/auth")
            .with_cookies_from(&login_resp_b)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": preview_channel,
            }))
            .await
            .assert_forbidden();

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 4. Shared Inertia `reverb` Props Secret Hygiene & Graceful Disabled Mode
// ---------------------------------------------------------------------------

#[laravel::test]
async fn shared_reverb_props_never_leak_secret_and_degrade_when_disabled_or_guest()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();

    // Part A: Reverb enabled — authenticated CP gets public config only; guest gets disabled.
    let enabled_app = reverb_app(workspace.path());
    enabled_app
        .scope(async || {
            let admin = create!(User {
                name: "Theo Brennan",
                email: "theo@fieldnotes.dev",
                password: "ChannelsPropsPass2026!",
                is_super_admin: true,
            })
            .await?;

            // Unauthenticated /cp/login never exposes Reverb host/key.
            let guest_resp = enabled_app.get("/cp/login").await;
            guest_resp.assert_ok();
            let guest_body = guest_resp.text();
            assert!(!guest_body.contains(TEST_REVERB_APP_SECRET));
            assert!(!guest_body.contains(TEST_REVERB_APP_ID));
            assert!(!guest_body.contains(TEST_REVERB_APP_KEY));
            let guest_page = AssertablePage::from_body(&guest_body);
            assert_eq!(guest_page.page().props["reverb"]["enabled"], false);
            assert!(guest_page.page().props["reverb"]["key"].is_null());

            // Authenticated /cp exposes public Reverb config and ZERO secret/app_id bytes.
            let cp_resp = enabled_app.get("/cp").acting_as(&admin).await;
            cp_resp.assert_ok();
            let cp_body = cp_resp.text();
            assert!(
                !cp_body.contains(TEST_REVERB_APP_SECRET),
                "REVERB_APP_SECRET must NEVER appear in Inertia props or HTML"
            );
            assert!(
                !cp_body.contains(TEST_REVERB_APP_ID),
                "REVERB_APP_ID must NEVER appear in Inertia props or HTML"
            );

            let page = AssertablePage::from_body(&cp_body);
            let reverb = &page.page().props["reverb"];
            assert_eq!(reverb["enabled"], true);
            assert_eq!(reverb["key"], TEST_REVERB_APP_KEY);
            assert_eq!(reverb["wsHost"], "127.0.0.1");
            assert_eq!(reverb["wsPort"], 8080);
            assert_eq!(reverb["wssPort"], 8080);
            assert_eq!(reverb["wsPath"], "");
            assert_eq!(reverb["forceTls"], false);
            assert_eq!(reverb["authEndpoint"], "/broadcasting/auth");

            Ok::<(), laravel::Error>(())
        })
        .await?;

    // Part B: `BROADCAST_CONNECTION=discard` — CP sets `reverb.enabled=false` and auth fails closed.
    let disabled_app = discard_app(workspace.path());
    disabled_app
        .scope(async || {
            let admin = create!(User {
                name: "Theo Brennan",
                email: "theo@fieldnotes.dev",
                password: "ChannelsDisabledPass2026!",
                is_super_admin: true,
            })
            .await?;

            let cp_resp = disabled_app.get("/cp").acting_as(&admin).await;
            cp_resp.assert_ok();
            let page = AssertablePage::from_body(&cp_resp.text());
            assert_eq!(page.page().props["reverb"]["enabled"], false);
            assert!(page.page().props["reverb"]["key"].is_null());

            disabled_app
                .post("/broadcasting/auth")
                .acting_as(&admin)
                .json(json!({
                    "socket_id": TEST_SOCKET_ID,
                    "channel_name": "private-cp.ai.inbox",
                }))
                .await
                .assert_forbidden();

            Ok(())
        })
        .await
}

#[laravel::test]
async fn reverb_public_url_separates_internal_publish_host_from_browser_props_and_csp()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();

    // Part A: Docker Compose split (`REVERB_HOST=reverb` internally, `ws://localhost:8080` in browser).
    let docker_app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", TEST_REVERB_APP_ID),
            ("REVERB_APP_KEY", TEST_REVERB_APP_KEY),
            ("REVERB_APP_SECRET", TEST_REVERB_APP_SECRET),
            ("REVERB_HOST", "reverb"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
            ("STOKE_REVERB_PUBLIC_URL", "ws://localhost:8080"),
        ])
        .refresh_database()
        .create();

    docker_app
        .scope(async || {
            let admin = create!(User {
                name: "Theo Brennan",
                email: "theo@fieldnotes.dev",
                password: "DockerReverbPass2026!",
                is_super_admin: true,
            })
            .await?;

            let resp = docker_app.get("/cp").acting_as(&admin).await;
            resp.assert_ok();
            let csp = resp
                .header("content-security-policy")
                .expect("CP HTML must emit CSP header");
            assert!(
                csp.contains("connect-src 'self' ws://localhost:8080;"),
                "expected CSP connect-src to allow browser-facing ws://localhost:8080, got: {csp}"
            );
            assert!(
                !csp.contains("reverb:8080"),
                "internal Docker hostname must not leak into CSP: {csp}"
            );

            let page = AssertablePage::from_body(&resp.text());
            let reverb = &page.page().props["reverb"];
            assert_eq!(reverb["enabled"], true);
            assert_eq!(reverb["key"], TEST_REVERB_APP_KEY);
            assert_eq!(reverb["wsHost"], "localhost");
            assert_eq!(reverb["wsPort"], 8080);
            assert_eq!(reverb["wssPort"], 8080);
            assert_eq!(reverb["forceTls"], false);
            Ok::<(), laravel::Error>(())
        })
        .await?;

    // Part B: Reverse-proxied TLS split (`REVERB_HOST=127.0.0.1` internally, `wss://cms.fieldnotes.test` in browser).
    let proxy_app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", TEST_REVERB_APP_ID),
            ("REVERB_APP_KEY", TEST_REVERB_APP_KEY),
            ("REVERB_APP_SECRET", TEST_REVERB_APP_SECRET),
            ("REVERB_HOST", "127.0.0.1"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
            ("STOKE_REVERB_PUBLIC_URL", "wss://cms.fieldnotes.test"),
        ])
        .refresh_database()
        .create();

    proxy_app
        .scope(async || {
            let admin = create!(User {
                name: "Theo Brennan",
                email: "theo@fieldnotes.dev",
                password: "ProxyReverbPass2026!",
                is_super_admin: true,
            })
            .await?;

            let resp = proxy_app.get("/cp").acting_as(&admin).await;
            resp.assert_ok();
            let csp = resp
                .header("content-security-policy")
                .expect("CP HTML must emit CSP header");
            assert!(
                csp.contains("connect-src 'self' wss://cms.fieldnotes.test;"),
                "expected CSP connect-src to allow wss://cms.fieldnotes.test, got: {csp}"
            );
            assert!(
                !csp.contains("127.0.0.1:8080"),
                "internal loopback Reverb host must not leak into CSP: {csp}"
            );

            let page = AssertablePage::from_body(&resp.text());
            let reverb = &page.page().props["reverb"];
            assert_eq!(reverb["enabled"], true);
            assert_eq!(reverb["wsHost"], "cms.fieldnotes.test");
            assert_eq!(reverb["wsPort"], 443);
            assert_eq!(reverb["wssPort"], 443);
            assert_eq!(reverb["forceTls"], true);
            Ok::<(), laravel::Error>(())
        })
        .await?;

    // Part C: Malformed/injection `STOKE_REVERB_PUBLIC_URL` fails closed across BOTH props and CSP.
    let invalid_app = app::app::configure_with_root(workspace.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", TEST_REVERB_APP_ID),
            ("REVERB_APP_KEY", TEST_REVERB_APP_KEY),
            ("REVERB_APP_SECRET", TEST_REVERB_APP_SECRET),
            ("REVERB_HOST", "reverb"),
            ("REVERB_PORT", "8080"),
            ("REVERB_SCHEME", "http"),
            (
                "STOKE_REVERB_PUBLIC_URL",
                "wss://evil.test; script-src 'unsafe-inline'",
            ),
        ])
        .refresh_database()
        .create();

    invalid_app
        .scope(async || {
            let admin = create!(User {
                name: "Theo Brennan",
                email: "theo@fieldnotes.dev",
                password: "InvalidReverbPass2026!",
                is_super_admin: true,
            })
            .await?;

            let resp = invalid_app.get("/cp").acting_as(&admin).await;
            resp.assert_ok();
            let csp = resp
                .header("content-security-policy")
                .expect("CP HTML must emit CSP header");
            assert!(
                csp.contains("connect-src 'self';"),
                "malformed STOKE_REVERB_PUBLIC_URL must fail closed in CSP, got: {csp}"
            );
            assert!(!csp.contains("evil.test"));
            assert!(!csp.contains("reverb:8080"));

            let page = AssertablePage::from_body(&resp.text());
            assert_eq!(page.page().props["reverb"]["enabled"], false);
            assert!(page.page().props["reverb"]["wsHost"].is_null());
            Ok(())
        })
        .await
}

// ---------------------------------------------------------------------------
// 5. Wave 3: Reverb Upgrade-Hardening Middleware (`with_reverb`)
// ---------------------------------------------------------------------------

#[laravel::test]
async fn reverb_hardening_middleware_blocks_disallowed_origins_throttles_upgrades_and_sets_headers()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();
    let stoke_cfg = stoke_core::config::StokeConfig::load_from_file(
        workspace.path().join("config/stoke.yaml"),
    )
    .expect("load workspace config");

    // Simulate production Reverb config with Laravel's permissive default `allowed_origins: ["*"]`.
    let mut framework_cfg = laravel::config::Config::default();
    framework_cfg.app.env = laravel::config::app::Environment::Production;
    framework_cfg
        .reverb
        .apps
        .push(laravel::config::reverb::App::new(
            TEST_REVERB_APP_ID,
            TEST_REVERB_APP_KEY,
            TEST_REVERB_APP_SECRET,
        ));

    let hardening = ReverbHardeningMiddleware::from_config(
        &stoke_cfg,
        &framework_cfg,
        &ReverbHardeningEnv {
            explicit_app_url: Some("https://fieldnotes.dev".to_owned()),
            extra_allowed_origins: None,
            upgrade_rpm: Some(2),
            api_rpm: Some(10),
            ..ReverbHardeningEnv::default()
        },
    );

    let app = laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                route.middleware(hardening).group(|route| {
                    route.get("/app/{key}", async || "ws-upgrade-ready");
                    route.post("/apps/{app}/events", async || "broadcast-accepted");
                    route.get("/up", async || "ok");
                });
            });
        })
        .create();

    // 1. Missing Origin on `/app/{key}` -> 403 Forbidden + baseline security headers.
    let missing = app.get(format!("/app/{TEST_REVERB_APP_KEY}")).await;
    missing.assert_forbidden();
    assert_eq!(missing.json()["error"], "forbidden_origin");
    assert_eq!(missing.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(missing.header("x-frame-options"), Some("DENY"));
    assert_eq!(missing.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(missing.header("cache-control"), Some("no-store"));

    // 2. Disallowed origins (evil host, null, HTTP scheme downgrade) -> 403 Forbidden.
    for bad_origin in [
        "https://evil.attacker.test",
        "null",
        "http://fieldnotes.dev",
        "https://fieldnotes.dev.evil.test",
    ] {
        let resp = app
            .get(format!("/app/{TEST_REVERB_APP_KEY}"))
            .header("Origin", bad_origin)
            .await;
        resp.assert_forbidden();
        assert_eq!(resp.json()["error"], "forbidden_origin");
    }

    // 3. Server-to-server `/apps/{app}/events` and `/up` succeed without Origin,
    //    while rejecting cross-origin browser requests carrying disallowed Origin.
    let api_ok = app.post(format!("/apps/{TEST_REVERB_APP_ID}/events")).await;
    api_ok.assert_ok();
    assert_eq!(api_ok.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(api_ok.header("x-frame-options"), Some("DENY"));

    let api_evil = app
        .post(format!("/apps/{TEST_REVERB_APP_ID}/events"))
        .header("Origin", "https://evil.attacker.test")
        .await;
    api_evil.assert_forbidden();

    let health = app.get("/up").await;
    health.assert_ok();
    assert_eq!(health.header("cache-control"), Some("no-store"));

    // 4. Allowed Origin on `/app/{key}` passes up to `upgrade_rpm` (2), then 429 with
    //    `Retry-After` and security headers via `Throttle::by`.
    let ok1 = app
        .get(format!("/app/{TEST_REVERB_APP_KEY}"))
        .header("Origin", "https://fieldnotes.dev")
        .await;
    ok1.assert_ok();
    assert_eq!(ok1.header("x-ratelimit-limit"), Some("2"));
    assert_eq!(ok1.header("x-ratelimit-remaining"), Some("1"));
    assert_eq!(ok1.header("x-frame-options"), Some("DENY"));

    let ok2 = app
        .get(format!("/app/{TEST_REVERB_APP_KEY}"))
        .header("Origin", "https://fieldnotes.dev")
        .await;
    ok2.assert_ok();
    assert_eq!(ok2.header("x-ratelimit-remaining"), Some("0"));

    let limited = app
        .get(format!("/app/{TEST_REVERB_APP_KEY}"))
        .header("Origin", "https://fieldnotes.dev")
        .await;
    limited.assert_status(429);
    assert!(limited.header("retry-after").is_some());
    assert_eq!(limited.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(limited.header("x-frame-options"), Some("DENY"));
    assert_eq!(limited.header("referrer-policy"), Some("no-referrer"));

    Ok(())
}

#[laravel::test]
async fn reverb_hardening_enforces_origin_and_throttling_across_cli_path_overrides_and_unknown_routes()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();
    let stoke_cfg = stoke_core::config::StokeConfig::load_from_file(
        workspace.path().join("config/stoke.yaml"),
    )
    .expect("load workspace config");

    // `config.reverb.path` is empty, simulating an operator overriding `--path /custom-ws` at CLI runtime.
    let mut framework_cfg = laravel::config::Config::default();
    framework_cfg.app.env = laravel::config::app::Environment::Production;
    framework_cfg.reverb.path = String::new();

    let hardening = ReverbHardeningMiddleware::from_config(
        &stoke_cfg,
        &framework_cfg,
        &ReverbHardeningEnv {
            explicit_app_url: Some("https://fieldnotes.dev".to_owned()),
            extra_allowed_origins: None,
            upgrade_rpm: Some(2),
            api_rpm: Some(10),
            ..ReverbHardeningEnv::default()
        },
    );

    let app = laravel::Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_routing(move |routing, _| {
            routing.routes(move |route| {
                route.middleware(hardening).group(|route| {
                    route.get("/custom-ws/app/{key}", async || "override-ws-ok");
                    route.get("/arbitrary-upgrade", async || "header-ws-ok");
                    route.get("/unknown-probe", async || "probe-ok");
                });
            });
        })
        .create();

    // 1. CLI `--path` override `/custom-ws/app/{key}` still requires an allowed Origin!
    app.get(format!("/custom-ws/app/{TEST_REVERB_APP_KEY}"))
        .await
        .assert_forbidden();

    // 2. Any route carrying WebSocket upgrade headers (`Upgrade: websocket` / `Sec-WebSocket-Key`)
    //    is treated as WebSocketUpgrade regardless of path prefix -> requires Origin + throttled.
    app.get("/arbitrary-upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .await
        .assert_forbidden();

    for _ in 0..2 {
        app.get("/arbitrary-upgrade")
            .header("Upgrade", "websocket")
            .header("Origin", "https://fieldnotes.dev")
            .await
            .assert_ok();
    }
    app.get("/arbitrary-upgrade")
        .header("Upgrade", "websocket")
        .header("Origin", "https://fieldnotes.dev")
        .await
        .assert_status(429);

    // 3. Unknown non-health fallback paths (`ReverbRouteKind::Other`) are still rate-limited per IP.
    for _ in 0..2 {
        app.get("/unknown-probe").await.assert_ok();
    }
    let throttled_probe = app.get("/unknown-probe").await;
    throttled_probe.assert_status(429);
    assert_eq!(
        throttled_probe.header("x-content-type-options"),
        Some("nosniff")
    );

    Ok(())
}

#[laravel::test]
async fn cp_git_channel_broadcasts_immediately_and_enforces_fail_closed_rbac()
-> laravel::Result<()> {
    let workspace = build_realtime_workspace();
    let app = reverb_app(workspace.path());

    app.scope(async || {
        let broadcasts = broadcast::fake();

        laravel::event::dispatch(GitSyncUpdated {
            run_id: "01JGITRUN00000000000000001".to_owned(),
            status: "pushed".to_owned(),
            mode: "commit_and_push".to_owned(),
            trigger: "auto_debounced".to_owned(),
            branch: "main".to_owned(),
            commits_pushed: 2,
            pr_url: None,
            updated_at: "2026-12-28T16:00:00Z".to_owned(),
        })
        .await?;

        broadcasts.assert_broadcasted_where::<GitSyncUpdated>(|b| {
            !b.queued
                && b.name == "git.sync.updated"
                && b.channels == ["private-cp.git"]
                && b.payload["runId"] == "01JGITRUN00000000000000001"
                && b.payload["status"] == "pushed"
                && b.payload["commitsPushed"] == 2
        });

        let admin = create!(User {
            name: "Git Admin",
            email: "git-admin@fieldnotes.dev",
            password: "GitChannelPass2026!",
            is_super_admin: true,
        })
        .await?;

        let writer = create!(User {
            name: "Plain Writer",
            email: "writer@fieldnotes.dev",
            password: "GitChannelPass2026!",
            is_super_admin: false,
        })
        .await?;
        let writer_role = create!(Role {
            handle: "articles_only".to_owned(),
            title: "Articles Only".to_owned(),
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&writer, &writer_role).await?;

        let pusher = create!(User {
            name: "Git Pusher",
            email: "pusher@fieldnotes.dev",
            password: "GitChannelPass2026!",
            is_super_admin: false,
        })
        .await?;
        let push_role = create!(Role {
            handle: "git_pusher".to_owned(),
            title: "Git Pusher".to_owned(),
            permissions: json!(["git.push"]),
        })
        .await?;
        assign_role(&pusher, &push_role).await?;

        // Guest is rejected.
        app.post("/broadcasting/auth")
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.git"
            }))
            .await
            .assert_status(403);

        // User without Git permission is rejected.
        app.post("/broadcasting/auth")
            .acting_as(&writer)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.git"
            }))
            .await
            .assert_status(403);

        // User with `git.push` (part of GIT_VIEW_PERMISSIONS) is authorized with valid HMAC.
        let pusher_resp = app
            .post("/broadcasting/auth")
            .acting_as(&pusher)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.git"
            }))
            .await;
        pusher_resp.assert_ok();
        let expected_auth = compute_pusher_auth(
            TEST_REVERB_APP_SECRET,
            TEST_REVERB_APP_KEY,
            &format!("{TEST_SOCKET_ID}:private-cp.git"),
        );
        let body: Value = pusher_resp.json();
        assert_eq!(body["auth"], expected_auth);

        // Super-admin is authorized.
        app.post("/broadcasting/auth")
            .acting_as(&admin)
            .json(json!({
                "socket_id": TEST_SOCKET_ID,
                "channel_name": "private-cp.git"
            }))
            .await
            .assert_ok();

        Ok(())
    })
    .await
}
