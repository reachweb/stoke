//! Control Panel Collection Index, Bulk Actions, Taxonomy Index, Entry Editor & Slideout JSON
//! Integration Tests (`T4.5`, `T4.6`, `T4.7`).

use std::fs;

use app::events::EntrySaved;
use app::models::{EditorialReview, Role, User};
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::inertia::AssertablePage;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Taxonomy settings, term editing, and bulk term deletes, on the same workspace.
#[path = "cp_taxonomies.rs"]
mod cp_taxonomies;

fn build_cp_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/authors")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/newsletters")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/authors")).unwrap();
    fs::create_dir_all(root.join("content/collections/newsletters")).unwrap();
    fs::create_dir_all(root.join("content/taxonomies/tags")).unwrap();
    fs::create_dir_all(root.join("fieldsets")).unwrap();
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

    fs::write(
        root.join("fieldsets/seo.yaml"),
        r#"
handle: seo
title: SEO
fields:
  - handle: meta_title
    display: Meta title
    type: text
    validate:
      - rule: max_length
        value: 60
  - handle: meta_description
    display: Meta description
    type: textarea
    validate:
      - rule: max_length
        value: 160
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
      - handle: author
        display: Author
        type: entries
        config:
          collections:
            - authors
          max_items: 1
      - handle: related
        display: Related articles
        type: entries
        config:
          collections:
            - articles
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies:
            - tags
      - handle: meta_group
        display: Distribution
        type: group
        config:
          fields:
            - handle: syndicate
              display: Syndicate
              type: toggle
            - handle: canonical_url
              display: Canonical URL
              type: text
              required: true
              show_when:
                truthy:
                  field: syndicate
              validate:
                - rule: url
  seo:
    display: SEO
    placement: main
    fields:
      - import: seo
        prefix: seo_
"#,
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
      - handle: name
        display: Name
        type: text
        required: true
      - handle: role
        display: Role
        type: text
      - handle: bio
        display: Bio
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
default_blueprint: collections/articles/article
taxonomies:
  - tags
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/authors/collection.yaml"),
        r#"
title: Authors
route: /authors/{slug}
default_blueprint: collections/authors/author
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/newsletters/collection.yaml"),
        r#"
title: Newsletters
route: /newsletters/{slug}
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/taxonomies/tags/taxonomy.yaml"),
        r#"
title: Tags
route: /tags/{slug}
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/taxonomies/tags/rust.yaml"),
        "id: tags:default:rust\ntitle: Rust\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/tags/architecture.yaml"),
        "id: tags:default:architecture\ntitle: Architecture\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/tags/kubernetes.yaml"),
        "id: tags:default:kubernetes\ntitle: Kubernetes\n",
    )
    .unwrap();

    // Author entry
    fs::write(
        root.join("content/collections/authors/elena-vance.md"),
        r#"---
id: 01JAUTH0000000000000000001
blueprint: collections/authors/author
slug: elena-vance
status: published
published_at: 2026-01-10T09:00:00Z
updated_at: 2026-12-10T09:00:00Z
name: Elena Vance
role: Staff Writer
bio: Elena writes about Rust and editorial tooling.
---
"#,
    )
    .unwrap();

    // Articles (3 entries: 1 published, 1 draft, 1 in_review referencing the draft via `related`)
    fs::write(
        root.join("content/collections/articles/2026-12-10.field-types-every-day.md"),
        r#"---
id: 01JART00000000000000000001
blueprint: collections/articles/article
slug: field-types-every-day
status: published
published_at: 2026-12-10T10:00:00Z
updated_at: 2026-12-15T11:30:00Z
updated_by: Hugo Martin
title: Field types we use every day
summary: Everyday patterns across blueprints.
author: 01JAUTH0000000000000000001
tags:
  - rust
  - architecture
---
Body text about field types.
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/2026-12-16.blueprints-in-git.md"),
        r#"---
id: 01JART00000000000000000002
blueprint: collections/articles/article
slug: blueprints-in-git
status: draft
updated_at: 2026-12-16T09:15:00Z
updated_by: Sofia Marchetti
title: Why we moved our blueprints into Git
summary: Version-controlled YAML schemas.
author: 01JAUTH0000000000000000001
tags:
  - rust
---
Blueprints live alongside templates in Git.
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/2026-12-18.single-sqlite-cms.md"),
        r#"---
id: 01JART00000000000000000003
blueprint: collections/articles/article
slug: single-sqlite-cms
status: in_review
updated_at: 2026-12-18T10:42:00Z
updated_by: Daniel Kim
title: Shipping a CMS on a single SQLite file
summary: Flat files for content, SQLite for operations.
author: 01JAUTH0000000000000000001
related:
  - 01JART00000000000000000002
tags:
  - architecture
---
SQLite FTS5 powers instant CP search.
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
async fn cp_collection_index_pagination_filtering_partial_reload_and_bulk_actions()
-> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "IndexTestAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let editor = create!(User {
            name: "Sofia Marchetti",
            email: "sofia@fieldnotes.dev",
            password: "IndexTestEditorPass2026!",
            is_super_admin: false,
        })
        .await?;
        let editor_role = create!(Role {
            handle: "editor",
            title: "Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let eid = editor.id;
        let rid = editor_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({eid}, {rid})")
            .insert()
            .await?;

        // Seed an MCP-originated EditorialReview so row #3 displays the `MCP Draft` badge.
        create!(EditorialReview {
            entry_id: "01JART00000000000000000003",
            collection: "articles",
            site: "default",
            status: "in_review",
            author_id: None::<i64>,
        })
        .await?;

        // 1. Collection index loads with pagination, MCP origin, and backlinks metadata.
        let resp = app
            .get("/cp/collections/articles?per_page=2&page=1")
            .acting_as(&admin)
            .await;
        resp.assert_ok();
        let page = AssertablePage::from_body(&resp.text());
        let inertia_version = page.page().version.clone();
        assert_eq!(page.page().component, "Entries/Index");
        assert_eq!(page.page().props["totalInCollection"], 3);
        assert_eq!(page.page().props["entries"]["total"], 3);
        assert_eq!(page.page().props["entries"]["totalPages"], 2);
        assert_eq!(page.page().props["entries"]["hasNext"], true);
        let items = page.page().props["entries"]["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        // Default sort is updated_at desc -> single-sqlite-cms first with MCP Draft origin
        assert_eq!(items[0]["slug"], "single-sqlite-cms");
        assert_eq!(items[0]["origin"], "mcp");
        assert_eq!(items[0]["originLabel"], "MCP Draft");
        // Second row (`blueprints-in-git`) has a backlink from `single-sqlite-cms` via `related`
        assert_eq!(items[1]["slug"], "blueprints-in-git");
        let backlinks = items[1]["backlinks"].as_array().unwrap();
        assert_eq!(backlinks.len(), 1);
        assert_eq!(backlinks[0]["entryId"], "01JART00000000000000000003");
        assert_eq!(backlinks[0]["field"], "related");

        // 2. Partial reload with status & search filters returns only `entries` & `filters`.
        let partial = app
            .get("/cp/collections/articles?status=published&q=field")
            .header("X-Inertia", "true")
            .header("X-Inertia-Version", &inertia_version)
            .header("X-Inertia-Partial-Component", "Entries/Index")
            .header("X-Inertia-Partial-Data", "entries,filters")
            .acting_as(&admin)
            .await;
        partial.assert_ok();
        let partial_page = AssertablePage::from_body(&partial.text());
        assert_eq!(partial_page.page().props["entries"]["total"], 1);
        assert_eq!(
            partial_page.page().props["entries"]["items"][0]["slug"],
            "field-types-every-day"
        );
        assert_eq!(partial_page.page().props["filters"]["status"], "published");
        assert_eq!(partial_page.page().props["filters"]["q"], "field");

        // 3. Empty collection distinguishes `totalInCollection == 0`.
        let empty = app
            .get("/cp/collections/newsletters")
            .acting_as(&admin)
            .await;
        empty.assert_ok();
        let empty_page = AssertablePage::from_body(&empty.text());
        assert_eq!(empty_page.page().props["totalInCollection"], 0);
        assert_eq!(empty_page.page().props["entries"]["total"], 0);

        // 4. Bulk publish requires `entries.publish` permission (editor without it gets 403).
        let forbidden_pub = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "publish",
                "ids": ["01JART00000000000000000002"]
            }))
            .acting_as(&editor)
            .await;
        forbidden_pub.assert_status(403);

        // 5. Admin bulk publish transitions draft -> published.
        let pub_resp = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "publish",
                "ids": ["01JART00000000000000000002"]
            }))
            .acting_as(&admin)
            .await;
        pub_resp.assert_ok();
        let pub_json: Value = pub_resp.json();
        assert_eq!(pub_json["affectedCount"], 1);

        // Verify entry status updated to published.
        let after_pub = app
            .get("/cp/collections/articles?status=published")
            .acting_as(&admin)
            .await;
        let after_pub_page = AssertablePage::from_body(&after_pub.text());
        assert_eq!(after_pub_page.page().props["entries"]["total"], 2);

        // 6a. Bulk unpublishing a Published entry MUST fail closed (403) for an editor lacking
        //     `entries.publish:articles`.
        let forbidden_draft_resp = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "draft",
                "ids": ["01JART00000000000000000002"]
            }))
            .acting_as(&editor)
            .await;
        forbidden_draft_resp.assert_forbidden();

        // 6b. Bulk move to draft works for a user with `entries.publish:articles` (admin).
        let draft_resp = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "draft",
                "ids": ["01JART00000000000000000002"]
            }))
            .acting_as(&admin)
            .await;
        draft_resp.assert_ok();

        // 7. Cross-collection ID tampering is rejected (cannot delete an author via /collections/articles/bulk).
        let cross_col = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "delete",
                "ids": ["01JAUTH0000000000000000001"],
                "force": true
            }))
            .acting_as(&admin)
            .await;
        cross_col.assert_unprocessable();

        // 8. Bulk delete fail-closed backlink guard: without `force: true`, deleting referenced entry fails 422.
        let blocked_del = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "delete",
                "ids": ["01JART00000000000000000002"],
                "force": false
            }))
            .acting_as(&admin)
            .await;
        blocked_del.assert_unprocessable();
        let blocked_json: Value = blocked_del.json();
        assert_eq!(blocked_json["error"], "backlinks_exist");
        assert_eq!(blocked_json["backlinks"].as_array().unwrap().len(), 1);

        // 9. Bulk delete with `force: true` and `removeLinks: true` strips the reference and deletes cleanly.
        let forced_del = app
            .post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "delete",
                "ids": ["01JART00000000000000000002"],
                "force": true,
                "removeLinks": true
            }))
            .acting_as(&admin)
            .await;
        forced_del.assert_ok();
        let forced_json: Value = forced_del.json();
        assert_eq!(forced_json["affectedCount"], 1);

        // Confirm `single-sqlite-cms` had its `related` link cleaned up.
        let ref_entry_json: Value = app
            .get("/cp/collections/articles/entries/01JART00000000000000000003")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(ref_entry_json["entry"]["data"]["related"], json!([]));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_taxonomies_index_entry_editor_validation_and_slideout_json_lifecycle()
-> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "EditorTestAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        // 1. Taxonomy index computes entry counts, `usedIn` collection chips, and `unused` flag.
        let tax_resp = app
            .get("/cp/taxonomies/tags")
            .acting_as(&admin)
            .await;
        tax_resp.assert_ok();
        let tax_page = AssertablePage::from_body(&tax_resp.text());
        assert_eq!(tax_page.page().component, "Taxonomies/Index");
        assert_eq!(tax_page.page().props["totalInTaxonomy"], 3);
        let terms = tax_page.page().props["terms"]["items"].as_array().unwrap();
        assert_eq!(terms.len(), 3);
        // Sorted by entry_count desc -> Rust & Architecture (2 entries each), Kubernetes (0, unused)
        let k8s = terms.iter().find(|t| t["slug"] == "kubernetes").unwrap();
        assert_eq!(k8s["entryCount"], 0);
        assert_eq!(k8s["unused"], true);
        let rust = terms.iter().find(|t| t["slug"] == "rust").unwrap();
        assert_eq!(rust["entryCount"], 2);
        assert_eq!(rust["unused"], false);
        assert_eq!(rust["usedIn"][0]["handle"], "articles");

        // Inline term creation endpoint creates a new term YAML atomically.
        let create_term = app
            .post("/cp/api/taxonomies/tags/terms")
            .header("Accept", "application/json")
            .json(json!({ "title": "Editorial UX" }))
            .acting_as(&admin)
            .await;
        create_term.assert_status(201);
        let created_term_json: Value = create_term.json();
        assert_eq!(created_term_json["term"]["slug"], "editorial-ux");

        // 2. Entry Editor create page delivers compiled Draft 2020-12 JSON Schema & resolved sections.
        let create_page_resp = app
            .get("/cp/collections/articles/create")
            .acting_as(&admin)
            .await;
        create_page_resp.assert_ok();
        let create_page = AssertablePage::from_body(&create_page_resp.text());
        assert_eq!(create_page.page().component, "Entries/Edit");
        assert_eq!(create_page.page().props["mode"], "create");
        assert_eq!(
            create_page.page().props["jsonSchema"]["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );

        // 3. POST /cp/collections/articles enforces Blueprint validation and maps dot-path errors.
        let invalid_create = app
            .post("/cp/collections/articles")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "bad-article",
                "status": "draft",
                "data": {
                    "title": "Hi",
                    "meta_group": {
                        "syndicate": true,
                        "canonical_url": "not-a-url"
                    }
                }
            }))
            .acting_as(&admin)
            .await;
        invalid_create.assert_unprocessable();
        let invalid_json: Value = invalid_create.json();
        assert!(
            invalid_json["errors"]["data.title"].is_array(),
            "expected data.title error: {invalid_json}"
        );
        assert!(
            invalid_json["errors"]["data.meta_group.canonical_url"].is_array(),
            "expected nested group error: {invalid_json}"
        );

        // 4. Valid POST creates entry and returns JSON summary for Slideout/SPA consumption.
        let valid_create = app
            .post("/cp/collections/articles")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "calm-software-notes",
                "status": "draft",
                "data": {
                    "title": "Calm software notes",
                    "summary": "Building studio-grade flat-file tools.",
                    "author": "01JAUTH0000000000000000001",
                    "tags": ["rust", "editorial-ux"]
                }
            }))
            .acting_as(&admin)
            .await;
        valid_create.assert_status(201);
        let created_json: Value = valid_create.json();
        let new_id = created_json["id"].as_str().unwrap().to_owned();
        let new_etag = created_json["etag"].as_str().unwrap().to_owned();

        // 5. Slideout JSON GET fetches Author entry + hydrated summary; PUT saves without navigating away.
        let author_slideout = app
            .get("/cp/collections/authors/entries/01JAUTH0000000000000000001")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        author_slideout.assert_ok();
        let author_payload: Value = author_slideout.json();
        assert_eq!(author_payload["entry"]["data"]["name"], "Elena Vance");
        let author_etag = author_payload["entry"]["etag"].as_str().unwrap().to_owned();

        let author_save = app
            .put("/cp/collections/authors/entries/01JAUTH0000000000000000001")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "elena-vance",
                "status": "published",
                "expectedEtag": author_etag,
                "data": {
                    "name": "Elena Vance",
                    "role": "Staff Writer, Platform",
                    "bio": "Elena writes about Rust and editorial tooling."
                }
            }))
            .acting_as(&admin)
            .await;
        author_save.assert_ok();
        let author_saved_json: Value = author_save.json();
        assert_eq!(
            author_saved_json["summary"]["subtitle"],
            "Staff Writer, Platform"
        );

        // Stale ETag on PUT returns 409 Conflict.
        let stale_put = app
            .put(format!("/cp/collections/articles/entries/{new_id}"))
            .header("Accept", "application/json")
            .json(json!({
                "slug": "calm-software-notes",
                "status": "draft",
                "expectedEtag": "stale-etag-value",
                "data": { "title": "Updated title" }
            }))
            .acting_as(&admin)
            .await;
        stale_put.assert_status(409);

        // Fresh ETag succeeds.
        let fresh_put = app
            .put(format!("/cp/collections/articles/entries/{new_id}"))
            .header("Accept", "application/json")
            .json(json!({
                "slug": "calm-software-notes",
                "status": "published",
                "expectedEtag": new_etag,
                "data": {
                    "title": "Calm software notes (Published)",
                    "author": "01JAUTH0000000000000000001"
                }
            }))
            .acting_as(&admin)
            .await;
        fresh_put.assert_ok();
        assert_eq!(fresh_put.json()["status"], "published");

        // 6. Relation search endpoints return hydrated entries & terms.
        let rel_entries: Value = app
            .get("/cp/api/relations/entries?collections=authors&q=elena")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(rel_entries["items"].as_array().unwrap().len(), 1);
        assert_eq!(rel_entries["items"][0]["subtitle"], "Staff Writer, Platform");

        let rel_terms: Value = app
            .get("/cp/api/relations/terms?taxonomies=tags&q=editorial")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(rel_terms["items"].as_array().unwrap().len(), 1);
        assert_eq!(rel_terms["items"][0]["slug"], "editorial-ux");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn cp_security_review_rbac_reserved_slugs_origin_isolation_and_hydration()
-> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path().to_path_buf();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo-sec@fieldnotes.dev",
            password: "SecurityAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let no_perms = create!(User {
            name: "Guest Role",
            email: "guest-sec@fieldnotes.dev",
            password: "SecurityGuestPass2026!",
            is_super_admin: false,
        })
        .await?;

        let articles_only = create!(User {
            name: "Articles Viewer",
            email: "viewer-sec@fieldnotes.dev",
            password: "SecurityViewerPass2026!",
            is_super_admin: false,
        })
        .await?;
        let viewer_role = create!(Role {
            handle: "articles_viewer_sec",
            title: "Articles Viewer",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let uid = articles_only.id;
        let rid = viewer_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
            .insert()
            .await?;

        // 1. Unprivileged user receives fail-closed 403 + private no-store on term search API.
        let forbidden_terms = app
            .get("/cp/api/relations/terms?taxonomies=tags")
            .header("Accept", "application/json")
            .acting_as(&no_perms)
            .await;
        forbidden_terms.assert_status(403);
        assert_eq!(
            forbidden_terms.header("cache-control"),
            Some("private, no-store")
        );

        // 2. Reserved term slugs (`taxonomy`) cannot overwrite `taxonomy.yaml`.
        let before_tax_yaml =
            fs::read_to_string(root.join("content/taxonomies/tags/taxonomy.yaml")).unwrap();
        let reserved_resp = app
            .post("/cp/api/taxonomies/tags/terms")
            .header("Accept", "application/json")
            .json(json!({ "title": "Taxonomy" }))
            .acting_as(&admin)
            .await;
        reserved_resp.assert_status(422);
        let after_tax_yaml =
            fs::read_to_string(root.join("content/taxonomies/tags/taxonomy.yaml")).unwrap();
        assert_eq!(before_tax_yaml, after_tax_yaml);

        // 3. Cross-collection `originId` is rejected with 422 on entry creation.
        let bad_origin = app
            .post("/cp/collections/articles")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "bad-origin-test",
                "status": "draft",
                "originId": "01JAUTH0000000000000000001",
                "data": { "title": "Cross collection origin" }
            }))
            .acting_as(&admin)
            .await;
        bad_origin.assert_status(422);

        // 4. `hydratedRelations.entries` must NOT leak Author metadata to a user with only `entries.view:articles`.
        let scoped_edit = app
            .get("/cp/collections/articles/entries/01JART00000000000000000001")
            .header("Accept", "application/json")
            .acting_as(&articles_only)
            .await;
        scoped_edit.assert_ok();
        let scoped_json = scoped_edit.json();
        assert!(
            scoped_json["hydratedRelations"]["entries"]
                .as_object()
                .unwrap()
                .is_empty(),
            "private authors relation must not be hydrated for articles-only viewer"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn entries_index_wires_live_entry_saved_props_and_broadcasts_on_mutations()
-> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "LiveIndexAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        // 1. `Entries/Index` exposes Reverb `.live()` props (`entries` & `totalInCollection`)
        //    subscribed to `EntrySaved` on `private-cp.collection.articles`.
        let resp = app
            .get("/cp/collections/articles")
            .acting_as(&admin)
            .await;
        resp.assert_ok();
        let page = AssertablePage::from_body(&resp.text());
        let live_props = &page.page().metadata.live_props;

        for prop_name in ["entries", "totalInCollection"] {
            let live_cfg = live_props.get(prop_name).unwrap_or_else(|| {
                panic!("expected `{prop_name}` in liveProps metadata: {live_props:?}")
            });
            assert_eq!(live_cfg.throttle, Some(500));
            assert!(
                live_cfg.listeners.iter().any(|listener| {
                    listener.channel == laravel::inertia::LiveChannel::private("cp.collection.articles")
                        && listener
                            .events
                            .iter()
                            .any(|evt| evt == "entry.saved" || evt == ".entry.saved")
                }),
                "expected `{prop_name}` subscribed to private cp.collection.articles / entry.saved, got: {live_cfg:?}"
            );
        }

        // 2. Entry store, update, bulk status change, and delete all broadcast `EntrySaved` immediately.
        let broadcasts = broadcast::fake();

        let created = app
            .post("/cp/collections/articles")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "live-broadcast-note",
                "status": "draft",
                "data": { "title": "Live Broadcast Note" }
            }))
            .acting_as(&admin)
            .await;
        created.assert_status(201);
        let created_id = created.json()["id"].as_str().unwrap().to_owned();

        app.post("/cp/collections/articles/bulk")
            .header("Accept", "application/json")
            .json(json!({
                "action": "publish",
                "ids": [created_id.clone()]
            }))
            .acting_as(&admin)
            .await
            .assert_ok();

        app.delete(format!("/cp/collections/articles/entries/{created_id}"))
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .assert_ok();

        let saved_events = broadcasts.broadcasted::<EntrySaved>();
        assert!(
            saved_events.len() >= 3,
            "expected EntrySaved broadcasts across create/bulk/delete, got: {saved_events:?}"
        );
        assert!(
            saved_events
                .iter()
                .all(|rec| !rec.queued && rec.channels.iter().any(|c| c == "private-cp.collection.articles")),
            "all EntrySaved broadcasts must target private-cp.collection.articles immediately: {saved_events:?}"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn precognition_validates_entries_slug_uri_collisions_relations_and_terms_without_side_effects()
-> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path().to_path_buf();
    let app = app_for_workspace(&root);

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo@fieldnotes.dev",
            password: "PrecogEntryAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let author = create!(User {
            name: "Draft Author",
            email: "author@fieldnotes.dev",
            password: "PrecogAuthorPass2026!",
            is_super_admin: false,
        })
        .await?;
        let author_role = create!(Role {
            handle: "author_precog",
            title: "Author",
            permissions: json!(["entries.view:articles", "entries.create:articles", "entries.edit:articles"]),
        })
        .await?;
        let aid = author.id;
        let rid = author_role.id;
        db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({aid}, {rid})")
            .insert()
            .await?;

        let initial_files: usize = fs::read_dir(root.join("content/collections/articles"))
            .unwrap()
            .count();

        // 1. POST /cp/collections/articles with Precognition-Validate-Only: slug detects duplicate_uri
        //    even while required `data.title` is still blank (and omits unrelated `data.title` error).
        let dup_slug = app
            .post("/cp/collections/articles")
            .precognitive()
            .header("Precognition-Validate-Only", "slug")
            .json(json!({
                "slug": "field-types-every-day",
                "status": "draft",
                "publishedAt": "2026-12-10T10:00:00Z",
                "data": { "title": "" }
            }))
            .acting_as(&admin)
            .await;
        dup_slug.assert_unprocessable();
        assert_eq!(dup_slug.header("precognition"), Some("true"));
        let dup_json: Value = dup_slug.json();
        assert!(
            dup_json["errors"]["slug"].is_array(),
            "expected slug collision error: {dup_json}"
        );
        assert!(
            dup_json["errors"]["data.title"].is_null(),
            "Precognition-Validate-Only: slug must filter out data.title error: {dup_json}"
        );

        // 2. Fresh unique slug passes Precognition-Validate-Only: slug even while `data.title` is empty.
        app.post("/cp/collections/articles")
            .precognitive()
            .header("Precognition-Validate-Only", "slug")
            .json(json!({
                "slug": "precognition-unique-slug",
                "status": "draft",
                "data": { "title": "" }
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();

        // 3. Relation field check (`data.author`) catches nonexistent entry IDs and passes valid IDs.
        let bad_rel = app
            .post("/cp/collections/articles")
            .precognitive()
            .header("Precognition-Validate-Only", "data.author")
            .json(json!({
                "slug": "",
                "status": "draft",
                "data": { "author": "01JDOESNOTEXIST00000000000" }
            }))
            .acting_as(&admin)
            .await;
        bad_rel.assert_unprocessable();
        let bad_rel_json: Value = bad_rel.json();
        assert!(
            bad_rel_json["errors"]["data.author"].is_array(),
            "expected broken author relation error: {bad_rel_json}"
        );
        assert!(bad_rel_json["errors"]["slug"].is_null());

        app.post("/cp/collections/articles")
            .precognitive()
            .header("Precognition-Validate-Only", "data.author")
            .json(json!({
                "slug": "",
                "status": "draft",
                "data": { "author": "01JAUTH0000000000000000001" }
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();

        // 4. PUT /cp/collections/articles/entries/{id} allows keeping own slug and rejects another entry's slug.
        app.put("/cp/collections/articles/entries/01JART00000000000000000002")
            .precognitive()
            .header("Precognition-Validate-Only", "slug")
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "data": { "title": "Why we moved our blueprints into Git" }
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();

        let update_collision = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .precognitive()
            .header("Precognition-Validate-Only", "slug")
            .json(json!({
                "slug": "field-types-every-day",
                "status": "draft",
                "publishedAt": "2026-12-10T10:00:00Z",
                "data": { "title": "Why we moved our blueprints into Git" }
            }))
            .acting_as(&admin)
            .await;
        update_collision.assert_unprocessable();
        assert!(update_collision.json()["errors"]["slug"].is_array());

        // 5. Fail-closed RBAC still enforced during Precognition (author without entries.publish -> 403).
        app.post("/cp/collections/articles")
            .precognitive()
            .json(json!({
                "slug": "unauthorized-publish-probe",
                "status": "published",
                "data": { "title": "Should be forbidden" }
            }))
            .acting_as(&author)
            .await
            .assert_forbidden();

        // 6. Non-Precognitive PUT with stale expectedEtag + invalid Blueprint field must still
        //    preserve 409 Conflict (`etag_mismatch`) precedence over 422 validation errors.
        let stale_etag_put = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "expectedEtag": "stale-etag-from-another-tab",
                "data": { "title": "" }
            }))
            .acting_as(&admin)
            .await;
        stale_etag_put.assert_status(409);
        assert_eq!(stale_etag_put.json()["error"], "etag_mismatch");

        // 7. Zero files created on disk after all Precognition requests.
        let after_files: usize = fs::read_dir(root.join("content/collections/articles"))
            .unwrap()
            .count();
        assert_eq!(initial_files, after_files);

        // 8. POST /cp/api/taxonomies/tags/terms Precognition checks duplicate/reserved slugs without writing YAML.
        let dup_term = app
            .post("/cp/api/taxonomies/tags/terms")
            .precognitive()
            .header("Precognition-Validate-Only", "slug")
            .json(json!({ "title": "Rust" }))
            .acting_as(&admin)
            .await;
        dup_term.assert_unprocessable();
        assert!(dup_term.json()["errors"]["slug"].is_array());

        app.post("/cp/api/taxonomies/tags/terms")
            .precognitive()
            .json(json!({ "title": "Precognition Live" }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert!(
            !root.join("content/taxonomies/tags/precognition-live.yaml").exists(),
            "Precognition term validation must never write term YAML to disk"
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn entry_update_and_transitions_reject_unknown_blueprints_and_validate_empty_blueprint()
-> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let app = app_for_workspace(workspace.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo-bp-guard@fieldnotes.dev",
            password: "BlueprintGuardPass2026!",
            is_super_admin: true,
        })
        .await?;

        // 1. Normal PUT with empty `blueprint: ""` MUST fall back to `existing.blueprint` and
        //    still enforce required/min_length Blueprint validation (never bypassing it).
        let empty_bp_put = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "blueprint": "",
                "data": { "title": "" }
            }))
            .acting_as(&admin)
            .await;
        empty_bp_put.assert_unprocessable();
        let empty_bp_json: Value = empty_bp_put.json();
        assert!(
            empty_bp_json["errors"]["data.title"].is_array(),
            "empty blueprint must still validate against existing.blueprint: {empty_bp_json}"
        );

        // 2. Precognition PUT with whitespace `blueprint: "   "` also validates against existing.blueprint.
        let precog_empty_bp = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .precognitive()
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "blueprint": "   ",
                "data": { "title": "Hi" }
            }))
            .acting_as(&admin)
            .await;
        precog_empty_bp.assert_unprocessable();
        assert!(
            precog_empty_bp.json()["errors"]["data.title"].is_array(),
            "Precognition with blank blueprint must still validate fields"
        );

        // 3. Normal PUT with unknown `blueprint: "nonexistent"` returns 422 on `blueprint`.
        let unknown_bp_put = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "blueprint": "nonexistent",
                "data": { "title": "Valid Title Length" }
            }))
            .acting_as(&admin)
            .await;
        unknown_bp_put.assert_unprocessable();
        let unknown_bp_json: Value = unknown_bp_put.json();
        assert!(
            unknown_bp_json["errors"]["blueprint"].is_array(),
            "expected 422 blueprint error: {unknown_bp_json}"
        );

        // 4. Precognition PUT with unknown or cross-collection blueprint also returns 422 on `blueprint`.
        let precog_unknown_bp = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .precognitive()
            .header("Precognition-Validate-Only", "blueprint")
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "blueprint": "nonexistent",
                "data": { "title": "Valid Title Length" }
            }))
            .acting_as(&admin)
            .await;
        precog_unknown_bp.assert_unprocessable();
        assert!(precog_unknown_bp.json()["errors"]["blueprint"].is_array());

        let cross_collection_bp = app
            .put("/cp/collections/articles/entries/01JART00000000000000000002")
            .header("Accept", "application/json")
            .json(json!({
                "slug": "blueprints-in-git",
                "status": "draft",
                "blueprint": "collections/authors/author",
                "data": { "title": "Valid Title Length" }
            }))
            .acting_as(&admin)
            .await;
        cross_collection_bp.assert_unprocessable();
        assert!(cross_collection_bp.json()["errors"]["blueprint"].is_array());

        // 5. Workflow transitions (`POST .../publish`) also reject unknown blueprints and validate
        //    against `existing.blueprint` when `blueprint` is blank.
        let transition_unknown = app
            .post("/cp/collections/articles/entries/01JART00000000000000000002/publish")
            .header("Accept", "application/json")
            .json(json!({
                "blueprint": "nonexistent",
                "data": { "title": "Valid Title Length" }
            }))
            .acting_as(&admin)
            .await;
        transition_unknown.assert_unprocessable();
        assert!(transition_unknown.json()["errors"]["blueprint"].is_array());

        let transition_blank = app
            .post("/cp/collections/articles/entries/01JART00000000000000000002/publish")
            .header("Accept", "application/json")
            .json(json!({
                "blueprint": "",
                "data": { "title": "" }
            }))
            .acting_as(&admin)
            .await;
        transition_blank.assert_unprocessable();
        assert!(transition_blank.json()["errors"]["data.title"].is_array());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn collections_index_filtering_rbac_and_precognitive_create_flow() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path().to_path_buf();
    let app = app_for_workspace(&root);

    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo-collections@fieldnotes.dev",
            password: "CollectionsAdminPass2026!",
            is_super_admin: true,
        })
        .await?;

        let reader = create!(User {
            name: "Articles Reader",
            email: "reader-collections@fieldnotes.dev",
            password: "CollectionsReaderPass2026!",
            is_super_admin: false,
        })
        .await?;
        let reader_role = create!(Role {
            handle: "articles_reader",
            title: "Articles Reader",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let uid = reader.id;
        let rid = reader_role.id;
        laravel::db::query!(
            "INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})"
        )
        .insert()
        .await?;

        // 1. Admin GET /cp/collections renders `Collections/Index` Inertia component with all collections.
        let index_page = app.get("/cp/collections").acting_as(&admin).await;
        index_page.assert_ok();
        let page = index_page.assert_inertia();
        page.component("Collections/Index")
            .equals("canCreate", true)
            .equals("createUrl", "/cp/collections");
        let total = page.page().props["totalCount"]
            .as_u64()
            .expect("totalCount prop");
        assert!(total >= 2, "expected seeded collections, got {total}");

        // 2. Inertia visit with `?mode=dated` preserves the full collection list so client-side
        //    filter resets ("All" / "Clear filters") work, while JSON API mode filters server-side.
        let inertia_dated = app.get("/cp/collections?mode=dated").acting_as(&admin).await;
        inertia_dated.assert_ok();
        let inertia_dated_page = inertia_dated.assert_inertia();
        inertia_dated_page
            .component("Collections/Index")
            .equals("filters.mode", "dated")
            .equals("totalCount", total);
        assert_eq!(
            inertia_dated_page.page().props["collections"]
                .as_array()
                .expect("inertia collections")
                .len() as u64,
            total,
            "Inertia visits must send the complete RBAC-visible list so client filter reset works"
        );

        let dated_resp = app
            .get("/cp/collections?mode=dated")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        dated_resp.assert_ok();
        let dated_json: Value = dated_resp.json();
        let dated_items = dated_json["collections"].as_array().expect("collections");
        assert!(dated_items.iter().all(|c| c["dated"].as_bool() == Some(true)));
        assert!(dated_items.iter().any(|c| c["handle"] == "articles"));
        assert_eq!(dated_json["totalCount"].as_u64(), Some(total));

        // 3. Scoped reader only sees `articles` (`canCreate: false`) in BOTH the page table AND
        //    shared Studio Rail `nav.collections`, and cannot POST /cp/collections (403).
        let reader_inertia = app.get("/cp/collections").acting_as(&reader).await;
        reader_inertia.assert_ok();
        let reader_page = reader_inertia.assert_inertia();
        reader_page.equals("canCreate", false).has_count("collections", 1);
        let reader_nav_cols = reader_page.page().props["nav"]["collections"]
            .as_array()
            .expect("nav.collections");
        assert_eq!(reader_nav_cols.len(), 1);
        assert_eq!(reader_nav_cols[0]["handle"], "articles");

        let reader_resp = app
            .get("/cp/collections")
            .header("Accept", "application/json")
            .acting_as(&reader)
            .await;
        reader_resp.assert_ok();
        let reader_json: Value = reader_resp.json();
        assert_eq!(reader_json["canCreate"], false);
        let reader_cols = reader_json["collections"].as_array().expect("collections");
        assert_eq!(reader_cols.len(), 1);
        assert_eq!(reader_cols[0]["handle"], "articles");

        app.post("/cp/collections")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Unauthorized",
                "handle": "unauthorized",
                "route": "/unauthorized/{slug}",
                "dated": false,
                "structured": false
            }))
            .acting_as(&reader)
            .await
            .assert_forbidden();

        // 4. Precognition checks duplicate/invalid handles and invalid route tokens without writing disk.
        let dup_precog = app
            .post("/cp/collections")
            .precognitive()
            .header("Precognition-Validate-Only", "handle")
            .json(json!({
                "title": "Articles",
                "handle": "articles",
                "route": "/articles/{slug}"
            }))
            .acting_as(&admin)
            .await;
        dup_precog.assert_unprocessable();
        assert!(dup_precog.json()["errors"]["handle"].is_array());

        let bad_route_precog = app
            .post("/cp/collections")
            .precognitive()
            .header("Precognition-Validate-Only", "route")
            .json(json!({
                "title": "Podcasts",
                "handle": "podcasts",
                "route": "/podcasts/{bogus}"
            }))
            .acting_as(&admin)
            .await;
        bad_route_precog.assert_unprocessable();
        assert!(bad_route_precog.json()["errors"]["route"].is_array());

        app.post("/cp/collections")
            .precognitive()
            .json(json!({
                "title": "Podcasts",
                "handle": "podcasts",
                "route": "/podcasts/{slug}",
                "dated": true,
                "structured": false
            }))
            .acting_as(&admin)
            .await
            .assert_successful_precognition();
        assert!(
            !root.join("content/collections/podcasts/collection.yaml").exists(),
            "Precognition must not create collection files on disk"
        );

        // 5. Real POST /cp/collections creates collection YAML, structured tree YAML, starter Blueprint,
        //    and reloads ContentStore immediately.
        let created = app
            .post("/cp/collections")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Guides",
                "handle": "guides",
                "route": "/guides/{parent_uri}/{slug}",
                "dated": false,
                "structured": true
            }))
            .acting_as(&admin)
            .await;
        created.assert_status(201);
        let created_json: Value = created.json();
        assert_eq!(created_json["ok"], true);
        assert_eq!(created_json["handle"], "guides");
        assert_eq!(created_json["indexUrl"], "/cp/collections/guides");

        assert!(root.join("content/collections/guides/collection.yaml").is_file());
        assert!(
            root.join("content/trees/collections/guides.yaml").is_file()
                || root.join("content/trees/collections/en/guides.yaml").is_file()
                || root.join("content/trees/collections/default/guides.yaml").is_file(),
            "structured collection should persist a tree YAML file"
        );
        assert!(root.join("blueprints/collections/guides/guides.yaml").is_file());

        // Newly created collection appears immediately on GET /cp/collections and GET /cp/collections/guides.
        let after_index = app
            .get("/cp/collections")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        after_index.assert_ok();
        let after_cols = after_index.json()["collections"].as_array().unwrap().clone();
        let guides = after_cols
            .iter()
            .find(|c| c["handle"] == "guides")
            .expect("new collection visible immediately");
        assert_eq!(guides["structured"], true);
        assert_eq!(guides["treeUrl"], "/cp/collections/guides/tree");
        assert_eq!(guides["configureUrl"], "/cp/blueprints/collections/guides/guides");

        app.get("/cp/collections/guides")
            .acting_as(&admin)
            .await
            .assert_ok();

        // 6. Newly created collections omit missing `template` overrides so `stoke validate`
        //    emits zero `missing_template` errors (for both routed and unrouted collections),
        //    and pre-existing blueprints under `collections/{handle}/` are reused cleanly.
        let guides_yaml = fs::read_to_string(root.join("content/collections/guides/collection.yaml"))
            .expect("read guides collection.yaml");
        assert!(
            !guides_yaml.contains("guides/show.html"),
            "collection.yaml must not pin a non-existent template override: {guides_yaml}"
        );

        fs::create_dir_all(root.join("blueprints/collections/podcasts")).unwrap();
        fs::write(
            root.join("blueprints/collections/podcasts/episode.yaml"),
            "handle: episode\nnamespace: collections/podcasts\ntitle: Episode\nsections:\n  main:\n    display: Main\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
        )
        .unwrap();
        let state = laravel::resolve::<app::state::AppState>().await?;
        state.content_store.reload_full().await?;

        let podcasts = app
            .post("/cp/collections")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Podcasts",
                "handle": "podcasts",
                "route": null,
                "dated": true,
                "structured": false
            }))
            .acting_as(&admin)
            .await;
        podcasts.assert_status(201);
        let podcasts_yaml =
            fs::read_to_string(root.join("content/collections/podcasts/collection.yaml"))
                .expect("read podcasts collection.yaml");
        assert!(
            podcasts_yaml.contains("default_blueprint: collections/podcasts/episode"),
            "expected pre-existing blueprint to be reused as default_blueprint, got:\n{podcasts_yaml}"
        );
        assert!(
            !root.join("blueprints/collections/podcasts/podcasts.yaml").exists(),
            "should not scaffold a duplicate starter blueprint when an existing blueprint was reused"
        );

        // Project validation must report zero `missing_template` diagnostics for `guides` or `podcasts`.
        let report = stoke_templates::ProjectValidator::validate_all(
            &state.content_store,
            &state.templates,
            None,
        );
        let template_errors: Vec<_> = report
            .diagnostics
            .iter()
            .filter(|d| {
                d.rule == "missing_template"
                    && (d.file.contains("collections/guides/")
                        || d.file.contains("collections/podcasts/"))
            })
            .collect();
        assert!(
            template_errors.is_empty(),
            "unexpected missing_template errors after POST /cp/collections: {template_errors:#?}"
        );

        // 7. Atomic create-only guard on ContentStore rejects duplicates under write_lock without
        //    overwriting the existing collection.yaml.
        let dup_err = state
            .content_store
            .create_collection(stoke_core::models::CollectionConfig {
                handle: "guides".to_owned(),
                title: "Overwritten Guides".to_owned(),
                route: None,
                template: None,
                layout: None,
                dated: false,
                structured: false,
                sort_field: None,
                sort_dir: stoke_core::models::SortDirection::Asc,
                default_blueprint: None,
                taxonomies: Vec::new(),
                sites: Vec::new(),
                revisions: true,
            })
            .await;
        assert!(
            matches!(dup_err, Err(stoke_core::store::StoreError::AlreadyExists { .. })),
            "expected AlreadyExists on duplicate create_collection, got {dup_err:?}"
        );
        assert_eq!(
            state.content_store.load().collections["guides"].title,
            "Guides",
            "existing collection title must remain untouched after AlreadyExists"
        );

        // 8. Site-scoped collections (`sites: [default]`) disable `canCreateEntry` when viewing `fr`.
        fs::create_dir_all(root.join("content/collections/en_only")).unwrap();
        fs::write(
            root.join("content/collections/en_only/collection.yaml"),
            "title: English Only\nsites:\n  - default\n",
        )
        .unwrap();
        state.content_store.reload_full().await?;

        let default_site_rows = app
            .get("/cp/collections?site=default")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        let en_default = default_site_rows["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["handle"] == "en_only")
            .expect("en_only row on default site");
        assert_eq!(en_default["canCreateEntry"], true);

        let fr_site_rows = app
            .get("/cp/collections?site=fr")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        let en_fr = fr_site_rows["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["handle"] == "en_only")
            .expect("en_only row on fr site");
        assert_eq!(en_fr["canCreateEntry"], false);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn collections_index_renders_empty_state_when_site_has_zero_collections()
-> laravel::Result<()> {
    let dir = tempfile::TempDir::new().expect("temp dir");
    fs::create_dir_all(dir.path().join("config")).unwrap();
    fs::create_dir_all(dir.path().join("content/collections")).unwrap();
    fs::write(
        dir.path().join("config/stoke.yaml"),
        "brand:\n  name: Empty Studio\n  cp_prefix: /cp\nsites:\n  - handle: default\n    name: Empty Studio\n    locale: en\n    url_prefix: /\n    url: http://127.0.0.1:8000\n    default: true\n",
    )
    .unwrap();

    let app = app_for_workspace(dir.path());
    app.scope(async || {
        let admin = create!(User {
            name: "Theo Brennan",
            email: "theo-empty-col@fieldnotes.dev",
            password: "EmptyCollectionsPass2026!",
            is_super_admin: true,
        })
        .await?;

        let resp = app.get("/cp/collections").acting_as(&admin).await;
        resp.assert_ok();
        resp.assert_inertia()
            .component("Collections/Index")
            .equals("totalCount", 0)
            .has_count("collections", 0)
            .equals("canCreate", true);

        Ok(())
    })
    .await
}
