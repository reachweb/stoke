//! Split-Screen Live Preview Engine Integration Tests (`T5.2`).
//!
//! Verifies:
//! 1. Minting a session- & user-bound preview token (`POST /cp/preview/session`), pushing unsaved
//!    title and Replicator/Aesop block changes (`POST /cp/preview/{token}`), and rendering them
//!    via `GET /cp/preview/{token}` while the underlying `.md` file on disk and public route
//!    remain byte-for-byte untouched.
//! 2. Strict preview response security headers (`Content-Security-Policy` with
//!    `frame-ancestors 'self'`, `script-src 'self'`, `form-action 'none'`; `X-Frame-Options: SAMEORIGIN`;
//!    `Cache-Control: private, no-store`; `X-Content-Type-Options: nosniff`; `X-Robots-Tag: noindex, nofollow`)
//!    and zero Inertia SPA markup leakage inside preview HTML.
//! 3. Fail-closed cross-user (including super-admin) AND cross-session (same user, different
//!    browser session) isolation returning 403 Forbidden on `GET`, `POST`, and `DELETE`.
//! 4. Immediate (`queued == false`) `PreviewUpdated` Reverb broadcast over `private-cp.preview.{token}`
//!    containing compact metadata only (never full HTML).
//! 5. Stale preview resilience (`frame:7fnm3b0owy`): template errors preserve last good HTML,
//!    return structured `{ template, line, message }`, mark `X-Stoke-Preview-Stale: true`, and
//!    recover cleanly on `retry: true`.

use std::fs;
use std::path::Path;

use app::events::PreviewUpdated;
use app::models::{Role, User};
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

const ARTICLE_ID: &str = "01JPREVART0000000000000001";

fn build_preview_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blocks")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("templates/articles")).unwrap();
    fs::create_dir_all(root.join("templates/blocks")).unwrap();
    fs::create_dir_all(root.join("templates/layouts")).unwrap();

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
        root.join("blocks/callout.yaml"),
        r#"
handle: callout
namespace: blocks
title: Callout
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: body
        display: Body
        type: textarea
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
        validate:
          - rule: min_length
            value: 3
      - handle: summary
        display: Summary
        type: textarea
      - handle: blocks
        display: Page blocks
        type: replicator
        config:
          blocks:
            - callout
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndefault_blueprint: collections/articles/article\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/field-types-every-day.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: Original Saved Title
slug: field-types-every-day
status: published
published_at: 2026-12-15T10:00:00Z
updated_at: 2026-12-18T10:00:00Z
summary: Saved summary copy on disk.
blocks:
  - id: blk_orig_1
    type: callout
    enabled: true
    heading: Saved Callout Heading
    body: Original callout copy on disk.
---
Original markdown paragraph on disk.
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("templates/blocks/callout.html"),
        r#"<aside class="callout"><h3>{{ block.heading }}</h3><p>{{ block.body }}</p></aside>"#,
    )
    .unwrap();

    fs::write(
        root.join("templates/layouts/base.html"),
        r#"<!doctype html>
<html lang="en" data-stoke-layout="article">
<head>
  <meta charset="utf-8">
  <title>{{ entry.title }}</title>
  <link rel="stylesheet" href="/assets/site.css">
</head>
<body>
  <main>{% block content %}{% endblock %}</main>
</body>
</html>
"#,
    )
    .unwrap();

    fs::write(
        root.join("templates/articles/show.html"),
        r#"{% extends "layouts/base.html" %}
{% block content %}
<article data-preview-flag="{{ is_preview }}">
  <h1 {{ stoke_field('title') }}>{{ entry.title }}</h1>
  <p class="summary" {{ stoke_field('summary', label='Summary') }}>{{ entry.summary }}</p>
  <div class="blocks">{{ render_blocks(entry.blocks) }}</div>
  <div class="body" {{ stoke_field('body') }}>{{ entry.body_html | safe }}</div>
</article>
{% endblock %}
"#,
    )
    .unwrap();

    dir
}

fn preview_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-preview-test"),
            ("REVERB_APP_KEY", "stoke-preview-key"),
            ("REVERB_APP_SECRET", "stoke-preview-secret"),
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

async fn sign_in_session(
    app: &Application,
    email: &str,
    password: &str,
) -> laravel::testing::TestResponse {
    let login_page = app.get("/cp/login").await;
    login_page.assert_ok();
    let login_resp = app
        .post("/cp/login")
        .with_cookies_from(&login_page)
        .form([("email", email), ("password", password)])
        .await;
    login_resp.assert_redirect();
    login_resp
}

#[laravel::test]
async fn live_preview_renders_unsaved_title_and_blocks_without_touching_disk_and_broadcasts_immediately()
-> laravel::Result<()> {
    let workspace = build_preview_workspace();
    let entry_file = workspace
        .path()
        .join("content/collections/articles/field-types-every-day.md");
    let disk_before = fs::read_to_string(&entry_file).expect("read initial entry on disk");

    let app = preview_app(workspace.path());
    app.scope(async || {
        let broadcasts = broadcast::fake();

        let editor = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "PreviewEditorPass2026!",
            is_super_admin: false,
        })
        .await?;
        let role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&editor, &role).await?;

        let session = sign_in_session(&app, &editor.email, "PreviewEditorPass2026!").await;
        let csrf = session.cookie("XSRF-TOKEN").expect("csrf token");

        // 1. Mint a Live Preview session bound to Elena's user & browser session.
        let mint_resp = app
            .post("/cp/preview/session")
            .with_cookies_from(&session)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "site": "default",
                "slug": "field-types-every-day",
                "status": "published",
                "data": {
                    "title": "Original Saved Title",
                    "summary": "Saved summary copy on disk.",
                    "blocks": [
                        {
                            "id": "blk_orig_1",
                            "type": "callout",
                            "enabled": true,
                            "heading": "Saved Callout Heading",
                            "body": "Original callout copy on disk."
                        }
                    ]
                },
                "bodyMarkdown": "Original markdown paragraph on disk.",
                "isDirty": false
            }))
            .await;
        mint_resp.assert_ok();
        let minted: Value = mint_resp.json();
        let token = minted["token"].as_str().expect("token string").to_owned();
        assert!(!token.contains('.'), "preview channel token must be dot-free ULID");
        assert_eq!(minted["version"], 1);
        assert_eq!(minted["channel"], format!("cp.preview.{token}"));
        assert_eq!(minted["uri"], "/articles/field-types-every-day");

        // 2. Push unsaved title, Replicator block, and markdown body edits.
        let push_resp = app
            .post(format!("/cp/preview/{token}"))
            .with_cookies_from(&session)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({
                "slug": "field-types-every-day",
                "status": "draft",
                "data": {
                    "title": "Unsaved Draft Headline In Memory",
                    "summary": "Live preview summary never written to disk.",
                    "blocks": [
                        {
                            "id": "blk_orig_1",
                            "type": "callout",
                            "enabled": true,
                            "heading": "Start with fewer fields (Unsaved)",
                            "body": "Live Replicator block edit rendered over Idiomorph."
                        }
                    ]
                },
                "bodyMarkdown": "Transient markdown paragraph.",
                "isDirty": true
            }))
            .await;
        push_resp.assert_ok();
        let pushed: Value = push_resp.json();
        assert_eq!(pushed["version"], 2);
        assert_eq!(pushed["hasRenderError"], false);
        assert_eq!(pushed["hasLastGoodHtml"], true);
        assert_eq!(pushed["isUnsavedOverlay"], true);

        // 3. Assert `PreviewUpdated` fired immediately (`queued == false`) without embedding HTML.
        let expected_channel = format!("private-cp.preview.{token}");
        let records = broadcasts.broadcasted::<PreviewUpdated>();
        assert!(
            records.iter().any(|b| {
                !b.queued
                    && b.name == "preview.updated"
                    && b.channels == [expected_channel.as_str()]
                    && b.payload["token"] == token
                    && b.payload["version"] == 2
                    && b.payload["hasErrors"] == false
                    && b.payload.get("html").is_none()
            }),
            "expected immediate PreviewUpdated without embedded HTML, got: {records:?}"
        );

        // 4. Fetch `GET /cp/preview/{token}` HTML and check unsaved content + strict CSP headers.
        let html_resp = app
            .get(format!("/cp/preview/{token}?v=2"))
            .with_cookies_from(&session)
            .await;
        html_resp.assert_ok();

        let html = html_resp.text();
        assert!(html.contains("Unsaved Draft Headline In Memory"));
        assert!(html.contains("Start with fewer fields (Unsaved)"));
        assert!(html.contains("Live Replicator block edit rendered over Idiomorph."));
        assert!(html.contains("Transient markdown paragraph."));
        // Visual Click-to-Edit markers appear strictly in CP Live Preview renders (zero wrapper div).
        assert!(
            html.contains(r#"<h1 data-stoke-field="title">Unsaved Draft Headline In Memory</h1>"#),
            "expected data-stoke-field on title in CP Live Preview: {html}"
        );
        assert!(
            html.contains(r#"data-stoke-field="summary" data-stoke-label="Summary""#),
            "expected data-stoke-field + label on summary in CP Live Preview: {html}"
        );
        assert!(
            html.contains(
                r#"<aside class="callout" data-stoke-block="blk_orig_1" data-stoke-block-type="callout" data-stoke-block-field="blocks">"#
            ),
            "expected auto-instrumented root tag on callout block in CP Live Preview: {html}"
        );
        assert!(
            !html.contains("data-page="),
            "preview HTML must never embed Inertia SPA data-page markup"
        );

        let csp = html_resp
            .headers()
            .get("content-security-policy")
            .and_then(|v| v.to_str().ok())
            .expect("Content-Security-Policy header");
        assert!(
            csp.contains("frame-ancestors 'self'"),
            "CSP must enforce frame-ancestors 'self': {csp}"
        );
        assert!(csp.contains("script-src 'self'"));
        assert!(csp.contains("form-action 'none'"));
        assert_eq!(
            html_resp
                .headers()
                .get("x-frame-options")
                .and_then(|v| v.to_str().ok()),
            Some("SAMEORIGIN")
        );
        assert_eq!(
            html_resp
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("private, no-store")
        );
        assert_eq!(
            html_resp
                .headers()
                .get("x-content-type-options")
                .and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        assert_eq!(
            html_resp
                .headers()
                .get("x-stoke-preview-stale")
                .and_then(|v| v.to_str().ok()),
            Some("false")
        );

        // 5. Verify on-disk `.md` file AND anonymous public route remain completely untouched!
        let disk_after = fs::read_to_string(&entry_file).expect("read disk entry after preview");
        assert_eq!(
            disk_before, disk_after,
            "live preview MUST NEVER modify flat files on disk"
        );

        let public_resp = app.get("/articles/field-types-every-day").await;
        public_resp.assert_ok();
        let public_html = public_resp.text();
        assert!(public_html.contains("Original Saved Title"));
        assert!(public_html.contains("Saved Callout Heading"));
        assert!(!public_html.contains("Unsaved Draft Headline In Memory"));
        assert!(
            !public_html.contains("data-stoke-field")
                && !public_html.contains("data-stoke-block")
                && !public_html.contains("data-stoke-label"),
            "public production SSR MUST NEVER leak visual click-to-edit markers: {public_html}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn live_preview_enforces_cross_user_and_cross_session_403_isolation() -> laravel::Result<()> {
    let workspace = build_preview_workspace();
    let app = preview_app(workspace.path());

    app.scope(async || {
        let owner = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "OwnerPass2026!",
            is_super_admin: false,
        })
        .await?;
        let editor_role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        assign_role(&owner, &editor_role).await?;

        // Even a super-admin MUST NOT access another user's transient preview session.
        let other_admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "AdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        // Owner signs in on Browser Session A and Browser Session B.
        let owner_sess_a = sign_in_session(&app, &owner.email, "OwnerPass2026!").await;
        let csrf_a = owner_sess_a.cookie("XSRF-TOKEN").expect("csrf A");

        let owner_sess_b = sign_in_session(&app, &owner.email, "OwnerPass2026!").await;
        let csrf_b = owner_sess_b.cookie("XSRF-TOKEN").expect("csrf B");

        let admin_sess = sign_in_session(&app, &other_admin.email, "AdminPass2026!").await;
        let csrf_admin = admin_sess.cookie("XSRF-TOKEN").expect("csrf admin");

        let mint_resp = app
            .post("/cp/preview/session")
            .with_cookies_from(&owner_sess_a)
            .header("x-csrf-token", &csrf_a)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "data": { "title": "Private Session A Draft" }
            }))
            .await;
        mint_resp.assert_ok();
        let token = mint_resp.json()["token"]
            .as_str()
            .expect("token")
            .to_owned();

        // Owner's Session A succeeds.
        app.get(format!("/cp/preview/{token}"))
            .with_cookies_from(&owner_sess_a)
            .await
            .assert_ok();

        // Cross-user (super-admin!) -> 403 on GET, POST, DELETE.
        app.get(format!("/cp/preview/{token}"))
            .with_cookies_from(&admin_sess)
            .await
            .assert_forbidden();

        app.post(format!("/cp/preview/{token}"))
            .with_cookies_from(&admin_sess)
            .header("x-csrf-token", &csrf_admin)
            .header("accept", "application/json")
            .json(json!({ "data": { "title": "Hijack" } }))
            .await
            .assert_forbidden();

        app.delete(format!("/cp/preview/{token}"))
            .with_cookies_from(&admin_sess)
            .header("x-csrf-token", &csrf_admin)
            .header("accept", "application/json")
            .await
            .assert_forbidden();

        // Cross-session (SAME user `owner`, distinct browser session B!) -> 403 on GET, POST, DELETE.
        app.get(format!("/cp/preview/{token}"))
            .with_cookies_from(&owner_sess_b)
            .await
            .assert_forbidden();

        app.post(format!("/cp/preview/{token}"))
            .with_cookies_from(&owner_sess_b)
            .header("x-csrf-token", &csrf_b)
            .header("accept", "application/json")
            .json(json!({ "data": { "title": "Session B Replay" } }))
            .await
            .assert_forbidden();

        // Owner's Session A can still cleanly release its own session.
        app.delete(format!("/cp/preview/{token}"))
            .with_cookies_from(&owner_sess_a)
            .header("x-csrf-token", &csrf_a)
            .header("accept", "application/json")
            .await
            .assert_ok();

        // After deletion, Session A receives 403 (fail-closed).
        app.get(format!("/cp/preview/{token}"))
            .with_cookies_from(&owner_sess_a)
            .await
            .assert_forbidden();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn live_preview_preserves_stale_working_html_on_template_error_and_recovers_on_retry()
-> laravel::Result<()> {
    let workspace = build_preview_workspace();
    let tpl_path = workspace.path().join("templates/articles/show.html");
    let good_tpl = fs::read_to_string(&tpl_path).expect("read template");

    let app = preview_app(workspace.path());
    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "TemplateErrorPass2026!",
            is_super_admin: true,
        })
        .await?;

        let session = sign_in_session(&app, &admin.email, "TemplateErrorPass2026!").await;
        let csrf = session.cookie("XSRF-TOKEN").expect("csrf");

        let mint_resp = app
            .post("/cp/preview/session")
            .with_cookies_from(&session)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "data": { "title": "Last Working Preview Title" }
            }))
            .await;
        mint_resp.assert_ok();
        let token = mint_resp.json()["token"]
            .as_str()
            .expect("token")
            .to_owned();

        // Break the template with a runtime filter/operation error and trigger reload (`retry: true`).
        fs::write(
            &tpl_path,
            "{% extends \"layouts/base.html\" %}\n{% block content %}\n{{ entry.title | unknown_broken_filter }}\n{% endblock %}\n",
        )
        .unwrap();

        let err_push = app
            .post(format!("/cp/preview/{token}"))
            .with_cookies_from(&session)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({
                "data": { "title": "Edited While Template Broken" },
                "retry": true
            }))
            .await;
        err_push.assert_ok();
        let err_json: Value = err_push.json();
        assert_eq!(err_json["hasRenderError"], true);
        assert_eq!(err_json["hasLastGoodHtml"], true);
        assert!(
            err_json["renderError"]["template"]
                .as_str()
                .is_some_and(|t| t.contains("articles/show.html")),
            "expected template name in renderError: {err_json}"
        );
        assert!(
            err_json["renderError"]["message"]
                .as_str()
                .is_some_and(|m| !m.is_empty()),
            "expected error message in renderError: {err_json}"
        );

        // `GET /cp/preview/{token}` still serves the last working preview marked stale!
        let stale_resp = app
            .get(format!("/cp/preview/{token}"))
            .with_cookies_from(&session)
            .await;
        stale_resp.assert_ok();
        assert_eq!(
            stale_resp
                .headers()
                .get("x-stoke-preview-stale")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        assert!(stale_resp.text().contains("Last Working Preview Title"));

        // Fix the template and retry -> recovers cleanly with the new draft title!
        fs::write(&tpl_path, good_tpl).unwrap();
        let recovered_push = app
            .post(format!("/cp/preview/{token}"))
            .with_cookies_from(&session)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({
                "data": { "title": "Recovered Live Preview Title" },
                "retry": true
            }))
            .await;
        recovered_push.assert_ok();
        let recovered_json: Value = recovered_push.json();
        assert_eq!(recovered_json["hasRenderError"], false);

        let fresh_resp = app
            .get(format!("/cp/preview/{token}"))
            .with_cookies_from(&session)
            .await;
        fresh_resp.assert_ok();
        assert_eq!(
            fresh_resp
                .headers()
                .get("x-stoke-preview-stale")
                .and_then(|v| v.to_str().ok()),
            Some("false")
        );
        assert!(fresh_resp.text().contains("Recovered Live Preview Title"));

        // Oversized draft payload (> 2 MiB) is rejected with 413 Payload Too Large before deserialization.
        let oversized = "x".repeat(2 * 1024 * 1024 + 1024);
        let too_large_resp = app
            .post(format!("/cp/preview/{token}"))
            .with_cookies_from(&session)
            .header("x-csrf-token", &csrf)
            .header("accept", "application/json")
            .json(json!({ "data": { "title": oversized } }))
            .await;
        too_large_resp.assert_status(413);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn live_preview_reports_rbac_filtered_referenced_entries_from_collection_loops()
-> laravel::Result<()> {
    let workspace = build_preview_workspace();
    let root = workspace.path();

    // Add a second collection (`games`) queried from `articles/show.html` via `collection('games')`.
    const GAME_ID: &str = "01JPREVGAME000000000000001";
    fs::create_dir_all(root.join("blueprints/collections/games")).unwrap();
    fs::create_dir_all(root.join("content/collections/games")).unwrap();
    fs::write(
        root.join("blueprints/collections/games/game.yaml"),
        "handle: game\nnamespace: collections/games\ntitle: Game\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
    )
    .unwrap();
    fs::write(
        root.join("content/collections/games/collection.yaml"),
        "title: Games\nroute: /games/{slug}\ndefault_blueprint: collections/games/game\n",
    )
    .unwrap();
    fs::write(
        root.join("content/collections/games/chess.md"),
        format!(
            "---\nid: {GAME_ID}\nblueprint: collections/games/game\ntitle: Chess Master\nslug: chess\nstatus: published\npublished_at: 2026-12-10T10:00:00Z\nupdated_at: 2026-12-18T10:00:00Z\n---\n"
        ),
    )
    .unwrap();

    // Render `collection('games')` and `collection('articles')` inside the article template.
    fs::write(
        root.join("templates/articles/show.html"),
        r#"{% extends "layouts/base.html" %}
{% block content %}
<h1 {{ stoke_field('title') }}>{{ entry.title }}</h1>
<section class="games">
  {% for game in collection('games', sort='title:asc') %}
    <article {{ stoke_entry(game) }}><a href="{{ game.uri }}">{{ game.title }}</a></article>
  {% endfor %}
</section>
<section class="self-check">
  {% for art in collection('articles') %}
    <a href="{{ art.uri }}">{{ art.title }}</a>
  {% endfor %}
</section>
{% endblock %}
"#,
    )
    .unwrap();

    let app = preview_app(root);
    app.scope(async || {
        // 1. Super-admin sees the game in `referencedEntries` (with `canEdit: true`) and never sees the current article itself.
        let admin = create!(User {
            name: "Admin Editor",
            email: "admin-refs@fieldnotes.dev",
            password: "AdminRefsPass2026!",
            is_super_admin: true,
        })
        .await?;

        let admin_session = sign_in_session(&app, &admin.email, "AdminRefsPass2026!").await;
        let admin_csrf = admin_session.cookie("XSRF-TOKEN").expect("csrf");

        let mint_resp = app
            .post("/cp/preview/session")
            .with_cookies_from(&admin_session)
            .header("x-csrf-token", &admin_csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "data": { "title": "Home with Games" }
            }))
            .await;
        mint_resp.assert_ok();
        let mint_json: Value = mint_resp.json();
        let token = mint_json["token"].as_str().expect("token").to_owned();
        let refs = mint_json["referencedEntries"]
            .as_array()
            .expect("referencedEntries array");
        assert_eq!(refs.len(), 1, "self entry must be excluded: {refs:?}");
        assert_eq!(refs[0]["id"], GAME_ID);
        assert_eq!(refs[0]["collection"], "games");
        assert_eq!(refs[0]["collectionTitle"], "Games");
        assert_eq!(refs[0]["blueprintTitle"], "Game");
        assert_eq!(refs[0]["title"], "Chess Master");
        assert_eq!(refs[0]["uri"], "/games/chess");
        assert_eq!(refs[0]["publicUrl"], "https://fieldnotes.dev/games/chess");
        assert_eq!(
            refs[0]["editUrl"],
            format!("/cp/collections/games/entries/{GAME_ID}")
        );
        assert_eq!(refs[0]["canEdit"], true);

        // Preview HTML contains `data-stoke-entry`, while public SSR never leaks it.
        let preview_html = app
            .get(format!("/cp/preview/{token}"))
            .with_cookies_from(&admin_session)
            .await;
        preview_html.assert_ok();
        assert!(
            preview_html
                .text()
                .contains(&format!(r#"data-stoke-entry="{GAME_ID}""#))
        );

        let public_html = app.get("/articles/field-types-every-day").await;
        public_html.assert_ok();
        assert!(!public_html.text().contains("data-stoke-entry"));

        // 2. Scoped editor who can ONLY access `articles` (not `games`) gets an empty `referencedEntries` list (fail-closed RBAC).
        let scoped_user = create!(User {
            name: "Articles Only",
            email: "articles-only@fieldnotes.dev",
            password: "ArticlesOnlyPass2026!",
            is_super_admin: false,
        })
        .await?;
        let articles_only_role = create!(Role {
            handle: "articles_only_preview",
            title: "Articles Only",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        assign_role(&scoped_user, &articles_only_role).await?;

        let scoped_session =
            sign_in_session(&app, &scoped_user.email, "ArticlesOnlyPass2026!").await;
        let scoped_csrf = scoped_session.cookie("XSRF-TOKEN").expect("csrf");
        let scoped_mint = app
            .post("/cp/preview/session")
            .with_cookies_from(&scoped_session)
            .header("x-csrf-token", &scoped_csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "data": { "title": "Scoped Preview" }
            }))
            .await;
        scoped_mint.assert_ok();
        let scoped_refs = scoped_mint.json()["referencedEntries"]
            .as_array()
            .expect("referencedEntries")
            .clone();
        assert!(
            scoped_refs.is_empty(),
            "user without games permission must not receive games in referencedEntries: {scoped_refs:?}"
        );

        // 3. `entries.create:games` alone cannot read existing entries via `entries::edit`, so it
        //    must NOT receive existing `games` metadata in `referencedEntries`.
        let create_only_user = create!(User {
            name: "Games Creator Only",
            email: "games-create-only@fieldnotes.dev",
            password: "GamesCreatePass2026!",
            is_super_admin: false,
        })
        .await?;
        let create_only_role = create!(Role {
            handle: "games_create_only_preview",
            title: "Games Creator Only",
            permissions: json!(["entries.view:articles", "entries.create:games"]),
        })
        .await?;
        assign_role(&create_only_user, &create_only_role).await?;
        let create_session =
            sign_in_session(&app, &create_only_user.email, "GamesCreatePass2026!").await;
        let create_csrf = create_session.cookie("XSRF-TOKEN").expect("csrf");
        let create_mint = app
            .post("/cp/preview/session")
            .with_cookies_from(&create_session)
            .header("x-csrf-token", &create_csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "data": { "title": "Create Only Preview" }
            }))
            .await;
        create_mint.assert_ok();
        assert!(
            create_mint.json()["referencedEntries"]
                .as_array()
                .expect("referencedEntries")
                .is_empty(),
            "entries.create alone must not expose existing entries in referencedEntries"
        );

        // 4. `entries.publish:games` without `entries.edit:games` can view the entry slideout
        //    read-only (`canEdit == false`), matching `build_collection_meta`.
        let publisher_user = create!(User {
            name: "Games Publisher",
            email: "games-publisher@fieldnotes.dev",
            password: "GamesPublishPass2026!",
            is_super_admin: false,
        })
        .await?;
        let publisher_role = create!(Role {
            handle: "games_publisher_preview",
            title: "Games Publisher",
            permissions: json!(["entries.view:articles", "entries.publish:games"]),
        })
        .await?;
        assign_role(&publisher_user, &publisher_role).await?;
        let pub_session =
            sign_in_session(&app, &publisher_user.email, "GamesPublishPass2026!").await;
        let pub_csrf = pub_session.cookie("XSRF-TOKEN").expect("csrf");
        let pub_mint = app
            .post("/cp/preview/session")
            .with_cookies_from(&pub_session)
            .header("x-csrf-token", &pub_csrf)
            .header("accept", "application/json")
            .json(json!({
                "collection": "articles",
                "entryId": ARTICLE_ID,
                "data": { "title": "Publisher Preview" }
            }))
            .await;
        pub_mint.assert_ok();
        let pub_refs = pub_mint.json()["referencedEntries"]
            .as_array()
            .expect("referencedEntries")
            .clone();
        assert_eq!(pub_refs.len(), 1);
        assert_eq!(pub_refs[0]["id"], GAME_ID);
        assert_eq!(pub_refs[0]["canEdit"], false);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cross_replica_shared_cache_serves_preview_and_enforces_owner_and_session_isolation()
-> laravel::Result<()> {
    use app::services::preview_store::{DEFAULT_PREVIEW_TTL, PreviewStore, RecordPreviewSuccess};
    use app::state::{PreviewOverlayStore, hash_preview_session_id};
    use chrono::Utc;

    let ws_a = build_preview_workspace();
    let ws_b = build_preview_workspace();
    let db_dir = TempDir::new().expect("shared cache sqlite dir");
    let db_path = db_dir.path().join("shared_preview.sqlite");
    fs::write(&db_path, []).unwrap();
    let db_url = format!("sqlite://{}", db_path.display());

    let replica_a = app::app::configure_with_root(ws_a.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1wcmV2aWV3LXJlcGxpY2EtYS1rZXk=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", db_url.as_str()),
            ("CACHE_STORE", "database"),
        ])
        .create();
    replica_a.command("migrate --force").await.assert_successful();

    let replica_b = app::app::configure_with_root(ws_b.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1wcmV2aWV3LXJlcGxpY2EtYi1rZXk=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", db_url.as_str()),
            ("CACHE_STORE", "database"),
        ])
        .create();

    let now = Utc::now();
    let session_id = "replica-sess-alpha-123";
    let session_hash = Some(hash_preview_session_id(session_id));

    // Replica A mints a preview session & records a snapshot, mirroring both to shared DB cache.
    let token_id = replica_a
        .scope(async || {
            let overlay_store_a = PreviewOverlayStore::new();
            let preview_store_a = PreviewStore::new();
            let token = overlay_store_a.mint_cp_session(
                42,
                Some(session_id),
                Some("articles".to_owned()),
                Some("default".to_owned()),
                Some("/articles/cross-replica".to_owned()),
                None,
                DEFAULT_PREVIEW_TTL,
            );
            let minted = overlay_store_a.get(&token, now).expect("local overlay");
            overlay_store_a.mirror_to_shared_cache(&minted).await;

            let snap = preview_store_a.record_success(
                RecordPreviewSuccess {
                    token_id: token.clone(),
                    owner_user_id: 42,
                    owner_session_hash: session_hash,
                    collection: "articles".to_owned(),
                    entry_id: Some(ARTICLE_ID.to_owned()),
                    site: "default".to_owned(),
                    uri: Some("/articles/cross-replica".to_owned()),
                    html: "<html><body><h1>Rendered on Replica A</h1></body></html>".to_owned(),
                    render_us: 900,
                    layout_signature: "sig-a".to_owned(),
                    warnings: Vec::new(),
                    is_unsaved_overlay: true,
                    referenced_entries: Vec::new(),
                    ttl: DEFAULT_PREVIEW_TTL,
                },
                now,
            );
            preview_store_a.mirror_to_shared_cache(&snap).await;
            Ok::<_, laravel::Error>(token)
        })
        .await?;

    // Replica B starts with completely empty local RAM and serves the preview from shared cache
    // while enforcing exact owner_user_id & constant-time owner_session_hash checks!
    replica_b
        .scope(async || {
            let overlay_store_b = PreviewOverlayStore::new();
            let preview_store_b = PreviewStore::new();

            // Fail-closed: wrong user ID or wrong session ID MUST return None.
            assert!(
                overlay_store_b
                    .authorize_owner_shared(&token_id, 99, Some(session_id), now)
                    .await
                    .is_none()
            );
            assert!(
                overlay_store_b
                    .authorize_owner_shared(&token_id, 42, Some("wrong-session"), now)
                    .await
                    .is_none()
            );
            assert!(
                preview_store_b
                    .get_owned_shared(&token_id, 99, Some(session_id), now)
                    .await
                    .is_none()
            );
            assert!(
                preview_store_b
                    .get_owned_shared(&token_id, 42, Some("wrong-session"), now)
                    .await
                    .is_none()
            );

            // Fail-closed: non-owner cannot evict the shared preview cache entry!
            assert!(
                !preview_store_b
                    .remove_owned_shared(&token_id, 99, Some(session_id), now)
                    .await
                    .expect("shared cache check succeeds")
            );

            // Authorized owner on Replica B loads both overlay and HTML snapshot from Replica A!
            let overlay = overlay_store_b
                .authorize_owner_shared(&token_id, 42, Some(session_id), now)
                .await
                .expect("Replica B should load overlay from shared cache");
            assert_eq!(overlay.collection.as_deref(), Some("articles"));

            let snap = preview_store_b
                .get_owned_shared(&token_id, 42, Some(session_id), now)
                .await
                .expect("Replica B should load preview HTML from shared cache");
            assert_eq!(snap.version, 1);
            assert_eq!(
                snap.html.as_deref().map(String::as_str),
                Some("<html><body><h1>Rendered on Replica A</h1></body></html>")
            );

            // Replica B hydrates Replica A's v1 snapshot before rendering v2 on a fresh store ->
            // version must advance monotonically to 2 (never regress to 1!).
            let replica_b_editor = PreviewStore::new();
            replica_b_editor
                .hydrate_from_shared_cache(&token_id, 42, session_hash, now)
                .await;
            let snap_v2 = replica_b_editor.record_success(
                RecordPreviewSuccess {
                    token_id: token_id.clone(),
                    owner_user_id: 42,
                    owner_session_hash: session_hash,
                    collection: "articles".to_owned(),
                    entry_id: Some(ARTICLE_ID.to_owned()),
                    site: "default".to_owned(),
                    uri: Some("/articles/cross-replica".to_owned()),
                    html: "<html><body><h1>Edited on Replica B</h1></body></html>".to_owned(),
                    render_us: 800,
                    layout_signature: "sig-b".to_owned(),
                    warnings: Vec::new(),
                    is_unsaved_overlay: true,
                    referenced_entries: Vec::new(),
                    ttl: DEFAULT_PREVIEW_TTL,
                },
                now,
            );
            assert_eq!(snap_v2.version, 2);
            replica_b_editor.mirror_to_shared_cache(&snap_v2).await;

            // Replica B's earlier local copy (v1) transparently upgrades to v2 on read!
            let upgraded = preview_store_b
                .get_owned_shared(&token_id, 42, Some(session_id), now)
                .await
                .expect("upgraded v2 snapshot");
            assert_eq!(upgraded.version, 2);
            assert_eq!(
                upgraded.html.as_deref().map(String::as_str),
                Some("<html><body><h1>Edited on Replica B</h1></body></html>")
            );

            // Owner removes the session on Replica B -> cleared from shared cache AND any
            // sibling replica holding a stale local RAM copy immediately fails closed!
            assert!(
                preview_store_b
                    .remove_owned_shared(&token_id, 42, Some(session_id), now)
                    .await
                    .expect("shared preview eviction succeeds")
            );
            assert!(
                overlay_store_b
                    .remove_owned_shared(&token_id, 42, Some(session_id), now)
                    .await
                    .expect("shared overlay eviction succeeds")
            );
            assert!(
                replica_b_editor
                    .get_owned_shared(&token_id, 42, Some(session_id), now)
                    .await
                    .is_none(),
                "stale local RAM snapshot must be evicted fail-closed once revoked in shared cache"
            );
            Ok::<_, laravel::Error>(())
        })
        .await?;

    // Signed public preview overlay (`register_preview_overlay`) MUST also mirror to shared DB
    // cache so Replica B can resolve it on `?preview_token=...` without sticky sessions (#25).
    let public_signed_token = replica_a
        .scope(async || {
            let state_a = laravel::resolve::<app::state::AppState>().await?;
            let mut draft_entry = state_a
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .expect("article")
                .as_ref()
                .clone();
            draft_entry.data.insert(
                "title".to_owned(),
                stoke_core::schema::FieldValue::String("Cross-Replica Signed Preview".to_owned()),
            );
            let tok = app::http::handlers::public::register_preview_overlay(
                &state_a,
                draft_entry,
                chrono::Duration::minutes(10),
            )
            .await;
            Ok::<_, laravel::Error>(tok)
        })
        .await?;

    let token_id_part = public_signed_token
        .split('.')
        .next()
        .expect("token_id prefix");
    replica_b
        .scope(async || {
            let state_b = laravel::resolve::<app::state::AppState>().await?;
            let overlay = state_b
                .preview_store
                .get_shared(token_id_part, Utc::now())
                .await
                .expect("Replica B must load signed public preview overlay from shared cache");
            assert_eq!(
                overlay
                    .entry
                    .as_ref()
                    .and_then(|e| e.data.get("title")),
                Some(&stoke_core::schema::FieldValue::String(
                    "Cross-Replica Signed Preview".to_owned()
                ))
            );
            Ok::<_, laravel::Error>(())
        })
        .await?;

    // Tier-2 `FieldValue` variants (`Date`, `DateTime`, `Aesop`, `Replicator` with nested `Date` /
    // `DateTime`) MUST round-trip losslessly through `CachedPreviewOverlay` JSON in shared cache (#14).
    let expected_date = chrono::NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
    let expected_dt = chrono::DateTime::parse_from_rfc3339("2027-01-02T09:30:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let expected_aesop = stoke_core::schema::FieldValue::Aesop(vec![
        stoke_core::schema::AesopNode::Prose {
            node: serde_json::json!({"type": "paragraph", "content": [{"type": "text", "text": "Rich preview body"}]}),
        },
        stoke_core::schema::AesopNode::Set {
            id: "01JAESOPSET000000000000001".to_owned(),
            block_type: "callout".to_owned(),
            enabled: true,
            values: indexmap::indexmap! {
                "published_on".to_owned() => stoke_core::schema::FieldValue::Date(expected_date),
                "heading".to_owned() => stoke_core::schema::FieldValue::String("Note".to_owned()),
            },
        },
    ]);
    let expected_replicator = stoke_core::schema::FieldValue::Replicator(vec![
        stoke_core::schema::ReplicatorBlock {
            id: "01JREPLICATOR0000000000001".to_owned(),
            block_type: "hero".to_owned(),
            enabled: false,
            values: indexmap::indexmap! {
                "scheduled_at".to_owned() => stoke_core::schema::FieldValue::DateTime(expected_dt),
            },
        },
    ]);

    let typed_aesop_clone = expected_aesop.clone();
    let typed_rep_clone = expected_replicator.clone();
    let typed_signed_token = replica_a
        .scope(async move || {
            let state_a = laravel::resolve::<app::state::AppState>().await?;
            let mut draft_entry = state_a
                .content_store
                .load()
                .entries_by_id
                .get(ARTICLE_ID)
                .expect("article")
                .as_ref()
                .clone();
            draft_entry.data.insert(
                "publish_date".to_owned(),
                stoke_core::schema::FieldValue::Date(expected_date),
            );
            draft_entry.data.insert(
                "publish_at".to_owned(),
                stoke_core::schema::FieldValue::DateTime(expected_dt),
            );
            draft_entry.data.insert("body".to_owned(), typed_aesop_clone);
            draft_entry.data.insert("blocks".to_owned(), typed_rep_clone);
            let tok = app::http::handlers::public::register_preview_overlay(
                &state_a,
                draft_entry,
                chrono::Duration::minutes(10),
            )
            .await;
            Ok::<_, laravel::Error>(tok)
        })
        .await?;

    let typed_token_id = typed_signed_token.split('.').next().expect("token_id");
    replica_b
        .scope(async || {
            let state_b = laravel::resolve::<app::state::AppState>().await?;
            let overlay = state_b
                .preview_store
                .get_shared(typed_token_id, Utc::now())
                .await
                .expect("Replica B loads typed preview overlay");
            let entry = overlay.entry.as_ref().expect("overlay entry");
            assert_eq!(
                entry.data.get("publish_date"),
                Some(&stoke_core::schema::FieldValue::Date(expected_date)),
                "FieldValue::Date must not downgrade to String across shared cache"
            );
            assert_eq!(
                entry.data.get("publish_at"),
                Some(&stoke_core::schema::FieldValue::DateTime(expected_dt)),
                "FieldValue::DateTime must not downgrade to String across shared cache"
            );
            assert_eq!(
                entry.data.get("body"),
                Some(&expected_aesop),
                "FieldValue::Aesop (including nested Set Date) must not downgrade to List across shared cache"
            );
            assert_eq!(
                entry.data.get("blocks"),
                Some(&expected_replicator),
                "FieldValue::Replicator (including nested Block DateTime) must not downgrade to List across shared cache"
            );
            Ok::<_, laravel::Error>(())
        })
        .await?;

    Ok(())
}
