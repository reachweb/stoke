//! Multi-Site Localization UI, Entry Lineage Sync & Hreflang Integration Tests (`T5.8`).
//!
//! Verifies:
//! 1. `POST /cp/sites/switch` switches active session site against configured `config.sites`
//!    and fails closed (`422`) on unknown site handles.
//! 2. `POST /cp/entries/{id}/localize/{target_site}` creates a linked translation entry sharing
//!    `origin_id`, rejects duplicate localizations (`409`), and keeps flat-file `.md` clean of
//!    operational outdated metadata.
//! 3. Updating BOTH a `localizable: false` field (`reading_time`, `featured_image`) and
//!    `localizable: true` fields (`title`, `summary`) on the `en` origin entry:
//!    - Automatically reflects the updated `localizable: false` fields on the `fr` localization
//!      (in CP editor payload AND public HTML delivery).
//!    - NEVER overwrites the `fr` entry's translated `localizable: true` fields.
//!    - Flags ONLY modified `localizable: true` fields as `Outdated` in SQL
//!      (`entry_localization_field_states`) with accurate origin previous/current diff values.
//! 4. `POST /cp/entries/{id}/localization/acknowledge` clears ONLY the explicitly acknowledged
//!    field handles without modifying translated content; unacknowledged fields remain `Outdated`.
//! 5. Public delivery at `/articles/{en_slug}` and `/fr/articles/{fr_slug}` renders localized
//!    content + inherited non-localizable fields + reciprocal `<link rel="alternate" hreflang>`
//!    and `x-default` tags.
//! 6. Fail-closed RBAC on `/localize/{site}` and `/localization/acknowledge`.

use std::fs;
use std::path::Path;

use app::models::{EntryLocalizationFieldState, Role, User};
use laravel::Application;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

const ORIGIN_EN_ID: &str = "01JMSITEEN0000000000000001";

fn build_multisite_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/en")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/fr")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/de")).unwrap();
    fs::create_dir_all(root.join("templates/articles")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: Fieldnotes
    locale: en-US
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: Fieldnotes FR
    locale: fr-FR
    url_prefix: /fr
    url: https://fieldnotes.dev
  - handle: de
    name: Fieldnotes DE
    locale: de-DE
    url_prefix: /de
    url: https://fieldnotes.dev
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
        localizable: true
      - handle: summary
        display: Summary
        type: textarea
        localizable: true
      - handle: reading_time
        display: Reading Time
        type: number
        localizable: false
      - handle: featured_image
        display: Featured Image
        type: text
        localizable: false
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        r#"title: Articles
route: /articles/{slug}
template: articles/show
default_blueprint: collections/articles/article
sites:
  - en
  - fr
  - de
"#,
    )
    .unwrap();

    fs::write(
        root.join("templates/articles/show.html"),
        r#"<!doctype html>
<html lang="{{ site.locale }}">
<head>
{{ seo_head() }}
</head>
<body>
  <h1>{{ entry.title }}</h1>
  <p class="summary">{{ entry.summary }}</p>
  <span class="reading-time">{{ entry.reading_time }} min</span>
  <span class="featured-image">{{ entry.featured_image }}</span>
</body>
</html>"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/en/zero-js-static-delivery.md"),
        format!(
            r#"---
id: {ORIGIN_EN_ID}
site: en
blueprint: collections/articles/article
title: Zero-JS Static Delivery
slug: zero-js-static-delivery
status: published
published_at: 2026-12-18T09:00:00Z
updated_at: 2026-12-18T10:00:00Z
summary: Fast HTML pages without client hydration overhead.
reading_time: 7
featured_image: /media/hero-v1.jpg
---
Original English body copy.
"#
        ),
    )
    .unwrap();

    dir
}

fn multisite_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "reverb"),
            ("REVERB_APP_ID", "stoke-ms-test"),
            ("REVERB_APP_KEY", "stoke-ms-key"),
            ("REVERB_APP_SECRET", "stoke-ms-secret"),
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
async fn multisite_localize_lineage_sync_outdated_acknowledge_and_hreflang() -> laravel::Result<()>
{
    let dir = build_multisite_workspace();
    let app = multisite_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        // 1. Site switcher validates against `config.sites`.
        let switch_ok = app
            .post("/cp/sites/switch")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "site": "fr" }))
            .await;
        switch_ok.assert_ok();
        assert_eq!(switch_ok.json()["activeSite"]["handle"], "fr");
        assert_eq!(switch_ok.json()["activeSite"]["homeUrl"], "/fr");

        let switch_bad = app
            .post("/cp/sites/switch")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "site": "xx-nonexistent" }))
            .await;
        switch_bad.assert_unprocessable();

        // 2. Localize `en` origin entry into `fr`.
        let loc_res = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/fr"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        loc_res.assert_created();
        let loc_json: Value = loc_res.json();
        let fr_id = loc_json["id"].as_str().expect("fr entry id").to_owned();
        assert_eq!(loc_json["originId"], ORIGIN_EN_ID);
        assert_eq!(loc_json["site"], "fr");
        assert_eq!(loc_json["status"], "draft");

        // Duplicate localization is cleanly rejected with 409 Conflict + existingEditUrl.
        let dup_loc = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/fr"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        dup_loc.assert_status(409);
        assert!(dup_loc.json()["editUrl"].as_str().is_some());

        // 3. Translate and publish the `fr` entry.
        let fr_update = app
            .put(format!("/cp/collections/articles/entries/{fr_id}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "livraison-statique-zero-js",
                "status": "published",
                "blueprint": "collections/articles/article",
                "site": "fr",
                "originId": ORIGIN_EN_ID,
                "data": {
                    "title": "Livraison statique Zero-JS",
                    "summary": "Pages HTML rapides sans surcharge client.",
                    "reading_time": 999
                },
                "bodyMarkdown": "Contenu traduit en francais."
            }))
            .await;
        fr_update.assert_ok();

        // Verify `fr` inherits `reading_time: 7` from `en` (local override on non-localizable field stripped!).
        let fr_get_initial = app
            .get(format!("/cp/collections/articles/entries/{fr_id}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        fr_get_initial.assert_ok();
        let fr_initial_json: Value = fr_get_initial.json();
        assert_eq!(
            fr_initial_json["entry"]["data"]["title"],
            "Livraison statique Zero-JS"
        );
        assert_eq!(fr_initial_json["entry"]["data"]["reading_time"], 7);
        assert_eq!(
            fr_initial_json["entry"]["data"]["featured_image"],
            "/media/hero-v1.jpg"
        );
        assert_eq!(fr_initial_json["localization"]["isLocalized"], true);
        assert_eq!(
            fr_initial_json["localization"]["outdatedFields"]
                .as_array()
                .unwrap()
                .len(),
            0
        );

        // 4. Update BOTH non-localizable (`reading_time`, `featured_image`) AND localizable
        //    (`title`, `summary`) fields on the `en` origin entry (leaving `bodyMarkdown` untouched).
        let en_update = app
            .put(format!("/cp/collections/articles/entries/{ORIGIN_EN_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "zero-js-static-delivery",
                "status": "published",
                "blueprint": "collections/articles/article",
                "site": "en",
                "data": {
                    "title": "Zero-JS Static Delivery in 2026",
                    "summary": "Fast HTML pages with deterministic flat files.",
                    "reading_time": 12,
                    "featured_image": "/media/hero-v2.jpg"
                },
                "bodyMarkdown": "Original English body copy."
            }))
            .await;
        en_update.assert_ok();

        // 5. Inspect `fr` entry via CP API:
        //    - Non-localizable fields automatically reflect `en` updates (12, /media/hero-v2.jpg).
        //    - Translated French `title` and `summary` are 100% preserved (NEVER overwritten!).
        //    - `outdatedFields` flags ONLY `title` and `summary` with accurate origin diffs.
        let fr_get_after = app
            .get(format!("/cp/collections/articles/entries/{fr_id}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        fr_get_after.assert_ok();
        let fr_after_json: Value = fr_get_after.json();
        assert_eq!(
            fr_after_json["entry"]["data"]["title"],
            "Livraison statique Zero-JS"
        );
        assert_eq!(
            fr_after_json["entry"]["data"]["summary"],
            "Pages HTML rapides sans surcharge client."
        );
        assert_eq!(fr_after_json["entry"]["data"]["reading_time"], 12);
        assert_eq!(
            fr_after_json["entry"]["data"]["featured_image"],
            "/media/hero-v2.jpg"
        );

        let outdated = fr_after_json["localization"]["outdatedFields"]
            .as_array()
            .expect("outdatedFields array");
        let handles: Vec<&str> = outdated
            .iter()
            .filter_map(|item| item["handle"].as_str())
            .collect();
        assert_eq!(handles, vec!["title", "summary"]);
        assert_eq!(outdated[0]["originPrevious"], "Zero-JS Static Delivery");
        assert_eq!(
            outdated[0]["originCurrent"],
            "Zero-JS Static Delivery in 2026"
        );

        // Verify flat-file `.md` for `fr` contains ZERO operational outdated metadata.
        let fr_md_path = dir
            .path()
            .join("content/collections/articles/fr/livraison-statique-zero-js.md");
        let fr_raw_md = fs::read_to_string(&fr_md_path)?;
        assert!(fr_raw_md.contains("Livraison statique Zero-JS"));
        assert!(!fr_raw_md.contains("is_outdated"));
        assert!(!fr_raw_md.contains("origin_previous_json"));
        assert!(!fr_raw_md.contains("reading_time:"));

        // Empty `{ "fields": [] }` without `all: true` MUST fail closed with 422 (never silently clear all).
        let ack_empty = app
            .post(format!("/cp/entries/{fr_id}/localization/acknowledge"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "fields": [] }))
            .await;
        ack_empty.assert_unprocessable();

        // 6. Partial acknowledge: mark ONLY `title` up to date -> `summary` stays Outdated!
        let ack_partial = app
            .post(format!("/cp/entries/{fr_id}/localization/acknowledge"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "fields": ["title"] }))
            .await;
        ack_partial.assert_ok();
        assert_eq!(ack_partial.json()["remainingOutdatedCount"], 1);

        let still_outdated = EntryLocalizationFieldState::query()
            .filter(EntryLocalizationFieldState::entry_id.eq(&fr_id))
            .filter(EntryLocalizationFieldState::is_outdated.eq(true))
            .get()
            .await?;
        assert_eq!(still_outdated.len(), 1);
        assert_eq!(still_outdated[0].field_handle, "summary");

        // Acknowledge remaining field (`summary`) -> 0 outdated fields remain.
        let ack_rest = app
            .post(format!("/cp/entries/{fr_id}/localization/acknowledge"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "fields": ["summary"] }))
            .await;
        ack_rest.assert_ok();
        assert_eq!(ack_rest.json()["remainingOutdatedCount"], 0);

        // 7. Public delivery + reciprocal `hreflang` alternates on BOTH `/articles/...` and `/fr/articles/...`!
        let en_public = app.get("/articles/zero-js-static-delivery").await;
        en_public.assert_ok();
        let en_html = en_public.text();
        assert!(en_html.contains("Zero-JS Static Delivery in 2026"));
        assert!(en_html.contains("12 min"));
        assert!(en_html.contains(r#"hreflang="en-US""#) || en_html.contains(r#"hreflang="en""#));
        assert!(en_html.contains("https://fieldnotes.dev/fr/articles/livraison-statique-zero-js"));
        assert!(en_html.contains(r#"hreflang="x-default""#));

        let fr_public = app.get("/fr/articles/livraison-statique-zero-js").await;
        fr_public.assert_ok();
        let fr_html = fr_public.text();
        assert!(fr_html.contains("Livraison statique Zero-JS"));
        assert!(fr_html.contains("Pages HTML rapides sans surcharge client."));
        assert!(fr_html.contains("12 min"));
        assert!(fr_html.contains("/media/hero-v2.jpg"));
        assert!(fr_html.contains("https://fieldnotes.dev/articles/zero-js-static-delivery"));
        assert!(fr_html.contains("https://fieldnotes.dev/fr/articles/livraison-statique-zero-js"));
        assert!(fr_html.contains(r#"hreflang="x-default""#));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn multisite_rbac_and_invalid_site_enforced_fail_closed() -> laravel::Result<()> {
    let dir = build_multisite_workspace();
    let app = multisite_app(dir.path());

    app.scope(async || {
        let viewer_role = create!(Role {
            handle: "viewer",
            title: "Viewer",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let viewer = create!(User {
            name: "Viewer Only",
            email: "viewer@fieldnotes.dev",
            password: "password-secret-123",
        })
        .await?;
        let admin = create!(User {
            name: "Admin User",
            email: "admin@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        // Viewer without `entries.create` cannot localize.
        let denied_loc = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/fr"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        denied_loc.assert_forbidden();

        // Unknown target site fails closed with 422.
        let bad_site = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/zz"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        bad_site.assert_unprocessable();

        // Localize as admin, then verify viewer without `entries.edit` cannot acknowledge.
        let loc_ok = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/fr"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        loc_ok.assert_created();
        let fr_id = loc_ok.json()["id"].as_str().unwrap().to_owned();

        let denied_ack = app
            .post(format!("/cp/entries/{fr_id}/localization/acknowledge"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({ "fields": ["title"] }))
            .await;
        denied_ack.assert_forbidden();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn multisite_outdated_counts_batch_across_multiple_locales_without_n_plus_one()
-> laravel::Result<()> {
    use std::sync::{Arc, Mutex};

    let dir = build_multisite_workspace();
    let app = multisite_app(dir.path());

    app.scope(async || {
        let admin = create!(User {
            name: "Admin User",
            email: "admin-batch@fieldnotes.dev",
            password: "password-secret-123",
            is_super_admin: true,
        })
        .await?;

        // Localize origin entry into BOTH `fr` and `de`.
        let fr_res = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/fr"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        fr_res.assert_created();
        let fr_id = fr_res.json()["id"].as_str().unwrap().to_owned();

        let de_res = app
            .post(format!("/cp/entries/{ORIGIN_EN_ID}/localize/de"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        de_res.assert_created();
        let de_id = de_res.json()["id"].as_str().unwrap().to_owned();

        // Update 2 localizable fields (`title` and `summary`) on the `en` origin entry so both
        // `fr` and `de` record 2 outdated fields atomically inside a single transaction.
        let update_origin = app
            .put(format!("/cp/collections/articles/entries/{ORIGIN_EN_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "slug": "zero-js-delivery",
                "status": "published",
                "blueprint": "collections/articles/article",
                "site": "en",
                "data": {
                    "title": "Zero-JS Static Delivery v2",
                    "summary": "Updated summary across all locales.",
                    "reading_time": 6,
                    "featured_image": "/assets/hero.jpg"
                },
                "bodyMarkdown": "Original English body copy."
            }))
            .await;
        update_origin.assert_ok();

        // Record SQL during `GET /cp/collections/articles/entries/{ORIGIN_EN_ID}` and verify
        // outdated counts for `en`, `fr`, and `de` execute in 1 grouped query (zero N+1, no `= 1`).
        let executed_sql: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sql_log = Arc::clone(&executed_sql);
        db::listen(move |info| {
            sql_log.lock().unwrap().push(info.sql.clone());
        });

        let edit_resp = app
            .get(format!("/cp/collections/articles/entries/{ORIGIN_EN_ID}"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .await;
        edit_resp.assert_ok();
        let edit_json: Value = edit_resp.json();
        let localizations = edit_json["locales"]
            .as_array()
            .expect("locales array");

        let fr_loc = localizations
            .iter()
            .find(|l| l["entryId"].as_str() == Some(fr_id.as_str()))
            .expect("fr localization present");
        let de_loc = localizations
            .iter()
            .find(|l| l["entryId"].as_str() == Some(de_id.as_str()))
            .expect("de localization present");
        assert_eq!(fr_loc["outdatedCount"], 2);
        assert_eq!(de_loc["outdatedCount"], 2);

        let state_queries: Vec<String> = executed_sql
            .lock()
            .unwrap()
            .iter()
            .filter(|q| q.contains("entry_localization_field_states"))
            .cloned()
            .collect();
        assert_eq!(
            state_queries.len(),
            1,
            "outdated counts across locales must run in a single grouped SQL query: {state_queries:#?}"
        );
        assert!(
            state_queries[0].to_ascii_uppercase().contains("GROUP BY"),
            "expected GROUP BY query, got: {}",
            state_queries[0]
        );
        assert!(
            !state_queries[0].contains("is_outdated = 1"),
            "query must use typed boolean binding, not SQLite integer literal `= 1`: {}",
            state_queries[0]
        );

        Ok(())
    })
    .await
}

#[tokio::test]
async fn production_trust_hosts_accepts_distinct_multisite_domains_and_blocks_untrusted_hosts() {
    let dir = build_multisite_workspace();
    // Configure distinct production domains for `en` and `fr`.
    fs::write(
        dir.path().join("config/stoke.yaml"),
        r##"
brand:
  name: Stoke
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: Fieldnotes
    locale: en-US
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: Carnets
    locale: fr-FR
    url_prefix: /
    url: https://carnets.fr
"##,
    )
    .unwrap();

    let prod_app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "production"),
            ("APP_DEBUG", "false"),
            ("APP_URL", "https://fieldnotes.dev"),
            (
                "STOKE_MEDIA_SIGNING_KEY",
                "multisite-prod-signing-key-32-bytes-min",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    // Primary APP_URL domain -> 200 OK.
    let en_resp = prod_app
        .get("/articles/zero-js-static-delivery")
        .header("Host", "fieldnotes.dev")
        .await;
    en_resp.assert_ok();

    // Distinct second site domain -> 200 OK on /robots.txt (NOT 400 Bad Request from TrustHosts).
    let fr_robots = prod_app
        .get("/robots.txt")
        .header("Host", "carnets.fr")
        .await;
    fr_robots.assert_ok();

    // Untrusted external Host header MUST still fail closed with 400 Bad Request.
    let untrusted = prod_app
        .get("/robots.txt")
        .header("Host", "attacker.invalid")
        .await;
    untrusted.assert_status(400);
}
