//! End-to-end HTTP integration tests for the stateless public delivery handler (`T2.4`).
//!
//! Exercises `app::http::handlers::public::resolve` mounted via `route.fallback(public::resolve)`
//! inside `routing.routes(...)` (zero session, zero CSRF, zero Inertia JS):
//! 1. 200 HTML rendering for homepage, published entries, collection archives, and taxonomy terms
//!    with strong BLAKE3 `ETag`, `304 Not Modified`, `HEAD`, zero `Set-Cookie`, zero `X-Inertia`,
//!    and zero SPA `<script>` tags.
//! 2. 404 Not Found on unknown URIs, drafts, and future-dated scheduled entries — testing both
//!    custom `templates/errors/404.html` and built-in semantic fallback HTML.
//! 3. 500 Internal Server Error on broken or missing templates — testing both custom
//!    `templates/errors/500.html` and built-in semantic fallback HTML without leaking internal errors.
//! 4. Signed stateless draft preview tokens (`sign_draft_preview_token`) — valid 200 preview with
//!    `X-Robots-Tag: noindex, nofollow`, `Cache-Control: no-store, private`, stripped
//!    `preview_token` from `request.query`, and fail-closed 404 for tampered/wrong-URI/expired tokens.
//! 5. Transient in-memory `Entry` overlays (`register_preview_overlay`) for both draft and published
//!    entries — verifying disk files and live `ContentStore::load()` remain 100% unchanged.
//! 6. `405 Method Not Allowed` with `Allow: GET, HEAD` for non-GET/HEAD requests.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use app::http::handlers::public::{self, register_preview_overlay, sign_draft_preview_token};
use app::state::AppState;
use chrono::{Duration, Utc};
use laravel::Application;
use laravel::http::Method;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use stoke_core::config::StokeConfig;
use stoke_core::schema::{EntryStatus, FieldValue};
use tempfile::TempDir;

const TEST_SIGNING_KEY: &[u8] = b"stoke-public-delivery-test-signing-key-32b";

fn write_fixture(root: &Path, rel: &str, contents: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).expect("create fixture parent directories");
    }
    fs::write(&abs, contents).expect("write fixture file");
}

struct PublicFixture {
    dir: TempDir,
    state: AppState,
    app: Application,
}

impl PublicFixture {
    fn build(include_error_templates: bool) -> Self {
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
"#,
        );

        // Collections: `home` (`/`), `articles` (`/articles/{slug}`)
        write_fixture(
            root,
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\ntemplate: home/show.html\n",
        );
        write_fixture(
            root,
            "content/collections/home/home.md",
            "---\nid: page_home\ntitle: Welcome to Stoke\nslug: home\nstatus: published\n---\n\nFast flat-file publishing.\n",
        );

        write_fixture(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\ntemplate: articles/show.html\ntaxonomies: [tags]\n",
        );
        write_fixture(
            root,
            "content/collections/articles/hello-stoke.md",
            "---\nid: art_hello\nblueprint: collections/articles/article\ntitle: Hello Stoke\nslug: hello-stoke\nstatus: published\npublished_at: 2025-01-15T10:00:00Z\ntags:\n  - rust\n---\n\nPublished **Rust** CMS article.\n",
        );
        write_fixture(
            root,
            "content/collections/articles/secret-draft.md",
            "---\nid: art_draft\nblueprint: collections/articles/article\ntitle: Secret Draft Post\nslug: secret-draft\nstatus: draft\n---\n\nConfidential draft content.\n",
        );
        write_fixture(
            root,
            "content/collections/articles/future-launch.md",
            "---\nid: art_future\nblueprint: collections/articles/article\ntitle: Future Launch Announcement\nslug: future-launch\nstatus: published\npublished_at: 2099-01-01T00:00:00Z\n---\n\nScheduled for the far future.\n",
        );
        write_fixture(
            root,
            "content/collections/articles/broken-entry.md",
            "---\nid: art_broken\nblueprint: collections/articles/article\ntitle: Broken Template Entry\nslug: broken-entry\nstatus: published\ntemplate: articles/broken.html\n---\n\nBody.\n",
        );

        // Taxonomy: `tags` (`/tags/{slug}`)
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

        // Templates (zero JS, semantic HTML)
        write_fixture(
            root,
            "templates/home/show.html",
            r#"<!doctype html>
<html lang="en">
<head><title>{{ title }} | {{ site.name }}</title></head>
<body>
  <main data-preview="{% if is_preview %}true{% else %}false{% endif %}">
    <h1>{{ title }}</h1>
    <div class="body">{{ entry.body_html }}</div>
  </main>
</body>
</html>"#,
        );
        write_fixture(
            root,
            "templates/articles/show.html",
            r#"<!doctype html>
<html lang="en">
<head><title>{{ entry.title }}</title></head>
<body>
  <article data-preview="{% if is_preview %}true{% else %}false{% endif %}" data-status="{{ entry.status }}">
    <h1>{{ entry.title }}</h1>
    <div class="content">{{ entry.body_html }}</div>
    <p class="query-keys">{{ request.query | tojson }}</p>
  </article>
</body>
</html>"#,
        );
        write_fixture(
            root,
            "templates/articles/index.html",
            r#"<!doctype html>
<html lang="en">
<head><title>{{ collection.title }}</title></head>
<body>
  <h1>{{ collection.title }}</h1>
  <ul>
  {% for item in collection("articles", sort="title:asc") %}
    <li><a href="{{ item.uri }}">{{ item.title }}</a></li>
  {% endfor %}
  </ul>
</body>
</html>"#,
        );
        write_fixture(
            root,
            "templates/tags/term.html",
            r#"<!doctype html>
<html lang="en">
<head><title>Tag: {{ term.title }} | {{ taxonomy.title }}</title></head>
<body>
  <h1>Tag: {{ term.title }}</h1>
  <p class="tax-count">{{ taxonomy("tags").terms | length }}</p>
  <ul>
  {% for item in collection("articles", taxonomy="tags", term=term.slug) %}
    <li>{{ item.title }}</li>
  {% endfor %}
  </ul>
</body>
</html>"#,
        );
        // Intentionally invalid MiniJinja syntax to trigger 500 error handling.
        write_fixture(
            root,
            "templates/articles/broken.html",
            r#"<!doctype html><html><body>{% if unclosed_secret_internal_marker %}</body></html>"#,
        );

        if include_error_templates {
            write_fixture(
                root,
                "templates/errors/404.html",
                r#"<!doctype html>
<html lang="en">
<head><title>Custom 404 ({{ http_status }})</title></head>
<body data-noindex="{% if seo_noindex %}true{% else %}false{% endif %}">
  <h1>Custom Missing Page</h1>
  <p>Requested path: {{ request.path }}</p>
</body>
</html>"#,
            );
            write_fixture(
                root,
                "templates/errors/500.html",
                r#"<!doctype html>
<html lang="en">
<head><title>Custom 500 ({{ http_status }})</title></head>
<body data-noindex="{% if seo_noindex %}true{% else %}false{% endif %}">
  <h1>Custom Render Failure</h1>
  <p>Please try again later.</p>
</body>
</html>"#,
            );
        }

        let state = AppState::from_config_with_signing_key(
            root,
            StokeConfig::default(),
            Arc::from(TEST_SIGNING_KEY),
        );
        let state_for_container = state.clone();

        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_services(move |services| {
                services.instance(state_for_container);
            })
            .with_routing(|routing, _| {
                routing.routes(|route| {
                    route.fallback(public::resolve);
                });
            })
            .create();

        Self { dir, state, app }
    }
}

fn assert_stateless_zero_js_headers_and_body(resp: &TestResponse) {
    assert_eq!(
        resp.header("content-type"),
        Some("text/html; charset=utf-8"),
        "expected UTF-8 HTML Content-Type"
    );
    assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
    assert!(
        resp.header("set-cookie").is_none(),
        "public stateless delivery must never emit Set-Cookie"
    );
    assert!(
        resp.header("x-inertia").is_none(),
        "public stateless delivery must never emit X-Inertia"
    );

    let html = resp.text();
    assert!(
        !html.contains("<script"),
        "public HTML must contain zero <script> tags, got:\n{html}"
    );
    assert!(
        !html.contains("data-page="),
        "public HTML must not contain Inertia mount attributes"
    );
    assert!(
        !html.contains("/build/"),
        "public HTML must not inject Control Panel Vite bundle paths"
    );
}

// =============================================================================
// 1. 200 HTML Rendering, ETag/304, HEAD, and Zero-JS/Zero-Cookie Isolation
// =============================================================================

#[tokio::test]
async fn renders_homepage_entry_collection_archive_and_taxonomy_term_with_etag_304_and_head() {
    let fixture = PublicFixture::build(true);

    // 1a. Homepage `/` (even when client sends `X-Inertia: true`)
    let home = fixture.app.get("/").header("X-Inertia", "true").await;
    home.assert_ok()
        .assert_see_text_in_order(&["Welcome to Stoke", "Fast flat-file publishing."]);
    assert_stateless_zero_js_headers_and_body(&home);
    assert!(
        home.text().contains(r#"data-preview="false""#),
        "got home html:\n{}",
        home.text()
    );

    // 1b. Published entry `/articles/hello-stoke`
    let entry = fixture.app.get("/articles/hello-stoke").await;
    entry
        .assert_ok()
        .assert_see_text_in_order(&["Hello Stoke", "Published Rust CMS article."]);
    assert_stateless_zero_js_headers_and_body(&entry);
    assert!(entry.text().contains("<strong>Rust</strong>"));
    assert!(
        entry.header("x-robots-tag").is_none(),
        "published public entry should not emit X-Robots-Tag: noindex"
    );

    assert_eq!(
        entry.header("cache-control"),
        Some("public, max-age=0, must-revalidate")
    );
    let etag = entry
        .header("etag")
        .expect("200 HTML response must include strong ETag")
        .to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    let etag_hex = etag.trim_matches('"');
    assert_eq!(etag_hex.len(), 64, "ETag must be 64-char BLAKE3 hex");
    assert_eq!(
        etag_hex,
        blake3::hash(entry.text().as_bytes()).to_hex().as_str()
    );

    // Exact `If-None-Match` -> 304 Not Modified
    let not_mod = fixture
        .app
        .get("/articles/hello-stoke")
        .header("If-None-Match", &etag)
        .await;
    not_mod.assert_not_modified();
    assert_eq!(not_mod.header("etag"), Some(etag.as_str()));
    assert_eq!(
        not_mod.header("cache-control"),
        Some("public, max-age=0, must-revalidate")
    );
    assert!(not_mod.text().is_empty());

    // Weak `W/"..."` and multi-tag comma-separated `If-None-Match` -> 304 Not Modified
    let weak_multi = format!(r#""other-tag", W/{etag}"#);
    fixture
        .app
        .get("/articles/hello-stoke")
        .header("If-None-Match", &weak_multi)
        .await
        .assert_not_modified();

    // Wildcard `*` `If-None-Match` -> 304 Not Modified
    fixture
        .app
        .get("/articles/hello-stoke")
        .header("If-None-Match", "*")
        .await
        .assert_not_modified();

    // Non-matching `If-None-Match` -> 200 OK
    fixture
        .app
        .get("/articles/hello-stoke")
        .header("If-None-Match", r#""0000000000000000""#)
        .await
        .assert_ok();

    // `HEAD /articles/hello-stoke` -> 200 OK with headers & empty body
    let head_resp = fixture
        .app
        .request(Method::HEAD, "/articles/hello-stoke")
        .await;
    head_resp.assert_ok();
    assert_eq!(
        head_resp.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    let expected_len = entry.text().len().to_string();
    assert_eq!(
        head_resp.header("content-length"),
        Some(expected_len.as_str()),
        "HEAD response must report Content-Length matching GET body length"
    );
    assert_eq!(
        head_resp.header("cache-control"),
        Some("public, max-age=0, must-revalidate")
    );
    assert_eq!(head_resp.header("etag"), Some(etag.as_str()));
    assert_eq!(head_resp.header("x-content-type-options"), Some("nosniff"));
    assert!(head_resp.header("set-cookie").is_none());
    assert!(head_resp.text().is_empty(), "HEAD response must have empty body");

    // 1c. Collection archive `/articles` (draft & future entries MUST be excluded)
    let archive = fixture.app.get("/articles").await;
    archive
        .assert_ok()
        .assert_see_text_in_order(&["Articles", "Hello Stoke"])
        .assert_dont_see_text("Secret Draft Post")
        .assert_dont_see_text("Future Launch Announcement");
    assert_stateless_zero_js_headers_and_body(&archive);

    // 1d. Taxonomy term archive `/tags/rust`
    let tag_page = fixture.app.get("/tags/rust").await;
    tag_page
        .assert_ok()
        .assert_see_text("Tag: Rust | Tags")
        .assert_see_text_in_order(&["Tag: Rust", "1", "Hello Stoke"]);
    assert_stateless_zero_js_headers_and_body(&tag_page);
    assert!(tag_page.text().contains(r#"<p class="tax-count">1</p>"#));
}

// =============================================================================
// 2. 404 Not Found (Unknown, Draft, Future-Dated) — Custom & Built-in Fallbacks
// =============================================================================

#[tokio::test]
async fn returns_404_with_custom_template_for_unknown_draft_and_future_entries() {
    let fixture = PublicFixture::build(true);

    for path in [
        "/does-not-exist",
        "/articles/secret-draft",
        "/articles/future-launch",
    ] {
        let resp = fixture.app.get(path).await;
        resp.assert_not_found()
            .assert_see_text_in_order(&["Custom Missing Page", &format!("Requested path: {path}")])
            .assert_dont_see_text("Secret Draft Post")
            .assert_dont_see_text("Future Launch");
        assert_stateless_zero_js_headers_and_body(&resp);
        assert_eq!(resp.header("x-robots-tag"), Some("noindex, nofollow"));
        assert_eq!(resp.header("cache-control"), Some("no-store"));

        let html = resp.text();
        assert!(html.contains("Custom 404 (404)"), "path {path}: {html}");
        assert!(html.contains(r#"data-noindex="true""#));
    }
}

#[tokio::test]
async fn returns_404_with_builtin_semantic_html_when_error_template_is_absent() {
    let fixture = PublicFixture::build(false);

    let resp = fixture.app.get("/articles/secret-draft").await;
    resp.assert_not_found()
        .assert_see_text("404 Not Found")
        .assert_dont_see_text("Secret Draft Post");
    assert_stateless_zero_js_headers_and_body(&resp);
    assert_eq!(resp.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(resp.header("cache-control"), Some("no-store"));

    let html = resp.text();
    assert!(html.contains("<!doctype html>"));
    assert!(html.contains(r#"name="robots" content="noindex, nofollow""#));

    // `HEAD` on 404 returns 404 with headers and empty body.
    let head_404 = fixture
        .app
        .request(Method::HEAD, "/articles/secret-draft")
        .await;
    head_404.assert_not_found();
    assert_eq!(head_404.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(head_404.header("cache-control"), Some("no-store"));
    assert!(head_404.text().is_empty());

    // Even if a custom `errors/404.html` has broken syntax, it falls back cleanly to built-in 404.
    write_fixture(
        fixture.dir.path(),
        "templates/errors/404.html",
        "{% if broken_404_internal_secret %}oops",
    );
    fixture.state.templates.reload().unwrap();
    let broken_404 = fixture.app.get("/definitely-missing").await;
    broken_404.assert_not_found();
    assert!(broken_404.text().contains("<h1>404 Not Found</h1>"));
    assert!(!broken_404.text().contains("broken_404_internal_secret"));
}

// =============================================================================
// 3. 500 Internal Server Error (Broken & Missing Templates) — No Internal Leaks
// =============================================================================

#[tokio::test]
async fn returns_500_with_custom_template_and_redacts_internal_errors() {
    let fixture = PublicFixture::build(true);

    // 3a. Broken template syntax on `/articles/broken-entry`
    let broken = fixture.app.get("/articles/broken-entry").await;
    broken.assert_status(500);
    assert_stateless_zero_js_headers_and_body(&broken);
    assert_eq!(broken.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(broken.header("cache-control"), Some("no-store"));

    let html = broken.text();
    assert!(html.contains("Custom 500 (500)"));
    assert!(html.contains("<h1>Custom Render Failure</h1>"));
    assert!(html.contains(r#"data-noindex="true""#));
    assert!(
        !html.contains("unclosed_secret_internal_marker"),
        "500 page must never leak internal template source or parser errors"
    );
    assert!(
        !html.contains("articles/broken.html"),
        "500 page must never leak internal template paths"
    );

    // 3b. Missing template candidates (remove `home/show.html`, no `default.html` exists)
    fs::remove_file(fixture.dir.path().join("templates/home/show.html")).unwrap();
    fixture.state.templates.reload().unwrap();

    let missing = fixture.app.get("/").await;
    missing.assert_status(500);
    assert_stateless_zero_js_headers_and_body(&missing);
    assert_eq!(missing.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(missing.header("cache-control"), Some("no-store"));
    assert!(missing.text().contains("<h1>Custom Render Failure</h1>"));
}

#[tokio::test]
async fn returns_500_with_builtin_fallback_when_no_500_template_exists() {
    let fixture = PublicFixture::build(false);

    let broken = fixture.app.get("/articles/broken-entry").await;
    broken.assert_status(500);
    assert_stateless_zero_js_headers_and_body(&broken);
    assert_eq!(broken.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(broken.header("cache-control"), Some("no-store"));

    let html = broken.text();
    assert!(html.contains("<!doctype html>"));
    assert!(html.contains("<h1>500 Internal Server Error</h1>"));
    assert!(!html.contains("unclosed_secret_internal_marker"));
    assert!(!html.contains("articles/broken.html"));
}

// =============================================================================
// 4. Signed Stateless Draft Preview Tokens (`sign_draft_preview_token`)
// =============================================================================

#[tokio::test]
async fn signed_stateless_draft_preview_token_unlocks_draft_and_future_while_invalid_tokens_404() {
    let fixture = PublicFixture::build(true);
    let expires_at = Utc::now() + Duration::minutes(10);

    // Valid token for draft entry
    let draft_token = sign_draft_preview_token(
        fixture.state.signing_key(),
        "default",
        "/articles/secret-draft",
        expires_at,
    );
    let preview_url = format!("/articles/secret-draft?preview_token={draft_token}&utm_source=cp");
    let preview = fixture.app.get(&preview_url).await;
    preview.assert_ok();
    assert_stateless_zero_js_headers_and_body(&preview);
    assert_eq!(preview.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(preview.header("cache-control"), Some("no-store, private"));

    let html = preview.text();
    assert!(html.contains("<h1>Secret Draft Post</h1>"));
    assert!(html.contains("Confidential draft content."));
    assert!(html.contains(r#"data-preview="true""#));
    assert!(
        !html.contains(&draft_token),
        "preview_token must be stripped from request.query so templates never echo it"
    );
    assert!(
        html.contains("utm_source"),
        "non-secret query parameters should remain available in request.query"
    );

    // Preview responses must NEVER return 304 even with matching `If-None-Match` or `*`.
    let preview_etag = preview.header("etag").expect("preview ETag").to_owned();
    fixture
        .app
        .get(&preview_url)
        .header("If-None-Match", &preview_etag)
        .await
        .assert_ok();
    fixture
        .app
        .get(&preview_url)
        .header("If-None-Match", "*")
        .await
        .assert_ok();

    // Valid token for future-dated scheduled entry
    let future_token = sign_draft_preview_token(
        fixture.state.signing_key(),
        "default",
        "/articles/future-launch",
        expires_at,
    );
    let future_resp = fixture
        .app
        .get(format!("/articles/future-launch?preview_token={future_token}"))
        .await;
    future_resp.assert_ok();
    assert_eq!(future_resp.header("x-robots-tag"), Some("noindex, nofollow"));
    assert_eq!(
        future_resp.header("cache-control"),
        Some("no-store, private")
    );
    assert!(future_resp.text().contains("<h1>Future Launch Announcement</h1>"));

    // Tampered token -> 404
    let mut tampered = draft_token.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == '0' { '1' } else { '0' });
    fixture
        .app
        .get(format!("/articles/secret-draft?preview_token={tampered}"))
        .await
        .assert_not_found();

    // Wrong URI (using draft token signed for `/articles/secret-draft` against `/articles/future-launch`) -> 404
    fixture
        .app
        .get(format!("/articles/future-launch?preview_token={draft_token}"))
        .await
        .assert_not_found();

    // Wrong site -> 404
    let wrong_site_token = sign_draft_preview_token(
        fixture.state.signing_key(),
        "fr",
        "/articles/secret-draft",
        expires_at,
    );
    fixture
        .app
        .get(format!("/articles/secret-draft?preview_token={wrong_site_token}"))
        .await
        .assert_not_found();

    // Expired token -> 404
    let expired_token = sign_draft_preview_token(
        fixture.state.signing_key(),
        "default",
        "/articles/secret-draft",
        Utc::now() - Duration::seconds(10),
    );
    fixture
        .app
        .get(format!("/articles/secret-draft?preview_token={expired_token}"))
        .await
        .assert_not_found();
}

// =============================================================================
// 5. Transient In-Memory Entry Overlay (`register_preview_overlay`)
// =============================================================================

#[tokio::test]
async fn transient_preview_overlay_renders_unsaved_edits_without_touching_disk_or_live_store() {
    let fixture = PublicFixture::build(true);

    let draft_disk_path = fixture
        .dir
        .path()
        .join("content/collections/articles/secret-draft.md");
    let pub_disk_path = fixture
        .dir
        .path()
        .join("content/collections/articles/hello-stoke.md");
    let draft_disk_before = fs::read_to_string(&draft_disk_path).unwrap();
    let pub_disk_before = fs::read_to_string(&pub_disk_path).unwrap();

    let live_before = fixture.state.content_store.load();

    // 5a. Overlay a modified DRAFT entry in memory (changing title & body)
    let mut draft_override = (**live_before
        .entry_by_uri("default", "/articles/secret-draft")
        .expect("draft entry in graph"))
    .clone();
    draft_override.data.insert(
        "title".to_owned(),
        FieldValue::String("Live Unsaved Draft Headline".to_owned()),
    );
    draft_override.body_markdown = Some("Unsaved **live preview** paragraph.".to_owned());

    let draft_overlay_token =
        register_preview_overlay(&fixture.state, draft_override, Duration::minutes(5)).await;

    let draft_preview = fixture
        .app
        .get(format!(
            "/articles/secret-draft?preview_token={draft_overlay_token}"
        ))
        .await;
    draft_preview.assert_ok();
    assert_stateless_zero_js_headers_and_body(&draft_preview);
    assert_eq!(
        draft_preview.header("x-robots-tag"),
        Some("noindex, nofollow")
    );
    assert_eq!(
        draft_preview.header("cache-control"),
        Some("no-store, private")
    );
    let draft_html = draft_preview.text();
    assert!(draft_html.contains("<h1>Live Unsaved Draft Headline</h1>"));
    assert!(draft_html.contains("<strong>live preview</strong>"));
    assert!(draft_html.contains(r#"data-preview="true""#));
    assert!(!draft_html.contains(&draft_overlay_token));

    // Scope isolation: draft overlay token MUST NOT unlock another draft URI.
    fixture
        .app
        .get(format!(
            "/articles/future-launch?preview_token={draft_overlay_token}"
        ))
        .await
        .assert_not_found();

    // Anonymous visit to draft MUST still return 404.
    fixture
        .app
        .get("/articles/secret-draft")
        .await
        .assert_not_found();

    // 5b. Overlay a modified PUBLISHED entry in memory (changing title, body, AND status to Draft)
    let mut pub_override = (**live_before
        .entry_by_uri("default", "/articles/hello-stoke")
        .expect("published entry in graph"))
    .clone();
    pub_override.status = EntryStatus::Draft;
    pub_override.data.insert(
        "title".to_owned(),
        FieldValue::String("Overlaid Published Title".to_owned()),
    );
    pub_override.body_markdown = Some("Transient edited body for published entry.".to_owned());

    let pub_overlay_token =
        register_preview_overlay(&fixture.state, pub_override, Duration::minutes(5)).await;

    let pub_preview = fixture
        .app
        .get(format!(
            "/articles/hello-stoke?preview_token={pub_overlay_token}"
        ))
        .await;
    pub_preview.assert_ok();
    assert_eq!(
        pub_preview.header("x-robots-tag"),
        Some("noindex, nofollow")
    );
    assert_eq!(
        pub_preview.header("cache-control"),
        Some("no-store, private")
    );
    let pub_preview_html = pub_preview.text();
    assert!(pub_preview_html.contains("<h1>Overlaid Published Title</h1>"));
    assert!(pub_preview_html.contains("Transient edited body for published entry."));
    assert!(pub_preview_html.contains(r#"data-status="draft""#));

    // Anonymous visit to published entry MUST still render original live content!
    let pub_anon = fixture.app.get("/articles/hello-stoke").await;
    pub_anon.assert_ok();
    assert!(pub_anon.text().contains("<h1>Hello Stoke</h1>"));
    assert!(pub_anon.text().contains("Published <strong>Rust</strong> CMS article."));
    assert!(!pub_anon.text().contains("Overlaid Published Title"));

    // 5c. Overlay a brand-new transient Entry that does NOT exist on disk (`uri: None`)
    let mut new_entry = (**live_before
        .entry_by_uri("default", "/articles/secret-draft")
        .unwrap())
    .clone();
    new_entry.id = "art_unsaved_new".to_owned();
    new_entry.slug = "unsaved-brand-new".to_owned();
    new_entry.uri = None;
    new_entry.status = EntryStatus::Draft;
    new_entry.data.insert(
        "title".to_owned(),
        FieldValue::String("Brand New Unsaved Entry".to_owned()),
    );
    new_entry.body_markdown = Some("Exists only in PreviewOverlayStore.".to_owned());

    let new_overlay_token =
        register_preview_overlay(&fixture.state, new_entry, Duration::minutes(5)).await;

    let new_preview = fixture
        .app
        .get(format!(
            "/articles/unsaved-brand-new?preview_token={new_overlay_token}"
        ))
        .await;
    new_preview.assert_ok();
    assert!(new_preview.text().contains("<h1>Brand New Unsaved Entry</h1>"));
    assert!(
        new_preview
            .text()
            .contains("Exists only in PreviewOverlayStore.")
    );
    fixture
        .app
        .get("/articles/unsaved-brand-new")
        .await
        .assert_not_found();

    // Expired overlay token -> 404 on draft
    let expired_draft = (**live_before
        .entry_by_uri("default", "/articles/secret-draft")
        .unwrap())
    .clone();
    let expired_overlay_token =
        register_preview_overlay(&fixture.state, expired_draft, Duration::seconds(-10)).await;
    fixture
        .app
        .get(format!(
            "/articles/secret-draft?preview_token={expired_overlay_token}"
        ))
        .await
        .assert_not_found();

    // Verify disk files and live ContentStore snapshot are 100% unchanged.
    assert_eq!(fs::read_to_string(&draft_disk_path).unwrap(), draft_disk_before);
    assert_eq!(fs::read_to_string(&pub_disk_path).unwrap(), pub_disk_before);

    let live_after = fixture.state.content_store.load();
    assert_eq!(live_after.generation, live_before.generation);
    assert_eq!(
        live_after
            .entry_by_uri("default", "/articles/secret-draft")
            .unwrap()
            .data
            .get("title"),
        Some(&FieldValue::String("Secret Draft Post".to_owned()))
    );
    let live_pub = live_after
        .entry_by_uri("default", "/articles/hello-stoke")
        .unwrap();
    assert_eq!(live_pub.status, EntryStatus::Published);
    assert_eq!(
        live_pub.data.get("title"),
        Some(&FieldValue::String("Hello Stoke".to_owned()))
    );
}

// =============================================================================
// 6. Non-GET/HEAD Fallback Methods -> 404, Static Public Files & API 404/405
// =============================================================================

#[tokio::test]
async fn non_get_head_methods_on_public_fallback_return_404() {
    let fixture = PublicFixture::build(true);

    for resp in [
        fixture.app.post("/").await,
        fixture.app.put("/articles/hello-stoke").await,
        fixture.app.delete("/articles/hello-stoke").await,
    ] {
        resp.assert_status(404);
    }
}

#[tokio::test]
async fn public_static_files_still_serve_and_api_returns_json_404_and_405() {
    let fixture = PublicFixture::build(true);
    let root = fixture.dir.path();
    write_fixture(root, "public/hello-static.txt", "stoke-static-asset-ok");
    write_fixture(root, "public/assets/site.css", "body { color: #1b1b1f; }\n");

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_env("APP_ENV", "testing")
        .with_env("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=")
        .with_env("DB_CONNECTION", "sqlite")
        .with_env("DATABASE_URL", "sqlite::memory:")
        .with_env("SESSION_DRIVER", "cookie")
        .with_env("CACHE_STORE", "memory")
        .with_env("BROADCAST_CONNECTION", "discard")
        .create();

    // (a) Static files under `public/` continue to serve cleanly ahead of `public::resolve`.
    let static_txt = app.get("/hello-static.txt").await;
    static_txt.assert_ok();
    assert_eq!(static_txt.text(), "stoke-static-asset-ok");

    let static_css = app.get("/assets/site.css").await;
    static_css.assert_ok();
    assert!(static_css.text().contains("color: #1b1b1f"));

    // Public CMS pages still resolve through `.fallback(public::resolve)`.
    let article = app.get("/articles/hello-stoke").await;
    article.assert_ok();
    assert!(article.text().contains("Hello Stoke"));

    // (b) Unknown `/api/*` paths return JSON `404` instead of falling through to public HTML 404.
    let api_missing = app.get("/api/v1/does-not-exist").await;
    api_missing.assert_status(404);
    assert!(
        api_missing
            .header("content-type")
            .is_some_and(|ct| ct.contains("application/json")),
        "expected JSON content-type on unknown /api/* path, got: {:?}",
        api_missing.header("content-type")
    );
    let missing_body: serde_json::Value = api_missing.json();
    assert!(
        missing_body.get("message").and_then(|v| v.as_str()).is_some(),
        "expected JSON message payload, got: {missing_body}"
    );

    // (c) Wrong HTTP method on `/api/v1/content/*` returns JSON `405 Method Not Allowed`.
    let api_wrong_method = app.post("/api/v1/content/collections/articles").await;
    api_wrong_method.assert_status(405);
    assert!(
        api_wrong_method
            .header("content-type")
            .is_some_and(|ct| ct.contains("application/json")),
        "expected JSON content-type on 405 /api/v1/content/*, got: {:?}",
        api_wrong_method.header("content-type")
    );
    let wrong_method_body: serde_json::Value = api_wrong_method.json();
    assert!(
        wrong_method_body
            .get("message")
            .and_then(|v| v.as_str())
            .is_some(),
        "expected JSON message payload on 405, got: {wrong_method_body}"
    );
}

// =============================================================================
// 7. Multi-Site Public Template Localization (`laravel::lang` + `TemplateTranslator`)
// =============================================================================

#[tokio::test]
async fn public_multisite_routes_set_locale_and_translate_template_helpers() {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    write_fixture(
        root,
        "config/stoke.yaml",
        r#"brand:
  name: Fieldnotes
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: http://fieldnotes.test
    default: true
  - handle: fr
    name: Français
    locale: fr
    url_prefix: /fr
    url: http://fieldnotes.test/fr
"#,
    );
    write_fixture(
        root,
        "lang/fr.json",
        r#"{
    "Read more, :Name": "Lire la suite, :Name",
    ":count articles": {
        "=0": "Aucun article",
        "one": ":count article",
        "other": ":count articles publiés"
    }
}"#,
    );
    write_fixture(
        root,
        "blueprints/collections/articles/article.yaml",
        r#"handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
"#,
    );
    write_fixture(
        root,
        "content/collections/articles/collection.yaml",
        r#"handle: articles
title: Articles
route: /articles/{slug}
sites:
  - en
  - fr
"#,
    );
    write_fixture(
        root,
        "content/collections/articles/en/hello.md",
        r#"---
id: art_en_i18n
blueprint: collections/articles/article
slug: hello
site: en
status: published
published_at: 2026-01-01T00:00:00Z
title: Hello World
---
English body
"#,
    );
    write_fixture(
        root,
        "content/collections/articles/fr/bonjour.md",
        r#"---
id: art_fr_i18n
blueprint: collections/articles/article
slug: bonjour
site: fr
status: published
published_at: 2026-01-01T00:00:00Z
title: Bonjour le Monde
---
Contenu français
"#,
    );
    write_fixture(
        root,
        "templates/articles/show.html",
        r#"<!doctype html><html lang="{{ site.locale }}"><body>
<h1>{{ entry.title }}</h1>
<p class="cta">{{ __("Read more, :Name", name="ada") }}</p>
<p class="zero">{{ trans_choice(0, ":count article", ":count articles") }}</p>
<p class="many">{{ trans_choice(3, ":count article", ":count articles") }}</p>
</body></html>"#,
    );

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("APP_LOCALE", "en"),
            ("APP_FALLBACK_LOCALE", "en"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    // French site route sets request locale to `fr` and translates `__(...)` and `trans_choice(...)`.
    let fr = app
        .get("/fr/articles/bonjour")
        .header("Host", "fieldnotes.test")
        .await;
    fr.assert_ok();
    let fr_body = fr.text();
    assert!(fr_body.contains("Lire la suite, Ada"), "got: {fr_body}");
    assert!(fr_body.contains("Aucun article"), "got: {fr_body}");
    assert!(fr_body.contains("3 articles publiés"), "got: {fr_body}");

    // Subsequent English site route stays isolated on `en` with zero cross-request locale leak.
    let en = app
        .get("/articles/hello")
        .header("Host", "fieldnotes.test")
        .await;
    en.assert_ok();
    let en_body = en.text();
    assert!(en_body.contains("Read more, Ada"), "got: {en_body}");
    assert!(en_body.contains("0 articles"), "got: {en_body}");
    assert!(en_body.contains("3 articles"), "got: {en_body}");

    // Static export (`StaticExporter` running inside a booted `Application` context, matching
    // `stoke build --static`) must also honor each site's `site.locale` via `RenderScope` and
    // restore the ambient `APP_LOCALE` cleanly afterward.
    let dist_dir = TempDir::new().expect("temp dist");
    let out_dir = dist_dir.path().join("dist");
    app.scope(async || {
        assert_eq!(laravel::lang::locale(), "en");
        let state = laravel::resolve::<AppState>().await.expect("state");
        let graph = state.content_store.load();
        let exporter = stoke_templates::StaticExporter::new(
            Arc::clone(&graph),
            Arc::clone(&state.templates),
            Arc::clone(&state.site_router),
            Arc::clone(&state.config),
            &out_dir,
        );
        exporter.export().await.expect("static export succeeds");
        assert_eq!(
            laravel::lang::locale(),
            "en",
            "static export must not leak per-site locale onto ambient context"
        );
    })
    .await;

    let exported_fr = fs::read_to_string(out_dir.join("fr/articles/bonjour/index.html"))
        .expect("read exported French page");
    assert!(
        exported_fr.contains("Lire la suite, Ada")
            && exported_fr.contains("Aucun article")
            && exported_fr.contains("3 articles publiés"),
        "expected French translations in static export, got: {exported_fr}"
    );
    let exported_en = fs::read_to_string(out_dir.join("articles/hello/index.html"))
        .expect("read exported English page");
    assert!(
        exported_en.contains("Read more, Ada")
            && exported_en.contains("0 articles")
            && exported_en.contains("3 articles"),
        "expected English translations in static export, got: {exported_en}"
    );
}

// =============================================================================
// 8. Public Media Library Serving (`public::resolve` Fallback)
// =============================================================================

fn write_binary_fixture(root: &Path, rel: &str, bytes: &[u8]) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&abs, bytes).expect("write binary fixture");
}

#[tokio::test]
async fn public_fallback_serves_media_library_files_with_security_headers_etag_head_and_precedence()
{
    let fixture = PublicFixture::build(true);
    let root = fixture.dir.path();

    // Minimal valid 1x1 PNG bytes.
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90,
        0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, b'I', b'D', b'A', b'T', 0x08, 0xD7, 0x63, 0xF8,
        0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D, 0xB4, 0x00, 0x00, 0x00,
        0x00, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    let svg_bytes: &[u8] =
        br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><circle cx="8" cy="8" r="6"/></svg>"#;
    let pdf_bytes: &[u8] = b"%PDF-1.4\n%stoke-test-pdf\n%%EOF\n";

    // Populate media library files + sidecars.
    write_binary_fixture(root, "storage/app/public/assets/photo.png", png_bytes);
    write_fixture(
        root,
        "storage/app/public/assets/.meta/photo.png.yaml",
        "alt: Sample photo\nmime_type: image/png\nbytes: 67\n",
    );
    write_binary_fixture(root, "storage/app/public/assets/home/whale.svg", svg_bytes);
    write_fixture(
        root,
        "storage/app/public/assets/home/.meta/whale.svg.yaml",
        "alt: Whale mark\nmime_type: image/svg+xml\nbytes: 89\n",
    );
    write_binary_fixture(
        root,
        "storage/app/public/assets/docs/handbook.pdf",
        pdf_bytes,
    );
    write_binary_fixture(
        root,
        "storage/app/public/assets/team photo+1.png",
        png_bytes,
    );
    write_binary_fixture(
        root,
        "storage/app/public/assets/home/café.svg",
        svg_bytes,
    );
    // Conflicting path in BOTH `public/` and media library: `public/` must win.
    write_fixture(root, "public/assets/site.css", "body { color: #ff5a4d; }\n");
    write_fixture(
        root,
        "storage/app/public/assets/site.css",
        "body { color: #000000; }\n",
    );

    // Add a CMS collection & page routed under `/assets/brand-kit` to verify fallback keeps
    // routing CMS pages when no media file exists at that path.
    write_fixture(
        root,
        "content/collections/brand_assets/collection.yaml",
        "title: Brand Assets\nroute: /assets/{slug}\ntemplate: home/show.html\n",
    );
    write_fixture(
        root,
        "content/collections/brand_assets/brand-kit.md",
        r#"---
id: page_brand_kit
slug: brand-kit
status: published
title: Brand Kit Guidelines
---
Download approved marks here.
"#,
    );

    // Escaping symlink inside media library pointing to an external secret file.
    let outside_dir = TempDir::new().expect("outside temp dir");
    let secret_file = outside_dir.path().join("secret.txt");
    fs::write(&secret_file, "TOP-SECRET-OUTSIDE").expect("write outside secret");
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        &secret_file,
        root.join("storage/app/public/assets/escape.txt"),
    )
    .expect("create escaping symlink");

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    // 1. Raster image: 200, image/png, nosniff, ETag, public non-immutable cache, inline, no sandbox CSP.
    let img = app.get("/assets/photo.png").await;
    img.assert_ok();
    assert_eq!(img.bytes(), png_bytes);
    assert_eq!(img.header("content-type"), Some("image/png"));
    assert_eq!(img.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(
        img.header("content-disposition"),
        Some("inline; filename=\"photo.png\"")
    );
    assert!(
        img.header("content-security-policy").is_none(),
        "raster image should not require sandbox CSP"
    );
    let img_cc = img.header("cache-control").expect("cache-control");
    assert!(img_cc.contains("public"), "expected public caching: {img_cc}");
    assert!(
        !img_cc.contains("immutable") && !img_cc.contains("private"),
        "public media must not be immutable or private: {img_cc}"
    );
    let img_etag = img.header("etag").expect("ETag header").to_owned();
    assert!(img_etag.starts_with('"') && img_etag.ends_with('"'));

    // 2. Nested SVG: 200, image/svg+xml, sandbox CSP, inline disposition, nosniff.
    let svg = app.get("/assets/home/whale.svg").await;
    svg.assert_ok();
    assert_eq!(svg.bytes(), svg_bytes);
    assert_eq!(svg.header("content-type"), Some("image/svg+xml"));
    assert_eq!(svg.header("x-content-type-options"), Some("nosniff"));
    assert!(
        svg.header("content-security-policy")
            .is_some_and(|csp| csp.contains("sandbox") && csp.contains("default-src 'none'")),
        "SVG must be served with sandbox CSP, got: {:?}",
        svg.header("content-security-policy")
    );
    assert_eq!(
        svg.header("content-disposition"),
        Some("inline; filename=\"whale.svg\"")
    );
    let svg_etag = svg.header("etag").expect("SVG ETag").to_owned();

    // 3. Non-image (PDF): 200, application/pdf, sandbox CSP, attachment disposition.
    let pdf = app.get("/assets/docs/handbook.pdf").await;
    pdf.assert_ok();
    assert_eq!(pdf.bytes(), pdf_bytes);
    assert_eq!(pdf.header("content-type"), Some("application/pdf"));
    assert_eq!(pdf.header("x-content-type-options"), Some("nosniff"));
    assert!(
        pdf.header("content-security-policy")
            .is_some_and(|csp| csp.contains("sandbox")),
        "non-image must carry sandbox CSP"
    );
    assert_eq!(
        pdf.header("content-disposition"),
        Some("attachment; filename=\"handbook.pdf\"")
    );

    // 4. Percent-encoded filenames (spaces, literal `+`, UTF-8).
    let encoded_space = app.get("/assets/team%20photo+1.png").await;
    encoded_space.assert_ok();
    assert_eq!(encoded_space.bytes(), png_bytes);
    assert_eq!(encoded_space.header("content-type"), Some("image/png"));

    let encoded_utf8 = app.get("/assets/home/caf%C3%A9.svg").await;
    encoded_utf8.assert_ok();
    assert_eq!(encoded_utf8.bytes(), svg_bytes);
    assert_eq!(encoded_utf8.header("content-type"), Some("image/svg+xml"));

    // 5. Missing file falls through to normal 404 HTML page.
    let missing = app.get("/assets/does-not-exist.png").await;
    missing.assert_not_found();
    assert!(
        missing
            .header("content-type")
            .is_some_and(|ct| ct.contains("text/html")),
        "missing asset should fall through to normal 404 page"
    );
    assert!(missing.text().contains("Custom Missing Page"));

    // 6. `.meta` sidecars are never served (raw or percent-encoded).
    for sidecar_url in [
        "/assets/.meta/photo.png.yaml",
        "/assets/home/.meta/whale.svg.yaml",
        "/assets/home/%2emeta/whale.svg.yaml",
        "/assets/home/.meta%2Fwhale.svg.yaml",
    ] {
        let resp = app.get(sidecar_url).await;
        resp.assert_not_found();
        assert!(
            !resp.text().contains("Sample photo") && !resp.text().contains("Whale mark"),
            "sidecar body leaked at {sidecar_url}"
        );
    }

    // 7. Path traversal, malformed percent-encoding, and escaping symlinks are rejected.
    for bad_url in [
        "/assets/%2e%2e/config/stoke.yaml",
        "/assets/..%2F..%2Fconfig%2Fstoke.yaml",
        "/assets/..%5Cconfig%5Cstoke.yaml",
        "/assets/bad%ZZ.png",
    ] {
        let resp = app.get(bad_url).await;
        resp.assert_status(400);
        assert!(
            !resp.text().contains("Fieldnotes"),
            "traversal leaked config at {bad_url}"
        );
    }
    #[cfg(unix)]
    {
        let symlink_resp = app.get("/assets/escape.txt").await;
        symlink_resp.assert_status(400);
        assert!(!symlink_resp.text().contains("TOP-SECRET-OUTSIDE"));
    }

    // 8. Conditional GET `If-None-Match` -> 304 Not Modified (exact & weak ETag).
    let not_mod = app
        .get("/assets/photo.png")
        .header("if-none-match", &img_etag)
        .await;
    not_mod.assert_not_modified();
    assert!(not_mod.bytes().is_empty());
    assert_eq!(not_mod.header("etag"), Some(img_etag.as_str()));
    assert_eq!(not_mod.header("cache-control"), Some(img_cc));

    let weak_not_mod = app
        .get("/assets/photo.png")
        .header("if-none-match", format!("W/{img_etag}"))
        .await;
    weak_not_mod.assert_not_modified();

    let stale_etag = app
        .get("/assets/photo.png")
        .header("if-none-match", "\"0000000000000000\"")
        .await;
    stale_etag.assert_ok();
    assert_eq!(stale_etag.bytes(), png_bytes);

    // 9. HEAD works (200 with empty body + accurate Content-Length, and 304 with If-None-Match).
    let head_svg = app.request(Method::HEAD, "/assets/home/whale.svg").await;
    head_svg.assert_ok();
    assert!(head_svg.bytes().is_empty());
    assert_eq!(
        head_svg.header("content-length"),
        Some(svg_bytes.len().to_string().as_str())
    );
    assert_eq!(head_svg.header("content-type"), Some("image/svg+xml"));
    assert_eq!(head_svg.header("etag"), Some(svg_etag.as_str()));
    assert!(
        head_svg
            .header("content-security-policy")
            .is_some_and(|csp| csp.contains("sandbox"))
    );

    let head_304 = app
        .request(Method::HEAD, "/assets/home/whale.svg")
        .header("if-none-match", &svg_etag)
        .await;
    head_304.assert_not_modified();
    assert!(head_304.bytes().is_empty());

    // 10. Real file in `public/` takes priority over same path in media library.
    let public_wins = app.get("/assets/site.css").await;
    public_wins.assert_ok();
    assert!(
        public_wins.text().contains("#ff5a4d"),
        "expected public/assets/site.css to take priority, got: {}",
        public_wins.text()
    );

    // 11. CMS pages routed under `/assets/` continue to render normally (with or without `/`).
    for page_url in ["/assets/brand-kit", "/assets/brand-kit/"] {
        let cms_page = app.get(page_url).await;
        cms_page.assert_ok();
        assert!(
            cms_page
                .header("content-type")
                .is_some_and(|ct| ct.contains("text/html"))
        );
        assert!(cms_page.text().contains("Brand Kit Guidelines"));
    }
}

#[tokio::test]
async fn public_fallback_honors_custom_local_disk_url_and_falls_back_on_external_url() {
    // (a) Custom local disk `url: /media` serves under `/media/*` and does not match `/assets/*`.
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();
    write_fixture(
        root,
        "config/stoke.yaml",
        r#"brand:
  name: Custom Media URL
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: library
  asset_root: storage/app/public/library
  disks:
    library:
      driver: local
      root: storage/app/public/library
      url: /media/
      visibility: public
"#,
    );
    let svg: &[u8] = br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width="4" height="4"/></svg>"#;
    write_binary_fixture(root, "storage/app/public/library/brand/mark.svg", svg);

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    let hit = app.get("/media/brand/mark.svg").await;
    hit.assert_ok();
    assert_eq!(hit.bytes(), svg);
    assert_eq!(hit.header("content-type"), Some("image/svg+xml"));

    let old_prefix = app.get("/assets/brand/mark.svg").await;
    old_prefix.assert_not_found();

    // (b) External URL (`https://cdn.example.com`) falls back to `/assets`.
    let ext_dir = TempDir::new().expect("temp workspace");
    let ext_root = ext_dir.path();
    write_fixture(
        ext_root,
        "config/stoke.yaml",
        r#"brand:
  name: External Disk URL
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: public
  asset_root: storage/app/public/assets
  disks:
    public:
      driver: local
      root: storage/app/public/assets
      url: https://cdn.example.com/assets
      visibility: public
"#,
    );
    write_binary_fixture(ext_root, "storage/app/public/assets/logo.svg", svg);

    let ext_app = app::app::configure_with_root(ext_root)
        .for_testing(ext_root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    let fallback_hit = ext_app.get("/assets/logo.svg").await;
    fallback_hit.assert_ok();
    assert_eq!(fallback_hit.bytes(), svg);

    // (c) `visibility: private` local disk must NEVER be served publicly via `public::resolve`.
    let priv_dir = TempDir::new().expect("temp workspace");
    let priv_root = priv_dir.path();
    write_fixture(
        priv_root,
        "config/stoke.yaml",
        r#"brand:
  name: Private Disk
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: private_media
  asset_root: storage/app/private/media
  disks:
    private_media:
      driver: local
      root: storage/app/private/media
      url: /assets
      visibility: private
"#,
    );
    write_binary_fixture(priv_root, "storage/app/private/media/secret.svg", svg);
    let priv_app = app::app::configure_with_root(priv_root)
        .for_testing(priv_root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();
    priv_app.get("/assets/secret.svg").await.assert_not_found();

    // (d) Remote S3 disks are NOT proxied via `/assets/*` in `public::resolve`.
    let s3_dir = TempDir::new().expect("temp workspace");
    let s3_root = s3_dir.path();
    write_fixture(
        s3_root,
        "config/stoke.yaml",
        r#"brand:
  name: S3 Disk
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: s3
  asset_root: storage/app/public/assets
  disks:
    s3:
      driver: s3
      bucket: fieldnotes-media
      region: eu-west-1
      url: https://cdn.fieldnotes.dev
      visibility: public
"#,
    );
    let s3_app = app::app::configure_with_root(s3_root)
        .for_testing(s3_root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();
    s3_app
        .scope(async || {
            let fake_s3 = laravel::storage::fake("s3").expect("fake s3");
            fake_s3.put("logo.svg", svg).await.expect("put fake s3");
            s3_app.get("/assets/logo.svg").await.assert_not_found();
        })
        .await;

    // (e) Uppercase/parameterized sidecar MIME (`IMAGE/SVG+XML; charset=utf-8`) and large (>256 KiB)
    //     payload hashing still apply inline/sandbox headers and ETag/304 accurately.
    let mime_dir = TempDir::new().expect("temp workspace");
    let mime_root = mime_dir.path();
    write_fixture(
        mime_root,
        "config/stoke.yaml",
        r#"brand:
  name: Mime & Hash
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
"#,
    );
    write_binary_fixture(mime_root, "storage/app/public/assets/cased.svg", svg);
    write_fixture(
        mime_root,
        "storage/app/public/assets/.meta/cased.svg.yaml",
        "mime_type: \"IMAGE/SVG+XML; charset=utf-8\"\nbytes: 74\n",
    );
    let large_pdf: Vec<u8> = {
        let mut buf = b"%PDF-1.4\n".to_vec();
        buf.resize(300 * 1024, b'A');
        buf
    };
    write_binary_fixture(mime_root, "storage/app/public/assets/large.pdf", &large_pdf);
    let mime_app = app::app::configure_with_root(mime_root)
        .for_testing(mime_root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    let cased_resp = mime_app.get("/assets/cased.svg").await;
    cased_resp.assert_ok();
    assert_eq!(
        cased_resp.header("content-disposition"),
        Some("inline; filename=\"cased.svg\"")
    );
    assert!(
        cased_resp
            .header("content-security-policy")
            .is_some_and(|csp| csp.contains("sandbox"))
    );

    let large_resp = mime_app.get("/assets/large.pdf").await;
    large_resp.assert_ok();
    assert_eq!(large_resp.bytes().len(), large_pdf.len());
    let large_etag = large_resp.header("etag").expect("large ETag").to_owned();
    mime_app
        .get("/assets/large.pdf")
        .header("if-none-match", &large_etag)
        .await
        .assert_not_modified();

    // (f) Streamed `Range` requests (`206 Partial Content` & `416 Range Not Satisfiable`) plus
    //     cached ETag invalidation when a local asset is overwritten on disk.
    let range_resp = mime_app
        .get("/assets/large.pdf")
        .header("range", "bytes=0-15")
        .await;
    range_resp.assert_status(206);
    assert_eq!(range_resp.bytes(), &large_pdf[..16]);
    assert_eq!(
        range_resp.header("content-range"),
        Some(format!("bytes 0-15/{}", large_pdf.len()).as_str())
    );
    mime_app
        .get("/assets/large.pdf")
        .header("range", "bytes=9999999-")
        .await
        .assert_status(416);

    let updated_pdf = b"%PDF-1.4\nupdated-content\n";
    write_binary_fixture(mime_root, "storage/app/public/assets/large.pdf", updated_pdf);
    let updated_resp = mime_app
        .get("/assets/large.pdf")
        .header("if-none-match", &large_etag)
        .await;
    updated_resp.assert_ok();
    assert_eq!(updated_resp.bytes(), updated_pdf.as_slice());
    assert_ne!(updated_resp.header("etag"), Some(large_etag.as_str()));

    // (g) Case-insensitive `.META` sidecars, hidden dotfiles (`.env`, `.DS_Store`, `.hidden/*`),
    //     and in-root symlinks targeting `.meta/` are strictly blocked.
    write_fixture(mime_root, "storage/app/public/assets/.env", "SECRET=1\n");
    write_fixture(mime_root, "storage/app/public/assets/.DS_Store", "finder\n");
    write_fixture(
        mime_root,
        "storage/app/public/assets/.hidden/notes.txt",
        "hidden\n",
    );
    for hidden_url in [
        "/assets/.META/cased.svg.yaml",
        "/assets/.Meta/cased.svg.yaml",
        "/assets/.env",
        "/assets/.DS_Store",
        "/assets/.hidden/notes.txt",
    ] {
        let resp = mime_app.get(hidden_url).await;
        resp.assert_not_found();
        assert!(
            !resp.text().contains("SECRET=1") && !resp.text().contains("IMAGE/SVG+XML"),
            "hidden/sidecar file leaked at {hidden_url}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            ".meta/cased.svg.yaml",
            mime_root.join("storage/app/public/assets/sneaky.yaml"),
        )
        .expect("create in-root symlink to .meta");
        let sym_resp = mime_app.get("/assets/sneaky.yaml").await;
        sym_resp.assert_status(400);
        assert!(!sym_resp.text().contains("IMAGE/SVG+XML"));
    }

    // (h) Hot-reloading `config/stoke.yaml` to flip `visibility: private` -> `public` MUST NOT
    //     expose a boot-time private disk anonymously before restart.
    let reload_dir = TempDir::new().expect("temp workspace");
    let reload_root = reload_dir.path();
    write_fixture(
        reload_root,
        "config/stoke.yaml",
        r#"brand:
  name: Private Boot
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: private_media
  asset_root: storage/app/private/media
  disks:
    private_media:
      driver: local
      root: storage/app/private/media
      url: /assets
      visibility: private
"#,
    );
    write_binary_fixture(
        reload_root,
        "storage/app/private/media/secret.svg",
        svg,
    );
    let reload_app = app::app::configure_with_root(reload_root)
        .for_testing(reload_root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();
    reload_app.get("/assets/secret.svg").await.assert_not_found();

    // Flip `visibility: public` on disk and trigger live `ContentStore::reload_full()`.
    write_fixture(
        reload_root,
        "config/stoke.yaml",
        r#"brand:
  name: Private Boot
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: private_media
  asset_root: storage/app/private/media
  disks:
    private_media:
      driver: local
      root: storage/app/private/media
      url: /assets
      visibility: public
"#,
    );
    reload_app
        .scope(async || {
            let state = laravel::resolve::<app::state::AppState>()
                .await
                .expect("resolve AppState");
            state
                .content_store
                .reload_full()
                .await
                .expect("reload updated config");
            assert_eq!(
                state.content_store.config().storage.disks["private_media"].visibility,
                "public"
            );
        })
        .await;
    reload_app.get("/assets/secret.svg").await.assert_not_found();

    // (i) Sites that already have a `public/assets` symlink pointing to `storage/app/public/assets`
    //     must keep serving media library files cleanly while STILL blocking `.meta/` sidecars,
    //     hidden dotfiles, and enforcing sandbox CSP on SVGs.
    #[cfg(unix)]
    {
        let sym_dir = TempDir::new().expect("temp workspace");
        let sym_root = sym_dir.path();
        write_fixture(
            sym_root,
            "config/stoke.yaml",
            r#"brand:
  name: Symlinked Public Assets
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
"#,
        );
        write_binary_fixture(sym_root, "storage/app/public/assets/home/whale.svg", svg);
        write_fixture(
            sym_root,
            "storage/app/public/assets/home/.meta/whale.svg.yaml",
            "alt: Secret sidecar note\nmime_type: image/svg+xml\n",
        );
        write_fixture(
            sym_root,
            "storage/app/public/assets/home/.secret",
            "HIDDEN-DOTFILE-SECRET",
        );
        fs::create_dir_all(sym_root.join("public")).expect("create public dir");
        std::os::unix::fs::symlink(
            "../storage/app/public/assets",
            sym_root.join("public/assets"),
        )
        .expect("create public/assets symlink");

        let sym_app = app::app::configure_with_root(sym_root)
            .for_testing(sym_root)
            .with_envs([
                ("APP_ENV", "testing"),
                ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
                ("SESSION_DRIVER", "cookie"),
                ("CACHE_STORE", "memory"),
                ("BROADCAST_CONNECTION", "discard"),
            ])
            .create();

        let resp = sym_app.get("/assets/home/whale.svg").await;
        resp.assert_ok();
        assert_eq!(resp.bytes(), svg);
        assert!(
            resp.header("content-security-policy")
                .is_some_and(|csp| csp.contains("sandbox")),
            "SVG served via legacy public/assets symlink must carry sandbox CSP"
        );
        assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));

        for blocked_url in [
            "/assets/home/.meta/whale.svg.yaml",
            "/assets/home/%2emeta/whale.svg.yaml",
            "/assets/home/.meta%2Fwhale.svg.yaml",
            "/assets/home/.secret",
        ] {
            let blocked = sym_app.get(blocked_url).await;
            blocked.assert_not_found();
            let body = blocked.text();
            assert!(
                !body.contains("Secret sidecar note") && !body.contains("HIDDEN-DOTFILE-SECRET"),
                "legacy public/assets symlink leaked hidden file at {blocked_url}"
            );
        }
    }

    // (j) Setting `storage.asset_root` alone (without overriding `storage.disks`) serves from that
    //     configured folder under `/assets` AND aligns `ContentGraph::asset_info`, `Augmenter`,
    //     `ProjectValidator`, and `LinkChecker`. Setting a custom local disk `root` + `url`
    //     without repeating `storage.asset_root` honors `/media` and rejects unserved `/assets`.
    {
        let custom_dir = TempDir::new().expect("temp workspace");
        let custom_root = custom_dir.path();
        write_fixture(
            custom_root,
            "config/stoke.yaml",
            r#"brand:
  name: Asset Root Only
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  asset_root: media/custom
"#,
        );
        write_fixture(
            custom_root,
            "blueprints/collections/pages/page.yaml",
            "handle: page\nnamespace: collections/pages\ntitle: Page\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n      - handle: hero\n        display: Hero\n        type: asset\n",
        );
        write_fixture(
            custom_root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /\ndefault_blueprint: collections/pages/page\ntemplate: pages/home.html\n",
        );
        write_fixture(
            custom_root,
            "content/collections/pages/home.md",
            "---\nid: page_home\nslug: home\nstatus: published\ntitle: Home\nhero: home/whale.svg\n---\n",
        );
        write_fixture(
            custom_root,
            "templates/pages/home.html",
            "<!doctype html><html><body><img src=\"{{ hero.url }}\" alt=\"{{ hero.alt }}\"></body></html>",
        );
        write_binary_fixture(custom_root, "media/custom/home/whale.svg", svg);
        write_fixture(
            custom_root,
            "media/custom/home/.meta/whale.svg.yaml",
            "alt: Custom root whale\nmime_type: image/svg+xml\n",
        );

        let custom_app = app::app::configure_with_root(custom_root)
            .for_testing(custom_root)
            .with_envs([
                ("APP_ENV", "testing"),
                ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
                ("SESSION_DRIVER", "cookie"),
                ("CACHE_STORE", "memory"),
                ("BROADCAST_CONNECTION", "discard"),
            ])
            .create();

        let resp = custom_app.get("/assets/home/whale.svg").await;
        resp.assert_ok();
        assert_eq!(resp.bytes(), svg);
        assert_eq!(resp.header("content-type"), Some("image/svg+xml"));
        assert!(
            resp.header("content-security-policy")
                .is_some_and(|csp| csp.contains("sandbox"))
        );

        // Page rendering hydrates sidecar alt text from `media/custom/home/.meta/whale.svg.yaml`.
        let home = custom_app.get("/").await;
        home.assert_ok();
        assert!(
            home.text().contains("alt=\"Custom root whale\""),
            "Augmenter should read sidecar from custom storage.asset_root: {}",
            home.text()
        );

        // `stoke validate --strict` passes (including blueprint `asset` field validation).
        custom_app
            .scope(async || {
                let state = laravel::resolve::<app::state::AppState>()
                    .await
                    .expect("resolve AppState");
                let report = app::console::validate::run_state_validation(&state, true, false);
                assert!(
                    report.valid && report.broken_images.is_empty(),
                    "validate should honor storage.asset_root for blueprint assets & links: {report:#?}"
                );
            })
            .await;
    }

    {
        let disk_dir = TempDir::new().expect("temp workspace");
        let disk_root = disk_dir.path();
        write_fixture(
            disk_root,
            "config/stoke.yaml",
            r#"brand:
  name: Custom Disk Root Only
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
storage:
  default_disk: library
  disks:
    library:
      driver: local
      root: media/library
      url: /media
      visibility: public
"#,
        );
        write_fixture(
            disk_root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /\ntemplate: pages/home.html\n",
        );
        write_fixture(
            disk_root,
            "content/collections/pages/home.md",
            "---\nid: page_home\nslug: home\nstatus: published\ntitle: Home\n---\n",
        );
        write_fixture(
            disk_root,
            "templates/pages/home.html",
            "<!doctype html><html><body><img src=\"/media/whale.svg\" alt=\"Whale\"></body></html>",
        );
        write_binary_fixture(disk_root, "media/library/whale.svg", svg);

        let disk_app = app::app::configure_with_root(disk_root)
            .for_testing(disk_root)
            .with_envs([
                ("APP_ENV", "testing"),
                ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
                ("SESSION_DRIVER", "cookie"),
                ("CACHE_STORE", "memory"),
                ("BROADCAST_CONNECTION", "discard"),
            ])
            .create();

        let resp = disk_app.get("/media/whale.svg").await;
        resp.assert_ok();
        assert_eq!(resp.bytes(), svg);
        // `/assets/whale.svg` is NOT served when default disk uses `/media`.
        disk_app.get("/assets/whale.svg").await.assert_not_found();

        disk_app
            .scope(async || {
                let state = laravel::resolve::<app::state::AppState>()
                    .await
                    .expect("resolve AppState");
                let report = app::console::validate::run_state_validation(&state, true, false);
                assert!(
                    report.valid && report.broken_images.is_empty(),
                    "validate should honor custom local disk root: {report:#?}"
                );
            })
            .await;

        // Linking to unserved `/assets/whale.svg` MUST be flagged broken by `stoke validate`
        // to match `stoke serve`'s 404.
        write_fixture(
            disk_root,
            "templates/pages/home.html",
            "<!doctype html><html><body><a href=\"/assets/whale.svg\">Wrong Prefix</a><img src=\"/assets/whale.svg\" alt=\"Wrong\"></body></html>",
        );
        disk_app
            .scope(async || {
                let state = laravel::resolve::<app::state::AppState>()
                    .await
                    .expect("resolve AppState");
                state.templates.reload().expect("reload templates");
                let report = app::console::validate::run_state_validation(&state, true, false);
                assert!(
                    !report.valid
                        && !report.broken_links.is_empty()
                        && !report.broken_images.is_empty(),
                    "validate must reject /assets/* when active local disk serves /media: {report:#?}"
                );
            })
            .await;
    }
}

#[tokio::test]
async fn templateless_collection_and_taxonomy_archives_return_404_while_missing_entry_template_returns_500()
{
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    write_fixture(
        root,
        "config/stoke.yaml",
        r#"brand:
  name: Archive 404 Test
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: http://localhost:8000
    default: true
"#,
    );
    // Collection `docs` with `route: /docs/{slug}`, `docs/show.html`, NO `docs/index.html`, NO `default.html`.
    write_fixture(
        root,
        "content/collections/docs/collection.yaml",
        "title: Docs\nroute: /docs/{slug}\ntemplate: docs/show.html\n",
    );
    write_fixture(
        root,
        "content/collections/docs/intro.md",
        "---\nid: doc_intro\nslug: intro\nstatus: published\ntitle: Getting Started\n---\nHello docs.\n",
    );
    // Collection `notes` with an entry whose template does NOT exist -> MUST stay 500!
    write_fixture(
        root,
        "content/collections/notes/collection.yaml",
        "title: Notes\nroute: /notes/{slug}\n",
    );
    write_fixture(
        root,
        "content/collections/notes/broken.md",
        "---\nid: note_broken\nslug: broken\nstatus: published\ntitle: Missing Template Entry\n---\nBody.\n",
    );
    // Taxonomy `tags` with term `rust`, NO taxonomy templates and NO `default.html`.
    write_fixture(
        root,
        "content/taxonomies/tags/taxonomy.yaml",
        "title: Tags\nroute: /tags/{slug}\n",
    );
    write_fixture(
        root,
        "content/taxonomies/tags/rust.yaml",
        "id: term_rust\nslug: rust\ntitle: Rust\n",
    );

    write_fixture(
        root,
        "templates/docs/show.html",
        "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
    );
    write_fixture(
        root,
        "templates/errors/404.html",
        "<!doctype html><html><body><h1>Site Custom 404</h1><p>{{ request.path }}</p></body></html>",
    );
    write_fixture(
        root,
        "templates/errors/500.html",
        "<!doctype html><html><body><h1>Site Custom 500</h1></body></html>",
    );

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    // Valid entry with template renders 200 OK.
    let doc_entry = app.get("/docs/intro").await;
    doc_entry.assert_ok();
    assert!(doc_entry.text().contains("Getting Started"));

    // Templateless collection archive (`/docs/` and `/docs`) and taxonomy routes (`/tags`, `/tags/rust`)
    // MUST return 404 rendered via `errors/404.html`, never 500!
    for url in ["/docs/", "/docs", "/tags", "/tags/", "/tags/rust"] {
        let resp = app.get(url).await;
        assert_eq!(
            resp.status(),
            404,
            "expected 404 for templateless route {url}, got {} body={}",
            resp.status(),
            resp.text()
        );
        assert!(
            resp.text().contains("Site Custom 404"),
            "expected custom errors/404.html for {url}, got: {}",
            resp.text()
        );
    }

    // An entry whose template is missing MUST remain a 500 error!
    let missing_entry_tpl = app.get("/notes/broken").await;
    missing_entry_tpl.assert_status(500);
    assert!(missing_entry_tpl.text().contains("Site Custom 500"));
}

#[tokio::test]
async fn trailing_slash_redirects_enforce_canonical_urls_in_never_and_always_modes() {
    use app::http::middleware::trailing_slash::wrap_public_router;
    use app::state::AppState;
    use laravel::axum::body::Body;
    use laravel::axum::http::Request as AxumRequest;
    use tower::ServiceExt as _;

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path();

    let setup_site = |trailing_slash_line: &str| {
        write_fixture(
            root,
            "config/stoke.yaml",
            &format!(
                r#"
{trailing_slash_line}
sites:
  - handle: el
    name: Greek
    locale: el
    url_prefix: /
    url: https://example.com
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://example.com
    fallback_site: el
cache:
  enabled: true
  ttl_seconds: 300
"#
            ),
        );
        write_fixture(
            root,
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\ntemplate: page.html\n",
        );
        write_fixture(
            root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ntemplate: page.html\n",
        );
        write_fixture(
            root,
            "content/collections/home/el/home.md",
            "---\nid: h_el\nslug: home\nstatus: published\ntitle: Home EL\n---\n",
        );
        write_fixture(
            root,
            "content/collections/home/en/home.md",
            "---\nid: h_en\norigin_id: h_el\nslug: home\nstatus: published\ntitle: Home EN\n---\n",
        );
        write_fixture(
            root,
            "content/collections/pages/el/support.md",
            "---\nid: s_el\nslug: support\nstatus: published\ntitle: Support EL\n---\n",
        );
        write_fixture(
            root,
            "content/collections/pages/en/support.md",
            "---\nid: s_en\norigin_id: s_el\nslug: support\nstatus: published\ntitle: Support EN\n---\n",
        );
        write_fixture(
            root,
            "templates/page.html",
            "<!doctype html><html><body><h1>{{ entry.title }}</h1></body></html>",
        );
    };

    // 1. Default `trailing_slash: never` -> `/en/` 301-> `/en`, `/support/?q=1` 301-> `/support?q=1`.
    setup_site("trailing_slash: never");
    let app_never = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();
    app_never.boot().await.expect("boot app");
    let state_never = Arc::new((*app_never.resolve::<AppState>().await).clone());
    let router_never = wrap_public_router(app_never.clone().into_router(), state_never);

    // Warm static HTML cache on `/en` and `/support`.
    let ok_en = router_never
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/en")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_en.status(), 200);

    // Trailing-slash duplicates return 301 even after cache is warm.
    let redir_en = router_never
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/en/")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redir_en.status(), 301);
    assert_eq!(redir_en.headers().get("location").unwrap(), "/en");

    let redir_sup_q = router_never
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/support/?tab=faq")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redir_sup_q.status(), 301);
    assert_eq!(
        redir_sup_q.headers().get("location").unwrap(),
        "/support?tab=faq"
    );

    // Root `/` stays 200; 404 `/en/nope/` returns 404 directly (no 301 -> 404).
    let root_resp = router_never
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(root_resp.status(), 200);

    let nf_resp = router_never
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/en/nope/")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(nf_resp.status(), 404);

    // 2. `trailing_slash: always` -> `/en` 301-> `/en/`, and `/en/` serves 200 with zero loop.
    setup_site("trailing_slash: always");
    let app_always = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();
    app_always.boot().await.expect("boot app");
    let state_always = Arc::new((*app_always.resolve::<AppState>().await).clone());
    let router_always = wrap_public_router(app_always.clone().into_router(), state_always);

    let redir_to_slash = router_always
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/en?ref=1")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(redir_to_slash.status(), 301);
    assert_eq!(
        redir_to_slash.headers().get("location").unwrap(),
        "/en/?ref=1"
    );

    let ok_with_slash = router_always
        .clone()
        .oneshot(
            AxumRequest::builder()
                .uri("/en/")
                .header("host", "example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_with_slash.status(), 200);
}

#[tokio::test]
async fn public_responses_gzip_compress_and_public_files_emit_cache_control() {
    use flate2::read::GzDecoder;
    use std::io::Read as _;

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path();

    write_fixture(
        root,
        "config/stoke.yaml",
        r#"
sites:
  - handle: default
    name: Perf Site
    locale: en
    url_prefix: /
    url: https://perf.example.com
    default: true
"#,
    );
    write_fixture(
        root,
        "content/collections/pages/collection.yaml",
        "title: Pages\nroute: /{slug}\ntemplate: page.html\n",
    );
    let long_body = "Stoke CMS pure Rust performance paragraph. ".repeat(30);
    write_fixture(
        root,
        "content/collections/pages/about.md",
        &format!("---\nid: p1\nslug: about\nstatus: published\ntitle: About Perf\n---\n{long_body}\n"),
    );
    write_fixture(
        root,
        "templates/page.html",
        "<!doctype html><html><body><h1>{{ entry.title }}</h1><main>{{ entry.body_html | safe }}</main></body></html>",
    );
    let long_css = "body { font-family: sans-serif; color: #111; margin: 0; padding: 0; }\n".repeat(25);
    write_fixture(root, "public/build/assets/app-deadbeef.css", &long_css);
    write_fixture(root, "public/styles.css", &long_css);
    write_binary_fixture(root, "public/fonts/inter.woff2", &vec![b'w'; 1024]);

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    // 1. HTML without Accept-Encoding: gzip -> uncompressed, carries Vary: Accept-Encoding.
    let plain_html = app.get("/about").await;
    plain_html.assert_ok();
    assert!(plain_html.header("content-encoding").is_none());
    assert!(
        plain_html
            .header("vary")
            .unwrap_or_default()
            .to_ascii_lowercase()
            .contains("accept-encoding")
    );
    assert!(plain_html.text().contains("About Perf"));

    // 2. HTML with Accept-Encoding: gzip, br -> gzip-compressed & decodes back identically.
    let gz_html = app
        .get("/about")
        .header("accept-encoding", "gzip, br")
        .await;
    gz_html.assert_ok();
    assert_eq!(gz_html.header("content-encoding"), Some("gzip"));
    let gz_bytes = gz_html.bytes();
    assert!(
        gz_bytes.len() < plain_html.bytes().len(),
        "expected compressed HTML ({}) to be smaller than uncompressed ({})",
        gz_bytes.len(),
        plain_html.bytes().len()
    );
    let mut decoded = String::new();
    GzDecoder::new(gz_bytes.as_ref())
        .read_to_string(&mut decoded)
        .expect("valid gzip HTML");
    assert_eq!(decoded, plain_html.text());

    // 3. Vite build asset under `public/build/assets/*` -> immutable Cache-Control + gzip.
    let build_css = app
        .get("/build/assets/app-deadbeef.css")
        .header("accept-encoding", "gzip, br")
        .await;
    build_css.assert_ok();
    assert_eq!(
        build_css.header("cache-control"),
        Some("public, max-age=31536000, immutable")
    );
    assert_eq!(build_css.header("content-encoding"), Some("gzip"));
    let mut decoded_css = String::new();
    GzDecoder::new(build_css.bytes().as_ref())
        .read_to_string(&mut decoded_css)
        .expect("valid gzip CSS");
    assert_eq!(decoded_css, long_css);

    // 4. Static CSS directly under `public/` -> 1h Cache-Control + gzip.
    let static_css = app
        .get("/styles.css")
        .header("accept-encoding", "gzip")
        .await;
    static_css.assert_ok();
    assert_eq!(static_css.header("cache-control"), Some("public, max-age=3600"));
    assert_eq!(static_css.header("content-encoding"), Some("gzip"));

    // 5. Self-hosted font under `public/fonts/*` -> 7d Cache-Control, NOT gzipped (woff2).
    let font = app
        .get("/fonts/inter.woff2")
        .header("accept-encoding", "gzip, br")
        .await;
    font.assert_ok();
    assert_eq!(font.header("cache-control"), Some("public, max-age=604800"));
    assert!(font.header("content-encoding").is_none());
}

#[tokio::test]
async fn content_api_blocks_secondary_site_global_inheriting_private_flag() {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path();

    write_fixture(
        root,
        "config/stoke.yaml",
        r#"
sites:
  - handle: el
    name: Greek
    locale: el
    url_prefix: /
    url: https://example.com
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://example.com
    fallback_site: el
"#,
    );
    write_fixture(
        root,
        "content/globals/el/integrations.yaml",
        "title: Integrations\nprivate: true\napi_secret: super-secret-key\nlabel: Ενσωματώσεις\n",
    );
    write_fixture(
        root,
        "content/globals/en/integrations.yaml",
        "title: Integrations\nlabel: Integrations\n",
    );

    let app = app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("SESSION_DRIVER", "cookie"),
            ("CACHE_STORE", "memory"),
            ("BROADCAST_CONNECTION", "discard"),
        ])
        .create();

    let el_resp = app.get("/api/v1/content/globals/integrations?site=el").await;
    el_resp.assert_not_found();

    let en_resp = app.get("/api/v1/content/globals/integrations?site=en").await;
    en_resp.assert_not_found();
    assert!(
        !en_resp.text().contains("super-secret-key"),
        "secondary-site global must not leak secrets from private fallback global: {}",
        en_resp.text()
    );
}
