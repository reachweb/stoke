//! Control Panel Structured Collection Trees, Hierarchical Navigations, and Block Schema
//! (Aesop & Replicator) Integration Tests (`T4.8`, `T4.9`).

use std::fs;

use app::models::{Role, User};
use app::state::AppState;
use laravel::Application;
use laravel::db;
use laravel::inertia::AssertablePage;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

const PAGE_HOME_ID: &str = "01JPAGE0000000000000000001";
const PAGE_ABOUT_ID: &str = "01JPAGE0000000000000000002";
const PAGE_TEAM_ID: &str = "01JPAGE0000000000000000003";
const PAGE_PRESS_ID: &str = "01JPAGE0000000000000000004";
const PAGE_ORPHAN_ID: &str = "01JPAGE0000000000000000005";
const PAGE_FR_ID: &str = "01JPAGE0000000000000000006";
const ARTICLE_ID: &str = "01JART00000000000000000001";

fn build_tree_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blocks")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/pages")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages/default")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages/fr")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/default")).unwrap();
    fs::create_dir_all(root.join("content/trees/collections/default")).unwrap();
    fs::create_dir_all(root.join("content/trees/navigations/default")).unwrap();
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
  - handle: fr
    name: Fieldnotes FR
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev/fr
    default: false
"##,
    )
    .unwrap();

    // Global Blocks for Replicator & Aesop (`T4.8`, `T4.9`)
    fs::write(
        root.join("blocks/hero.yaml"),
        r#"
handle: hero
namespace: blocks
title: Hero
description: Full-bleed banner with headline and link
icon: layout
sections:
  main:
    display: Hero
    placement: main
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: featured_article
        display: Featured article
        type: entries
        config:
          collections:
            - articles
          max_items: 1
"#,
    )
    .unwrap();

    fs::write(
        root.join("blocks/callout.yaml"),
        r#"
handle: callout
namespace: blocks
title: Callout
description: Highlighted note or warning card
icon: alert-circle
sections:
  main:
    display: Callout
    placement: main
    fields:
      - handle: tone
        display: Tone
        type: select
        default: info
        config:
          options:
            info: Info
            warning: Warning
      - handle: title
        display: Title
        type: text
        required: true
      - handle: body
        display: Body
        type: textarea
"#,
    )
    .unwrap();

    // Structured Pages Blueprint with Replicator + Aesop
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
      - handle: blocks
        display: Page Blocks
        type: replicator
        config:
          blocks:
            - hero
            - callout
      - handle: body
        display: Body
        type: aesop
        config:
          sets:
            - callout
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
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/collection.yaml"),
        r#"
title: Pages
route: /{parent_uri}/{slug}
structured: true
default_blueprint: collections/pages/page
sites:
  - default
  - fr
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        r#"
title: Articles
route: /articles/{slug}
structured: false
default_blueprint: collections/articles/article
sites:
  - default
"#,
    )
    .unwrap();

    // Article referenced inside a Hero Replicator block
    fs::write(
        root.join("content/collections/articles/default/flat-files.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
slug: flat-files
status: published
updated_at: 2026-12-18T10:00:00Z
title: Why Flat Files Win
---
"#
        ),
    )
    .unwrap();

    // Structured Pages (default site)
    fs::write(
        root.join("content/collections/pages/default/home.md"),
        format!(
            r#"---
id: {PAGE_HOME_ID}
blueprint: collections/pages/page
slug: home
status: published
updated_at: 2026-12-18T10:00:00Z
title: Home
blocks:
  - id: 01JBLK00000000000000000001
    type: hero
    enabled: true
    heading: Build Fast
    featured_article: {ARTICLE_ID}
body:
  - kind: prose
    node:
      type: paragraph
      content:
        - type: text
          text: Welcome to Fieldnotes.
  - kind: set
    id: 01JSET00000000000000000001
    type: callout
    enabled: true
    values:
      tone: info
      title: Zero-JS Delivery
      body: Public pages compile in Rust.
---
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/default/about.md"),
        format!(
            r#"---
id: {PAGE_ABOUT_ID}
blueprint: collections/pages/page
slug: about
status: published
updated_at: 2026-12-18T09:00:00Z
title: About
---
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/default/team.md"),
        format!(
            r#"---
id: {PAGE_TEAM_ID}
blueprint: collections/pages/page
slug: team
status: published
updated_at: 2026-12-18T08:00:00Z
title: Team
---
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/default/press.md"),
        format!(
            r#"---
id: {PAGE_PRESS_ID}
blueprint: collections/pages/page
slug: press
status: draft
updated_at: 2026-12-18T07:00:00Z
title: Press
---
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/default/changelog.md"),
        format!(
            r#"---
id: {PAGE_ORPHAN_ID}
blueprint: collections/pages/page
slug: changelog
status: draft
updated_at: 2026-12-18T06:00:00Z
title: Changelog
---
"#
        ),
    )
    .unwrap();

    // French page (for strict site-isolation assertions)
    fs::write(
        root.join("content/collections/pages/fr/a-propos.md"),
        format!(
            r#"---
id: {PAGE_FR_ID}
blueprint: collections/pages/page
slug: a-propos
status: published
updated_at: 2026-12-18T09:00:00Z
title: À propos
---
"#
        ),
    )
    .unwrap();

    // Initial flat pages tree (missing PAGE_ORPHAN_ID intentionally so orphan detection is exercised)
    fs::write(
        root.join("content/trees/collections/default/pages.yaml"),
        format!(
            r#"tree:
  - entry: {PAGE_HOME_ID}
  - entry: {PAGE_ABOUT_ID}
  - entry: {PAGE_TEAM_ID}
  - entry: {PAGE_PRESS_ID}
"#
        ),
    )
    .unwrap();

    // Initial Main Navigation (`max_depth: 3`)
    fs::write(
        root.join("content/trees/navigations/default/main.yaml"),
        format!(
            r#"title: Main Navigation
max_depth: 3
tree:
  - id: nav_home
    title: Home
    entry_id: {PAGE_HOME_ID}
  - id: nav_about
    title: About
    entry_id: {PAGE_ABOUT_ID}
    children:
      - id: nav_team
        title: Team
        entry_id: {PAGE_TEAM_ID}
  - id: nav_github
    title: GitHub
    url: https://github.com/reachweb/stoke
    target: _blank
"#
        ),
    )
    .unwrap();

    dir
}

fn app_for_workspace(root: &std::path::Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .refresh_database()
        .create()
}

async fn attach_role(user_id: i64, role_id: i64) -> laravel::Result<()> {
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({user_id}, {role_id})")
        .insert()
        .await?;
    Ok(())
}

#[laravel::test]
async fn structured_page_tree_crud_recomputes_uris_and_enforces_security() -> laravel::Result<()> {
    let workspace = build_tree_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "TreeTestAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let viewer = create!(User {
            name: "Elena Rossi",
            email: "elena@fieldnotes.dev",
            password: "TreeTestViewerPass2026!",
            is_super_admin: false,
        })
        .await?;
        let viewer_role = create!(Role {
            handle: "viewer",
            title: "Viewer",
            permissions: json!(["entries.view:pages", "navigations.view"]),
        })
        .await?;
        attach_role(viewer.id, viewer_role.id).await?;

        // 1. Unauthenticated requests redirect to /cp/login.
        let unauth = app.get("/cp/collections/pages/tree").await;
        unauth.assert_redirect().assert_header("location", "/cp/login");

        // 2. Authenticated GET renders Inertia `Entries/Tree` with initial tree + orphan page.
        let inertia_resp = app
            .get("/cp/collections/pages/tree")
            .acting_as(&admin)
            .await;
        inertia_resp.assert_ok();
        let page = AssertablePage::from_body(&inertia_resp.text());
        assert_eq!(page.page().component, "Entries/Tree");

        // JSON API response includes tree, orphan page, etag, and collection treeUrl.
        let tree_resp = app
            .get("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        tree_resp.assert_ok();
        let tree_json: Value = tree_resp.json();
        assert_eq!(tree_json["totalPages"], 5);
        assert_eq!(tree_json["routePattern"], "/{parent_uri}/{slug}");
        assert_eq!(tree_json["collection"]["treeUrl"], "/cp/collections/pages/tree");
        let initial_etag = tree_json["etag"].as_str().expect("tree etag").to_owned();
        let tree_nodes = tree_json["tree"].as_array().expect("tree array");
        assert!(
            tree_nodes
                .iter()
                .any(|n| n["entryId"] == PAGE_ORPHAN_ID && n["isOrphan"] == true),
            "orphan page must be appended at root so authors can organize it"
        );

        // 3. Non-structured collection rejects tree GET (404) & PUT (422).
        app.get("/cp/collections/articles/tree")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .assert_status(404);
        app.put("/cp/collections/articles/tree")
            .header("Accept", "application/json")
            .json(json!({ "tree": [] }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // 4. Viewer role can GET tree (200) but receives 403 on PUT.
        app.get("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .acting_as(&viewer)
            .await
            .assert_ok();
        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(json!({ "tree": [] }))
            .acting_as(&viewer)
            .await
            .assert_status(403);

        // 5. PUT nests About -> Team -> Press (3 levels) and immediately recomputes `{parent_uri}` URIs.
        let nested_payload = json!({
            "site": "default",
            "expectedEtag": initial_etag,
            "tree": [
                { "entry": PAGE_HOME_ID, "children": [] },
                {
                    "entry": PAGE_ABOUT_ID,
                    "children": [
                        {
                            "entry": PAGE_TEAM_ID,
                            "children": [
                                { "entry": PAGE_PRESS_ID, "children": [] }
                            ]
                        }
                    ]
                },
                { "entry": PAGE_ORPHAN_ID, "children": [] }
            ]
        });
        let save_http = app
            .put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(nested_payload.clone())
            .acting_as(&admin)
            .await;
        save_http.assert_ok();
        let save_resp: Value = save_http.json();
        assert_eq!(save_resp["ok"], true);
        assert_eq!(save_resp["nodeCount"], 5);
        assert_eq!(save_resp["uris"][PAGE_ABOUT_ID], "/about");
        assert_eq!(save_resp["uris"][PAGE_TEAM_ID], "/about/team");
        assert_eq!(save_resp["uris"][PAGE_PRESS_ID], "/about/team/press");

        // Verify live ContentGraph updated immediately without server restart.
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        assert_eq!(
            graph.entries_by_id[PAGE_PRESS_ID].uri.as_deref(),
            Some("/about/team/press")
        );
        // Verify YAML written atomically to disk.
        let disk_yaml =
            fs::read_to_string(workspace.path().join("content/trees/collections/default/pages.yaml"))
                .expect("saved pages tree yaml");
        assert!(disk_yaml.contains(PAGE_PRESS_ID));

        // 6. Stale ETag returns 409 Conflict for JSON callers.
        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(nested_payload)
            .acting_as(&admin)
            .await
            .assert_status(409);

        // 7. Validation guards: duplicate entry, cycle, cross-collection, cross-site, unknown entry.
        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [
                    { "entry": PAGE_ABOUT_ID, "children": [] },
                    { "entry": PAGE_ABOUT_ID, "children": [] }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [
                    {
                        "entry": PAGE_ABOUT_ID,
                        "children": [
                            { "entry": PAGE_ABOUT_ID, "children": [] }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Cross-collection injection (`articles` entry into `pages` tree) rejected.
        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [{ "entry": ARTICLE_ID, "children": [] }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Cross-site injection (`fr` page into `default` site tree) rejected.
        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [{ "entry": PAGE_FR_ID, "children": [] }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Unknown entry rejected.
        app.put("/cp/collections/pages/tree")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [{ "entry": "01JDOESNOTEXIST00000000000", "children": [] }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn navigations_crud_security_url_validation_and_max_depth() -> laravel::Result<()> {
    let workspace = build_tree_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "NavTestAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let viewer = create!(User {
            name: "Elena Rossi",
            email: "elena@fieldnotes.dev",
            password: "NavTestViewerPass2026!",
            is_super_admin: false,
        })
        .await?;
        let viewer_role = create!(Role {
            handle: "nav_viewer",
            title: "Nav Viewer",
            permissions: json!(["navigations.view"]),
        })
        .await?;
        attach_role(viewer.id, viewer_role.id).await?;

        // 1. Unauthenticated /cp/navigations redirects to /cp/login.
        app.get("/cp/navigations")
            .await
            .assert_redirect()
            .assert_header("location", "/cp/login");

        // 2. GET /cp/navigations returns JSON list and redirects browser to /cp/navigations/main.
        let list_http = app
            .get("/cp/navigations")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        list_http.assert_ok();
        let list_json: Value = list_http.json();
        assert_eq!(list_json["navigations"][0]["handle"], "main");
        assert_eq!(list_json["navigations"][0]["itemCount"], 4);

        app.get("/cp/navigations")
            .acting_as(&admin)
            .await
            .assert_redirect()
            .assert_header("location", "/cp/navigations/main");

        // 3. GET /cp/navigations/main renders Inertia `Navigations/Edit` and JSON payload.
        let inertia_resp = app
            .get("/cp/navigations/main")
            .acting_as(&admin)
            .await;
        inertia_resp.assert_ok();
        let page = AssertablePage::from_body(&inertia_resp.text());
        assert_eq!(page.page().component, "Navigations/Edit");

        let nav_http = app
            .get("/cp/navigations/main")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        nav_http.assert_ok();
        let nav_json: Value = nav_http.json();
        assert_eq!(nav_json["navigation"]["handle"], "main");
        assert_eq!(nav_json["navigation"]["maxDepth"], 3);
        assert_eq!(nav_json["canEdit"], true);
        assert_eq!(nav_json["tree"][2]["isExternal"], true);
        assert!(nav_json["hydratedEntries"][PAGE_HOME_ID].is_object());
        let initial_etag = nav_json["navigation"]["etag"]
            .as_str()
            .expect("nav etag")
            .to_owned();

        // 4. Viewer role (navigations.view only, NO entries.view:pages) gets `canEdit: false`,
        // receives NO hydrated entries and NO leaked entry URI in `resolvedPath`, and gets `403` on PUT.
        let viewer_http = app
            .get("/cp/navigations/main")
            .header("Accept", "application/json")
            .acting_as(&viewer)
            .await;
        viewer_http.assert_ok();
        let viewer_json: Value = viewer_http.json();
        assert_eq!(viewer_json["canEdit"], false);
        assert!(
            viewer_json["hydratedEntries"]
                .as_object()
                .is_some_and(serde_json::Map::is_empty),
            "viewer without entries.view must not receive hydrated entry summaries"
        );
        assert_eq!(
            viewer_json["tree"][1]["resolvedPath"], "/",
            "viewer without entries.view must not leak private entry URI"
        );

        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({ "tree": [] }))
            .acting_as(&viewer)
            .await
            .assert_status(403);

        // 4b. Entry-only editor (`entries.edit:main`, NO `navigations.*`) must receive 403 on GET & PUT.
        let entries_only = create!(User {
            name: "Hugo Martin",
            email: "hugo@fieldnotes.dev",
            password: "NavTestEntriesOnly2026!",
            is_super_admin: false,
        })
        .await?;
        let entries_only_role = create!(Role {
            handle: "entries_only",
            title: "Entries Only",
            permissions: json!(["entries.view:main", "entries.edit:main"]),
        })
        .await?;
        attach_role(entries_only.id, entries_only_role.id).await?;

        app.get("/cp/navigations/main")
            .header("Accept", "application/json")
            .acting_as(&entries_only)
            .await
            .assert_status(403);
        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({ "tree": [] }))
            .acting_as(&entries_only)
            .await
            .assert_status(403);

        // 4c. Nav editor (`navigations.edit` without `navigations.manage`) cannot create arbitrary new nav files.
        let nav_editor = create!(User {
            name: "Sofia Marchetti",
            email: "sofia@fieldnotes.dev",
            password: "NavTestEditorOnly2026!",
            is_super_admin: false,
        })
        .await?;
        let nav_editor_role = create!(Role {
            handle: "nav_editor",
            title: "Nav Editor",
            permissions: json!(["navigations.view", "navigations.edit"]),
        })
        .await?;
        attach_role(nav_editor.id, nav_editor_role.id).await?;

        app.put("/cp/navigations/arbitrary_new")
            .header("Accept", "application/json")
            .json(json!({ "site": "default", "tree": [] }))
            .acting_as(&nav_editor)
            .await
            .assert_status(404);

        // 5. Valid 3-level nested save persists cleanly and reloads ContentStore.
        let updated_payload = json!({
            "title": "Main Navigation",
            "maxDepth": 3,
            "site": "default",
            "expectedEtag": initial_etag,
            "tree": [
                {
                    "id": "nav_home",
                    "title": "Home",
                    "entryId": PAGE_HOME_ID,
                    "visible": true,
                    "children": []
                },
                {
                    "id": "nav_about",
                    "title": "About",
                    "entryId": PAGE_ABOUT_ID,
                    "visible": true,
                    "children": [
                        {
                            "id": "nav_team",
                            "title": "Team",
                            "entryId": PAGE_TEAM_ID,
                            "visible": true,
                            "children": [
                                {
                                    "id": "nav_press",
                                    "title": "Press Kit",
                                    "url": "/about/team/press",
                                    "visible": false,
                                    "children": []
                                }
                            ]
                        }
                    ]
                },
                {
                    "id": "nav_github",
                    "title": "GitHub",
                    "url": "https://github.com/reachweb/stoke",
                    "target": "_blank",
                    "visible": true,
                    "children": []
                }
            ]
        });

        let put_http = app
            .put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(updated_payload.clone())
            .acting_as(&admin)
            .await;
        put_http.assert_ok();
        let put_resp: Value = put_http.json();
        assert_eq!(put_resp["ok"], true);
        assert_eq!(put_resp["nodeCount"], 5);

        let disk_yaml = fs::read_to_string(
            workspace
                .path()
                .join("content/trees/navigations/default/main.yaml"),
        )
        .expect("saved main nav yaml");
        assert!(disk_yaml.contains("Press Kit"));
        assert!(disk_yaml.contains("hidden: true"));

        // Stale ETag rejected with 409 Conflict.
        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(updated_payload)
            .acting_as(&admin)
            .await
            .assert_status(409);

        // 6. Security guards: unsafe URL protocols rejected with 422.
        for bad_url in [
            "javascript:alert(1)",
            "JAVASCRIPT:void(0)",
            "data:text/html,<script>alert(1)</script>",
            "vbscript:msgbox(1)",
            "//evil.example/phish",
            "/ok\\..\\bad",
        ] {
            app.put("/cp/navigations/main")
                .header("Accept", "application/json")
                .json(json!({
                    "site": "default",
                    "tree": [{ "id": "bad", "title": "Bad", "url": bad_url, "children": [] }]
                }))
                .acting_as(&admin)
                .await
                .assert_status(422);
        }

        // 7. Max depth overflow (4 levels when main.yaml configures max_depth: 3) rejected
        // even if the client tries to spoof `maxDepth: 10`.
        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "maxDepth": 10,
                "tree": [{
                    "id": "l1", "title": "L1", "url": "/l1", "children": [{
                        "id": "l2", "title": "L2", "url": "/l2", "children": [{
                            "id": "l3", "title": "L3", "url": "/l3", "children": [{
                                "id": "l4", "title": "L4 Too Deep", "url": "/l4", "children": []
                            }]
                        }]
                    }]
                }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // 8. Cross-site entry link, duplicate IDs, bad target, and invalid handle rejected.
        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [{ "id": "xsite", "title": "FR", "entryId": PAGE_FR_ID, "children": [] }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [
                    { "id": "dup_id", "title": "One", "url": "/one", "children": [] },
                    { "id": "dup_id", "title": "Two", "url": "/two", "children": [] }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "tree": [{ "id": "t1", "title": "One", "url": "/one", "target": "_top", "children": [] }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.put("/cp/navigations/Bad-Handle!")
            .header("Accept", "application/json")
            .json(json!({ "site": "default", "tree": [] }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn entry_editor_resolves_aesop_and_replicator_blocks_and_hydrates_nested_relations()
-> laravel::Result<()> {
    let workspace = build_tree_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "BlockTestAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let editor_http = app
            .get(format!("/cp/collections/pages/entries/{PAGE_HOME_ID}"))
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        editor_http.assert_ok();
        let editor_json: Value = editor_http.json();

        let fields = editor_json["blueprint"]["sections"][0]["fields"]
            .as_array()
            .expect("main fields");

        let blocks_field = fields
            .iter()
            .find(|f| f["handle"] == "blocks")
            .expect("replicator field");
        let replicator_blocks = blocks_field["blocks"]
            .as_array()
            .expect("resolved replicator blocks");
        assert_eq!(replicator_blocks.len(), 2);
        assert_eq!(replicator_blocks[0]["handle"], "hero");
        assert_eq!(replicator_blocks[1]["handle"], "callout");

        let body_field = fields
            .iter()
            .find(|f| f["handle"] == "body")
            .expect("aesop field");
        let aesop_sets = body_field["blocks"]
            .as_array()
            .expect("resolved aesop sets");
        assert_eq!(aesop_sets.len(), 1);
        assert_eq!(aesop_sets[0]["handle"], "callout");

        // Relation inside a Replicator block must be hydrated automatically!
        assert_eq!(
            editor_json["hydratedRelations"]["entries"][ARTICLE_ID]["title"],
            "Why Flat Files Win"
        );

        // Saving invalid nested block values returns dot-notation error paths (`data.blocks.0.heading`).
        let invalid_resp = app
            .put(format!("/cp/collections/pages/entries/{PAGE_HOME_ID}"))
            .header("Accept", "application/json")
            .json(json!({
                "slug": "home",
                "status": "published",
                "data": {
                    "title": "Home",
                    "blocks": [
                        {
                            "id": "01JBLK00000000000000000001",
                            "type": "hero",
                            "enabled": true,
                            "heading": ""
                        }
                    ],
                    "body": [
                        {
                            "kind": "set",
                            "id": "01JSET00000000000000000001",
                            "type": "callout",
                            "enabled": true,
                            "values": {
                                "tone": "info",
                                "title": ""
                            }
                        }
                    ]
                }
            }))
            .acting_as(&admin)
            .await;
        invalid_resp.assert_status(422);
        let err_json: Value = invalid_resp.json();
        let errors_obj = err_json["errors"].as_object().expect("errors object");
        assert!(
            errors_obj.contains_key("data.blocks.0.heading"),
            "expected nested replicator error key, got: {errors_obj:?}"
        );
        assert!(
            errors_obj.contains_key("data.body.0.values.title"),
            "expected nested aesop set error key, got: {errors_obj:?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn navigation_without_ids_round_trips_without_synthesizing_id_lines() -> laravel::Result<()> {
    let workspace = build_tree_workspace();
    let nav_path = workspace
        .path()
        .join("content/trees/navigations/default/main.yaml");
    let original_yaml = format!(
        r#"title: Main Navigation
max_depth: 3
tree:
  - title: Home
    entry_id: {PAGE_HOME_ID}
  - title: About
    entry_id: {PAGE_ABOUT_ID}
  - title: GitHub
    url: https://github.com/reachweb/stoke
"#
    );
    fs::write(&nav_path, &original_yaml).expect("write id-less main.yaml");

    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo-nav-noids@fieldnotes.dev",
            password: "NavNoIdsAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        // 1. GET returns `id: null` for items without explicit YAML IDs (no synthetic `nav_0`).
        let get_resp = app
            .get("/cp/navigations/main")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        get_resp.assert_ok();
        let nav_json: Value = get_resp.json();
        assert_eq!(nav_json["tree"][0]["id"], Value::Null);
        assert_eq!(nav_json["tree"][1]["id"], Value::Null);
        assert_eq!(nav_json["tree"][2]["id"], Value::Null);
        let etag = nav_json["navigation"]["etag"].as_str().unwrap().to_owned();

        // 2. Round-tripping unchanged items with `id: null` produces a zero-byte YAML diff.
        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Main Navigation",
                "maxDepth": 3,
                "site": "default",
                "expectedEtag": etag,
                "tree": [
                    { "id": null, "title": "Home", "entryId": PAGE_HOME_ID, "visible": true, "children": [] },
                    { "id": null, "title": "About", "entryId": PAGE_ABOUT_ID, "visible": true, "children": [] },
                    { "id": null, "title": "GitHub", "url": "https://github.com/reachweb/stoke", "visible": true, "children": [] }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let round_tripped = fs::read_to_string(&nav_path).expect("read round-tripped yaml");
        assert_eq!(
            round_tripped, original_yaml,
            "unchanged ID-less navigation must round-trip with zero diff and no synthetic id lines"
        );

        // 3. Reordering and adding a new item with `id: null` omits `id:` everywhere in YAML.
        app.put("/cp/navigations/main")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Main Navigation",
                "maxDepth": 3,
                "site": "default",
                "tree": [
                    { "id": null, "title": "Home", "entryId": PAGE_HOME_ID, "visible": true, "children": [] },
                    { "id": null, "title": "GitHub", "url": "https://github.com/reachweb/stoke", "visible": true, "children": [] },
                    { "id": null, "title": "About", "entryId": PAGE_ABOUT_ID, "visible": true, "children": [] },
                    { "id": null, "title": "Pricing", "url": "/pricing", "visible": true, "children": [] }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let saved_yaml = fs::read_to_string(&nav_path).expect("read saved yaml");
        assert!(
            !saved_yaml.contains("\n  - id:") && !saved_yaml.contains("\n    id:"),
            "saving ID-less navigation items must not add `id:` lines to YAML:\n{saved_yaml}"
        );
        assert!(saved_yaml.contains("title: Pricing"));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn saves_the_loader_could_not_read_back_return_422_and_change_nothing() -> laravel::Result<()> {
    let workspace = build_tree_workspace();
    let root = workspace.path();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "ReadbackAdminPass2026!",
            is_super_admin: true,
        })
        .await?;
        let state = laravel::resolve::<AppState>().await?;
        let entry_file = root.join(&state.content_store.load().entries_by_id[PAGE_ABOUT_ID].source_path);
        let nav_file = root.join("content/trees/navigations/default/main.yaml");
        let before = [fs::read(&entry_file).unwrap(), fs::read(&nav_file).unwrap()];

        let entry_url = format!("/cp/collections/pages/entries/{PAGE_ABOUT_ID}");
        let editor: Value = app
            .get(&entry_url)
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        // Lists nested 20 levels deep in a rich-text field.
        let paragraph = json!({ "type": "paragraph" });
        let list = (0..20).fold(paragraph, |inner, _| {
            json!({ "type": "bulletList", "content": [{ "type": "listItem", "content": [inner] }] })
        });
        let mut data = editor["entry"]["data"].clone();
        data["body"] = json!([{ "kind": "prose", "node": list }]);
        let entry = json!({
            "slug": editor["entry"]["slug"],
            "status": editor["entry"]["status"],
            "publishedAt": editor["entry"]["publishedAt"],
            "data": data,
        });
        let navigation = json!({
            "title": "Main",
            "tree": [{ "title": "Home", "url": "/", "data": { "note": "a".repeat(1024 * 1024 + 1) } }],
        });
        for (url, body, field, reason) in [
            (entry_url.as_str(), entry, "data.body", "nested too deeply"),
            ("/cp/navigations/main", navigation, "tree", "larger than the 1 MB"),
        ] {
            let response = app
                .put(url)
                .header("Accept", "application/json")
                .json(body)
                .acting_as(&admin)
                .await;
            response.assert_status(422);
            let reply: Value = response.json();
            let message = reply["errors"][field][0].as_str().unwrap_or_else(|| panic!("{reply}"));
            assert!(message.contains(reason), "{message}");
        }

        assert!([fs::read(&entry_file).unwrap(), fs::read(&nav_file).unwrap()] == before);
        state.content_store.reload_full().await.expect("the project still loads");
        Ok(())
    })
    .await
}
