//! End-to-end HTTP integration tests for stateless SEO endpoints (`T2.7`):
//! - `GET /sitemap.xml` (XML namespaces, `xhtml:link` alternates, draft/noindex/external-canonical
//!   exclusion, generation-keyed cache, strong BLAKE3 `ETag` + `304 Not Modified`, cache
//!   invalidation on `ContentStore` mutation)
//! - `GET /robots.txt` (dynamic `cp_prefix` disallow, `/api/` disallow, `/img/` allow, `Sitemap:`)
//! - `GET /rss/{collection_xml}` (`.xml` suffix enforcement, `404` on missing suffix or non-dated
//!   collection, `Host`-header multi-site resolution, `ETag` + `304`, RFC 2822 dates)
//! - Zero-JS / stateless isolation (`Set-Cookie` and `X-Inertia` strictly absent)

use std::fs;
use std::path::Path;
use std::sync::Arc;

use app::http::handlers::seo;
use app::state::AppState;
use chrono::{TimeZone, Utc};
use indexmap::IndexMap;
use laravel::Application;
use laravel::testing::prelude::*;
use stoke_core::config::StokeConfig;
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::UpsertEntryInput;
use tempfile::TempDir;

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, content).unwrap();
}

fn build_seo_test_app() -> (TempDir, AppState, Application) {
    let dir = TempDir::new().unwrap();

    let config_yaml = r#"
brand:
  name: Stoke Journal
  cp_prefix: /studio
sites:
  - handle: en
    name: Stoke Journal
    locale: en-US
    url_prefix: /
    url: https://example.com
    default: true
  - handle: fr
    name: Journal Stoke
    locale: fr-FR
    url_prefix: /fr
    url: https://example.com
    fallback_site: en
  - handle: de
    name: Stoke Magazin
    locale: de-DE
    url_prefix: /
    url: https://de.example.com
    fallback_site: en
"#;
    let config = StokeConfig::load_from_str(config_yaml).unwrap();

    write_file(
        dir.path(),
        "content/collections/pages/collection.yaml",
        "title: Pages\nroute: /{slug}\ndated: false\n",
    );
    write_file(
        dir.path(),
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ndated: true\nsites:\n  - en\n  - fr\n  - de\n",
    );
    write_file(
        dir.path(),
        "content/collections/pages/en/about.md",
        "---\nid: page-about\nslug: about\ntitle: About Stoke\nstatus: published\nupdated_at: 2026-01-10T10:00:00Z\n---\nAbout us.\n",
    );
    write_file(
        dir.path(),
        "content/collections/articles/en/2026-01-15.rust-cms.md",
        r#"---
id: art-en-1
slug: rust-cms
title: Building a Rust CMS
status: published
published_at: 2026-01-15T09:00:00Z
updated_at: 2026-01-16T12:00:00Z
---
Fast flat-file publishing in Rust.
"#,
    );
    write_file(
        dir.path(),
        "content/collections/articles/en/2026-01-20.newer-post.md",
        r#"---
id: art-en-2
slug: newer-post
title: Newer Rust Post
status: published
published_at: 2026-01-20T09:00:00Z
updated_at: 2026-01-20T09:00:00Z
---
Latest updates with ]]> guard.
"#,
    );
    write_file(
        dir.path(),
        "content/collections/articles/en/2026-01-18.draft-secret.md",
        r#"---
id: art-en-draft
slug: draft-secret
title: Unpublished Draft
status: draft
published_at: 2026-01-18T09:00:00Z
updated_at: 2026-01-18T09:00:00Z
---
Secret draft body.
"#,
    );
    write_file(
        dir.path(),
        "content/collections/articles/en/2026-01-17.private-noindex.md",
        r#"---
id: art-en-noindex
slug: private-noindex
title: Private Noindex Entry
status: published
published_at: 2026-01-17T09:00:00Z
updated_at: 2026-01-17T09:00:00Z
seo_noindex: true
---
Do not index.
"#,
    );
    write_file(
        dir.path(),
        "content/collections/articles/en/2026-01-16.cross-posted.md",
        r#"---
id: art-en-extcanon
slug: cross-posted
title: Cross Posted Article
status: published
published_at: 2026-01-16T09:00:00Z
updated_at: 2026-01-16T09:00:00Z
seo_canonical: https://partner.example.org/original
---
External canonical article.
"#,
    );
    write_file(
        dir.path(),
        "content/collections/articles/fr/2026-01-15.cms-rust.md",
        r#"---
id: art-fr-1
origin_id: art-en-1
slug: cms-rust
title: Construire un CMS Rust
status: published
published_at: 2026-01-15T09:00:00Z
updated_at: 2026-01-16T12:00:00Z
---
Publication rapide en Rust.
"#,
    );
    write_file(
        dir.path(),
        "content/collections/articles/de/2026-01-21.rust-magazin.md",
        r#"---
id: art-de-1
slug: rust-magazin
title: Deutsches Rust Magazin
status: published
published_at: 2026-01-21T09:00:00Z
updated_at: 2026-01-21T09:00:00Z
---
Hallo aus Deutschland.
"#,
    );

    let state = AppState::from_config_with_signing_key(
        dir.path(),
        config,
        Arc::from(&b"seo-integration-test-signing-key!!"[..]),
    );
    let injected = state.clone();

    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services(move |services| {
            services.instance(injected);
        })
        .with_routing(|routing, _| {
            routing.routes(|route| {
                route.get("/sitemap.xml", seo::sitemap);
                route.get("/robots.txt", seo::robots);
                route.get("/rss/{collection_xml}", seo::rss);
                route.get("/{site_prefix}/rss/{collection_xml}", seo::rss_prefixed);
                route.fallback(app::http::handlers::public::resolve);
            });
        })
        .create();

    (dir, state, app)
}

#[tokio::test]
async fn sitemap_xml_returns_valid_xml_honors_etag_304_and_invalidates_on_generation_bump() {
    let (_dir, state, app) = build_seo_test_app();

    let first = app.get("/sitemap.xml").await;
    first.assert_ok();
    assert_eq!(
        first.header("content-type"),
        Some("application/xml; charset=utf-8")
    );
    assert_eq!(first.header("cache-control"), Some("public, max-age=300"));
    assert_eq!(first.header("x-content-type-options"), Some("nosniff"));
    assert!(first.header("set-cookie").is_none());
    assert!(first.header("x-inertia").is_none());

    let etag = first
        .header("etag")
        .expect("sitemap must include strong ETag")
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));

    let xml = first.text();
    assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(xml.contains("xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\""));
    assert!(xml.contains("xmlns:xhtml=\"http://www.w3.org/1999/xhtml\""));
    assert!(xml.contains("<loc>https://example.com/articles/rust-cms</loc>"));
    assert!(xml.contains("<loc>https://example.com/fr/articles/cms-rust</loc>"));
    assert!(xml.contains("<loc>https://de.example.com/articles/rust-magazin</loc>"));
    assert!(xml.contains(
        "<xhtml:link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/cms-rust\" />"
    ));
    assert!(xml.contains(
        "<xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-cms\" />"
    ));

    // Excluded entries: draft, seo_noindex, external seo_canonical
    assert!(!xml.contains("draft-secret"));
    assert!(!xml.contains("private-noindex"));
    assert!(!xml.contains("cross-posted"));
    assert!(!xml.contains("<priority>"));
    assert!(!xml.contains("<changefreq>"));

    // Conditional request with matching ETag -> 304 Not Modified
    let not_modified = app
        .get("/sitemap.xml")
        .header("if-none-match", &etag)
        .await;
    not_modified.assert_not_modified();
    assert_eq!(not_modified.header("etag"), Some(etag.as_str()));
    assert!(not_modified.text().is_empty());

    // Weak ETag validator (`W/"..."`) also triggers 304
    let weak_not_modified = app
        .get("/sitemap.xml")
        .header("if-none-match", format!("W/{etag}"))
        .await;
    weak_not_modified.assert_not_modified();

    // Mutate ContentStore -> bumps generation -> invalidates sitemap_cache -> new ETag + new URL
    let mut input = UpsertEntryInput::new("articles", "fresh-release");
    input.site = Some("en".to_owned());
    input.status = EntryStatus::Published;
    input.published_at = Some(Utc.with_ymd_and_hms(2026, 1, 25, 10, 0, 0).unwrap());
    input.data = IndexMap::from([(
        "title".to_owned(),
        FieldValue::String("Fresh Release".to_owned()),
    )]);
    state.content_store.upsert_entry(input).await.unwrap();

    let refreshed = app
        .get("/sitemap.xml")
        .header("if-none-match", &etag)
        .await;
    refreshed.assert_ok();
    let new_etag = refreshed.header("etag").expect("new ETag").to_owned();
    assert_ne!(new_etag, etag);
    assert!(refreshed.text().contains("https://example.com/articles/fresh-release"));

    // Host-scoped sitemap (`Host: de.example.com`) lists only `de.example.com` `<loc>` URLs
    // while keeping cross-host `<xhtml:link>` alternates; `Host: example.com` lists `example.com`.
    let de_sitemap = app
        .get("/sitemap.xml")
        .header("host", "de.example.com")
        .await;
    de_sitemap.assert_ok();
    let de_xml = de_sitemap.text();
    assert!(de_xml.contains("<loc>https://de.example.com/articles/rust-magazin</loc>"));
    assert!(!de_xml.contains("<loc>https://example.com/"));

    let en_sitemap = app
        .get("/sitemap.xml")
        .header("host", "example.com")
        .await;
    en_sitemap.assert_ok();
    let en_xml = en_sitemap.text();
    assert!(en_xml.contains("<loc>https://example.com/articles/rust-cms</loc>"));
    assert!(en_xml.contains("<loc>https://example.com/fr/articles/cms-rust</loc>"));
    assert!(!en_xml.contains("<loc>https://de.example.com/"));

    // Simulate scheduled publication expiry: backdating `expires_at` forces cache rebuild without
    // bumping `ContentGraph::generation`.
    {
        let mut cache = state.sitemap_cache.write().unwrap();
        let entry = cache.get_mut("example.com").expect("cached example.com sitemap");
        entry.expires_at = Utc::now() - chrono::Duration::seconds(1);
    }
    let after_expiry = app
        .get("/sitemap.xml")
        .header("host", "example.com")
        .await;
    after_expiry.assert_ok();
    {
        let cache = state.sitemap_cache.read().unwrap();
        let entry = cache.get("example.com").expect("rebuilt example.com sitemap");
        assert!(
            entry.expires_at > Utc::now(),
            "expired sitemap cache entry must refresh expires_at on next request"
        );
    }
}

#[tokio::test]
async fn robots_txt_reflects_custom_cp_prefix_and_is_stateless() {
    let (_dir, _state, app) = build_seo_test_app();

    let resp = app.get("/robots.txt").await;
    resp.assert_ok();
    assert_eq!(
        resp.header("content-type"),
        Some("text/plain; charset=utf-8")
    );
    assert_eq!(resp.header("cache-control"), Some("public, max-age=3600"));
    assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
    assert!(resp.header("set-cookie").is_none());
    assert!(resp.header("x-inertia").is_none());

    let body = resp.text();
    assert!(body.contains("User-agent: *\n"));
    assert!(body.contains("Disallow: /studio/\n"));
    assert!(body.contains("Disallow: /api/\n"));
    assert!(body.contains("Allow: /img/\n"));
    assert!(body.contains("Sitemap: https://example.com/sitemap.xml\n"));

    // Secondary domain `Host: de.example.com` advertises its own sitemap origin.
    let de_robots = app
        .get("/robots.txt")
        .header("host", "de.example.com")
        .await;
    de_robots.assert_ok();
    assert!(
        de_robots
            .text()
            .contains("Sitemap: https://de.example.com/sitemap.xml\n")
    );
}

#[tokio::test]
async fn rss_endpoint_enforces_xml_suffix_dated_collections_host_routing_and_etag_304() {
    let (_dir, _state, app) = build_seo_test_app();

    // Missing `.xml` suffix -> 404 Not Found (`laravel-rust` segment-tail parameter rule)
    let missing_ext = app.get("/rss/articles").await;
    missing_ext.assert_not_found();

    // Non-dated collection -> 404 Not Found
    let non_dated = app.get("/rss/pages.xml").await;
    non_dated.assert_not_found();

    // Unknown collection -> 404 Not Found
    let unknown = app.get("/rss/does_not_exist.xml").await;
    unknown.assert_not_found();

    // Unsafe handle -> 404 Not Found
    let unsafe_handle = app.get("/rss/bad-handle!.xml").await;
    unsafe_handle.assert_not_found();

    // Valid dated collection on default site (`en`)
    let resp = app.get("/rss/articles.xml").await;
    resp.assert_ok();
    assert_eq!(
        resp.header("content-type"),
        Some("application/rss+xml; charset=utf-8")
    );
    assert_eq!(resp.header("cache-control"), Some("public, max-age=300"));
    assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
    assert!(resp.header("set-cookie").is_none());
    assert!(resp.header("x-inertia").is_none());

    let etag = resp.header("etag").expect("RSS ETag").to_owned();
    let xml = resp.text();
    assert!(xml.contains("xmlns:atom=\"http://www.w3.org/2005/Atom\""));
    assert!(xml.contains(
        "<atom:link href=\"https://example.com/rss/articles.xml\" rel=\"self\" type=\"application/rss+xml\" />"
    ));
    assert!(xml.contains("<title>Newer Rust Post</title>"));
    assert!(xml.contains("<title>Building a Rust CMS</title>"));
    assert!(!xml.contains("Unpublished Draft"));
    assert!(!xml.contains("Private Noindex Entry"));
    assert!(!xml.contains("]]>"));

    // Verify descending `published_at` ordering
    assert!(xml.find("Newer Rust Post").unwrap() < xml.find("Building a Rust CMS").unwrap());

    // `If-None-Match` -> 304 Not Modified
    let not_modified = app
        .get("/rss/articles.xml")
        .header("if-none-match", &etag)
        .await;
    not_modified.assert_not_modified();
    assert_eq!(not_modified.header("etag"), Some(etag.as_str()));

    // Host header selects secondary German site (`de.example.com`)
    let de_resp = app
        .get("/rss/articles.xml")
        .header("host", "de.example.com")
        .await;
    de_resp.assert_ok();
    let de_xml = de_resp.text();
    assert!(de_xml.contains("<title>Stoke Magazin — Articles</title>"));
    assert!(de_xml.contains("<title>Deutsches Rust Magazin</title>"));
    assert!(de_xml.contains("https://de.example.com/rss/articles.xml"));
    assert!(!de_xml.contains("Building a Rust CMS"));

    // Prefix-scoped multi-site RSS feed (`/fr/rss/articles.xml`) resolves to the French site.
    let fr_resp = app
        .get("/fr/rss/articles.xml")
        .header("host", "example.com")
        .await;
    fr_resp.assert_ok();
    assert_eq!(
        fr_resp.header("content-type"),
        Some("application/rss+xml; charset=utf-8")
    );
    let fr_xml = fr_resp.text();
    assert!(fr_xml.contains("<title>Journal Stoke — Articles</title>"));
    assert!(fr_xml.contains(
        "<atom:link href=\"https://example.com/fr/rss/articles.xml\" rel=\"self\" type=\"application/rss+xml\" />"
    ));
    assert!(fr_xml.contains("<title>Construire un CMS Rust</title>"));
    assert!(!fr_xml.contains("Building a Rust CMS"));

    // Prefix-scoped RSS still enforces `.xml` suffix (`404` without `.xml`).
    app.get("/fr/rss/articles")
        .header("host", "example.com")
        .await
        .assert_not_found();

    // Non-site prefix under `/{segment}/rss/{file}` delegates cleanly to `public::resolve` (HTML 404).
    let non_site = app.get("/docs/rss/guide").await;
    non_site.assert_not_found();
    assert!(
        non_site
            .header("content-type")
            .unwrap_or("")
            .contains("text/html"),
        "non-site prefix should fall through to public::resolve HTML 404"
    );
}

#[tokio::test]
async fn full_public_routes_integrates_public_resolve_seo_head_preview_and_img_routes() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    let cfg = StokeConfig::load_from_str(
        r#"
brand:
  name: Stoke Journal
sites:
  - handle: en
    name: Stoke Journal
    locale: en-US
    url_prefix: /
    url: https://example.com
    default: true
"#,
    )
    .unwrap();

    // Write templates using `{{ seo_head() }}` for articles and 404 error page.
    let templates_dir = root.join("templates");
    fs::create_dir_all(templates_dir.join("articles")).unwrap();
    fs::create_dir_all(templates_dir.join("errors")).unwrap();
    fs::write(
        templates_dir.join("articles/show.html"),
        "<!doctype html><html><head>{{ seo_head() }}</head><body><h1>{{ title }}</h1></body></html>",
    )
    .unwrap();
    fs::write(
        templates_dir.join("errors/404.html"),
        "<!doctype html><html><head>{{ seo_head() }}</head><body><h1>Missing Page</h1></body></html>",
    )
    .unwrap();

    // Seed dated `articles` collection with one published entry and one draft entry.
    let articles_dir = root.join("content/collections/articles");
    fs::create_dir_all(articles_dir.join("en")).unwrap();
    fs::write(
        articles_dir.join("collection.yaml"),
        r#"title: Articles
route: /articles/{slug}
dated: true
sites:
  - en
"#,
    )
    .unwrap();
    fs::write(
        articles_dir.join("en/2026-01-10.rust-cms.md"),
        r#"---
id: art-en-1
title: Building a Rust CMS
slug: rust-cms
status: published
published_at: "2026-01-10T09:00:00Z"
featured_image: heroes/cover.jpg
---
Fast flat-file publishing powered by Rust and MiniJinja.
"#,
    )
    .unwrap();
    fs::write(
        articles_dir.join("en/2026-01-15.draft-secret.md"),
        r#"---
id: art-en-draft
title: Secret Draft
slug: draft-secret
status: draft
---
Confidential draft body.
"#,
    )
    .unwrap();

    let state = AppState::from_config_with_signing_key(
        root,
        cfg,
        Arc::from(&b"integration-test-signing-key-32b"[..]),
    );
    let media_state = state.media_transform_state.clone();
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_services({
            let state = state.clone();
            move |services| {
                services.instance(media_state);
                services.instance(state);
            }
        })
        .with_routing(|routing, _| {
            // Mount the real production `public_routes` bundle (`/sitemap.xml`, `/robots.txt`,
            // `/rss/{collection_xml}`, `/img/custom/{*path}`, `/img/{preset}/{*path}`, `.fallback(public::resolve)`).
            routing.routes(app::routes::web::public_routes);
        })
        .create();

    // 1. Published entry rendered through `public::resolve` + `{{ seo_head() }}`
    let pub_resp = app.get("/articles/rust-cms").await;
    pub_resp.assert_ok();
    assert!(pub_resp.header("set-cookie").is_none());
    assert!(pub_resp.header("x-inertia").is_none());
    let pub_html = pub_resp.text();
    assert!(pub_html.contains("<title>Building a Rust CMS — Stoke Journal</title>"));
    assert!(pub_html.contains(
        "<link rel=\"canonical\" href=\"https://example.com/articles/rust-cms\">"
    ));
    assert!(pub_html.contains(
        "<meta property=\"og:image\" content=\"https://example.com/img/og/heroes/cover.jpg\">"
    ));
    assert!(pub_html.contains("application/ld+json"));
    assert!(pub_html.contains("BlogPosting"));
    assert!(!pub_html.contains("noindex"));

    // 2. Draft preview via signed `?preview_token=...` emits automatic `noindex, nofollow` in BOTH header and `seo_head()`
    let token = app::http::handlers::public::sign_draft_preview_token(
        state.signing_key(),
        "en",
        "/articles/draft-secret",
        Utc::now() + chrono::Duration::minutes(5),
    );
    let preview_resp = app
        .get(format!("/articles/draft-secret?preview_token={token}"))
        .await;
    preview_resp.assert_ok();
    assert_eq!(preview_resp.header("x-robots-tag"), Some("noindex, nofollow"));
    let preview_html = preview_resp.text();
    assert!(preview_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
    assert!(preview_html.contains("Secret Draft"));

    // 3. 404 custom template with `{{ seo_head() }}` emits `noindex, nofollow`
    let missing_resp = app.get("/does-not-exist").await;
    missing_resp.assert_not_found();
    assert_eq!(missing_resp.header("x-robots-tag"), Some("noindex, nofollow"));
    let missing_html = missing_resp.text();
    assert!(missing_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
    assert!(missing_html.contains("Missing Page"));

    // 4. `/img/custom/{*path}` and `/img/{preset}/{*path}` coexist cleanly in `public_routes`
    let unsigned_custom = app.get("/img/custom/heroes/cover.jpg?w=400").await;
    unsigned_custom.assert_forbidden();
    let missing_preset_asset = app.get("/img/thumb/heroes/missing.jpg").await;
    missing_preset_asset.assert_not_found();
}
