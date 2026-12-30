//! Control Panel Blueprint Visual Builder, Globals Editor & Brand Settings
//! Integration Tests (`T4.11`).

use std::fs;

use app::models::{Role, User};
use laravel::Application;
use laravel::db;
use laravel::inertia::AssertablePage;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

const ARTICLE_ID: &str = "01JBP000000000000000000001";

fn build_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/globals")).unwrap();
    fs::create_dir_all(root.join("fieldsets")).unwrap();
    fs::create_dir_all(root.join("blocks")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/globals")).unwrap();
    fs::create_dir_all(root.join("content/trees/navigations")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Studio
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
storage:
  default_disk: public
  asset_root: storage/app/public/assets
  image_cache_dir: storage/cache/images
  html_cache_dir: storage/cache/html
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      url: /assets
      visibility: public
media:
  max_width: 4096
  max_height: 4096
  max_upload_bytes: 5242880
  allowed_mime_types:
    - image/png
    - image/jpeg
    - image/webp
  presets:
    thumb:
      width: 320
      height: 320
      fit: cover
      quality: 80
      format: webp
"##,
    )
    .unwrap();

    fs::write(
        root.join("fieldsets/seo.yaml"),
        r#"
handle: seo
title: SEO Metadata
description: Shared search engine fields
fields:
  - handle: meta_title
    display: Meta Title
    type: text
    localizable: true
    width: 100
  - handle: meta_description
    display: Meta Description
    type: textarea
    localizable: true
    width: 100
"#,
    )
    .unwrap();

    fs::write(
        root.join("blocks/callout.yaml"),
        r#"
handle: callout
namespace: blocks
title: Callout
description: Highlighted note card
icon: alert-circle
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
        width: 100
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
        width: 100
      - handle: body
        display: Body
        type: aesop
        width: 100
        config:
          sets:
            - callout
"#,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/globals/site.yaml"),
        r#"
handle: site
namespace: globals
title: Site Settings
sections:
  identity:
    display: Brand & Identity
    placement: main
    fields:
      - handle: site_name
        display: Site Name
        type: text
        required: true
        width: 50
      - handle: tagline
        display: Tagline
        type: text
        width: 50
"#,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/globals/footer.yaml"),
        r#"
handle: footer
namespace: globals
title: Footer
sections:
  main:
    display: Footer
    placement: main
    fields:
      - handle: copyright
        display: Copyright
        type: text
        width: 100
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        r#"
title: Articles
route: /articles/{slug}
default_blueprint: collections/articles/article
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/first-dispatch.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
slug: first-dispatch
status: published
updated_at: 2026-12-18T10:00:00Z
title: First Dispatch
---
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/globals/site.yaml"),
        r#"blueprint: globals/site
updated_at: 2026-12-18T10:00:00Z
site_name: Fieldnotes Journal
tagline: Slow essays on craft & technology
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/globals/footer.yaml"),
        r#"blueprint: globals/footer
updated_at: 2026-12-18T10:00:00Z
copyright: "© 2026 Fieldnotes"
"#,
    )
    .unwrap();

    fs::write(
        root.join("templates/layout.html"),
        "<!doctype html><html><body>{% block content %}{% endblock %}</body></html>",
    )
    .unwrap();

    dir
}

fn app_for_workspace(dir: &TempDir) -> Application {
    app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .refresh_database()
        .create()
}

async fn create_admin() -> laravel::Result<User> {
    create!(User {
        name: "Theo Brennan",
        email: "theo@fieldnotes.dev",
        password: "AdminPassword2026!",
        is_super_admin: true,
    })
    .await
}

async fn create_user_with_perms(
    name: &str,
    email: &str,
    role_handle: &str,
    perms: Value,
) -> laravel::Result<User> {
    let user = create!(User {
        name: name,
        email: email,
        password: "EditorPassword2026!",
        is_super_admin: false,
    })
    .await?;
    let role = create!(Role {
        handle: role_handle,
        title: role_handle,
        permissions: perms,
    })
    .await?;
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(user)
}

#[tokio::test]
async fn blueprint_builder_round_trips_yaml_reloads_store_and_enforces_reserved_block_handles()
-> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;

        // 1. GET /cp/blueprints renders Inertia `Blueprints/Index` + lists blueprints, fieldsets, blocks
        let idx_html = app.get("/cp/blueprints").acting_as(&admin).await;
        idx_html.assert_ok();
        let page = AssertablePage::from_body(&idx_html.text());
        assert_eq!(page.page().component, "Blueprints/Index");

        let idx_json = app
            .get("/cp/blueprints")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        idx_json.assert_ok();
        let idx_body: Value = idx_json.json();
        assert_eq!(idx_body["counts"]["blueprints"], 3);
        assert_eq!(idx_body["counts"]["fieldsets"], 1);
        assert_eq!(idx_body["counts"]["blocks"], 1);

        // 2. GET /cp/blueprints/collections/articles/article renders `Blueprints/Edit`
        let edit_html = app
            .get("/cp/blueprints/collections/articles/article")
            .acting_as(&admin)
            .await;
        edit_html.assert_ok();
        let edit_page = AssertablePage::from_body(&edit_html.text());
        assert_eq!(edit_page.page().component, "Blueprints/Edit");

        let edit_json = app
            .get("/cp/blueprints/collections/articles/article")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        edit_json.assert_ok();
        let edit_body: Value = edit_json.json();
        let etag = edit_body["schema"]["etag"].as_str().expect("etag").to_owned();
        assert_eq!(edit_body["fieldTypes"].as_array().unwrap().len(), 20);

        // 3. POST /cp/blueprints/preview validates & compiles YAML + JSON Schema without writing disk
        let preview_resp = app
            .post("/cp/blueprints/preview")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "blueprint",
                "handle": "article",
                "namespace": "collections/articles",
                "title": "Article",
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "title",
                                "display": "Title",
                                "type": "text",
                                "required": true,
                                "width": 100
                            },
                            {
                                "handle": "reading_minutes",
                                "display": "Reading Time",
                                "type": "number",
                                "width": 50
                            }
                        ]
                    },
                    {
                        "key": "seo",
                        "display": "SEO",
                        "placement": "sidebar",
                        "fields": [
                            { "import": "seo" }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await;
        preview_resp.assert_ok();
        let preview_body: Value = preview_resp.json();
        assert_eq!(preview_body["valid"], true);
        assert!(
            preview_body["yaml"]
                .as_str()
                .unwrap_or_default()
                .contains("reading_minutes")
        );
        assert!(
            preview_body["jsonSchema"]["properties"]["reading_minutes"].is_object(),
            "compiled Draft 2020-12 JSON Schema must include new field"
        );
        assert!(
            preview_body["jsonSchema"]["properties"]["meta_title"].is_object(),
            "compiled JSON Schema must expand imported `seo` fieldset"
        );

        // 4. PUT /cp/blueprints/collections/articles/article writes deterministic YAML & immediately reloads store
        let save_resp = app
            .put("/cp/blueprints/collections/articles/article")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "blueprint",
                "handle": "article",
                "namespace": "collections/articles",
                "title": "Feature Article",
                "expectedEtag": etag,
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "title",
                                "display": "Title",
                                "type": "text",
                                "required": true,
                                "width": 100
                            },
                            {
                                "handle": "reading_minutes",
                                "display": "Reading Time",
                                "type": "number",
                                "width": 50
                            },
                            {
                                "handle": "body",
                                "display": "Body",
                                "type": "aesop",
                                "width": 100,
                                "config": { "sets": ["callout"] }
                            }
                        ]
                    },
                    {
                        "key": "seo",
                        "display": "SEO",
                        "placement": "sidebar",
                        "fields": [
                            { "import": "seo" }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await;
        save_resp.assert_ok();
        let save_body: Value = save_resp.json();
        assert_eq!(save_body["ok"], true);
        assert!(
            save_body["yaml"]
                .as_str()
                .unwrap_or_default()
                .contains("title: Feature Article")
        );

        // Verify disk YAML and live Entry Editor exposure immediately (zero restart)
        let yaml_on_disk = fs::read_to_string(
            dir.path().join("blueprints/collections/articles/article.yaml"),
        )
        .expect("blueprint saved");
        assert!(yaml_on_disk.contains("handle: reading_minutes"));
        assert!(yaml_on_disk.contains("import: seo"));

        let create_entry = app
            .get("/cp/collections/articles/create")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        create_entry.assert_ok();
        let create_body: Value = create_entry.json();
        assert_eq!(create_body["blueprint"]["title"], "Feature Article");
        assert!(
            create_body["jsonSchema"]["properties"]["reading_minutes"].is_object(),
            "Entry Editor must immediately expose newly added Blueprint field"
        );
        assert!(
            create_body["jsonSchema"]["properties"]["meta_title"].is_object(),
            "Entry Editor must immediately expose newly imported Fieldset fields"
        );

        // 5. Reserved block field handle (`type` / `id` / `enabled`) rejected on Global Block update
        let bad_block = app
            .put("/cp/blueprints/blocks/callout")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "block",
                "handle": "callout",
                "namespace": "blocks",
                "title": "Callout",
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "type",
                                "display": "Type",
                                "type": "text",
                                "width": 100
                            }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await;
        bad_block.assert_status(422);

        // 6. Body handle/namespace mismatch & path traversal rejected fail-closed
        app.put("/cp/blueprints/collections/articles/article")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "blueprint",
                "handle": "other_file",
                "namespace": "collections/articles",
                "title": "Spoof",
                "sections": []
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        app.put("/cp/blueprints/../../config/stoke")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Escape",
                "sections": []
            }))
            .acting_as(&admin)
            .await
            .assert_status(400);

        Ok(())
    })
    .await
}

#[tokio::test]
async fn globals_editor_and_settings_validate_save_reload_and_enforce_rbac() -> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let site_viewer = create_user_with_perms(
            "Site Viewer",
            "viewer@fieldnotes.dev",
            "global-viewer",
            json!(["globals.view:site"]),
        )
        .await?;

        // 1. Globals index redirects to first global; Edit renders `Globals/Edit`
        let g_idx = app.get("/cp/globals").acting_as(&admin).await;
        g_idx.assert_redirect();

        let g_page = app.get("/cp/globals/site").acting_as(&admin).await;
        g_page.assert_ok();
        let page = AssertablePage::from_body(&g_page.text());
        assert_eq!(page.page().component, "Globals/Edit");

        // 2. PUT /cp/globals/site enforces required Blueprint fields with dot-path 422 errors
        let invalid_global = app
            .put("/cp/globals/site")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "data": {
                    "site_name": "",
                    "tagline": "Only tagline"
                }
            }))
            .acting_as(&admin)
            .await;
        invalid_global.assert_status(422);
        let invalid_body: Value = invalid_global.json();
        assert!(
            invalid_body["errors"].get("data.site_name").is_some(),
            "expected dot-notation validation error for data.site_name, got: {invalid_body}"
        );

        // 3. Valid PUT /cp/globals/site atomically writes YAML & reloads ContentStore
        let valid_global = app
            .put("/cp/globals/site")
            .header("Accept", "application/json")
            .json(json!({
                "site": "default",
                "data": {
                    "site_name": "Fieldnotes Studio Updated",
                    "tagline": "Crafted with Rust"
                }
            }))
            .acting_as(&admin)
            .await;
        valid_global.assert_ok();
        let global_yaml = fs::read_to_string(dir.path().join("content/globals/site.yaml"))
            .expect("global saved");
        assert!(global_yaml.contains("site_name: Fieldnotes Studio Updated"));

        let g_after = app
            .get("/cp/globals/site")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        g_after.assert_ok();
        let g_after_body: Value = g_after.json();
        assert_eq!(
            g_after_body["global"]["data"]["site_name"],
            "Fieldnotes Studio Updated"
        );

        // 4. Settings page, brand update + live reload, Validate Project, and FTS5 Reindex
        let s_page = app.get("/cp/settings").acting_as(&admin).await;
        s_page.assert_ok();
        let s_inertia = AssertablePage::from_body(&s_page.text());
        assert_eq!(s_inertia.page().component, "Settings/Index");

        // Invalid accent hex rejected with 422
        app.put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "brandName": "Studio",
                "accentHex": "not-a-hex"
            }))
            .acting_as(&admin)
            .await
            .assert_status(422);

        // Valid brand update writes config/stoke.yaml, keeps cp_prefix immutable, and reloads live
        let s_put = app
            .put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "brandName": "Atelier Fieldnotes",
                "accentHex": "#1D4ED8"
            }))
            .acting_as(&admin)
            .await;
        s_put.assert_ok();
        let s_put_body: Value = s_put.json();
        assert_eq!(s_put_body["brand"]["name"], "Atelier Fieldnotes");
        assert_eq!(s_put_body["brand"]["accentHex"], "#1D4ED8");
        assert_eq!(s_put_body["brand"]["cpPrefix"], "/cp");

        let cfg_on_disk =
            fs::read_to_string(dir.path().join("config/stoke.yaml")).expect("config written");
        assert!(cfg_on_disk.contains("Atelier Fieldnotes"));
        assert!(cfg_on_disk.contains("#1D4ED8"));

        // Immediate reload verification
        let s_after = app
            .get("/cp/settings")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        s_after.assert_ok();
        let s_after_body: Value = s_after.json();
        assert_eq!(s_after_body["brand"]["name"], "Atelier Fieldnotes");

        // On-demand ProjectValidator
        let val_resp = app
            .post("/cp/settings/validate")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        val_resp.assert_ok();
        let val_body: Value = val_resp.json();
        assert_eq!(val_body["ok"], true);
        assert_eq!(
            val_body["valid"], true,
            "unexpected validation diagnostics: {}",
            val_body["diagnostics"]
        );
        assert_eq!(val_body["errorCount"], 0);

        // On-demand SQLite FTS5 Reindex
        let reindex_resp = app
            .post("/cp/settings/reindex")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        reindex_resp.assert_ok();
        let reindex_body: Value = reindex_resp.json();
        assert_eq!(reindex_body["ok"], true);
        assert_eq!(reindex_body["indexedDocuments"], 1);

        // 5. Fail-closed RBAC checks on Blueprints, Globals, and Settings
        app.get("/cp/globals/site")
            .header("Accept", "application/json")
            .acting_as(&site_viewer)
            .await
            .assert_ok();
        app.put("/cp/globals/site")
            .header("Accept", "application/json")
            .json(json!({ "data": { "site_name": "Blocked" } }))
            .acting_as(&site_viewer)
            .await
            .assert_status(403);
        app.get("/cp/globals/footer")
            .header("Accept", "application/json")
            .acting_as(&site_viewer)
            .await
            .assert_status(403);
        app.get("/cp/blueprints")
            .header("Accept", "application/json")
            .acting_as(&site_viewer)
            .await
            .assert_status(403);
        app.put("/cp/blueprints/collections/articles/article")
            .header("Accept", "application/json")
            .json(json!({ "title": "Nope", "sections": [] }))
            .acting_as(&site_viewer)
            .await
            .assert_status(403);
        app.get("/cp/settings")
            .header("Accept", "application/json")
            .acting_as(&site_viewer)
            .await
            .assert_status(403);
        app.post("/cp/settings/validate")
            .header("Accept", "application/json")
            .acting_as(&site_viewer)
            .await
            .assert_status(403);
        app.post("/cp/settings/reindex")
            .header("Accept", "application/json")
            .acting_as(&site_viewer)
            .await
            .assert_status(403);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn settings_counts_only_active_mcp_tokens_and_eager_loads_user_roles() -> laravel::Result<()>
{
    use std::sync::{Arc, Mutex};

    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let editor_role = create!(Role {
            handle: "editor",
            title: "Managing Editor",
            permissions: json!(["entries.*"]),
        })
        .await?;

        // Seed 6 additional users with roles to confirm eager loading (zero N+1 queries).
        for i in 0..6 {
            let user = create!(User {
                name: format!("Editor {i}"),
                email: format!("editor{i}@fieldnotes.dev"),
                password: "password-secret-123",
            })
            .await?;
            let uid = user.id;
            let rid = editor_role.id;
            db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
                .insert()
                .await?;
        }

        // Seed 4 MCP tokens: 1 non-expiring active, 1 future-expiring active, 1 revoked, 1 expired.
        let now_utc = chrono::Utc::now();
        let future_ts = app::compat::workflow::chrono_to_jiff(now_utc + chrono::Duration::days(30))?;
        let past_ts = app::compat::workflow::chrono_to_jiff(now_utc - chrono::Duration::days(1))?;

        create!(app::models::McpToken {
            user_id: Some(admin.id),
            name: "Active Forever",
            token_hash: "hash-active-forever",
            token_prefix: "stk_act1",
            scopes: json!(["mcp:read"]),
        })
        .await?;
        create!(app::models::McpToken {
            user_id: Some(admin.id),
            name: "Active Future",
            token_hash: "hash-active-future",
            token_prefix: "stk_act2",
            scopes: json!(["mcp:read"]),
            expires_at: Some(future_ts),
        })
        .await?;
        create!(app::models::McpToken {
            user_id: Some(admin.id),
            name: "Revoked Token",
            token_hash: "hash-revoked",
            token_prefix: "stk_rev1",
            scopes: json!(["mcp:read"]),
            revoked_at: Some(past_ts),
        })
        .await?;
        create!(app::models::McpToken {
            user_id: Some(admin.id),
            name: "Expired Token",
            token_hash: "hash-expired",
            token_prefix: "stk_exp1",
            scopes: json!(["mcp:read"]),
            expires_at: Some(past_ts),
        })
        .await?;

        let executed_sql: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sql_log = Arc::clone(&executed_sql);
        db::listen(move |info| {
            sql_log.lock().unwrap().push(info.sql.clone());
        });

        let resp = app
            .get("/cp/settings")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        resp.assert_ok();
        let body: Value = resp.json();

        assert_eq!(
            body["mcp"]["activeTokenCount"], 2,
            "activeTokenCount must exclude revoked and expired tokens"
        );
        let users = body["users"].as_array().expect("users array");
        assert_eq!(users.len(), 7);
        let editors_with_role = users
            .iter()
            .filter(|u| {
                u["roles"]
                    .as_array()
                    .is_some_and(|r| r.iter().any(|t| t == "Managing Editor"))
            })
            .count();
        assert_eq!(editors_with_role, 6);

        let role_queries: Vec<String> = executed_sql
            .lock()
            .unwrap()
            .iter()
            .filter(|q| q.contains("user_roles"))
            .cloned()
            .collect();
        assert!(
            role_queries.len() <= 2,
            "User roles on /cp/settings must be eager-loaded (no N+1 per user): {role_queries:#?}"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn precognition_validates_blueprints_settings_tokens_and_folders_without_side_effects()
-> laravel::Result<()> {
    let dir = build_workspace();
    let root = dir.path().to_path_buf();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;

        // 1. POST /cp/blueprints Precognition validates handle & namespace without writing files.
        let bad_bp_create = app
            .post("/cp/blueprints")
            .precognitive()
            .header("Precognition-Validate-Only", "handle")
            .json(json!({
                "kind": "blueprint",
                "namespace": "collections/articles",
                "handle": "Bad-Handle",
                "title": ""
            }))
            .acting_as(&admin)
            .await;
        bad_bp_create.assert_unprocessable();
        let bad_bp_json: Value = bad_bp_create.json();
        assert!(bad_bp_json["errors"]["handle"].is_array());
        assert!(bad_bp_json["errors"]["title"].is_null());

        app.post("/cp/blueprints")
            .precognitive()
            .json(json!({
                "kind": "blueprint",
                "namespace": "collections/articles",
                "handle": "case_study",
                "title": "Case Study"
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert!(
            !root.join("blueprints/collections/articles/case_study.yaml").exists(),
            "Precognition blueprint create must not write YAML to disk"
        );

        // 2. PUT /cp/blueprints/blocks/callout Precognition enforces reserved block handles (`type`)
        //    and leaves blocks/callout.yaml untouched on disk.
        let before_callout = fs::read_to_string(root.join("blocks/callout.yaml")).unwrap();
        let bad_block = app
            .put("/cp/blueprints/blocks/callout")
            .precognitive()
            .json(json!({
                "kind": "block",
                "handle": "callout",
                "namespace": "blocks",
                "title": "Callout",
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "type",
                                "display": "Type",
                                "type": "text",
                                "width": 100
                            }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await;
        bad_block.assert_unprocessable();
        assert!(bad_block.json()["errors"]["fields.type"].is_array());

        app.put("/cp/blueprints/blocks/callout")
            .precognitive()
            .json(json!({
                "kind": "block",
                "handle": "callout",
                "namespace": "blocks",
                "title": "Updated Callout",
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "heading",
                                "display": "Heading",
                                "type": "text",
                                "required": true,
                                "width": 100
                            }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert_eq!(
            before_callout,
            fs::read_to_string(root.join("blocks/callout.yaml")).unwrap(),
            "Precognition blueprint update must not mutate disk"
        );

        // 3. PUT /cp/settings Precognition validates accentHex & sites independently without
        //    short-circuiting sibling fields or mutating config/stoke.yaml.
        let before_config = fs::read_to_string(root.join("config/stoke.yaml")).unwrap();
        let bad_accent = app
            .put("/cp/settings")
            .precognitive()
            .header("Precognition-Validate-Only", "accentHex")
            .json(json!({
                "brandName": "",
                "accentHex": "not-a-hex"
            }))
            .acting_as(&admin)
            .await;
        bad_accent.assert_unprocessable();
        let bad_accent_json: Value = bad_accent.json();
        assert!(bad_accent_json["errors"]["accentHex"].is_array());
        assert!(bad_accent_json["errors"]["brandName"].is_null());

        // Regression: invalid accentHex must NOT mask invalid sites under `Precognition-Validate-Only: sites`.
        let bad_sites_with_bad_accent = app
            .put("/cp/settings")
            .precognitive()
            .header("Precognition-Validate-Only", "sites")
            .json(json!({
                "accentHex": "not-a-hex",
                "sites": [
                    { "handle": "default", "name": "EN", "locale": "en", "urlPrefix": "/", "url": "http://127.0.0.1:8000", "isDefault": true },
                    { "handle": "default", "name": "Dup", "locale": "de", "urlPrefix": "/de", "url": "http://127.0.0.1:8000", "isDefault": false }
                ]
            }))
            .acting_as(&admin)
            .await;
        bad_sites_with_bad_accent.assert_unprocessable();
        let bad_sites_json: Value = bad_sites_with_bad_accent.json();
        assert!(bad_sites_json["errors"]["sites"].is_array());
        assert!(bad_sites_json["errors"]["accentHex"].is_null());

        // Regression: blank `Precognition-Validate-Only` validates all fields instead of silently passing.
        app.put("/cp/settings")
            .precognitive()
            .header("Precognition-Validate-Only", "   ")
            .json(json!({ "accentHex": "not-a-hex" }))
            .acting_as(&admin)
            .await
            .assert_unprocessable();

        app.put("/cp/settings")
            .precognitive()
            .header("Precognition-Validate-Only", "accentHex")
            .json(json!({
                "brandName": "",
                "accentHex": "#1D4ED8"
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert_eq!(
            before_config,
            fs::read_to_string(root.join("config/stoke.yaml")).unwrap(),
            "Precognition settings update must not mutate config/stoke.yaml"
        );

        // 4. POST /cp/settings/tokens Precognition validates scopes & name without minting any token row.
        let bad_scope = app
            .post("/cp/settings/tokens")
            .precognitive()
            .header("Precognition-Validate-Only", "scopes")
            .json(json!({
                "name": "",
                "scopes": ["mcp:root"]
            }))
            .acting_as(&admin)
            .await;
        bad_scope.assert_unprocessable();
        let bad_scope_json: Value = bad_scope.json();
        assert!(bad_scope_json["errors"]["scopes"].is_array());
        assert!(bad_scope_json["errors"]["name"].is_null());

        app.post("/cp/settings/tokens")
            .precognitive()
            .json(json!({
                "name": "precog-bot",
                "scopes": ["mcp:read"],
                "rateLimitRpm": 30
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert_eq!(
            app::models::McpToken::query().count().await?,
            0,
            "Precognition token check must never persist an MCP token"
        );

        // 5. POST /cp/assets/folders Precognition validates folder & parent names without creating directories.
        let bad_folder = app
            .post("/cp/assets/folders")
            .precognitive()
            .header("Precognition-Validate-Only", "name")
            .json(json!({ "name": ".hidden" }))
            .acting_as(&admin)
            .await;
        bad_folder.assert_unprocessable();
        assert!(bad_folder.json()["errors"]["name"].is_array());

        app.post("/cp/assets/folders")
            .precognitive()
            .json(json!({ "name": "editorial-2026" }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert!(
            !root.join("storage/app/public/assets/editorial-2026").exists(),
            "Precognition folder validation must not create directories on disk"
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn blueprint_precognition_and_preview_report_field_and_cross_schema_errors_without_false_positives()
-> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;

        // 1. Blank `title` + invalid section key/display MUST NOT abort AST validation early:
        //    `Precognition-Validate-Only: fields.*` MUST still return 422 on reserved block field
        //    handle `type` instead of falsely returning 204!
        let bad_meta_and_field_payload = json!({
            "kind": "block",
            "handle": "callout",
            "namespace": "blocks",
            "title": "",
            "sections": [
                {
                    "key": "Bad Key",
                    "display": "",
                    "placement": "main",
                    "fields": [
                        {
                            "handle": "type",
                            "display": "Type",
                            "type": "text",
                            "width": 100
                        }
                    ]
                }
            ]
        });

        let precog_fields = app
            .put("/cp/blueprints/blocks/callout")
            .precognitive()
            .header("Precognition-Validate-Only", "fields.*")
            .json(bad_meta_and_field_payload.clone())
            .acting_as(&admin)
            .await;
        precog_fields.assert_unprocessable();
        let precog_fields_json: Value = precog_fields.json();
        assert!(
            precog_fields_json["errors"]["fields.type"].is_array(),
            "fields.* Precognition must still surface field errors when title/section key are invalid: {precog_fields_json}"
        );
        assert!(precog_fields_json["errors"]["title"].is_null());

        let preview_bad = app
            .post("/cp/blueprints/preview")
            .header("Accept", "application/json")
            .json(bad_meta_and_field_payload)
            .acting_as(&admin)
            .await;
        preview_bad.assert_ok();
        let preview_bad_json: Value = preview_bad.json();
        assert_eq!(preview_bad_json["valid"], false);
        let preview_paths: Vec<&str> = preview_bad_json["errors"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|e| e["path"].as_str())
            .collect();
        assert!(preview_paths.contains(&"title"), "{preview_paths:?}");
        assert!(preview_paths.contains(&"sections.0.key"), "{preview_paths:?}");
        assert!(preview_paths.contains(&"sections.0.display"), "{preview_paths:?}");
        assert!(preview_paths.contains(&"fields.type"), "{preview_paths:?}");

        // 2. Cross-schema fieldset -> blueprint handle collision is caught by both preview and
        //    Precognition BEFORE PUT!
        //    First attach `import: seo` to `collections/articles/article` (which already declares `title`).
        app.put("/cp/blueprints/collections/articles/article")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "blueprint",
                "handle": "article",
                "namespace": "collections/articles",
                "title": "Article",
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "title",
                                "display": "Title",
                                "type": "text",
                                "required": true,
                                "width": 100
                            },
                            { "import": "seo" }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let colliding_fieldset_payload = json!({
            "kind": "fieldset",
            "handle": "seo",
            "namespace": "fieldsets",
            "title": "SEO Metadata",
            "sections": [
                {
                    "key": "fields",
                    "display": "Fields",
                    "placement": "main",
                    "fields": [
                        {
                            "handle": "title",
                            "display": "Colliding Title",
                            "type": "text",
                            "width": 100
                        }
                    ]
                }
            ]
        });

        let preview_collision = app
            .post("/cp/blueprints/preview")
            .header("Accept", "application/json")
            .json(colliding_fieldset_payload.clone())
            .acting_as(&admin)
            .await;
        preview_collision.assert_ok();
        let preview_collision_json: Value = preview_collision.json();
        assert_eq!(
            preview_collision_json["valid"], false,
            "fieldset->blueprint collision must fail preview: {preview_collision_json}"
        );
        assert!(
            preview_collision_json["errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["path"] == "fields.title")
        );

        let precog_collision = app
            .put("/cp/blueprints/fieldsets/seo")
            .precognitive()
            .json(colliding_fieldset_payload)
            .acting_as(&admin)
            .await;
        precog_collision.assert_unprocessable();
        assert!(precog_collision.json()["errors"]["fields.title"].is_array());

        // Fieldset `icon` is trimmed and written on create, and updated on save.
        app.post("/cp/blueprints")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "fieldset",
                "handle": "social",
                "title": "Social Cards",
                "icon": " share-2 "
            }))
            .acting_as(&admin)
            .await
            .assert_status(201);
        let social_file = dir.path().join("fieldsets/social.yaml");
        assert!(fs::read_to_string(&social_file).unwrap().contains("icon: share-2"));

        let saved = app
            .put("/cp/blueprints/fieldsets/social")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "fieldset",
                "handle": "social",
                "namespace": "fieldsets",
                "title": "Social",
                "icon": "globe",
                "sections": []
            }))
            .acting_as(&admin)
            .await;
        saved.assert_ok();
        let saved_json: Value = saved.json();
        assert!(saved_json["yaml"].as_str().unwrap().contains("icon: globe"), "{saved_json}");
        assert!(fs::read_to_string(&social_file).unwrap().contains("icon: globe"));

        // 3. Mutual block cycle (`wrapper` -> `callout` and candidate `callout` -> `wrapper`) is
        //    detected by both preview and Precognition BEFORE PUT!
        app.post("/cp/blueprints")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "block",
                "handle": "wrapper",
                "title": "Wrapper Block"
            }))
            .acting_as(&admin)
            .await
            .assert_status(201);

        app.put("/cp/blueprints/blocks/wrapper")
            .header("Accept", "application/json")
            .json(json!({
                "kind": "block",
                "handle": "wrapper",
                "namespace": "blocks",
                "title": "Wrapper Block",
                "sections": [
                    {
                        "key": "main",
                        "display": "Content",
                        "placement": "main",
                        "fields": [
                            {
                                "handle": "nested",
                                "display": "Nested",
                                "type": "replicator",
                                "width": 100,
                                "config": { "blocks": ["callout"] }
                            }
                        ]
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let cyclic_callout_payload = json!({
            "kind": "block",
            "handle": "callout",
            "namespace": "blocks",
            "title": "Callout",
            "sections": [
                {
                    "key": "main",
                    "display": "Content",
                    "placement": "main",
                    "fields": [
                        {
                            "handle": "children",
                            "display": "Children",
                            "type": "replicator",
                            "width": 100,
                            "config": { "blocks": ["wrapper"] }
                        }
                    ]
                }
            ]
        });

        let preview_cycle = app
            .post("/cp/blueprints/preview")
            .header("Accept", "application/json")
            .json(cyclic_callout_payload.clone())
            .acting_as(&admin)
            .await;
        preview_cycle.assert_ok();
        assert_eq!(
            preview_cycle.json()["valid"], false,
            "mutual block cycle must fail preview"
        );

        app.put("/cp/blueprints/blocks/callout")
            .precognitive()
            .json(cyclic_callout_payload)
            .acting_as(&admin)
            .await
            .assert_unprocessable();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_settings_preserves_placeholders_env_overrides_and_site_mutations()
-> laravel::Result<()> {
    let dir = build_workspace();
    let config_path = dir.path().join("config/stoke.yaml");
    fs::write(
        &config_path,
        r##"brand:
  name: "${BRAND_NAME:-Disk Studio}"
  accent_hex: "${BRAND_ACCENT:-#1B1B1F}"
  cp_prefix: /cp
sites:
  - handle: default
    name: "${PRIMARY_SITE_NAME:-Default}"
    locale: en
    url_prefix: /
    url: "${APP_URL:-http://127.0.0.1:8000}"
    default: true
  - handle: fr
    name: French
    locale: "${FR_LOCALE:-fr}"
    url_prefix: /fr
    url: "${FR_URL:-http://127.0.0.1:8000}"
    default: false
    fallback_site: default
"##,
    )
    .unwrap();

    // Part 1: With STOKE_BRAND_NAME & APP_URL active, sending the full resolved payload while
    // changing ONLY accentHex must preserve brand.name placeholder (not baking STOKE_BRAND_NAME)
    // and all site placeholders on disk.
    let app_with_brand_override = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://127.0.0.1:8462"),
            ("FR_URL", "http://127.0.0.1:8462"),
            ("BRAND_NAME", "Resolved Studio"),
            ("BRAND_ACCENT", "#1B1B1F"),
            ("PRIMARY_SITE_NAME", "Resolved Site"),
            ("FR_LOCALE", "fr"),
            ("STOKE_BRAND_NAME", "Env Override Studio"),
            ("STOKE_AI_MODEL_TIER", "smartest"),
        ])
        .refresh_database()
        .create();

    app_with_brand_override
        .scope(async || {
            let admin = create_admin().await?;

            // Client sends every resolved field (just like an older form or direct JSON API call),
            // changing ONLY accentHex.
            app_with_brand_override
                .put("/cp/settings")
                .header("Accept", "application/json")
                .json(json!({
                    "brandName": "Env Override Studio",
                    "accentHex": "#1D4ED8",
                    "sites": [
                        {
                            "handle": "default",
                            "name": "Resolved Site",
                            "locale": "en",
                            "urlPrefix": "/",
                            "url": "http://127.0.0.1:8462",
                            "isDefault": true,
                            "fallbackSite": null
                        },
                        {
                            "handle": "fr",
                            "name": "French",
                            "locale": "fr",
                            "urlPrefix": "/fr",
                            "url": "http://127.0.0.1:8462",
                            "isDefault": false,
                            "fallbackSite": "default"
                        }
                    ]
                }))
                .acting_as(&admin)
                .await
                .assert_ok();

            let raw = stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
            assert_eq!(raw.brand.accent_hex, "#1D4ED8");
            assert_eq!(
                raw.brand.name, "${BRAND_NAME:-Disk Studio}",
                "untouched STOKE_BRAND_NAME override must not overwrite brand.name placeholder on disk"
            );
            assert_eq!(
                raw.site("default").unwrap().url,
                "${APP_URL:-http://127.0.0.1:8000}",
                "untouched site url placeholder must stay intact on disk"
            );
            assert_eq!(
                raw.site("default").unwrap().name,
                "${PRIMARY_SITE_NAME:-Default}"
            );
            assert_eq!(
                raw.site("fr").unwrap().url,
                "${FR_URL:-http://127.0.0.1:8000}"
            );
            assert_eq!(raw.site("fr").unwrap().locale, "${FR_LOCALE:-fr}");

            // AI settings: sending modelTier matching active STOKE_AI_MODEL_TIER while only
            // toggling enabled must not bake the env override into config/stoke.yaml.
            app_with_brand_override
                .put("/cp/settings/ai")
                .header("Accept", "application/json")
                .json(json!({
                    "enabled": true,
                    "draftOnlyPolicy": true,
                    "modelTier": "smartest",
                    "embeddingsEnabled": false
                }))
                .acting_as(&admin)
                .await
                .assert_ok();

            let raw_after_ai =
                stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
            assert!(raw_after_ai.ai.enabled);
            assert_eq!(
                raw_after_ai.ai.model_tier,
                stoke_core::config::AiModelTier::Balanced,
                "untouched STOKE_AI_MODEL_TIER override must not be baked into config/stoke.yaml"
            );

            Ok::<(), laravel::Error>(())
        })
        .await?;

    // Part 2: Reset accent_hex to placeholder, set STOKE_BRAND_ACCENT_HEX override, and test:
    // - changing only brandName preserves accent_hex + sites placeholders
    // - adding a site preserves placeholders on existing sites
    // - reordering sites preserves placeholders on all moved sites
    // - renaming a site handle preserves its untouched url placeholder
    // - removing a site preserves placeholders on remaining sites
    // - explicitly changing a site's URL saves the new URL
    fs::write(
        &config_path,
        r##"brand:
  name: "${BRAND_NAME:-Disk Studio}"
  accent_hex: "${BRAND_ACCENT:-#1B1B1F}"
  cp_prefix: /cp
sites:
  - handle: default
    name: "${PRIMARY_SITE_NAME:-Default}"
    locale: en
    url_prefix: /
    url: "${APP_URL:-http://127.0.0.1:8000}"
    default: true
  - handle: fr
    name: French
    locale: "${FR_LOCALE:-fr}"
    url_prefix: /fr
    url: "${FR_URL:-http://127.0.0.1:8000}"
    default: false
    fallback_site: default
"##,
    )
    .unwrap();

    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "http://127.0.0.1:8462"),
            ("FR_URL", "http://127.0.0.1:8462"),
            ("BRAND_NAME", "Resolved Studio"),
            ("BRAND_ACCENT", "#1B1B1F"),
            ("PRIMARY_SITE_NAME", "Resolved Site"),
            ("FR_LOCALE", "fr"),
            ("STOKE_BRAND_ACCENT_HEX", "#0F766E"),
        ])
        .refresh_database()
        .create();

    app.scope(async || {
        let admin = create_admin().await?;

        // 1. Change ONLY brandName while sending full resolved payload (including overridden accentHex).
        app.put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "brandName": "New Brand Name",
                "accentHex": "#0F766E",
                "sites": [
                    {
                        "handle": "default",
                        "name": "Resolved Site",
                        "locale": "en",
                        "urlPrefix": "/",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": true,
                        "fallbackSite": null
                    },
                    {
                        "handle": "fr",
                        "name": "French",
                        "locale": "fr",
                        "urlPrefix": "/fr",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": false,
                        "fallbackSite": "default"
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let raw = stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert_eq!(raw.brand.name, "New Brand Name");
        assert_eq!(
            raw.brand.accent_hex, "${BRAND_ACCENT:-#1B1B1F}",
            "untouched STOKE_BRAND_ACCENT_HEX override must not overwrite accent_hex placeholder"
        );
        assert_eq!(
            raw.site("default").unwrap().url,
            "${APP_URL:-http://127.0.0.1:8000}"
        );

        // 2. Add a new site `de` while existing sites still carry resolved URLs.
        app.put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "sites": [
                    {
                        "handle": "default",
                        "name": "Resolved Site",
                        "locale": "en",
                        "urlPrefix": "/",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": true,
                        "fallbackSite": null
                    },
                    {
                        "handle": "fr",
                        "name": "French",
                        "locale": "fr",
                        "urlPrefix": "/fr",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": false,
                        "fallbackSite": "default"
                    },
                    {
                        "handle": "de",
                        "name": "German",
                        "locale": "de",
                        "urlPrefix": "/de",
                        "url": "https://de.example.com",
                        "isDefault": false,
                        "fallbackSite": "default"
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let raw = stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert_eq!(raw.sites.len(), 3);
        assert_eq!(
            raw.site("default").unwrap().url,
            "${APP_URL:-http://127.0.0.1:8000}"
        );
        assert_eq!(
            raw.site("fr").unwrap().url,
            "${FR_URL:-http://127.0.0.1:8000}"
        );
        assert_eq!(raw.site("de").unwrap().url, "https://de.example.com");

        // 3. Reorder sites `[fr, de, default]` — placeholders follow their site handles.
        app.put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "sites": [
                    {
                        "handle": "fr",
                        "name": "French",
                        "locale": "fr",
                        "urlPrefix": "/fr",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": false,
                        "fallbackSite": "default"
                    },
                    {
                        "handle": "de",
                        "name": "German",
                        "locale": "de",
                        "urlPrefix": "/de",
                        "url": "https://de.example.com",
                        "isDefault": false,
                        "fallbackSite": "default"
                    },
                    {
                        "handle": "default",
                        "name": "Resolved Site",
                        "locale": "en",
                        "urlPrefix": "/",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": true,
                        "fallbackSite": null
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let raw = stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
        let handles: Vec<&str> = raw.sites.iter().map(|s| s.handle.as_str()).collect();
        assert_eq!(handles, vec!["fr", "de", "default"]);
        assert_eq!(raw.sites[0].url, "${FR_URL:-http://127.0.0.1:8000}");
        assert_eq!(raw.sites[0].locale, "${FR_LOCALE:-fr}");
        assert_eq!(raw.sites[1].url, "https://de.example.com");
        assert_eq!(raw.sites[2].url, "${APP_URL:-http://127.0.0.1:8000}");
        assert_eq!(raw.sites[2].name, "${PRIMARY_SITE_NAME:-Default}");

        // 4. Rename `fr` -> `fr_ca` (via originalHandle) and remove `de` simultaneously.
        app.put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "sites": [
                    {
                        "handle": "default",
                        "originalHandle": "default",
                        "name": "Resolved Site",
                        "locale": "en",
                        "urlPrefix": "/",
                        "isDefault": true,
                        "fallbackSite": null
                    },
                    {
                        "handle": "fr_ca",
                        "originalHandle": "fr",
                        "name": "French (CA)",
                        "locale": "fr",
                        "urlPrefix": "/fr",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": false,
                        "fallbackSite": "default"
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let raw = stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert_eq!(raw.sites.len(), 2);
        assert_eq!(
            raw.site("default").unwrap().url,
            "${APP_URL:-http://127.0.0.1:8000}"
        );
        assert_eq!(raw.site("fr_ca").unwrap().name, "French (CA)");
        assert_eq!(
            raw.site("fr_ca").unwrap().url,
            "${FR_URL:-http://127.0.0.1:8000}"
        );
        assert_eq!(raw.site("fr_ca").unwrap().locale, "${FR_LOCALE:-fr}");

        // 5. Explicitly change default site URL -> new URL is saved, sibling placeholder preserved.
        app.put("/cp/settings")
            .header("Accept", "application/json")
            .json(json!({
                "sites": [
                    {
                        "handle": "default",
                        "name": "Resolved Site",
                        "locale": "en",
                        "urlPrefix": "/",
                        "url": "https://prod.example.com",
                        "isDefault": true,
                        "fallbackSite": null
                    },
                    {
                        "handle": "fr_ca",
                        "name": "French (CA)",
                        "locale": "fr",
                        "urlPrefix": "/fr",
                        "url": "http://127.0.0.1:8462",
                        "isDefault": false,
                        "fallbackSite": "default"
                    }
                ]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        let raw = stoke_core::config::StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert_eq!(raw.site("default").unwrap().url, "https://prod.example.com");
        assert_eq!(
            raw.site("fr_ca").unwrap().url,
            "${FR_URL:-http://127.0.0.1:8000}"
        );

        Ok(())
    })
    .await
}
