use std::fs;
use std::path::Path;

use app::models::{Role, User};
use laravel::Application;
use laravel::db;
use laravel::inertia::AssertablePage;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};

use super::{app_for_workspace, build_cp_workspace};

const ARTICLE_RUST_ONLY: &str = "01JART00000000000000000002";

async fn admin() -> laravel::Result<User> {
    create!(User {
        name: "Theo Brennan",
        email: "theo@fieldnotes.dev",
        password: "TaxonomyAdminPass2026!",
        is_super_admin: true,
    })
    .await
}

async fn user_with(name: &str, permissions: &[&str]) -> laravel::Result<User> {
    let user = create!(User {
        name: name,
        email: format!("{name}@fieldnotes.dev"),
        password: "TaxonomyUserPass2026!",
        is_super_admin: false,
    })
    .await?;
    let role = create!(Role {
        handle: name,
        title: name,
        permissions: json!(permissions),
    })
    .await?;
    let (uid, rid) = (user.id, role.id);
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(user)
}

/// Sends a JSON request and returns `(status, body)`.
async fn call(app: &Application, user: &User, method: &str, url: &str, body: Value) -> (u16, Value) {
    let request = match method {
        "GET" => app.get(url),
        "POST" => app.post(url).json(body),
        "PUT" => app.put(url).json(body),
        "DELETE" => app.delete(url).json(body),
        other => panic!("unsupported method {other}"),
    };
    let response = request
        .header("Accept", "application/json")
        .acting_as(user)
        .await;
    let text = response.text();
    let status = response.status().as_u16();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

fn read(root: &Path, rel: &str) -> String {
    fs::read_to_string(root.join(rel)).unwrap()
}

#[laravel::test]
async fn index_create_settings_and_delete() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    fs::remove_dir_all(root.join("content/taxonomies")).unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = admin().await?;

        // Empty site: the rail links here, and it used to be a 404.
        let page = app.get("/cp/taxonomies").acting_as(&admin).await;
        page.assert_ok();
        let page = AssertablePage::from_body(&page.text());
        assert_eq!(page.page().component, "Taxonomies/List");
        let props = &page.page().props;
        assert_eq!(props["taxonomies"], json!([]));
        assert_eq!(props["totalCount"], 0);
        assert_eq!(props["canCreate"], true);
        assert_eq!(props["collectionOptions"].as_array().unwrap().len(), 3);

        for (body, field) in [
            (json!({"title": "", "handle": "topics"}), "title"),
            (json!({"title": "T", "handle": "Topics"}), "handle"),
            (json!({"title": "T", "handle": "../evil"}), "handle"),
            (json!({"title": "T", "handle": "a/b"}), "handle"),
            (json!({"title": "T", "handle": "t", "route": "/t/{year}/{slug}"}), "route"),
            (json!({"title": "T", "handle": "t", "route": "/t"}), "route"),
            (json!({"title": "T", "handle": "t", "collections": ["nope"]}), "collections"),
        ] {
            let (status, reply) = call(&app, &admin, "POST", "/cp/taxonomies", body.clone()).await;
            assert_eq!(status, 422, "{body}");
            assert!(reply["errors"].get(field).is_some(), "{body} gave {reply}");
        }
        assert!(!root.join("content/taxonomies").exists());

        // Articles already has a `terms` field for `tags`, so only its link is new. Authors gets both.
        let (status, reply) = call(
            &app,
            &admin,
            "POST",
            "/cp/taxonomies",
            json!({"title": "Topics", "handle": "topics", "route": "  ", "collections": ["authors"]}),
        )
        .await;
        assert_eq!(status, 201, "{reply}");
        assert_eq!(reply["indexUrl"], "/cp/taxonomies/topics");
        assert_eq!(reply["fieldsAdded"], json!(["authors"]));
        assert_eq!(read(root, "content/taxonomies/topics/taxonomy.yaml"), "title: Topics\n");
        let authors = "content/collections/authors/collection.yaml";
        assert!(read(root, authors).ends_with("author\ntaxonomies:\n  - topics\n"));
        assert!(!read(root, authors).contains("null"));
        let blueprint = read(root, "blueprints/collections/authors/author.yaml");
        assert!(blueprint.contains("- handle: topics\n        display: Topics\n        type: terms"));

        let (status, reply) = call(
            &app,
            &admin,
            "POST",
            "/cp/taxonomies",
            json!({"title": "Tags", "handle": "tags", "collections": ["articles"]}),
        )
        .await;
        assert_eq!((status, &reply["fieldsAdded"]), (201, &json!([])));

        let (status, reply) = call(
            &app,
            &admin,
            "POST",
            "/cp/taxonomies",
            json!({"title": "Again", "handle": "topics"}),
        )
        .await;
        assert_eq!(status, 422);
        assert!(reply["errors"].get("handle").is_some());

        // Terms page props for the settings drawer.
        let page = app.get("/cp/taxonomies/topics").acting_as(&admin).await;
        page.assert_ok();
        let page = AssertablePage::from_body(&page.text());
        let taxonomy = page.page().props["taxonomy"].clone();
        assert_eq!(taxonomy["linkedCollections"], json!(["authors"]));
        assert_eq!(taxonomy["canConfigure"], true);
        assert_eq!(taxonomy["blueprintUrl"], Value::Null);
        assert_eq!(taxonomy["deletable"], false);
        assert_eq!(
            taxonomy["deleteBlockers"],
            json!({"entryCount": 0, "globals": [], "fields": [
                {"blueprintKey": "collections/authors/author", "fieldHandle": "topics"}
            ]})
        );
        let etag = taxonomy["etag"].as_str().unwrap().to_owned();

        // Settings: a stale ETag is refused, then rename, set a route, and unlink.
        let settings = |etag: &str| {
            json!({"title": "Subjects", "route": "/subjects/{slug}", "collections": [], "etag": etag})
        };
        let (status, reply) =
            call(&app, &admin, "PUT", "/cp/taxonomies/topics", settings("stale")).await;
        assert_eq!((status, &reply["error"]), (409, &json!("etag_mismatch")));
        let (status, reply) =
            call(&app, &admin, "PUT", "/cp/taxonomies/topics", settings(&etag)).await;
        assert_eq!(status, 200, "{reply}");
        assert_eq!(
            read(root, "content/taxonomies/topics/taxonomy.yaml"),
            "title: Subjects\nroute: /subjects/{slug}\n"
        );
        assert!(!read(root, authors).contains("taxonomies"));
        assert_eq!(read(root, "blueprints/collections/authors/author.yaml"), blueprint);

        // The field still targets it.
        let (status, reply) =
            call(&app, &admin, "DELETE", "/cp/taxonomies/topics", json!({})).await;
        assert_eq!((status, &reply["error"]), (409, &json!("taxonomy_in_use")));
        assert_eq!(reply["deleteBlockers"]["fields"][0]["fieldHandle"], "topics");

        let (status, _) = call(
            &app,
            &admin,
            "POST",
            "/cp/taxonomies",
            json!({"title": "Series", "handle": "series"}),
        )
        .await;
        assert_eq!(status, 201);
        let (status, reply) =
            call(&app, &admin, "DELETE", "/cp/taxonomies/series", json!({})).await;
        assert_eq!((status, &reply["ok"]), (200, &json!(true)));
        assert!(!root.join("content/taxonomies/series").exists());

        // `Precognition` checks fields and writes nothing.
        let precognitive = app
            .post("/cp/taxonomies")
            .header("Accept", "application/json")
            .header("Precognition", "true")
            .header("Precognition-Validate-Only", "handle")
            .json(json!({"title": "", "handle": "fresh"}))
            .acting_as(&admin)
            .await;
        precognitive.assert_status(204);
        assert!(!root.join("content/taxonomies/fresh").exists());

        let (status, reply) = call(&app, &admin, "GET", "/cp/taxonomies?q=subj", json!({})).await;
        assert_eq!(status, 200);
        assert_eq!(reply["totalCount"], 2);
        assert_eq!(reply["taxonomies"][0]["handle"], "topics");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn term_editor_reads_and_saves_blueprint_fields() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    fs::create_dir_all(root.join("blueprints/taxonomies/tags")).unwrap();
    fs::write(
        root.join("blueprints/taxonomies/tags/term.yaml"),
        "handle: term\nnamespace: taxonomies/tags\ntitle: Tag\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: summary\n        display: Summary\n        type: textarea\n        validate:\n          - rule: max_length\n            value: 20\n",
    )
    .unwrap();
    let rust = "content/taxonomies/tags/rust.yaml";
    fs::write(root.join(rust), "# Language\nid: tags:default:rust\ntitle: Rust\n").unwrap();
    // Taxonomies without a route are served at `/{handle}/{slug}`.
    fs::write(root.join("content/taxonomies/tags/taxonomy.yaml"), "title: Tags\n").unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = admin().await?;
        let url = "/cp/taxonomies/tags/terms/rust?site=default";

        let (status, payload) = call(&app, &admin, "GET", url, json!({})).await;
        assert_eq!(status, 200, "{payload}");
        assert_eq!(payload["updateUrl"], url);
        assert_eq!(payload["term"]["uri"], "/tags/rust");
        assert_eq!(payload["term"]["data"], json!({"title": "Rust"}));
        assert_eq!(payload["term"]["entryCount"], 2);
        assert_eq!(payload["term"]["slugLocked"], true);
        assert_eq!(payload["taxonomy"]["singularTitle"], "Tag");
        assert_eq!(payload["blueprint"]["key"], "taxonomies/tags/term");
        // The Blueprint has no title field, so the editor adds one.
        let fields = payload["blueprint"]["sections"][0]["fields"].as_array().unwrap();
        let handles: Vec<_> = fields.iter().map(|f| f["handle"].as_str().unwrap()).collect();
        assert_eq!(handles, ["title", "summary"]);
        assert_eq!(payload["usedBy"].as_array().unwrap().len(), 2);
        let used = &payload["usedBy"][0];
        assert_eq!(used["collection"], "articles");
        assert!(["draft", "published"].contains(&used["status"].as_str().unwrap()));
        assert_eq!(
            payload["usedByCollections"],
            json!([{"handle": "articles", "title": "Articles", "count": 2}])
        );
        let etag = payload["term"]["etag"].as_str().unwrap();

        // Unchanged save: no write.
        let before = read(root, rust);
        let same = json!({"slug": "rust", "data": {"title": "Rust", "summary": null}, "etag": etag});
        let (status, reply) = call(&app, &admin, "PUT", url, same).await;
        assert_eq!((status, reply["term"]["etag"].as_str()), (200, Some(etag)));
        assert_eq!(read(root, rust), before);

        for (body, field) in [
            (json!({"slug": "rust", "data": {"title": ""}}), "data.title"),
            (json!({"slug": "rust", "data": {"title": "R", "summary": "a".repeat(21)}}), "data.summary"),
            (json!({"slug": "rs", "data": {"title": "Rust"}}), "slug"),
            (json!({"slug": "../evil", "data": {"title": "Rust"}}), "slug"),
        ] {
            let (status, reply) = call(&app, &admin, "PUT", url, body.clone()).await;
            assert_eq!(status, 422, "{body}");
            assert!(reply["errors"].get(field).is_some(), "{body} gave {reply}");
        }

        let changed = json!({"slug": "rust", "data": {"title": "Rust", "summary": "Fast"}, "etag": etag});
        let (status, reply) = call(&app, &admin, "PUT", url, changed.clone()).await;
        assert_eq!((status, &reply["term"]["data"]["summary"]), (200, &json!("Fast")));
        assert_eq!(read(root, rust), format!("{before}summary: Fast\n"));
        let (status, reply) = call(&app, &admin, "PUT", url, changed).await;
        assert_eq!((status, &reply["error"]), (409, &json!("etag_mismatch")));
        assert_eq!(reply["latest"]["data"]["summary"], "Fast");

        // An unused term can change its slug.
        let unused = "/cp/taxonomies/tags/terms/kubernetes?site=default";
        let taken = json!({"slug": "architecture", "data": {"title": "Kubernetes"}});
        let (status, reply) = call(&app, &admin, "PUT", unused, taken).await;
        assert_eq!(status, 422);
        assert!(reply["errors"].get("slug").is_some());
        let renamed = json!({"slug": "k8s", "data": {"title": "Kubernetes"}});
        let (status, reply) = call(&app, &admin, "PUT", unused, renamed).await;
        assert_eq!((status, &reply["term"]["slug"]), (200, &json!("k8s")));
        assert!(!root.join("content/taxonomies/tags/kubernetes.yaml").exists());

        for missing in [
            "/cp/taxonomies/tags/terms/nope",
            "/cp/taxonomies/nope/terms/rust",
            "/cp/taxonomies/tags/terms/rust?site=nope",
            "/cp/taxonomies/tags/terms/..%2F..%2Ftags%2Frust",
        ] {
            let (status, _) = call(&app, &admin, "GET", missing, json!({})).await;
            assert_eq!(status, 404, "{missing}");
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn bulk_delete_guards_terms_in_use_and_unlinks_entries() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    // Text that equals the slug must survive when the term is taken out.
    let entry_file = "content/collections/articles/2026-12-16.blueprints-in-git.md";
    let entry = read(root, entry_file).replace("summary: Version-controlled YAML schemas.", "summary: rust");
    fs::write(root.join(entry_file), entry).unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = admin().await?;
        let editor = user_with("editor", &["entries.view:articles", "entries.edit:articles"]).await?;
        let url = "/cp/taxonomies/tags/bulk";
        let delete = |slugs: &[&str], force: bool, remove_links: bool| {
            json!({"action": "delete", "slugs": slugs, "force": force, "removeLinks": remove_links})
        };

        let (status, reply) =
            call(&app, &admin, "POST", url, delete(&["rust", "kubernetes"], false, false)).await;
        assert_eq!((status, &reply["error"]), (409, &json!("backlinks_exist")));
        assert_eq!(reply["message"], "2 entries use these terms.");
        assert_eq!(reply["backlinks"].as_array().unwrap().len(), 2);
        assert_eq!(reply["backlinks"][0]["termSlugs"], json!(["rust"]));
        assert!(root.join("content/taxonomies/tags/kubernetes.yaml").exists());

        // One of the entries is published, and this editor can't publish.
        let (status, reply) = call(&app, &editor, "POST", url, delete(&["rust"], true, true)).await;
        assert_eq!((status, &reply["permission"]), (403, &json!("entries.publish:articles")));
        assert!(root.join("content/taxonomies/tags/rust.yaml").exists());
        assert!(read(root, entry_file).contains("  - rust"));

        let (status, reply) = call(&app, &admin, "POST", url, delete(&["rust"], true, true)).await;
        assert_eq!(status, 200, "{reply}");
        assert_eq!((&reply["deleted"], &reply["unlinkedEntries"]), (&json!(1), &json!(2)));
        assert!(!root.join("content/taxonomies/tags/rust.yaml").exists());
        let entry_url = format!("/cp/collections/articles/entries/{ARTICLE_RUST_ONLY}");
        let (_, entry) = call(&app, &admin, "GET", &entry_url, json!({})).await;
        assert_eq!(entry["entry"]["data"]["tags"], json!([]));
        assert_eq!(entry["entry"]["data"]["summary"], "rust");

        // `force` alone deletes the term and leaves the reference.
        let (status, reply) =
            call(&app, &admin, "POST", url, delete(&["architecture"], true, false)).await;
        assert_eq!((status, &reply["unlinkedEntries"]), (200, &json!(0)));

        for (body, field) in [
            (delete(&["nope"], true, false), "slugs"),
            (delete(&["../../config/stoke"], true, false), "slugs"),
            (delete(&[], true, false), "slugs"),
            (json!({"action": "publish", "slugs": ["kubernetes"]}), "action"),
            (json!({"action": "delete", "slugs": ["kubernetes"], "site": "nope"}), "site"),
        ] {
            let (status, reply) = call(&app, &admin, "POST", url, body.clone()).await;
            assert_eq!(status, 422, "{body}");
            assert!(reply["errors"].get(field).is_some(), "{body} gave {reply}");
        }
        Ok(())
    })
    .await
}

#[laravel::test]
async fn permissions_separate_viewing_terms_and_settings() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    let app = app_for_workspace(root);

    app.scope(async || {
        let viewer = user_with("viewer", &["entries.view:authors"]).await?;
        let manager = user_with("manager", &["taxonomies.manage:tags"]).await?;
        let outsider = user_with("outsider", &["assets.view"]).await?;
        let term = "/cp/taxonomies/tags/terms/rust";
        let save = json!({"slug": "rust", "data": {"title": "Rust"}});
        let settings = json!({"title": "Labels", "route": "/tags/{slug}"});

        for url in ["/cp/taxonomies", "/cp/taxonomies/tags", term] {
            let (status, _) = call(&app, &outsider, "GET", url, json!({})).await;
            assert_eq!(status, 403, "{url}");
        }
        let home = app.get("/cp").acting_as(&outsider).await;
        let page = AssertablePage::from_body(&home.text());
        assert_eq!(page.page().props["nav"]["taxonomies"], json!([]));

        // Read only, and entries from collections this person can't open stay hidden.
        let (status, payload) = call(&app, &viewer, "GET", term, json!({})).await;
        assert_eq!((status, &payload["canManage"]), (200, &json!(false)));
        assert_eq!(payload["term"]["entryCount"], 2);
        assert_eq!(payload["usedBy"], json!([]));
        for (method, url, body) in [
            ("PUT", term, save.clone()),
            ("POST", "/cp/taxonomies/tags/bulk", json!({"action": "delete", "slugs": ["kubernetes"]})),
            ("POST", "/cp/taxonomies", json!({"title": "X", "handle": "x"})),
            ("PUT", "/cp/taxonomies/tags", settings.clone()),
            ("DELETE", "/cp/taxonomies/tags", json!({})),
        ] {
            let (status, _) = call(&app, &viewer, method, url, body).await;
            assert_eq!(status, 403, "{method} {url}");
        }

        // Scoped to one taxonomy: may edit it, but not create others or change collections.
        let (status, reply) = call(&app, &manager, "PUT", term, save).await;
        assert_eq!(status, 200, "{reply}");
        let (status, reply) = call(&app, &manager, "PUT", "/cp/taxonomies/tags", settings).await;
        assert_eq!(status, 200, "{reply}");
        assert!(read(root, "content/taxonomies/tags/taxonomy.yaml").contains("title: Labels"));
        for (method, url, body) in [
            ("POST", "/cp/taxonomies", json!({"title": "X", "handle": "x"})),
            ("PUT", "/cp/taxonomies/tags", json!({"title": "Labels", "collections": []})),
        ] {
            let (status, _) = call(&app, &manager, method, url, body).await;
            assert_eq!(status, 403, "{method} {url}");
        }
        let (_, list) = call(&app, &manager, "GET", "/cp/taxonomies", json!({})).await;
        assert_eq!(list["canCreate"], false);
        assert_eq!(list["collectionOptions"], json!([]));
        assert_eq!(list["taxonomies"][0]["canConfigure"], true);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn terms_are_edited_and_deleted_per_site() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    fs::write(
        root.join("config/stoke.yaml"),
        "sites:\n  - handle: default\n    name: English\n    url: https://example.com\n    locale: en_US\n    default: true\n  - handle: fr\n    name: French\n    url: https://example.com/fr\n    locale: fr_FR\n",
    )
    .unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = admin().await?;
        let (status, reply) = call(
            &app,
            &admin,
            "POST",
            "/cp/api/taxonomies/tags/terms",
            json!({"title": "Rust", "site": "fr"}),
        )
        .await;
        assert_eq!(status, 201, "{reply}");
        let french = "content/taxonomies/tags/fr/rust.yaml";
        assert!(root.join(french).exists());

        // Same slug on two sites: entries on the default site don't lock the French term.
        let url = "/cp/taxonomies/tags/terms/rust?site=fr";
        let (_, payload) = call(&app, &admin, "GET", url, json!({})).await;
        assert_eq!(payload["term"]["sourcePath"], french);
        assert_eq!(payload["term"]["slugLocked"], false);
        let body = json!({"slug": "rouille", "data": {"title": "Rouille"}});
        let (status, reply) = call(&app, &admin, "PUT", url, body).await;
        assert_eq!((status, &reply["term"]["site"]), (200, &json!("fr")));
        assert!(read(root, "content/taxonomies/tags/rust.yaml").contains("title: Rust"));

        let body = json!({"action": "delete", "slugs": ["rouille"], "site": "fr"});
        let (status, _) = call(&app, &admin, "POST", "/cp/taxonomies/tags/bulk", body).await;
        assert_eq!(status, 200);
        assert!(root.join("content/taxonomies/tags/rust.yaml").exists());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn scoped_grants_open_only_their_taxonomy() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    fs::create_dir_all(root.join("content/taxonomies/secret")).unwrap();
    fs::write(root.join("content/taxonomies/secret/taxonomy.yaml"), "title: Secret\n").unwrap();
    fs::write(root.join("content/taxonomies/secret/plan.yaml"), "title: Plan\n").unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let scoped = user_with("scoped", &["taxonomies.view:tags"]).await?;
        let unscoped = user_with("unscoped", &["taxonomies.view"]).await?;

        let (status, list) = call(&app, &scoped, "GET", "/cp/taxonomies", json!({})).await;
        assert_eq!((status, &list["totalCount"]), (200, &json!(1)));
        assert_eq!(list["taxonomies"][0]["handle"], "tags");
        let (_, list) = call(&app, &unscoped, "GET", "/cp/taxonomies", json!({})).await;
        assert_eq!(list["totalCount"], 2);

        for (url, expected) in [
            ("/cp/taxonomies/tags/terms/rust", 200),
            ("/cp/taxonomies/secret", 403),
            ("/cp/taxonomies/secret/terms/plan", 403),
        ] {
            assert_eq!(call(&app, &scoped, "GET", url, json!({})).await.0, expected, "{url}");
            assert_ne!(call(&app, &unscoped, "GET", url, json!({})).await.0, 403, "{url}");
        }
        let (_, found) = call(&app, &scoped, "GET", "/cp/api/relations/terms", json!({})).await;
        let items = found["items"].as_array().unwrap();
        assert!(!items.is_empty() && items.iter().all(|t| t["taxonomy"] == "tags"));

        let page = app.get("/cp/taxonomies/tags").acting_as(&scoped).await;
        let page = AssertablePage::from_body(&page.text());
        let nav = page.page().props["nav"]["taxonomies"].as_array().unwrap().clone();
        assert_eq!(nav.len(), 1);
        assert_eq!(nav[0]["handle"], "tags");
        Ok(())
    })
    .await
}

#[laravel::test]
async fn creating_over_an_existing_link_needs_collection_rights() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    let collection = "content/collections/authors/collection.yaml";
    let linked = format!("{}taxonomies:\n  - later\n", read(root, collection));
    fs::write(root.join(collection), &linked).unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let manager = user_with("manager", &["taxonomies.manage"]).await?;
        for collections in [json!([]), json!(["authors"])] {
            let body = json!({"title": "Later", "handle": "later", "collections": collections});
            let (status, reply) = call(&app, &manager, "POST", "/cp/taxonomies", body).await;
            assert_eq!((status, &reply["permission"]), (403, &json!("collections.manage")));
        }
        assert_eq!(read(root, collection), linked);
        let body = json!({"title": "Later", "handle": "later"});
        assert_eq!(call(&app, &manager, "POST", "/cp/taxonomies", body).await.0, 201);
        assert_eq!(read(root, collection), linked);
        Ok(())
    })
    .await
}

#[laravel::test]
async fn deletes_check_rights_globals_origins_and_confirmed_usage() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    fs::write(
        root.join("config/stoke.yaml"),
        "sites:\n  - handle: default\n    name: English\n    url: https://example.com\n    locale: en_US\n    default: true\n  - handle: fr\n    name: French\n    url: https://example.com/fr\n    locale: fr_FR\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("content/taxonomies/tags/fr")).unwrap();
    fs::write(root.join("content/taxonomies/tags/fr/rust.yaml"), "title: Rouille\n").unwrap();
    fs::create_dir_all(root.join("content/collections/articles/fr")).unwrap();
    fs::write(
        root.join("content/collections/articles/fr/types-de-champ.md"),
        "---\nid: 01JARTFR000000000000000001\nblueprint: collections/articles/article\nslug: types-de-champ\nstatus: draft\norigin_id: 01JART00000000000000000001\ntitle: Types de champ\n---\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("blueprints/globals")).unwrap();
    fs::write(
        root.join("blueprints/globals/site.yaml"),
        "handle: site\nnamespace: globals\ntitle: Site\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n      - handle: featured\n        display: Featured\n        type: terms\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("content/globals")).unwrap();
    fs::write(
        root.join("content/globals/site.yaml"),
        "title: Site settings\nfeatured:\n  - kubernetes\n",
    )
    .unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = admin().await?;
        let editor = user_with("editor", &["entries.view:articles", "entries.edit:articles"]).await?;
        let url = "/cp/taxonomies/tags/bulk";
        let delete = |slug: &str, site: &str, extra: Value| {
            let mut body = json!({"action": "delete", "slugs": [slug], "site": site});
            body.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            body
        };

        // A global uses it: the slug is locked and `force` doesn't help.
        let term = "/cp/taxonomies/tags/terms/kubernetes?site=default";
        let (_, payload) = call(&app, &admin, "GET", term, json!({})).await;
        assert_eq!((&payload["term"]["entryCount"], &payload["term"]["slugLocked"]), (&json!(0), &json!(true)));
        assert_eq!(payload["usedByGlobals"][0]["title"], "Site settings");
        let body = delete("kubernetes", "default", json!({"force": true, "removeLinks": true}));
        let (status, reply) = call(&app, &admin, "POST", url, body).await;
        assert_eq!((status, &reply["error"]), (409, &json!("term_in_global")));
        assert_eq!(reply["globals"][0]["handle"], "site");
        assert_eq!(reply["globals"][0]["kind"], "global");
        assert_eq!(
            reply["message"],
            "Used by the global \"Site settings\". Take it out there first."
        );
        let page = app.get("/cp/taxonomies/tags").acting_as(&admin).await;
        let page = AssertablePage::from_body(&page.text());
        assert_eq!(page.page().props["taxonomy"]["deleteBlockers"]["globals"][0]["handle"], "site");

        // The French article inherits its tags, so the French term is in use and can't be unlinked there.
        let (_, payload) =
            call(&app, &admin, "GET", "/cp/taxonomies/tags/terms/rust?site=fr", json!({})).await;
        assert_eq!(payload["term"]["entryCount"], 1);
        assert_eq!(payload["usedBy"][0]["inheritedFrom"]["entryId"], "01JART00000000000000000001");
        let body = delete("rust", "fr", json!({"force": true, "removeLinks": true}));
        let (status, reply) = call(&app, &admin, "POST", url, body).await;
        assert_eq!((status, &reply["error"]), (422, &json!("term_inherited")));
        assert_eq!(reply["originId"], "01JART00000000000000000001");

        // `force` alone leaves live entries invalid, so it needs the rights to edit them.
        let (status, reply) =
            call(&app, &editor, "POST", url, delete("rust", "default", json!({"force": true}))).await;
        assert_eq!((status, &reply["permission"]), (403, &json!("entries.publish:articles")));

        // Someone tagged another entry after the dialog opened.
        let stale = delete("rust", "default", json!({"force": true, "expectedUsage": {"rust": 1}}));
        let (status, reply) = call(&app, &admin, "POST", url, stale).await;
        assert_eq!((status, &reply["error"]), (409, &json!("backlinks_exist")));
        assert_eq!(reply["usage"], json!({"rust": 2}));
        assert!(root.join("content/taxonomies/tags/rust.yaml").exists());
        let confirmed =
            delete("rust", "default", json!({"force": true, "expectedUsage": reply["usage"]}));
        assert_eq!(call(&app, &admin, "POST", url, confirmed).await.0, 200);
        assert!(!root.join("content/taxonomies/tags/rust.yaml").exists());
        Ok(())
    })
    .await
}

#[laravel::test]
async fn terms_held_by_other_terms_and_defaults_name_their_holder() -> laravel::Result<()> {
    let workspace = build_cp_workspace();
    let root = workspace.path();
    fs::create_dir_all(root.join("blueprints/taxonomies/tags")).unwrap();
    fs::write(
        root.join("blueprints/taxonomies/tags/term.yaml"),
        "handle: term\nnamespace: taxonomies/tags\ntitle: Tag\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n      - handle: parent\n        display: Parent\n        type: terms\n        default: architecture\n        config:\n          multiple: false\n",
    )
    .unwrap();
    fs::write(root.join("content/taxonomies/tags/k3s.yaml"), "title: K3s\nparent: kubernetes\n").unwrap();
    let app = app_for_workspace(root);

    app.scope(async || {
        let admin = admin().await?;
        for (slug, kind, message, edit_url) in [
            (
                "kubernetes",
                "term",
                "Used by the term \"K3s\". Take it out there first.",
                "/cp/taxonomies/tags?q=k3s&site=default",
            ),
            (
                "architecture",
                "default",
                "Used by the default of Parent in Tag. Take it out there first.",
                "/cp/blueprints/taxonomies/tags/term",
            ),
        ] {
            let body = json!({"action": "delete", "slugs": [slug], "force": true});
            let (status, reply) = call(&app, &admin, "POST", "/cp/taxonomies/tags/bulk", body).await;
            assert_eq!((status, &reply["error"]), (409, &json!("term_in_global")));
            assert_eq!(reply["message"], message);
            assert_eq!(reply["globals"][0]["kind"], kind);
            assert_eq!(reply["globals"][0]["editUrl"], edit_url);
        }
        let url = "/cp/taxonomies/tags/terms/kubernetes";
        let (_, payload) = call(&app, &admin, "GET", url, json!({})).await;
        assert_eq!(payload["term"]["slugLocked"], true);
        assert_eq!(payload["usedByGlobals"][0]["title"], "K3s");
        Ok(())
    })
    .await
}
