//! Control Panel Global Search Endpoint (`GET /cp/api/search?q=...`) Integration Tests (`T4.4`).
//!
//! Verifies authentication isolation, SQLite FTS5 BM25 + prefix matching (including drafts),
//! grouped results (Entries, Collections, Blueprints, Assets, Actions), RBAC blueprint filtering,
//! FTS5 special-character safety, and `<15ms` warm response latency.

use std::fs;
use std::time::Instant;

use app::models::{Role, User};
use laravel::Application;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::Value;
use tempfile::TempDir;

fn build_search_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets/.meta")).unwrap();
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
        r#"
title: Articles
route: /blog/{year}/{slug}
dated: true
default_blueprint: article
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/2026-12-12.image-focal-points.md"),
        r#"---
id: 01JFA000000000000000000001
blueprint: article
title: A practical guide to image focal points
slug: image-focal-points
status: published
published_at: 2026-12-12T10:00:00Z
updated_at: 2026-12-12T16:21:00Z
summary: Cropping responsive photographs around the subject without losing framing.
---
Responsive images look sharpest when every preset respects the photographer's focal point.
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/2026-12-18.draft-focal-workflow.md"),
        r#"---
id: 01JFA000000000000000000002
blueprint: article
title: Focal point notes for winter release
slug: draft-focal-workflow
status: draft
updated_at: 2026-12-18T09:15:00Z
summary: Internal draft exploring focal coordinates.
---
Draft content should be searchable by authenticated Control Panel editors.
"#,
    )
    .unwrap();

    // Create a sample image file + `.meta` sidecar for asset search matching.
    fs::write(
        root.join("storage/app/public/assets/hero-focal-demo.jpg"),
        b"\xFF\xD8\xFF\xE0fakejpegbytes",
    )
    .unwrap();
    fs::write(
        root.join("storage/app/public/assets/.meta/hero-focal-demo.jpg.yaml"),
        r#"
alt: Hero photograph demonstrating focal point selection
focal_point: [0.5, 0.5]
width: 2400
height: 1350
mime: image/jpeg
bytes: 421888
"#,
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

#[laravel::test]
async fn cp_search_requires_auth_returns_grouped_fts5_results_and_runs_under_15ms()
-> laravel::Result<()> {
    let workspace = build_search_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "SearchTestAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let author = create!(User {
            name: "Sofia Marchetti",
            email: "sofia@fieldnotes.dev",
            password: "SearchTestAuthorPass2026!",
            is_super_admin: false,
        })
        .await?;
        let author_role = create!(Role {
            handle: "author",
            title: "Author",
            permissions: json!(["entries.view"]),
        })
        .await?;
        let uid = author.id;
        let rid = author_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
            .insert()
            .await?;

        // 1. Unauthenticated JSON call must fail closed with 401 Unauthorized.
        let unauth_json = app
            .get("/cp/api/search?q=focal")
            .header("Accept", "application/json")
            .await;
        unauth_json.assert_status(401);

        // Unauthenticated browser visit redirects to /cp/login.
        let unauth_browser = app.get("/cp/api/search?q=focal").await;
        unauth_browser.assert_redirect();

        // 2. Authenticated prefix search (`q=foc`) returns both published & draft entries, assets, and actions.
        let resp = app
            .get("/cp/api/search?q=foc")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        resp.assert_ok();
        assert_eq!(resp.header("cache-control"), Some("private, no-store"));
        assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));

        let body: Value = resp.json();
        assert_eq!(body["query"], "foc");

        let entries = body["entries"].as_array().expect("entries array");
        assert_eq!(entries.len(), 2, "expected published + draft focal entries: {body}");
        assert!(
            entries
                .iter()
                .any(|e| e["title"] == "A practical guide to image focal points" && e["status"] == "published"),
            "missing published focal entry: {body}"
        );
        assert!(
            entries
                .iter()
                .any(|e| e["title"] == "Focal point notes for winter release" && e["status"] == "draft"),
            "missing draft focal entry: {body}"
        );

        let assets = body["assets"].as_array().expect("assets array");
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["filename"], "hero-focal-demo.jpg");
        assert_eq!(assets[0]["dimensions"], "2400×1350");
        assert_eq!(assets[0]["sizeLabel"], "412 KB");
        assert_eq!(assets[0]["thumbUrl"], "/img/thumb/hero-focal-demo.jpg");

        let actions = body["actions"].as_array().expect("actions array");
        assert!(
            actions.iter().any(|a| a["title"] == "Edit focal point…"),
            "expected contextual Edit focal point action: {body}"
        );

        // 3. Collection + Blueprint search respects RBAC permissions.
        let admin_art = app
            .get("/cp/api/search?q=article")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        admin_art.assert_ok();
        let admin_art_json: Value = admin_art.json();
        assert_eq!(admin_art_json["collections"].as_array().unwrap().len(), 1);
        assert_eq!(admin_art_json["blueprints"].as_array().unwrap().len(), 1);

        let author_art = app
            .get("/cp/api/search?q=article")
            .header("Accept", "application/json")
            .acting_as(&author)
            .await;
        author_art.assert_ok();
        let author_art_json: Value = author_art.json();
        assert_eq!(
            author_art_json["blueprints"].as_array().unwrap().len(),
            0,
            "author without blueprints permission must not receive blueprint search hits"
        );

        // Collection-scoped user (`entries.view:pages`) must NEVER see `articles` drafts or collections.
        let pages_only = create!(User {
            name: "Pages Editor",
            email: "pages@fieldnotes.dev",
            password: "SearchTestPagesPass2026!",
            is_super_admin: false,
        })
        .await?;
        let pages_role = create!(Role {
            handle: "pages-editor",
            title: "Pages Editor",
            permissions: json!(["entries.view:pages"]),
        })
        .await?;
        let pid = pages_only.id;
        let prid = pages_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({pid}, {prid})")
            .insert()
            .await?;

        let scoped_resp = app
            .get("/cp/api/search?q=foc")
            .header("Accept", "application/json")
            .acting_as(&pages_only)
            .await;
        scoped_resp.assert_ok();
        let scoped_json: Value = scoped_resp.json();
        assert_eq!(
            scoped_json["entries"].as_array().unwrap().len(),
            0,
            "pages-only role must not see articles drafts/entries in /cp/api/search: {scoped_json}"
        );

        let scoped_col = app
            .get("/cp/api/search?q=article")
            .header("Accept", "application/json")
            .acting_as(&pages_only)
            .await;
        scoped_col.assert_ok();
        let scoped_col_json: Value = scoped_col.json();
        assert_eq!(
            scoped_col_json["collections"].as_array().unwrap().len(),
            0,
            "pages-only role must not see articles collection in /cp/api/search: {scoped_col_json}"
        );

        // 4. Malicious / FTS5-operator query never crashes or causes SQL errors.
        let fts_injection = app
            .get("/cp/api/search?q=%22OR%20NEAR(focal)%20--%20%3B%20DROP%20TABLE%20users")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        fts_injection.assert_ok();

        // 5. Warm FTS5 search latency check (< 15ms server execution time).
        let wall_start = Instant::now();
        let warm = app
            .get("/cp/api/search?q=focal")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        let wall_ms = wall_start.elapsed().as_secs_f64() * 1000.0;
        warm.assert_ok();
        let warm_body: Value = warm.json();
        let server_ms = warm_body["tookMs"].as_f64().unwrap_or(999.0);
        assert!(
            server_ms < 15.0,
            "expected warm /cp/api/search server execution < 15ms, got {server_ms:.2}ms (wall {wall_ms:.2}ms)"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_search_pushes_multi_collection_rbac_into_fts5_and_honors_live_site_reloads()
-> laravel::Result<()> {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    for col in ["articles", "pages", "notes"] {
        fs::create_dir_all(root.join(format!("blueprints/collections/{col}"))).unwrap();
        fs::create_dir_all(root.join(format!("content/collections/{col}"))).unwrap();
        fs::write(
            root.join(format!("blueprints/collections/{col}/default.yaml")),
            "handle: default\ntitle: Default\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
        )
        .unwrap();
        fs::write(
            root.join(format!("content/collections/{col}/collection.yaml")),
            format!("title: {col}\nroute: /{col}/{{slug}}\ndefault_blueprint: default\n"),
        )
        .unwrap();
    }
    fs::create_dir_all(root.join("config")).unwrap();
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
    name: Default
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
"##,
    )
    .unwrap();

    // Seed 80 high-scoring forbidden `articles` entries (> MAX_ENTRY_HITS * 8 = 64!) so any
    // post-LIMIT collection filter would starve authorized `pages` + `notes` hits completely.
    for i in 0..80 {
        fs::write(
            root.join(format!("content/collections/articles/focal-{i:03}.md")),
            format!(
                "---\nid: 01JFAART000000000000000{i:03}\nblueprint: default\ntitle: Focal Focal Focal Article {i}\nslug: focal-{i:03}\nstatus: published\n---\nFocal article body {i}.\n"
            ),
        )
        .unwrap();
    }

    fs::write(
        root.join("content/collections/pages/studio-page.md"),
        "---\nid: 01JFAPAG000000000000000001\nblueprint: default\ntitle: Studio Overview\nslug: studio-page\nstatus: published\n---\nBody mentions focal once.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/collections/notes/field-note.md"),
        "---\nid: 01JFANOT000000000000000001\nblueprint: default\ntitle: Field Memo\nslug: field-note\nstatus: published\n---\nBody mentions focal once.\n",
    )
    .unwrap();

    let app = app_for_workspace(root);

    app.scope(async || {
        let scoped_user = create!(User {
            name: "Multi Collection Editor",
            email: "multi@fieldnotes.dev",
            password: "MultiColPassword2026!",
            is_super_admin: false,
        })
        .await?;
        let multi_role = create!(Role {
            handle: "pages-and-notes",
            title: "Pages and Notes",
            permissions: json!(["entries.view:pages", "entries.view:notes"]),
        })
        .await?;
        let uid = scoped_user.id;
        let rid = multi_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
            .insert()
            .await?;

        let resp = app
            .get("/cp/api/search?q=focal")
            .header("Accept", "application/json")
            .acting_as(&scoped_user)
            .await;
        resp.assert_ok();
        let body: Value = resp.json();
        let ids: Vec<&str> = body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            ids.len(),
            2,
            "SQLite FTS5 multi-collection pushdown must prevent starvation by 80 higher-ranked forbidden articles: {body}"
        );
        assert!(ids.contains(&"01JFAPAG000000000000000001"));
        assert!(ids.contains(&"01JFANOT000000000000000001"));

        // Live-add a second site (`fr`) via `ContentStore::update_config` without restarting so
        // `state.config.sites` remains frozen at `["default"]` while `graph.config.sites` gains `"fr"`.
        let admin = create!(User {
            name: "Live Site Admin",
            email: "admin-live-site@fieldnotes.dev",
            password: "LiveSiteAdminPass2026!",
            is_super_admin: true,
        })
        .await?;
        let state = laravel::resolve::<app::state::AppState>().await?;
        state
            .content_store
            .update_config(|cfg| {
                cfg.sites.push(stoke_core::config::SiteConfig {
                    handle: "fr".to_owned(),
                    name: "Français".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr".to_owned(),
                    url: "https://fieldnotes.dev/fr".to_owned(),
                    default: false,
                    fallback_site: Some("default".to_owned()),
                });
                Ok(())
            })
            .await
            .expect("live add fr site");

        let mut fr_data = indexmap::IndexMap::new();
        fr_data.insert(
            "title".to_owned(),
            stoke_core::schema::FieldValue::String("Bonjour Lumiere".to_owned()),
        );
        let mut fr_input = stoke_core::store::UpsertEntryInput::new("pages", "bonjour-lumiere");
        fr_input.id = Some("01JFAPAGFR0000000000000001".to_owned());
        fr_input.site = Some("fr".to_owned());
        fr_input.status = stoke_core::schema::EntryStatus::Published;
        fr_input.data = fr_data;
        state
            .content_store
            .upsert_entry(fr_input)
            .await
            .expect("upsert fr entry");

        // Ensure FTS5 index is synchronized immediately before querying.
        let fts = state.search_index().await.expect("fts index");
        use stoke_core::search::SearchIndex as _;
        fts.rebuild_all(&state.content_store.load())
            .await
            .expect("rebuild fts");

        let login_resp = app
            .post("/cp/login")
            .form([
                ("email", admin.email.as_str()),
                ("password", "LiveSiteAdminPass2026!"),
            ])
            .await;
        login_resp.assert_redirect();

        let switched = app
            .post("/cp/sites/switch")
            .with_cookies_from(&login_resp)
            .header("Accept", "application/json")
            .json(json!({ "site": "fr" }))
            .await;
        switched.assert_ok();

        let fr_resp = app
            .get("/cp/api/search?q=Lumiere")
            .with_cookies_from(&switched)
            .header("Accept", "application/json")
            .await;
        fr_resp.assert_ok();
        let fr_body: Value = fr_resp.json();
        let fr_ids: Vec<&str> = fr_body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect();
        assert_eq!(
            fr_ids,
            vec!["01JFAPAGFR0000000000000001"],
            "CP search must validate active session site against live graph.config.sites: {fr_body}"
        );

        Ok(())
    })
    .await
}
