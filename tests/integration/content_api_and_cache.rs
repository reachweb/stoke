//! End-to-end integration tests for Task T2.9:
//! 1. `StaticHtmlCache` + `StaticHtmlCacheMiddleware`: MISS -> HIT (`X-Cache`, `ETag`, `304`),
//!    real-time reactive invalidation on `ContentStore::upsert_entry` / `delete_entry` /
//!    `save_global`, scheduled-post expiry capping, and strict bypass on `?preview_token=...`,
//!    query params, and drafts (zero cache poisoning).
//! 2. Public Read-Only Content API (`/api/v1/content/*`): collections listing + pagination +
//!    sorting + taxonomy filtering, single entry by slug, globals (with private global blocking),
//!    navs (with draft/future entry node filtering), search (with XSS-safe `<mark>` snippets and
//!    draft/future exclusion), related-entry draft stripping, and zero filesystem path leakage.
//! 3. SSRF-Safe `WebhookDispatcher`: full CIDR blocklist verification, HMAC-SHA256 signing &
//!    verification, live delivery triggered by `StoreEvent` to a local `TcpListener` mock server,
//!    exponential backoff retry (`503 -> 503 -> 200`), and non-retry / no-redirect safety on
//!    `400` and `302` to metadata IP.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration as StdDuration;

use app::http::handlers::public::sign_draft_preview_token;
use app::http::middleware::html_cache::{compute_cache_expiry, spawn_store_invalidation_listener};
use app::models::WebhookDelivery;
use app::routes;
use app::services::webhooks::{
    DeliverDeployWebhookJob, DeliverWebhookJob, HEADER_WEBHOOK_DELIVERY, HEADER_WEBHOOK_EVENT,
    HEADER_WEBHOOK_SIGNATURE, HEADER_WEBHOOK_TIMESTAMP, WebhookDeliveryRecorded, WebhookDispatched,
    WebhookDispatcher, WebhookDispatcherConfig, WebhookEndpoint, WebhookError,
    verify_webhook_signature,
};
use app::state::AppState;
use chrono::{Duration, Utc};
use indexmap::IndexMap;
use laravel::Application;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_core::config::StokeConfig;
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::UpsertEntryInput;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex as AsyncMutex;

const TEST_SIGNING_KEY: &[u8] = b"stoke-t29-cache-api-webhooks-signing-key";

fn write_fixture(root: &Path, rel: &str, contents: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).expect("create fixture parent directories");
    }
    fs::write(&abs, contents).expect("write fixture file");
}

struct ContentFixture {
    dir: TempDir,
    state: AppState,
    app: Application,
}

impl ContentFixture {
    fn build(cache_enabled: bool) -> Self {
        let dir = TempDir::new().expect("create temp workspace");
        let root = dir.path();

        // Blueprints
        write_fixture(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies: [tags]
      - handle: related
        display: Related
        type: entries
        config:
          collections: [articles]
"#,
        );

        write_fixture(
            root,
            "blueprints/globals/site.yaml",
            r#"
handle: site
namespace: globals
title: Site Settings
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: tagline
        display: Tagline
        type: text
      - handle: featured
        display: Featured
        type: entries
        config:
          collections: [articles]
"#,
        );

        write_fixture(
            root,
            "blueprints/globals/bp_private.yaml",
            r#"
handle: bp_private
namespace: globals
title: Private Blueprint Global
sections:
  private:
    display: Private
    fields:
      - handle: api_secret
        display: API Secret
        type: text
"#,
        );

        // Collections
        write_fixture(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\ntemplate: articles/show.html\ntaxonomies: [tags]\n",
        );

        write_fixture(
            root,
            "content/collections/articles/hello-stoke.md",
            "---\nid: art_hello\nblueprint: collections/articles/article\ntitle: Hello Stoke\nslug: hello-stoke\nstatus: published\npublished_at: 2025-01-15T10:00:00Z\ntags:\n  - rust\nrelated:\n  - art_second\n  - art_draft\n  - art_future\n---\n\nPublished **Rust** CMS article with <script>alert('xss')</script> safety check.\n",
        );

        write_fixture(
            root,
            "content/collections/articles/second-post.md",
            "---\nid: art_second\nblueprint: collections/articles/article\ntitle: Second Post\nslug: second-post\nstatus: published\npublished_at: 2025-02-10T10:00:00Z\ntags:\n  - cms\n---\n\nAnother published flat-file post about Rust performance.\n",
        );

        write_fixture(
            root,
            "content/collections/articles/third-guide.md",
            "---\nid: art_third\nblueprint: collections/articles/article\ntitle: Alpha Guide\nslug: third-guide\nstatus: published\npublished_at: 2025-03-01T10:00:00Z\ntags:\n  - rust\n---\n\nGuide to flat-file speed and caching.\n",
        );

        write_fixture(
            root,
            "content/collections/articles/secret-draft.md",
            "---\nid: art_draft\nblueprint: collections/articles/article\ntitle: Secret Draft Post\nslug: secret-draft\nstatus: draft\ntags:\n  - rust\n---\n\nConfidential draft zebra_secret_token content.\n",
        );

        write_fixture(
            root,
            "content/collections/articles/future-launch.md",
            "---\nid: art_future\nblueprint: collections/articles/article\ntitle: Future Launch Announcement\nslug: future-launch\nstatus: published\npublished_at: 2099-01-01T00:00:00Z\ntags:\n  - rust\n---\n\nScheduled future_embargo_token launch post.\n",
        );

        // Taxonomy
        write_fixture(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\ntemplate: tags/term.html\n",
        );
        write_fixture(
            root,
            "content/taxonomies/tags/rust.yaml",
            "id: tag_rust\ntitle: Rust\n",
        );
        write_fixture(
            root,
            "content/taxonomies/tags/cms.yaml",
            "id: tag_cms\ntitle: CMS\n",
        );

        // Globals (public + various private conventions)
        write_fixture(
            root,
            "content/globals/site.yaml",
            "title: Stoke HQ\ntagline: Zero-JS speed\nfeatured:\n  - art_hello\n  - art_draft\n",
        );
        write_fixture(
            root,
            "content/globals/_internal.yaml",
            "title: Internal\nsecret_key: sk_live_internal\n",
        );
        write_fixture(
            root,
            "content/globals/private_keys.yaml",
            "title: Private Keys\ntoken: secret_token_123\n",
        );
        write_fixture(
            root,
            "content/globals/secret_flag.yaml",
            "title: Flagged Private\nprivate: true\ntoken: flag_secret\n",
        );
        write_fixture(
            root,
            "content/globals/hidden_flag.yaml",
            "title: Public False\npublic: false\ntoken: hidden_secret\n",
        );
        write_fixture(
            root,
            "content/globals/bp_private.yaml",
            "title: Blueprint Private\napi_secret: bp_secret_val\n",
        );

        // Navigation containing published, draft, future, missing, and external links
        write_fixture(
            root,
            "content/trees/navigations/main.yaml",
            r#"
title: Main Menu
tree:
  - id: nav_hello
    title: Hello
    entry_id: art_hello
    children:
      - id: nav_second
        title: Second
        entry_id: art_second
      - id: nav_nested_draft
        title: Nested Draft
        entry_id: art_draft
  - id: nav_draft_top
    title: Top Draft
    entry_id: art_draft
    children:
      - id: nav_under_draft
        title: Under Draft
        url: /should-be-filtered
  - id: nav_future
    title: Future Launch
    entry_id: art_future
  - id: nav_missing
    title: Missing Entry
    entry_id: art_does_not_exist
  - id: nav_external
    title: External Docs
    url: https://example.com/docs
    target: _blank
"#,
        );

        // Public HTML template rendering entry + global tagline
        write_fixture(
            root,
            "templates/articles/show.html",
            r#"<!doctype html>
<html lang="en">
<head><title>{{ entry.title }}</title></head>
<body>
  <header>{{ globals.site.tagline }}</header>
  <article data-preview="{% if is_preview %}true{% else %}false{% endif %}">
    <h1>{{ entry.title }}</h1>
    <div>{{ entry.body_html }}</div>
  </article>
</body>
</html>"#,
        );

        let mut config = StokeConfig::default();
        config.cache.enabled = cache_enabled;
        config.cache.ttl_seconds = 3600;

        let state =
            AppState::from_config_with_signing_key(root, config, Arc::from(TEST_SIGNING_KEY));
        let state_for_container = state.clone();
        let media_state = state.media_transform_state.clone();

        let app = Application::configure()
            .for_testing(root)
            .with_services(move |services| {
                services.instance(media_state);
                services.instance(state_for_container);
            })
            .with_routing(|routing, _| {
                routing
                    .routes(routes::web::public_routes)
                    .api(routes::api::routes);
            })
            .create();

        Self { dir, state, app }
    }
}

fn assert_no_filesystem_leaks(body: &str, root: &Path) {
    let root_str = root.to_string_lossy();
    assert!(
        !body.contains("\"source_path\""),
        "API response leaked source_path key: {body}"
    );
    assert!(
        !body.contains(root_str.as_ref()),
        "API response leaked workspace root_dir '{root_str}': {body}"
    );
    for forbidden in [
        "content/collections/",
        "content/globals/",
        "content/taxonomies/",
        "content/trees/",
    ] {
        assert!(
            !body.contains(forbidden),
            "API response leaked disk path '{forbidden}': {body}"
        );
    }
}

// =============================================================================
// 1. StaticHtmlCache & StaticHtmlCacheMiddleware Tests
// =============================================================================

#[tokio::test]
async fn static_html_cache_hit_etag_304_invalidation_and_strict_bypass() {
    let fixture = ContentFixture::build(true);
    let _invalidation_task = spawn_store_invalidation_listener(
        Arc::clone(&fixture.state.html_cache),
        &fixture.state.content_store,
    );

    // 1. Initial GET -> 200 MISS + ETag
    let first = fixture.app.get("/articles/hello-stoke").await;
    first.assert_ok();
    first.assert_header("x-cache", "MISS");
    first.assert_see("Hello Stoke");
    first.assert_see("Zero-JS speed");
    let etag = first
        .header("etag")
        .expect("expected ETag on cached public HTML")
        .to_owned();

    // 2. Second GET -> 200 HIT with identical ETag and security/cache headers
    let second = fixture.app.get("/articles/hello-stoke").await;
    second.assert_ok();
    second.assert_header("x-cache", "HIT");
    second.assert_header("etag", &etag);
    second.assert_header("cache-control", "public, max-age=0, must-revalidate");
    second.assert_header("x-content-type-options", "nosniff");
    second.assert_see("Hello Stoke");

    // 3. Conditional If-None-Match -> 304 Not Modified with X-Cache: HIT
    let not_modified = fixture
        .app
        .get("/articles/hello-stoke")
        .header("If-None-Match", &etag)
        .await;
    not_modified.assert_status(304);
    not_modified.assert_header("x-cache", "HIT");
    not_modified.assert_header("etag", &etag);
    assert!(not_modified.text().is_empty());

    // 4. Query string bypasses cache completely (never serves stale HIT)
    let with_query = fixture
        .app
        .get("/articles/hello-stoke?utm_source=test")
        .await;
    with_query.assert_ok();
    with_query.assert_header("x-cache", "BYPASS");

    // 5. Draft preview token bypasses cache and NEVER poisons cache for anonymous requests!
    let preview_token = sign_draft_preview_token(
        fixture.state.signing_key(),
        "default",
        "/articles/secret-draft",
        Utc::now() + Duration::minutes(10),
    );
    let preview_resp = fixture
        .app
        .get(format!(
            "/articles/secret-draft?preview_token={preview_token}"
        ))
        .await;
    preview_resp.assert_ok();
    preview_resp.assert_header("x-cache", "BYPASS");
    preview_resp.assert_header("x-robots-tag", "noindex, nofollow");
    preview_resp.assert_see("Secret Draft Post");

    let anon_draft = fixture.app.get("/articles/secret-draft").await;
    anon_draft.assert_not_found();
    anon_draft.assert_header("x-cache", "BYPASS");
    assert!(!anon_draft.text().contains("Secret Draft Post"));

    // 6. Reactive invalidation on ContentStore::upsert_entry
    let mut updated_data = IndexMap::new();
    updated_data.insert(
        "title".to_owned(),
        FieldValue::String("Hello Stoke Updated".to_owned()),
    );
    updated_data.insert(
        "tags".to_owned(),
        FieldValue::List(vec![FieldValue::String("rust".to_owned())]),
    );
    let mut upsert = UpsertEntryInput::new("articles", "hello-stoke");
    upsert.id = Some("art_hello".to_owned());
    upsert.blueprint = Some("collections/articles/article".to_owned());
    upsert.site = Some("default".to_owned());
    upsert.status = EntryStatus::Published;
    upsert.published_at = Some(Utc::now() - Duration::hours(1));
    upsert.data = updated_data;
    upsert.body_markdown = Some("Updated body content.".to_owned());

    fixture
        .state
        .content_store
        .upsert_entry(upsert)
        .await
        .expect("upsert updated entry");
    tokio::time::sleep(StdDuration::from_millis(30)).await;

    let after_upsert = fixture.app.get("/articles/hello-stoke").await;
    after_upsert.assert_ok();
    after_upsert.assert_header("x-cache", "MISS");
    after_upsert.assert_see("Hello Stoke Updated");

    // Re-warm cache -> HIT
    let rewarmed = fixture.app.get("/articles/hello-stoke").await;
    rewarmed.assert_ok();
    rewarmed.assert_header("x-cache", "HIT");

    // 7. Reactive invalidation on ContentStore::save_global
    let mut site_global = fixture
        .state
        .content_store
        .load()
        .globals
        .get(&("default".to_owned(), "site".to_owned()))
        .expect("site global")
        .as_ref()
        .clone();
    site_global.data.insert(
        "tagline".to_owned(),
        FieldValue::String("Blazing Fast Cache".to_owned()),
    );
    fixture
        .state
        .content_store
        .save_global(site_global, None)
        .await
        .expect("save updated global");
    tokio::time::sleep(StdDuration::from_millis(30)).await;

    let after_global = fixture.app.get("/articles/hello-stoke").await;
    after_global.assert_ok();
    after_global.assert_header("x-cache", "MISS");
    after_global.assert_see("Blazing Fast Cache");

    // 8. Reactive invalidation on ContentStore::delete_entry
    let warm_second = fixture.app.get("/articles/second-post").await;
    warm_second.assert_ok();
    warm_second.assert_header("x-cache", "MISS");
    let hit_second = fixture.app.get("/articles/second-post").await;
    hit_second.assert_ok();
    hit_second.assert_header("x-cache", "HIT");

    fixture
        .state
        .content_store
        .delete_entry("art_second", None)
        .await
        .expect("delete second entry");
    tokio::time::sleep(StdDuration::from_millis(30)).await;

    let after_delete = fixture.app.get("/articles/second-post").await;
    after_delete.assert_not_found();
    after_delete.assert_header("x-cache", "BYPASS");

    // 9. Scheduled publish timestamp caps cache expiry when sooner than TTL
    let now = Utc::now();
    let soon_publish = now + Duration::seconds(45);
    let mut scheduled_data = IndexMap::new();
    scheduled_data.insert(
        "title".to_owned(),
        FieldValue::String("Scheduled Soon".to_owned()),
    );
    let mut sched = UpsertEntryInput::new("articles", "scheduled-soon");
    sched.blueprint = Some("collections/articles/article".to_owned());
    sched.site = Some("default".to_owned());
    sched.status = EntryStatus::Published;
    sched.published_at = Some(soon_publish);
    sched.data = scheduled_data;
    fixture
        .state
        .content_store
        .upsert_entry(sched)
        .await
        .expect("upsert scheduled entry");

    let graph = fixture.state.content_store.load();
    let capped_exp = compute_cache_expiry(&graph, now, Duration::seconds(3600));
    assert!(
        (capped_exp - soon_publish).num_seconds().abs() <= 1,
        "expected expiry capped at scheduled publish time {soon_publish}, got {capped_exp}"
    );
}

// =============================================================================
// 2. Public Read-Only Content API (`/api/v1/content/*`) Tests
// =============================================================================

#[tokio::test]
async fn content_api_collections_single_entry_globals_navs_search_and_isolation() {
    let fixture = ContentFixture::build(false);

    // --- 2a. Collection listing: excludes drafts & future-dated, supports sort/pagination/taxonomy ---
    let list_resp = fixture
        .app
        .get("/api/v1/content/collections/articles?sort=title&dir=asc&per_page=2&page=1")
        .await;
    list_resp.assert_ok();
    list_resp.assert_header("cache-control", "public, max-age=0, must-revalidate");
    list_resp.assert_header("x-content-type-options", "nosniff");
    let list_body = list_resp.text();
    assert_no_filesystem_leaks(&list_body, fixture.dir.path());
    assert!(!list_body.contains("Secret Draft Post"));
    assert!(!list_body.contains("Future Launch Announcement"));

    let list_json: Value = list_resp.json();
    assert_eq!(list_json["collection"], "articles");
    assert_eq!(list_json["site"], "default");
    assert_eq!(list_json["meta"]["total"], 3);
    assert_eq!(list_json["meta"]["page"], 1);
    assert_eq!(list_json["meta"]["per_page"], 2);
    assert_eq!(list_json["meta"]["total_pages"], 2);
    assert_eq!(list_json["meta"]["has_prev"], false);
    assert_eq!(list_json["meta"]["has_next"], true);

    let items = list_json["data"].as_array().expect("data array");
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["title"], "Alpha Guide");
    assert_eq!(items[1]["title"], "Hello Stoke");

    // Page 2
    let page2_resp = fixture
        .app
        .get("/api/v1/content/collections/articles?sort=title&dir=asc&per_page=2&page=2")
        .await;
    page2_resp.assert_ok();
    let page2_json: Value = page2_resp.json();
    assert_eq!(page2_json["meta"]["has_prev"], true);
    assert_eq!(page2_json["meta"]["has_next"], false);
    assert_eq!(page2_json["data"].as_array().unwrap().len(), 1);
    assert_eq!(page2_json["data"][0]["title"], "Second Post");

    // Taxonomy filter (`tags=rust`): matches Alpha Guide & Hello Stoke (never draft/future)
    let tax_resp = fixture
        .app
        .get("/api/v1/content/collections/articles?taxonomy=tags&term=rust")
        .await;
    tax_resp.assert_ok();
    let tax_json: Value = tax_resp.json();
    assert_eq!(tax_json["meta"]["total"], 2);

    // Unknown collection -> 404 JSON
    let missing_col = fixture
        .app
        .get("/api/v1/content/collections/nonexistent")
        .await;
    missing_col.assert_not_found();
    let missing_col_json: Value = missing_col.json();
    assert_eq!(missing_col_json["error"], "collection_not_found");

    // --- 2b. Single entry by slug + related-entry draft stripping + term sanitization ---
    let entry_resp = fixture
        .app
        .get("/api/v1/content/collections/articles/hello-stoke")
        .await;
    entry_resp.assert_ok();
    let entry_body = entry_resp.text();
    assert_no_filesystem_leaks(&entry_body, fixture.dir.path());
    assert!(
        !entry_body.contains("art_draft") && !entry_body.contains("art_future"),
        "related draft/future entries leaked in single entry JSON: {entry_body}"
    );

    let entry_json: Value = entry_resp.json();
    assert_eq!(entry_json["data"]["id"], "art_hello");
    assert_eq!(entry_json["data"]["slug"], "hello-stoke");
    assert!(
        entry_json["data"]["body_html"]
            .as_str()
            .unwrap()
            .contains("<strong>Rust</strong>")
    );
    // Only `art_second` should survive in `fields.related`!
    let related = entry_json["data"]["fields"]["related"]
        .as_array()
        .expect("related array");
    assert_eq!(related.len(), 1);
    assert_eq!(related[0]["id"], "art_second");

    // Tags hydrated as clean PublicTerm without `source_path`
    let tags = entry_json["data"]["fields"]["tags"]
        .as_array()
        .expect("tags array");
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0]["slug"], "rust");
    assert!(tags[0].get("source_path").is_none());

    // Draft and future-dated single entry lookups strictly return 404
    fixture
        .app
        .get("/api/v1/content/collections/articles/secret-draft")
        .await
        .assert_not_found();
    fixture
        .app
        .get("/api/v1/content/collections/articles/future-launch")
        .await
        .assert_not_found();

    // --- 2c. Globals: public allowed (draft relations stripped), private blocked with 404 ---
    let global_resp = fixture.app.get("/api/v1/content/globals/site").await;
    global_resp.assert_ok();
    let global_body = global_resp.text();
    assert_no_filesystem_leaks(&global_body, fixture.dir.path());
    assert!(
        !global_body.contains("art_draft"),
        "draft related entry leaked inside global values: {global_body}"
    );
    let global_json: Value = global_resp.json();
    assert_eq!(global_json["data"]["handle"], "site");
    assert_eq!(global_json["data"]["values"]["tagline"], "Zero-JS speed");
    let featured = global_json["data"]["values"]["featured"]
        .as_array()
        .expect("featured entries array");
    assert_eq!(featured.len(), 1);
    assert_eq!(featured[0]["id"], "art_hello");

    for private_handle in [
        "_internal",
        "private_keys",
        "secret_flag",
        "hidden_flag",
        "bp_private",
        "does_not_exist",
    ] {
        let resp = fixture
            .app
            .get(format!("/api/v1/content/globals/{private_handle}"))
            .await;
        resp.assert_not_found();
        let body = resp.text();
        for secret_val in [
            "sk_live_internal",
            "secret_token_123",
            "flag_secret",
            "hidden_secret",
            "bp_secret_val",
        ] {
            assert!(
                !body.contains(secret_val),
                "private global leaked '{secret_val}': {body}"
            );
        }
    }

    // --- 2d. Navs: recursively filters out draft, future-dated, and missing entry nodes ---
    let nav_resp = fixture.app.get("/api/v1/content/navs/main").await;
    nav_resp.assert_ok();
    let nav_body = nav_resp.text();
    assert_no_filesystem_leaks(&nav_body, fixture.dir.path());
    for forbidden in [
        "Nested Draft",
        "Top Draft",
        "Under Draft",
        "Future Launch",
        "Missing Entry",
        "art_draft",
        "art_future",
    ] {
        assert!(
            !nav_body.contains(forbidden),
            "nav leaked unpublished node '{forbidden}': {nav_body}"
        );
    }

    let nav_json: Value = nav_resp.json();
    let nav_items = nav_json["data"]["items"].as_array().expect("nav items");
    assert_eq!(nav_items.len(), 2);
    assert_eq!(nav_items[0]["title"], "Hello");
    assert_eq!(nav_items[0]["url"], "/articles/hello-stoke");
    let nav_children = nav_items[0]["children"].as_array().unwrap();
    assert_eq!(nav_children.len(), 1);
    assert_eq!(nav_children[0]["title"], "Second");
    assert_eq!(nav_children[0]["url"], "/articles/second-post");
    assert_eq!(nav_items[1]["title"], "External Docs");
    assert_eq!(nav_items[1]["url"], "https://example.com/docs");

    fixture
        .app
        .get("/api/v1/content/navs/nonexistent")
        .await
        .assert_not_found();

    // --- 2e. Search: published-only, XSS-safe `<mark>` snippets, empty query handling ---
    let search_resp = fixture
        .app
        .get("/api/v1/content/search?q=rust+safety")
        .await;
    search_resp.assert_ok();
    let search_body = search_resp.text();
    assert_no_filesystem_leaks(&search_body, fixture.dir.path());
    let search_json: Value = search_resp.json();
    assert_eq!(search_json["meta"]["total"], 1);
    let hit = &search_json["data"][0];
    assert_eq!(hit["id"], "art_hello");
    let snippet = hit["snippet"].as_str().expect("snippet string");
    assert!(
        snippet.contains("<mark>"),
        "expected <mark> highlight: {snippet}"
    );
    assert!(
        !snippet.contains("<script>"),
        "XSS payload was not escaped in search snippet: {snippet}"
    );
    assert!(
        snippet.contains("&lt;script&gt;"),
        "expected escaped script tag in snippet: {snippet}"
    );

    // Searching directly for unique draft or future tokens yields 0 results
    for secret_term in ["zebra_secret_token", "future_embargo_token"] {
        let resp = fixture
            .app
            .get(format!("/api/v1/content/search?q={secret_term}"))
            .await;
        resp.assert_ok();
        let json: Value = resp.json();
        assert_eq!(
            json["meta"]["total"], 0,
            "unpublished entry leaked for search query '{secret_term}'"
        );
    }

    // Empty/whitespace search returns empty list cleanly
    let empty_search = fixture.app.get("/api/v1/content/search?q=%20%20").await;
    empty_search.assert_ok();
    let empty_json: Value = empty_search.json();
    assert_eq!(empty_json["meta"]["total"], 0);
    assert!(empty_json["data"].as_array().unwrap().is_empty());

    // Nonexistent collection search short-circuits to empty 200 OK cleanly
    let empty_col_search = fixture
        .app
        .get("/api/v1/content/search?q=rust&collection=nonexistent&mode=hybrid")
        .await;
    empty_col_search.assert_ok();
    let empty_col_json: Value = empty_col_search.json();
    assert_eq!(empty_col_json["meta"]["total"], 0);
    assert!(empty_col_json["data"].as_array().unwrap().is_empty());
}

// =============================================================================
// 3. SSRF-Safe WebhookDispatcher, HMAC Signing & Backoff Retry Tests
// =============================================================================

#[derive(Debug, Clone)]
struct RecordedWebhookRequest {
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn spawn_mock_webhook_server(
    statuses: Vec<(u16, Option<&'static str>)>,
) -> (
    String,
    Arc<AsyncMutex<Vec<RecordedWebhookRequest>>>,
    Arc<AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback mock webhook listener");
    let addr = listener.local_addr().expect("listener local addr");
    let recorded = Arc::new(AsyncMutex::new(Vec::new()));
    let hit_count = Arc::new(AtomicUsize::new(0));

    let recorded_clone = Arc::clone(&recorded);
    let hit_count_clone = Arc::clone(&hit_count);

    let handle = tokio::spawn(async move {
        let total_expected = statuses.len();
        for _ in 0..total_expected {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let idx = hit_count_clone.fetch_add(1, Ordering::SeqCst);
            let (status, location) = statuses.get(idx).copied().unwrap_or((200, None));

            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;

            loop {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let header_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in header_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_length = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && buf.len() >= end + content_length
                {
                    break;
                }
            }

            if let Some(end) = header_end {
                let header_str = String::from_utf8_lossy(&buf[..end - 4]);
                let mut headers = HashMap::new();
                for line in header_str.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
                    }
                }
                let body = buf[end..buf.len().min(end + content_length)].to_vec();
                recorded_clone
                    .lock()
                    .await
                    .push(RecordedWebhookRequest { headers, body });
            }

            let reason = match status {
                200 => "OK",
                302 => "Found",
                400 => "Bad Request",
                503 => "Service Unavailable",
                _ => "Status",
            };
            let mut resp = format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 2\r\n");
            if let Some(loc) = location {
                resp.push_str(&format!("Location: {loc}\r\n"));
            }
            resp.push_str("Connection: close\r\n\r\nok");
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    (
        format!("http://127.0.0.1:{}/webhook", addr.port()),
        recorded,
        hit_count,
        handle,
    )
}

#[tokio::test]
async fn webhook_dispatcher_enforces_ssrf_blocklist_on_all_cidrs() {
    let default_dispatcher = WebhookDispatcher::new(Vec::new(), WebhookDispatcherConfig::default());
    let loopback_dispatcher = WebhookDispatcher::new(
        Vec::new(),
        WebhookDispatcherConfig::default().with_allow_loopback_for_tests(true),
    );

    let all_blocked_default = [
        "http://127.0.0.1:8080/hook",
        "http://10.0.0.1/hook",
        "http://172.16.0.1/hook",
        "http://192.168.1.1/hook",
        "http://169.254.169.254/latest/meta-data/",
        "http://[::1]:8080/hook",
        "http://[fc00::1]/hook",
        "http://[fe80::1]/hook",
        "http://[::ffff:169.254.169.254]/latest/meta-data/",
        "file:///etc/passwd",
    ];

    for url in all_blocked_default {
        let ep = WebhookEndpoint {
            id: "ssrf-test".to_owned(),
            url: url.to_owned(),
            secret: "secret".to_owned(),
            events: vec!["*".to_owned()],
            enabled: true,
            timeout_ms: Some(1000),
            max_retries: Some(2),
            coalesce_seconds: None,
        };
        let err = default_dispatcher
            .deliver_to_endpoint(&ep, "entry.published", &json!({ "entry_id": "e1" }))
            .await
            .expect_err(&format!("expected SSRF block for {url}"));
        assert!(
            matches!(err, WebhookError::SsrfBlocked { .. }),
            "expected SsrfBlocked for {url}, got {err:?}"
        );
    }

    // Even with allow_loopback_for_tests(true), non-loopback private/metadata CIDRs MUST remain blocked!
    for still_blocked in [
        "http://10.0.0.1/hook",
        "http://172.16.0.1/hook",
        "http://192.168.1.1/hook",
        "http://169.254.169.254/latest/meta-data/",
        "http://[fc00::1]/hook",
        "http://[fe80::1]/hook",
        "http://[::ffff:169.254.169.254]/latest/meta-data/",
    ] {
        let ep = WebhookEndpoint {
            id: "ssrf-loopback-mode".to_owned(),
            url: still_blocked.to_owned(),
            secret: "secret".to_owned(),
            events: vec!["*".to_owned()],
            enabled: true,
            timeout_ms: Some(1000),
            max_retries: Some(0),
            coalesce_seconds: None,
        };
        let err = loopback_dispatcher
            .deliver_to_endpoint(&ep, "entry.published", &json!({ "entry_id": "e1" }))
            .await
            .expect_err(&format!(
                "expected non-loopback CIDR {still_blocked} to remain blocked"
            ));
        assert!(matches!(err, WebhookError::SsrfBlocked { .. }));
    }
}

#[tokio::test]
async fn webhook_dispatcher_delivers_signed_store_event_and_retries_503_with_backoff() {
    let fixture = ContentFixture::build(false);
    let secret = "whsec_integration_test_secret";

    // --- 3a. StoreEvent listener triggers signed POST on ContentStore::upsert_entry ---
    let (url_ok, recorded_ok, _hits_ok, server_ok) =
        spawn_mock_webhook_server(vec![(200, None)]).await;

    let endpoint = WebhookEndpoint {
        id: "local-receiver".to_owned(),
        url: url_ok,
        secret: secret.to_owned(),
        events: vec!["entry.published".to_owned()],
        enabled: true,
        timeout_ms: Some(3000),
        max_retries: Some(2),
        coalesce_seconds: None,
    };
    let dispatcher = Arc::new(WebhookDispatcher::new(
        vec![endpoint],
        WebhookDispatcherConfig::default()
            .with_allow_loopback_for_tests(true)
            .with_base_backoff(StdDuration::from_millis(15)),
    ));
    let _listener = WebhookDispatcher::spawn_listener(
        Arc::clone(&dispatcher),
        Arc::clone(&fixture.state.content_store),
    );

    let mut data = IndexMap::new();
    data.insert(
        "title".to_owned(),
        FieldValue::String("Webhook Triggered Post".to_owned()),
    );
    let mut upsert = UpsertEntryInput::new("articles", "webhook-triggered");
    upsert.blueprint = Some("collections/articles/article".to_owned());
    upsert.site = Some("default".to_owned());
    upsert.status = EntryStatus::Published;
    upsert.published_at = Some(Utc::now() - Duration::seconds(5));
    upsert.data = data;
    upsert.body_markdown = Some("Body content.".to_owned());

    fixture
        .state
        .content_store
        .upsert_entry(upsert)
        .await
        .expect("upsert published entry");

    tokio::time::timeout(StdDuration::from_secs(5), server_ok)
        .await
        .expect("mock server should receive webhook promptly")
        .expect("server task completed");

    let reqs = recorded_ok.lock().await;
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(
        req.headers
            .get(&HEADER_WEBHOOK_EVENT.to_ascii_lowercase())
            .map(String::as_str),
        Some("entry.published")
    );
    let delivery_id = req
        .headers
        .get(&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase())
        .expect("X-Stoke-Delivery header");
    assert_eq!(delivery_id.len(), 26, "expected ULID delivery ID");

    let ts: i64 = req
        .headers
        .get(&HEADER_WEBHOOK_TIMESTAMP.to_ascii_lowercase())
        .expect("X-Stoke-Timestamp header")
        .parse()
        .expect("numeric unix timestamp");
    let sig = req
        .headers
        .get(&HEADER_WEBHOOK_SIGNATURE.to_ascii_lowercase())
        .expect("X-Stoke-Signature-256 header");

    assert!(
        verify_webhook_signature(secret, ts, &req.body, sig),
        "HMAC-SHA256 webhook signature verification failed"
    );

    let body_str = String::from_utf8(req.body.clone()).expect("utf8 body");
    assert!(
        !body_str.contains("source_path"),
        "webhook leaked source_path: {body_str}"
    );
    let payload: Value = serde_json::from_str(&body_str).expect("valid json payload");
    assert_eq!(payload["event"], "entry.published");
    assert_eq!(payload["delivery_id"], delivery_id.as_str());
    assert_eq!(payload["data"]["slug"], "webhook-triggered");
    assert_eq!(payload["data"]["collection"], "articles");
    assert_eq!(payload["data"]["uri"], "/articles/webhook-triggered");

    // --- 3b. Exponential backoff retry on transient HTTP 503 -> 503 -> 200 ---
    let (url_retry, recorded_retry, hits_retry, server_retry) =
        spawn_mock_webhook_server(vec![(503, None), (503, None), (200, None)]).await;

    let retry_ep = WebhookEndpoint {
        id: "flaky-receiver".to_owned(),
        url: url_retry,
        secret: secret.to_owned(),
        events: vec!["entry.published".to_owned()],
        enabled: true,
        timeout_ms: Some(3000),
        max_retries: Some(3),
        coalesce_seconds: None,
    };
    let retry_dispatcher = WebhookDispatcher::new(
        vec![retry_ep.clone()],
        WebhookDispatcherConfig::default()
            .with_allow_loopback_for_tests(true)
            .with_base_backoff(StdDuration::from_millis(20)),
    );

    let started = std::time::Instant::now();
    let outcome = retry_dispatcher
        .deliver_to_endpoint(
            &retry_ep,
            "entry.published",
            &json!({ "entry_id": "e_retry" }),
        )
        .await
        .expect("delivery should succeed on 3rd attempt");
    let elapsed = started.elapsed();

    server_retry.await.expect("retry mock server finished");
    assert_eq!(outcome.attempts, 3);
    assert_eq!(outcome.status_code, 200);
    assert_eq!(hits_retry.load(Ordering::SeqCst), 3);
    // Backoff: attempt 0 -> 20ms, attempt 1 -> 40ms => total >= 50ms
    assert!(
        elapsed >= StdDuration::from_millis(50),
        "expected exponential backoff delay >= 50ms, elapsed={elapsed:?}"
    );

    let retry_reqs = recorded_retry.lock().await;
    assert_eq!(retry_reqs.len(), 3);
    let d0 = &retry_reqs[0].headers[&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase()];
    let d1 = &retry_reqs[1].headers[&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase()];
    let d2 = &retry_reqs[2].headers[&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase()];
    assert_eq!(d0, d1);
    assert_eq!(d1, d2);

    // --- 3c. Non-retryable 400 and 302 redirect to metadata IP (never retried, never followed) ---
    let (url_redirect, _rec_redir, hits_redir, server_redir) = spawn_mock_webhook_server(vec![(
        302,
        Some("http://169.254.169.254/latest/meta-data/"),
    )])
    .await;
    let redir_ep = WebhookEndpoint {
        id: "redirect-receiver".to_owned(),
        url: url_redirect,
        secret: secret.to_owned(),
        events: vec!["*".to_owned()],
        enabled: true,
        timeout_ms: Some(2000),
        max_retries: Some(3),
        coalesce_seconds: None,
    };
    let redir_err = retry_dispatcher
        .deliver_to_endpoint(
            &redir_ep,
            "entry.published",
            &json!({ "entry_id": "e_redir" }),
        )
        .await
        .expect_err("302 redirect must fail without following or retrying");
    server_redir.await.expect("redirect mock server finished");
    assert_eq!(hits_redir.load(Ordering::SeqCst), 1);
    assert!(matches!(
        redir_err,
        WebhookError::DeliveryFailed {
            attempts: 1,
            status_code: Some(302),
            ..
        }
    ));
}

#[tokio::test]
async fn queued_webhooks_deduplicate_deploy_hooks_and_coalesce_via_on_finish_for() {
    let dir = TempDir::new().expect("temp workspace");
    fs::create_dir_all(dir.path().join("content/collections/articles")).unwrap();
    fs::write(
        dir.path()
            .join("content/collections/articles/collection.yaml"),
        "title: Articles\nhandle: articles\nroute: \"/articles/{slug}\"\n",
    )
    .unwrap();
    let endpoints = vec![
        WebhookEndpoint {
            id: "audit-hook".to_owned(),
            url: "https://hooks.example.com/audit".to_owned(),
            secret: "whsec_do_not_serialize_audit".to_owned(),
            events: vec!["entry.published".to_owned()],
            enabled: true,
            timeout_ms: Some(3000),
            max_retries: Some(2),
            coalesce_seconds: None,
        },
        WebhookEndpoint {
            id: "vercel-rebuild".to_owned(),
            url: "https://hooks.example.com/deploy".to_owned(),
            secret: "whsec_do_not_serialize_deploy".to_owned(),
            events: vec!["entry.*".to_owned()],
            enabled: true,
            timeout_ms: Some(5000),
            max_retries: Some(2),
            coalesce_seconds: Some(30),
        },
        WebhookEndpoint {
            id: "disabled-hook".to_owned(),
            url: "https://hooks.example.com/off".to_owned(),
            secret: "whsec_disabled".to_owned(),
            events: vec!["*".to_owned()],
            enabled: false,
            timeout_ms: None,
            max_retries: None,
            coalesce_seconds: None,
        },
    ];
    let dispatcher = WebhookDispatcher::new(endpoints, WebhookDispatcherConfig::default());
    let dispatched_deploy_ids: Arc<tokio::sync::Mutex<Vec<String>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let dispatched_deploy_ids_listener = Arc::clone(&dispatched_deploy_ids);

    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:dGVzdC1zdG9rZS13ZWJob29rLXF1ZXVlLWtleS0zMmI="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .with_services({
            let disp = dispatcher.clone();
            move |services| {
                services.instance(disp);
            }
        })
        .with_events(move |events, _| {
            let captured = Arc::clone(&dispatched_deploy_ids_listener);
            events.listen(move |evt: laravel::event::Event<WebhookDispatched>| {
                let captured = Arc::clone(&captured);
                async move {
                    captured.lock().await.extend(evt.delivery_ids.clone());
                }
            });
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.post(
                    "/test/bulk-webhooks",
                    async |disp: laravel::container::Inject<WebhookDispatcher>| -> laravel::Result<String> {
                        let mut deferred_count = 0usize;
                        for generation in 1..=4 {
                            let res = disp
                                .enqueue_event(
                                    "entry.published",
                                    json!({ "generation": generation }),
                                )
                                .await?;
                            deferred_count += res.iter().filter(|d| d.deferred_to_finish).count();
                        }
                        Ok(deferred_count.to_string())
                    },
                );
                route.post(
                    "/test/store-bulk-saves",
                    async |state: laravel::container::Inject<AppState>| -> laravel::Result<String> {
                        for idx in 1..=3 {
                            state
                                .content_store
                                .upsert_entry(UpsertEntryInput {
                                    id: None,
                                    collection: "articles".to_owned(),
                                    blueprint: None,
                                    site: None,
                                    origin_id: None,
                                    slug: format!("batch-post-{idx}"),
                                    status: EntryStatus::Published,
                                    published_at: None,
                                    updated_at: None,
                                    updated_by: None,
                                    data: IndexMap::from([(
                                        "title".to_owned(),
                                        FieldValue::String(format!("Batch Post {idx}")),
                                    )]),
                                    body_markdown: Some(format!("Body {idx}")),
                                    expected_etag: None,
                                    coercion_options: Default::default(),
                                })
                                .await
                                .map_err(|err| std::io::Error::other(err.to_string()))?;
                        }
                        Ok("ok".to_owned())
                    },
                );
            });
        })
        .create();

    // 1. Burst enqueue inside `app.scope` deduplicates `DeliverDeployWebhookJob` via `unique_for`.
    app.scope(async || {
        let fake = laravel::queue::fake();
        let disp = laravel::resolve::<WebhookDispatcher>()
            .await
            .expect("dispatcher");

        // Unmatched event dispatches nothing.
        let none = disp
            .enqueue_event("taxonomy.unknown", json!({}))
            .await
            .expect("unmatched event");
        assert!(none.is_empty());

        for idx in 1..=5 {
            disp.enqueue_event("entry.published", json!({ "seq": idx }))
                .await
                .expect("enqueue published");
        }

        // Standard endpoint receives all 5 jobs; deploy hook collapses to 1 unique delayed job.
        fake.assert_pushed_times::<DeliverWebhookJob>(5);
        fake.assert_pushed_times::<DeliverDeployWebhookJob>(1);

        let std_jobs = fake.pushed::<DeliverWebhookJob>();
        assert!(
            std_jobs
                .iter()
                .all(|j| j.queue() == "webhooks" && j.endpoint_id == "audit-hook")
        );

        let deploy_jobs = fake.pushed::<DeliverDeployWebhookJob>();
        assert_eq!(deploy_jobs[0].queue(), "webhooks");
        assert_eq!(deploy_jobs[0].endpoint_id, "vercel-rebuild");
        assert_eq!(deploy_jobs[0].delay(), StdDuration::from_secs(30));

        // Verify secrets are NEVER present on queued job structs.
        let debug_std = format!("{:?}", *std_jobs[0]);
        let debug_deploy = format!("{:?}", *deploy_jobs[0]);
        assert!(!debug_std.contains("whsec_do_not_serialize_audit"));
        assert!(!debug_deploy.contains("whsec_do_not_serialize_deploy"));
    })
    .await;

    // 2. Multiple mutations inside one HTTP request coalesce deploy dispatch via `context::on_finish_for`
    //    so only the final payload (`generation = 4`) is flushed once the request completes, and
    //    `WebhookDispatched` emits ONLY the winning delivery_id (4 standard + 1 deploy = 5 total).
    app.scope(async || {
        dispatched_deploy_ids.lock().await.clear();
        let fake = laravel::queue::fake();
        let resp = app.post("/test/bulk-webhooks").await;
        resp.assert_ok();
        assert_eq!(resp.text(), "4");

        fake.assert_pushed_times::<DeliverWebhookJob>(4);
        fake.assert_pushed_times::<DeliverDeployWebhookJob>(1);
        let deploy = fake.pushed::<DeliverDeployWebhookJob>();
        assert_eq!(deploy[0].data["generation"], 4);

        let emitted_ids = dispatched_deploy_ids.lock().await.clone();
        assert_eq!(
            emitted_ids.len(),
            5,
            "WebhookDispatched must omit superseded on_finish_for deploy callbacks"
        );
        assert!(emitted_ids.contains(&deploy[0].delivery_id));
    })
    .await;

    // 3. Real production `ContentStore::upsert_entry` inside an HTTP request routes through
    //    `attach_store_hook` -> `context::on_finish_for`, coalescing 3 saves into 1 deploy job
    //    carrying the final entry (`batch-post-3`) while dispatching all 3 standard jobs.
    app.scope(async || {
        let fake = laravel::queue::fake();
        let resp = app.post("/test/store-bulk-saves").await;
        resp.assert_ok();

        fake.assert_pushed_times::<DeliverWebhookJob>(3);
        fake.assert_pushed_times::<DeliverDeployWebhookJob>(1);
        let deploy = fake.pushed::<DeliverDeployWebhookJob>();
        assert_eq!(deploy[0].data["slug"], "batch-post-3");
    })
    .await;

    // 4. Dropping `app` must release `ContentStore` cleanly (zero `Context` Arc reference cycle).
    let weak_store = app
        .scope(async || {
            let state = laravel::resolve::<AppState>().await.expect("state");
            Arc::downgrade(&state.content_store)
        })
        .await;
    drop(app);
    tokio::task::yield_now().await;
    assert!(
        weak_store.upgrade().is_none(),
        "active webhook hook must not form a Context -> ContentStore Arc leak cycle"
    );
}

#[tokio::test]
async fn queued_webhook_worker_persists_job_processed_delivery_telemetry_and_blocks_ssrf() {
    let dir = TempDir::new().expect("temp workspace");
    let secret = "whsec_super_secret_worker_key";

    let (ok_url, recorded, _hits, server_ok) = spawn_mock_webhook_server(vec![(200, None)]).await;
    let (retry_url, retry_recorded, _retry_hits, server_retry) =
        spawn_mock_webhook_server(vec![(503, None), (200, None)]).await;
    let endpoints = vec![
        WebhookEndpoint {
            id: "loopback-ok".to_owned(),
            url: ok_url,
            secret: secret.to_owned(),
            events: vec!["entry.published".to_owned()],
            enabled: true,
            timeout_ms: Some(3000),
            max_retries: Some(2),
            coalesce_seconds: None,
        },
        WebhookEndpoint {
            id: "loopback-retry".to_owned(),
            url: retry_url,
            secret: secret.to_owned(),
            events: vec!["global.saved".to_owned()],
            enabled: true,
            timeout_ms: Some(3000),
            max_retries: Some(3),
            coalesce_seconds: None,
        },
        WebhookEndpoint {
            id: "ssrf-metadata".to_owned(),
            url: "http://169.254.169.254/latest/meta-data/".to_owned(),
            secret: secret.to_owned(),
            events: vec!["entry.deleted".to_owned()],
            enabled: true,
            timeout_ms: Some(2000),
            max_retries: Some(3),
            coalesce_seconds: None,
        },
    ];
    let dispatcher = WebhookDispatcher::new(
        endpoints,
        WebhookDispatcherConfig::default().with_allow_loopback_for_tests(true),
    );
    let recorded_events = Arc::new(AtomicUsize::new(0));
    let recorded_events_listener = Arc::clone(&recorded_events);

    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS13ZWJob29rLXdvcmtlci1rZXktMzI=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "database"),
            ("CACHE_STORE", "database"),
        ])
        .with_services(move |services| {
            services.instance(dispatcher);
        })
        .with_events(move |events, _| {
            let counter = Arc::clone(&recorded_events_listener);
            events.listen(
                move |_evt: laravel::event::Event<WebhookDeliveryRecorded>| {
                    let counter = Arc::clone(&counter);
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                    }
                },
            );
        })
        .create();
    app.command("migrate --force").await.assert_successful();

    // 1. Enqueue successful webhook to `database` queue, verify secret is absent from `jobs` SQL table.
    let ok_delivery_id = app
        .scope(async || {
            let disp = laravel::resolve::<WebhookDispatcher>()
                .await
                .expect("dispatcher");
            let dispatches = disp
                .enqueue_event("entry.published", json!({ "slug": "queued-post" }))
                .await
                .expect("enqueue ok webhook");
            assert_eq!(dispatches.len(), 1);

            let payloads: Vec<String> = laravel::db::query!("SELECT payload FROM jobs")
                .select_as::<(String,)>()
                .await
                .expect("read jobs")
                .into_iter()
                .map(|(p,)| p)
                .collect();
            assert_eq!(payloads.len(), 1);
            assert!(
                !payloads[0].contains(secret),
                "webhook HMAC secret MUST NEVER be serialized into the SQL jobs table"
            );

            dispatches[0].delivery_id.clone()
        })
        .await;

    // Run real queue worker (`--once`) to execute `DeliverWebhookJob` and fire `JobProcessed`.
    app.command("queue:work --queue=webhooks --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    tokio::time::timeout(StdDuration::from_secs(5), server_ok)
        .await
        .expect("mock server received queued webhook")
        .expect("server completed");

    {
        let reqs = recorded.lock().await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].headers[&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase()],
            ok_delivery_id
        );
    }

    // Confirm `JobProcessed` listener recorded `webhook_deliveries` row with HTTP 200.
    app.scope(async || {
        let row = WebhookDelivery::query()
            .filter(WebhookDelivery::delivery_id.eq(&ok_delivery_id))
            .first()
            .await
            .expect("query webhook_deliveries")
            .expect("delivery row recorded by JobProcessed");
        assert_eq!(row.endpoint_id, "loopback-ok");
        assert_eq!(row.event, "entry.published");
        assert_eq!(row.status, "delivered");
        assert_eq!(row.http_status, Some(200));
        assert_eq!(row.attempts, 1);
        assert!(row.error_message.is_none());
        assert!(row.completed_at.is_some());
        assert!(row.job_id.is_some());
    })
    .await;

    // 2. Enqueue SSRF-blocked webhook -> worker fails immediately without retrying and records error.
    let ssrf_delivery_id = app
        .scope(async || {
            let disp = laravel::resolve::<WebhookDispatcher>()
                .await
                .expect("dispatcher");
            let dispatches = disp
                .enqueue_event("entry.deleted", json!({ "slug": "blocked" }))
                .await
                .expect("enqueue ssrf webhook");
            assert_eq!(dispatches.len(), 1);
            dispatches[0].delivery_id.clone()
        })
        .await;

    app.command("queue:work --queue=webhooks --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    app.scope(async || {
        let row = WebhookDelivery::query()
            .filter(WebhookDelivery::delivery_id.eq(&ssrf_delivery_id))
            .first()
            .await
            .expect("query ssrf delivery")
            .expect("ssrf failure row recorded by JobProcessed");
        assert_eq!(row.endpoint_id, "ssrf-metadata");
        assert_eq!(row.status, "failed");
        assert_eq!(
            row.attempts, 1,
            "SSRF rejection must fail immediately without retry"
        );
        assert!(row.completed_at.is_some());
        let err = row.error_message.as_deref().unwrap_or_default();
        assert!(
            err.contains("SSRF") || err.contains("blocked"),
            "expected SSRF error message, got: {err}"
        );
        assert!(!err.contains(secret));

        // Zero remaining pending jobs on the queue (SSRF job was failed permanently, not released).
        let remaining_jobs: i64 = laravel::db::query!("SELECT COUNT(*) FROM jobs")
            .scalar()
            .await
            .expect("count jobs")
            .unwrap_or(0);
        assert_eq!(remaining_jobs, 0);
    })
    .await;

    // 3. Transient HTTP 503 transitions `webhook_deliveries` from `retrying` (attempt 1) to
    //    `delivered` (attempt 2) after backoff, clearing `error_message` and updating `http_status`.
    let retry_delivery_id = app
        .scope(async || {
            let disp = laravel::resolve::<WebhookDispatcher>()
                .await
                .expect("dispatcher");
            let dispatches = disp
                .enqueue_event("global.saved", json!({ "handle": "site_settings" }))
                .await
                .expect("enqueue retry webhook");
            assert_eq!(dispatches.len(), 1);
            dispatches[0].delivery_id.clone()
        })
        .await;

    // Attempt 1 -> HTTP 503 -> released for retry.
    app.command("queue:work --queue=webhooks --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    app.scope(async || {
        let row = WebhookDelivery::query()
            .filter(WebhookDelivery::delivery_id.eq(&retry_delivery_id))
            .first()
            .await
            .expect("query retry delivery")
            .expect("retrying row recorded by JobProcessed");
        assert_eq!(row.endpoint_id, "loopback-retry");
        assert_eq!(row.status, "retrying");
        assert_eq!(row.http_status, Some(503));
        assert_eq!(row.attempts, 1);
        assert!(row.completed_at.is_none());
        assert!(
            row.error_message
                .as_deref()
                .unwrap_or_default()
                .contains("503")
        );
    })
    .await;

    // Advance clock past the 5s first backoff and execute attempt 2 -> HTTP 200.
    app.travel(laravel::time::ToSpan::seconds(10));
    app.command("queue:work --queue=webhooks --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    tokio::time::timeout(StdDuration::from_secs(5), server_retry)
        .await
        .expect("mock retry server completed both attempts")
        .expect("retry server task finished");

    {
        let reqs = retry_recorded.lock().await;
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0].headers[&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase()],
            retry_delivery_id
        );
        assert_eq!(
            reqs[1].headers[&HEADER_WEBHOOK_DELIVERY.to_ascii_lowercase()],
            retry_delivery_id
        );
    }

    app.scope(async || {
        let row = WebhookDelivery::query()
            .filter(WebhookDelivery::delivery_id.eq(&retry_delivery_id))
            .first()
            .await
            .expect("query delivered retry row")
            .expect("updated delivered row");
        assert_eq!(row.status, "delivered");
        assert_eq!(row.http_status, Some(200));
        assert_eq!(row.attempts, 2);
        assert!(row.completed_at.is_some());
        assert!(row.error_message.is_none());
    })
    .await;

    assert_eq!(
        recorded_events.load(Ordering::SeqCst),
        4,
        "WebhookDeliveryRecorded listener should have fired for all 4 processed job attempts"
    );
}

#[tokio::test]
async fn queued_deploy_webhook_retains_trailing_edge_edit_during_in_flight_delivery_and_flushes_scope_hooks()
 {
    let dir = TempDir::new().expect("temp workspace");
    fs::create_dir_all(dir.path().join("content/collections/articles")).unwrap();
    fs::write(
        dir.path()
            .join("content/collections/articles/collection.yaml"),
        "title: Articles\nhandle: articles\nroute: \"/articles/{slug}\"\n",
    )
    .unwrap();

    // Controlled mock server: holds the 1st deploy POST open until signaled so we can trigger a
    // 2nd edit deterministically while the 1st deploy job is in-flight, then accepts the 2nd POST.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind trailing-edge mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let received_bodies: Arc<AsyncMutex<Vec<Value>>> = Arc::new(AsyncMutex::new(Vec::new()));
    let received_bodies_srv = Arc::clone(&received_bodies);
    let (in_flight_tx, in_flight_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

    let server_task = tokio::spawn(async move {
        let mut in_flight_tx = Some(in_flight_tx);
        let mut release_rx = Some(release_rx);
        for req_idx in 0..2 {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut header_end = None;
            let mut content_length = 0usize;
            loop {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(pos + 4);
                    let header_str = String::from_utf8_lossy(&buf[..pos]);
                    for line in header_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                        {
                            content_length = v.trim().parse::<usize>().unwrap_or(0);
                        }
                    }
                }
                if let Some(end) = header_end
                    && buf.len() >= end + content_length
                {
                    break;
                }
            }
            if let Some(end) = header_end {
                let body = &buf[end..buf.len().min(end + content_length)];
                if let Ok(parsed) = serde_json::from_slice::<Value>(body) {
                    received_bodies_srv.lock().await.push(parsed);
                }
            }

            if req_idx == 0 {
                if let Some(tx) = in_flight_tx.take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.take() {
                    let _ = rx.await;
                }
            }

            let resp = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    let endpoints = vec![WebhookEndpoint {
        id: "vercel-deploy".to_owned(),
        url: format!("http://127.0.0.1:{}/deploy", addr.port()),
        secret: "whsec_trailing_edge_secret".to_owned(),
        events: vec!["entry.published".to_owned()],
        enabled: true,
        timeout_ms: Some(3000),
        max_retries: Some(1),
        coalesce_seconds: Some(2),
    }];
    let dispatcher = WebhookDispatcher::new(
        endpoints,
        WebhookDispatcherConfig::default().with_allow_loopback_for_tests(true),
    );
    let dispatched_ids: Arc<AsyncMutex<Vec<String>>> = Arc::new(AsyncMutex::new(Vec::new()));
    let dispatched_ids_listener = Arc::clone(&dispatched_ids);

    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS10cmFpbGluZy1lZGdlLWtleS0zMmI=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "database"),
            ("CACHE_STORE", "database"),
        ])
        .with_services(move |services| {
            services.instance(dispatcher);
        })
        .with_events(move |events, _| {
            let captured = Arc::clone(&dispatched_ids_listener);
            events.listen(move |evt: laravel::event::Event<WebhookDispatched>| {
                let captured = Arc::clone(&captured);
                async move {
                    captured.lock().await.extend(evt.delivery_ids.clone());
                }
            });
        })
        .create();
    app.command("migrate --force").await.assert_successful();

    // 1. Trigger Edit #1 via non-request `app.scope` `ContentStore::upsert_entry` to verify
    //    `attach_store_hook` flushes synchronously via `on_finish_for` before the scope exits.
    app.scope(async || {
        let state = laravel::resolve::<AppState>().await.expect("state");
        state
            .content_store
            .upsert_entry(UpsertEntryInput {
                id: None,
                collection: "articles".to_owned(),
                blueprint: None,
                site: None,
                origin_id: None,
                slug: "edit-1".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                updated_by: None,
                data: IndexMap::from([(
                    "title".to_owned(),
                    FieldValue::String("Edit One".to_owned()),
                )]),
                body_markdown: Some("First body".to_owned()),
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .expect("upsert edit-1");
    })
    .await;

    // Immediately after `app.scope` returns (zero sleep!), Job #1 MUST already be in `jobs`.
    app.scope(async || {
        let count: i64 = laravel::db::query!("SELECT COUNT(*) FROM jobs")
            .scalar()
            .await
            .expect("count jobs")
            .unwrap_or(0);
        assert_eq!(
            count, 1,
            "non-request scope mutation must flush webhook enqueue via on_finish_for before exiting"
        );
    })
    .await;
    assert_eq!(dispatched_ids.lock().await.len(), 1);

    // 2. Advance past coalesce delay and start worker for Job #1.
    app.travel(laravel::time::ToSpan::seconds(5));
    let app_for_worker = app.clone();
    let worker_task = tokio::spawn(async move {
        app_for_worker
            .command("queue:work --queue=webhooks --max-jobs=1 --stop-when-empty")
            .await
            .assert_successful();
    });

    // Wait until Job #1's HTTP POST reaches the mock server (confirmed in-flight).
    tokio::time::timeout(StdDuration::from_secs(5), in_flight_rx)
        .await
        .expect("Job #1 should start HTTP delivery")
        .expect("in-flight signal");

    // 3. Publish Edit #2 WHILE Job #1 is in-flight -> retained without phantom `WebhookDispatched`.
    app.scope(async || {
        let disp = laravel::resolve::<WebhookDispatcher>()
            .await
            .expect("dispatcher");
        let res = disp
            .enqueue_event("entry.published", json!({ "slug": "edit-2" }))
            .await
            .expect("enqueue edit-2 while in-flight");
        assert_eq!(res.len(), 1);
        assert!(res[0].coalesced);
        assert!(
            res[0].job_id.is_none(),
            "in-flight deploy trigger must defer to trailing-edge re-dispatch"
        );
    })
    .await;
    assert_eq!(
        dispatched_ids.lock().await.len(),
        1,
        "in-flight coalesced edit must not emit a phantom WebhookDispatched"
    );

    // 4. Release Job #1 HTTP response -> worker settles Job #1, releases unique lock, and
    //    `on_webhook_job_processed` re-dispatches the trailing-edge follow-up job for `edit-2`!
    let _ = release_tx.send(());
    tokio::time::timeout(StdDuration::from_secs(5), worker_task)
        .await
        .expect("worker #1 finishes promptly")
        .expect("worker #1 task succeeded");
    assert_eq!(
        dispatched_ids.lock().await.len(),
        2,
        "trailing-edge follow-up job must emit a truthful WebhookDispatched"
    );

    // 5. Advance past coalesce delay and run worker #2 -> delivers `edit-2` cleanly!
    app.travel(laravel::time::ToSpan::seconds(5));
    app.command("queue:work --queue=webhooks --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    tokio::time::timeout(StdDuration::from_secs(5), server_task)
        .await
        .expect("mock server should receive both deploy deliveries")
        .expect("mock server task finished");

    let payloads = received_bodies.lock().await;
    assert_eq!(payloads.len(), 2);
    assert_eq!(payloads[0]["data"]["slug"], "edit-1");
    assert_eq!(payloads[1]["data"]["slug"], "edit-2");

    app.scope(async || {
        let remaining: i64 = laravel::db::query!("SELECT COUNT(*) FROM jobs")
            .scalar()
            .await
            .expect("count remaining jobs")
            .unwrap_or(0);
        assert_eq!(remaining, 0);
    })
    .await;
}

#[tokio::test]
async fn deploy_webhook_unique_lock_absorption_returns_none_and_suppresses_phantom_dispatched_events() {
    let dir = TempDir::new().expect("temp workspace");
    let endpoints = vec![WebhookEndpoint {
        id: "vercel-unique".to_owned(),
        url: "https://hooks.example.com/deploy".to_owned(),
        secret: "whsec_unique_absorption_secret".to_owned(),
        events: vec!["entry.published".to_owned()],
        enabled: true,
        timeout_ms: Some(3000),
        max_retries: Some(1),
        coalesce_seconds: Some(30),
    }];
    let dispatcher = WebhookDispatcher::new(endpoints, WebhookDispatcherConfig::default());
    let dispatched_events: Arc<AsyncMutex<Vec<Vec<String>>>> =
        Arc::new(AsyncMutex::new(Vec::new()));
    let dispatched_events_listener = Arc::clone(&dispatched_events);

    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:dGVzdC1zdG9rZS11bmlxdWUtbG9jay1rZXktMzJi"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", "database"),
            ("CACHE_STORE", "database"),
        ])
        .with_services(move |services| {
            services.instance(dispatcher);
        })
        .with_events(move |events, _| {
            let captured = Arc::clone(&dispatched_events_listener);
            events.listen(move |evt: laravel::event::Event<WebhookDispatched>| {
                let captured = Arc::clone(&captured);
                async move {
                    captured.lock().await.push(evt.delivery_ids.clone());
                }
            });
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.post("/test/deploy-enqueue", async || -> laravel::Result<String> {
                    let disp = laravel::resolve::<WebhookDispatcher>().await?;
                    let res = disp
                        .enqueue_event("entry.published", json!({ "source": "http-enqueue" }))
                        .await?;
                    Ok(res.len().to_string())
                });
                route.post("/test/deploy-schedule", async || -> laravel::Result<&'static str> {
                    let disp = laravel::resolve::<WebhookDispatcher>().await?;
                    disp.schedule_in_request(
                        "entry.published",
                        json!({ "source": "http-schedule" }),
                    );
                    Ok("scheduled")
                });
            });
        })
        .create();
    app.command("migrate --force").await.assert_successful();

    // 1. First immediate enqueue acquires the `unique_for` lock -> `Some(JobId)` + 1 event.
    //    Second immediate enqueue hits the existing unique lock (`Ok(None)`) -> `job_id: None`
    //    and zero phantom `WebhookDispatched` events.
    app.scope(async || {
        let disp = laravel::resolve::<WebhookDispatcher>()
            .await
            .expect("dispatcher");

        let first = disp
            .enqueue_event("entry.published", json!({ "seq": 1 }))
            .await
            .expect("first deploy enqueue");
        assert_eq!(first.len(), 1);
        assert!(first[0].coalesced);
        assert!(first[0].job_id.is_some(), "first deploy job must acquire lock");

        let second = disp
            .enqueue_event("entry.published", json!({ "seq": 2 }))
            .await
            .expect("second deploy enqueue absorbed by unique lock");
        assert_eq!(second.len(), 1);
        assert!(second[0].coalesced);
        assert!(
            second[0].job_id.is_none(),
            "absorbed deploy job must report job_id: None"
        );
    })
    .await;

    {
        let recorded = dispatched_events.lock().await;
        assert_eq!(
            recorded.len(),
            1,
            "absorbed immediate deploy dispatch must not emit phantom WebhookDispatched: {recorded:?}"
        );
        assert_eq!(recorded[0].len(), 1);
    }

    // 2. HTTP `enqueue_event` (`on_finish_for`) and `schedule_in_request` (`on_finish_for`)
    //    while the unique lock is STILL held must both absorb cleanly (`Ok(None)`) with zero
    //    additional queued jobs and zero phantom `WebhookDispatched` events.
    app.post("/test/deploy-enqueue").await.assert_ok();
    app.post("/test/deploy-schedule").await.assert_ok();

    {
        let recorded = dispatched_events.lock().await;
        assert_eq!(
            recorded.len(),
            1,
            "absorbed on_finish_for deploy dispatches must not emit phantom WebhookDispatched: {recorded:?}"
        );
    }

    app.scope(async || {
        let count: i64 = laravel::db::query!("SELECT COUNT(*) FROM jobs")
            .scalar()
            .await
            .expect("count jobs")
            .unwrap_or(0);
        assert_eq!(count, 1, "only the first unique deploy job should exist in jobs");
    })
    .await;
}

#[tokio::test]
async fn distributed_html_cache_invalidation_epoch_flushes_sibling_replica() {
    use app::http::middleware::html_cache::{CachedHtmlResponse, StaticHtmlCache};
    use std::collections::HashSet;

    let ws = TempDir::new().expect("ws");
    let db_dir = TempDir::new().expect("shared db");
    let db_path = db_dir.path().join("shared_html_cache.sqlite");
    fs::write(&db_path, []).unwrap();
    let db_url = format!("sqlite://{}", db_path.display());

    let replica_a_app = app::app::configure_with_root(ws.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1odG1sLWNhY2hlLWVwb2NoLWEta2V5",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", db_url.as_str()),
            ("CACHE_STORE", "database"),
        ])
        .create();
    replica_a_app
        .command("migrate --force")
        .await
        .assert_successful();

    let replica_b_app = app::app::configure_with_root(ws.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1odG1sLWNhY2hlLWVwb2NoLWIta2V5",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", db_url.as_str()),
            ("CACHE_STORE", "database"),
        ])
        .create();

    let cache_a = StaticHtmlCache::new(true, 3600)
        .with_distributed_epoch_poll_interval(StdDuration::ZERO);
    let cache_b = StaticHtmlCache::new(true, 3600)
        .with_distributed_epoch_poll_interval(StdDuration::ZERO);

    let now = Utc::now();
    let mut tags = HashSet::new();
    tags.insert("collection:articles".to_owned());
    let sample = CachedHtmlResponse::new(
        Arc::from(b"<html><body>v1</body></html>".as_slice()),
        Arc::from("etag-v1"),
        Arc::from("text/html; charset=utf-8"),
        now,
        now + Duration::hours(1),
        tags,
    );
    cache_a.insert("default", "/articles/hello", sample.clone());
    cache_b.insert("default", "/articles/hello", sample);

    // Before any publish, Replica B's epoch sync does not flush its warm cache.
    replica_b_app
        .scope(async || {
            assert!(!cache_b.sync_distributed_epoch().await);
            assert!(cache_b.get("default", "/articles/hello").is_some());
        })
        .await;

    // Replica A publishes -> bumps distributed invalidation epoch in shared DB cache.
    replica_a_app
        .scope(async || {
            cache_a.clear();
            cache_a.bump_distributed_epoch().await;
            // Replica A recorded its own bump so it does not needlessly re-flush on next check.
            assert!(!cache_a.sync_distributed_epoch().await);
        })
        .await;

    // Replica B checks epoch on next request -> detects advance and flushes stale local HTML!
    replica_b_app
        .scope(async || {
            assert!(
                cache_b.sync_distributed_epoch().await,
                "Replica B must flush local HTML cache after Replica A bumped distributed epoch"
            );
            assert!(
                cache_b.get("default", "/articles/hello").is_none(),
                "stale entry must be evicted on Replica B"
            );
            // Subsequent sync with no new bump is a clean no-op.
            assert!(!cache_b.sync_distributed_epoch().await);

            // Recovery after shared cache eviction / Redis restart (Finding #27):
            // re-insert on Replica B, forget the epoch key in shared cache, bump on Replica A ->
            // Replica B detects the new opaque ULID token and flushes cleanly.
            let sample2 = CachedHtmlResponse::new(
                Arc::from(b"<html><body>v2</body></html>".as_slice()),
                Arc::from("etag-v2"),
                Arc::from("text/html; charset=utf-8"),
                now,
                now + Duration::hours(1),
                HashSet::new(),
            );
            cache_b.insert("default", "/articles/hello", sample2);
            let _ = laravel::cache::forget(
                app::http::middleware::html_cache::DISTRIBUTED_HTML_CACHE_EPOCH_KEY,
            )
            .await;
        })
        .await;

    replica_a_app
        .scope(async || {
            cache_a.bump_distributed_epoch().await;
        })
        .await;

    replica_b_app
        .scope(async || {
            assert!(
                cache_b.sync_distributed_epoch().await,
                "Replica B must flush even after shared epoch key was forgotten/expired"
            );
            assert!(cache_b.get("default", "/articles/hello").is_none());
        })
        .await;
}
