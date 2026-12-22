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
        register_preview_overlay(&fixture.state, draft_override, Duration::minutes(5));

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
        register_preview_overlay(&fixture.state, pub_override, Duration::minutes(5));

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
        register_preview_overlay(&fixture.state, new_entry, Duration::minutes(5));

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
        register_preview_overlay(&fixture.state, expired_draft, Duration::seconds(-10));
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
