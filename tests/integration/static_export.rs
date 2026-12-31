//! End-to-end integration tests for `stoke build --static` and [`StaticExporter`] (`T6.4`).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use app::console::{BuildCommandReport, MediaImageRenderer};
use app::state::AppState;
use chrono::{DateTime, Utc};
use laravel::Application;
use laravel::testing::prelude::*;
use stoke_templates::{StaticExportError, StaticExportOptions, StaticExporter};
use tempfile::TempDir;

fn build_cli_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1zdGF0aWMtZXhwb3J0LWtleS0zMmI=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("APP_URL", "https://fieldnotes.test"),
        ])
        .create()
}

/// Generates a valid RGB PNG using `image` (already a root dev-dependency) so `ImageTransformer`
/// runs real Lanczos3 resizing + WebP/AVIF/JPEG encoding.
fn generate_test_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(width, height);
    for (x, y, pixel) in img.enumerate_pixels_mut() {
        let r = ((x * 255) / width.max(1)) as u8;
        let g = ((y * 255) / height.max(1)) as u8;
        let b = (((x + y) * 127) / (width + height).max(1)) as u8;
        *pixel = image::Rgb([r, g, b]);
    }
    let mut bytes = Vec::new();
    let dyn_img = image::DynamicImage::ImageRgb8(img);
    dyn_img
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .expect("encode test PNG");
    bytes
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&path, content).expect("write fixture file");
}

fn assert_zero_spa_scripts(html: &str, file_label: &str) {
    // Allow `<script type="application/ld+json">` from `seo_head()` and the site's own compiled
    // Vite+ ES module bundle (`src="/build/assets/..."`). Strictly forbid inline scripts,
    // dev HMR `@vite/client`, and Control Panel `/vendor/stoke-cp/` or Inertia/React scripts.
    let lower = html.to_ascii_lowercase();
    let mut rest = lower.as_str();
    while let Some(idx) = rest.find("<script") {
        let after = &rest[idx..];
        let end_tag = after.find('>').unwrap_or(after.len());
        let open_tag = &after[..end_tag];
        let is_json_ld = open_tag.contains("application/ld+json");
        let is_site_module = open_tag.contains(r#"type="module""#)
            && open_tag.contains(r#"src="/build/assets/"#)
            && !open_tag.contains("/vendor/stoke-cp/");
        assert!(
            is_json_ld || is_site_module,
            "unexpected SPA/CP/inline <script> tag in exported HTML {file_label}: {open_tag}"
        );
        rest = &after[end_tag..];
    }
}

fn is_valid_webp_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP"
}

#[tokio::test]
async fn stoke_build_static_exports_published_site_seo_and_webp_derivatives_excluding_drafts() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("workspace dir");
    let out_parent = TempDir::new().expect("out parent dir");
    let dist_dir = out_parent.path().join("dist");

    // 1. Initialize a clean starter workspace via `stoke init`.
    let init_res = app
        .command(&format!(
            "init --name \"Fieldnotes Export\" --preset editorial --path {}",
            workspace.path().display()
        ))
        .await;
    init_res.assert_successful();

    // 2. Place a real raster PNG + sidecar `.meta/*.yaml` under `storage/app/public/assets/`.
    let asset_dir = workspace.path().join("storage/app/public/assets/heroes");
    fs::create_dir_all(asset_dir.join(".meta")).expect("create asset meta dir");
    let png_bytes = generate_test_png(320, 200);
    let png_hash = blake3::hash(&png_bytes).to_hex().to_string();
    fs::write(asset_dir.join("studio.png"), &png_bytes).expect("write studio.png");
    fs::write(
        asset_dir.join(".meta/studio.png.yaml"),
        format!(
            "alt: Morning studio desk\ncaption: Fieldnotes workspace\nfocal_point:\n  - 0.5\n  - 0.4\nwidth: 320\nheight: 200\nmime_type: image/png\nbytes: {}\ncontent_hash: {png_hash}\n",
            png_bytes.len()
        ),
    )
    .expect("write sidecar yaml");

    // 3. Add a published article referencing the asset, plus a draft, an in_review, and a
    //    future-scheduled entry that MUST NEVER leak into `dist/` or `sitemap.xml`.
    write_file(
        workspace.path(),
        "content/collections/articles/2026-02-01.live-launch.md",
        r#"---
id: 01JEXPORT00000000000000001
blueprint: collections/articles/article
title: Live Launch Story
slug: live-launch
status: published
published_at: 2026-02-01T09:00:00Z
excerpt: A published launch story with transformed media.
tags:
  - guides
seo_title: Live Launch Story
seo_description: A published launch story with transformed media.
seo_noindex: false
seo_image: heroes/studio.png
---

Welcome to our live launch story.
"#,
    );

    write_file(
        workspace.path(),
        "content/collections/articles/2026-02-02.secret-draft.md",
        r#"---
id: 01JEXPORT00000000000000002
blueprint: collections/articles/article
title: Unreleased Secret Draft
slug: secret-draft
status: draft
excerpt: Must never be exported.
seo_noindex: false
---

Confidential draft body.
"#,
    );

    write_file(
        workspace.path(),
        "content/collections/articles/2026-02-03.pending-review.md",
        r#"---
id: 01JEXPORT00000000000000003
blueprint: collections/articles/article
title: Pending AI Review
slug: pending-review
status: in_review
excerpt: Waiting for editor approval.
seo_noindex: false
---

Waiting for approval.
"#,
    );

    write_file(
        workspace.path(),
        "content/collections/articles/2099-12-31.future-scheduled.md",
        r#"---
id: 01JEXPORT00000000000000004
blueprint: collections/articles/article
title: Embargoed Future Release
slug: future-scheduled
status: published
published_at: 2099-12-31T23:59:59Z
excerpt: Scheduled far in the future.
seo_noindex: false
---

Do not leak before 2099.
"#,
    );

    // 4. Wire `/img/thumb/...` and responsive `picture(..., widths=[160, 240])` into `articles/show.html`
    //    plus a custom `errors/404.html` template.
    write_file(
        workspace.path(),
        "templates/articles/show.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<article>
  <h1 {{ stoke_field('title') }}>{{ entry.title }}</h1>
  <img src="{{ 'heroes/studio.png' | image(preset='thumb') }}" alt="Studio thumbnail" loading="lazy">
  <img src="{{ 'heroes/studio.png' | image(w=180, fm='webp', q=80) }}" alt="Studio custom filter" loading="lazy">
  {{ picture('heroes/studio.png', preset='card', widths=[160, 240], sizes='(min-width: 768px) 240px, 160px') }}
  <div class="prose">{{ entry.body_html | safe }}</div>
  <p><a href="/articles">Back to articles</a> | <a href="/rss/articles.xml">RSS Feed</a></p>
</article>
{% endblock %}
"#,
    );
    write_file(
        workspace.path(),
        "templates/errors/404.html",
        r#"{% extends "layouts/base.html" %}
{% block content %}
<section>
  <h1>Page Not Found</h1>
  <p><a href="/">Return home</a></p>
</section>
{% endblock %}
"#,
    );

    // Seed a stale file inside `dist/` to verify `--clean` removes it safely.
    fs::create_dir_all(&dist_dir).expect("create dist dir");
    fs::write(dist_dir.join("stale-old-page.html"), "stale").expect("write stale file");

    // 5. Execute `stoke build --static --clean --out <dist> --base-url https://publish.example.com --json --path <ws>`.
    let build_res = app
        .command(&format!(
            "build --static --clean --out {} --base-url https://publish.example.com --json --path {}",
            dist_dir.display(),
            workspace.path().display()
        ))
        .await;
    build_res.assert_successful();
    assert!(
        build_res.error_output().is_empty(),
        "expected empty stderr in --json mode, got: {:?}",
        build_res.error_output()
    );

    let report: BuildCommandReport =
        serde_json::from_str(build_res.output()).expect("valid build --json payload");
    assert!(report.ok, "expected build ok, got: {report:#?}");
    assert!(report.validation_errors.is_empty());
    let export = report.export.expect("export summary");
    assert!(
        export.broken_links.is_empty(),
        "expected zero broken links inside dist/: {:#?}",
        export.broken_links
    );
    assert!(
        export.pages_written >= 6,
        "expected home, about, articles archive, articles, tags, 404.html"
    );
    assert!(
        export.seo_files_written >= 3,
        "expected sitemap.xml, robots.txt, rss/articles.xml"
    );
    assert!(
        export.images_written >= 4,
        "expected thumb preset, card preset, and responsive custom widths"
    );
    assert!(export.bytes_written > 0);

    // Stale file was wiped by `--clean`.
    assert!(!dist_dir.join("stale-old-page.html").exists());

    // 6. Verify core HTML pages, 404.html, SEO XML, and RSS exist and remain strictly Zero-JS.
    for rel in [
        "index.html",
        "about/index.html",
        "articles/index.html",
        "articles/live-launch/index.html",
        "404.html",
    ] {
        let html = fs::read_to_string(dist_dir.join(rel))
            .unwrap_or_else(|e| panic!("missing exported HTML {rel}: {e}"));
        assert!(html.contains("<!doctype html>") || html.contains("<!DOCTYPE html>"));
        assert_zero_spa_scripts(&html, rel);
        assert!(
            !html.contains("data-stoke-field")
                && !html.contains("data-stoke-block")
                && !html.contains("data-stoke-label"),
            "exported static HTML {rel} must NEVER emit preview-only data-stoke-* markers"
        );
    }

    let sitemap = fs::read_to_string(dist_dir.join("sitemap.xml")).expect("sitemap.xml");
    assert!(sitemap.contains("<urlset"));
    assert!(sitemap.contains("https://publish.example.com/articles/live-launch"));

    let robots = fs::read_to_string(dist_dir.join("robots.txt")).expect("robots.txt");
    assert!(robots.contains("Sitemap: https://publish.example.com/sitemap.xml"));

    let rss = fs::read_to_string(dist_dir.join("rss/articles.xml")).expect("rss/articles.xml");
    assert!(rss.contains("<rss version=\"2.0\""));
    assert!(rss.contains("Live Launch Story"));

    // 7. Draft, in_review, and future-scheduled entries MUST be strictly absent everywhere.
    for forbidden_slug in ["secret-draft", "pending-review", "future-scheduled"] {
        assert!(
            !dist_dir.join(format!("articles/{forbidden_slug}")).exists(),
            "forbidden entry '{forbidden_slug}' must not be exported to dist/"
        );
        assert!(
            !sitemap.contains(forbidden_slug),
            "forbidden entry '{forbidden_slug}' leaked into sitemap.xml"
        );
        assert!(
            !rss.contains(forbidden_slug),
            "forbidden entry '{forbidden_slug}' leaked into rss/articles.xml"
        );
    }

    // 8. Verify pre-rendered `/img/*` WebP derivatives exist on disk with genuine WebP magic bytes,
    //    and custom `picture()` query-string URLs were rewritten to clean static paths.
    let thumb_bytes = fs::read(dist_dir.join("img/thumb/heroes/studio.png"))
        .expect("pre-rendered thumb derivative");
    assert!(
        is_valid_webp_magic(&thumb_bytes),
        "expected RIFF....WEBP magic bytes in dist/img/thumb/heroes/studio.png"
    );

    let card_bytes = fs::read(dist_dir.join("img/card/heroes/studio.png"))
        .expect("pre-rendered card derivative");
    assert!(
        is_valid_webp_magic(&card_bytes),
        "expected RIFF....WEBP magic bytes in dist/img/card/heroes/studio.png"
    );

    // Open Graph `og` JPEG preset referenced by `seo_head()` must also be pre-rendered!
    let og_bytes = fs::read(dist_dir.join("img/og/heroes/studio.png"))
        .expect("pre-rendered og JPEG derivative");
    assert!(
        og_bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "expected JPEG magic bytes in dist/img/og/heroes/studio.png"
    );

    let article_html =
        fs::read_to_string(dist_dir.join("articles/live-launch/index.html")).unwrap();
    assert!(
        !article_html.contains("/img/custom/heroes/studio.png?"),
        "expected query-string custom image URLs to be rewritten cleanly in static HTML"
    );
    assert!(article_html.contains("/img/custom/heroes/studio-"));

    // Confirm at least one rewritten custom WebP file exists on disk with valid WebP magic bytes.
    let custom_webp_files: Vec<&String> = export
        .written_files
        .iter()
        .filter(|p| p.starts_with("img/custom/heroes/studio-") && p.ends_with(".webp"))
        .collect();
    assert!(
        !custom_webp_files.is_empty(),
        "expected pre-rendered custom WebP derivatives in written_files: {:#?}",
        export.written_files
    );
    for rel in custom_webp_files {
        let bytes = fs::read(dist_dir.join(rel)).expect("read custom webp");
        assert!(
            is_valid_webp_magic(&bytes),
            "custom derivative {rel} must have valid WebP magic bytes"
        );
    }
}

#[tokio::test]
async fn stoke_build_fails_closed_without_static_flag_and_on_traversal_attempts() {
    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("workspace dir");

    app.command(&format!(
        "init --name \"Traversal Guard\" --preset minimal --path {}",
        workspace.path().display()
    ))
    .await
    .assert_successful();

    // 1. Omitting `--static` exits 1 with clear JSON/human error.
    let missing_flag = app
        .command(&format!(
            "build --json --path {}",
            workspace.path().display()
        ))
        .await;
    missing_flag.assert_exit_code(1);
    let parsed: BuildCommandReport =
        serde_json::from_str(missing_flag.output()).expect("valid JSON error");
    assert!(!parsed.ok);
    assert!(parsed.error.as_deref().unwrap_or("").contains("--static"));

    // 2. Relative path traversal in `--out` (`../escaped`) fails closed with exit code 1.
    let rel_traversal = app
        .command(&format!(
            "build --static --out ../escaped_dist --json --path {}",
            workspace.path().display()
        ))
        .await;
    rel_traversal.assert_exit_code(1);
    let rel_report: BuildCommandReport =
        serde_json::from_str(rel_traversal.output()).expect("valid JSON error");
    assert!(!rel_report.ok);
    assert!(rel_report.error.as_deref().unwrap_or("").contains(".."));

    // 3. Exporting directly over workspace root (`--out .`) fails closed.
    let clobber_ws = app
        .command(&format!(
            "build --static --clean --out . --json --path {}",
            workspace.path().display()
        ))
        .await;
    clobber_ws.assert_exit_code(1);

    // 4. Asset path traversal inside a rendered HTML `<img src="/img/thumb/%2e%2e/.env">` fails closed.
    write_file(
        workspace.path(),
        "templates/pages/home.html",
        r#"{% extends "layouts/base.html" %}{% block content %}<h1>Home</h1><img src="/img/thumb/%2e%2e/%2e%2e/.env" alt="evil">{% endblock %}"#,
    );
    let state = AppState::load_from_root(workspace.path()).expect("load state");
    let graph = state.content_store.load();
    let renderer = Arc::new(MediaImageRenderer::new(
        Arc::clone(&state.image_transformer),
        Arc::from(state.signing_key()),
    ));
    let safe_out = TempDir::new().expect("safe out");
    let exporter = StaticExporter::new(
        Arc::clone(&graph),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        safe_out.path().join("dist"),
    )
    .with_image_renderer(renderer)
    .with_options(StaticExportOptions::default().with_workspace_root(workspace.path()));

    let err = exporter
        .export()
        .await
        .expect_err("asset path traversal must fail closed");
    assert!(
        matches!(err, StaticExportError::UnsafePath { .. }),
        "expected UnsafePath, got {err:?}"
    );
}

#[tokio::test]
async fn static_exporter_handles_multisite_prefixed_pages_and_rss_feeds() {
    let workspace = TempDir::new().expect("workspace");
    let root = workspace.path();

    write_file(
        root,
        "config/stoke.yaml",
        r#"
brand:
  name: Multi-Site Export
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://multi.example.com
    default: true
  - handle: fr
    name: Français
    locale: fr
    url_prefix: /fr
    url: https://multi.example.com
    default: false
    fallback_site: en
"#,
    );

    write_file(
        root,
        "content/collections/home/collection.yaml",
        "title: Home\nroute: /\ntemplate: pages/home.html\n",
    );
    write_file(
        root,
        "content/collections/home/en/home.md",
        "---\nid: home_en\nblueprint: collections/pages/page\nslug: home\nstatus: published\ntitle: Welcome\n---\n\nEnglish home.\n",
    );
    write_file(
        root,
        "content/collections/home/fr/home.md",
        "---\nid: home_fr\norigin_id: home_en\nblueprint: collections/pages/page\nslug: home\nstatus: published\ntitle: Bienvenue\n---\n\nAccueil français.\n",
    );

    write_file(
        root,
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndated: true\n",
    );
    write_file(
        root,
        "content/collections/articles/en/2026-03-01.hello.md",
        "---\nid: art_en\nblueprint: collections/articles/article\nslug: hello\nstatus: published\npublished_at: 2026-03-01T12:00:00Z\ntitle: Hello\n---\n\nHello world.\n",
    );
    write_file(
        root,
        "content/collections/articles/fr/2026-03-01.bonjour.md",
        "---\nid: art_fr\norigin_id: art_en\nblueprint: collections/articles/article\nslug: bonjour\nstatus: published\npublished_at: 2026-03-01T12:00:00Z\ntitle: Bonjour\n---\n\nBonjour le monde.\n",
    );

    write_file(
        root,
        "templates/pages/home.html",
        r#"<!doctype html><html lang="{{ site.locale }}"><head>{{ seo_head() }}</head><body><h1>{{ title }}</h1><a href="/fr">FR</a></body></html>"#,
    );
    write_file(
        root,
        "templates/articles/show.html",
        r#"<!doctype html><html lang="{{ site.locale }}"><head>{{ seo_head() }}</head><body><h1>{{ title }}</h1><a href="/">Home</a></body></html>"#,
    );

    let state = AppState::load_from_root(root).expect("load multi-site state");
    let graph = state.content_store.load();
    let out_dir = TempDir::new().expect("out dir");
    let dist = out_dir.path().join("dist");
    let fixed_now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let report = StaticExporter::new(
        Arc::clone(&graph),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_options(
        StaticExportOptions::default()
            .with_now(fixed_now)
            .with_workspace_root(root),
    )
    .export()
    .await
    .expect("multi-site export succeeds");

    assert!(report.broken_links.is_empty(), "{:#?}", report.broken_links);
    assert!(dist.join("index.html").is_file());
    assert!(dist.join("fr/index.html").is_file());
    assert!(dist.join("articles/hello/index.html").is_file());
    assert!(dist.join("fr/articles/bonjour/index.html").is_file());
    assert!(dist.join("rss/articles.xml").is_file());
    assert!(dist.join("fr/rss/articles.xml").is_file());

    let fr_home = fs::read_to_string(dist.join("fr/index.html")).unwrap();
    assert!(fr_home.contains("Bienvenue"));
    let fr_rss = fs::read_to_string(dist.join("fr/rss/articles.xml")).unwrap();
    assert!(fr_rss.contains("Bonjour"));
    assert!(fr_rss.contains("https://multi.example.com/fr/rss/articles.xml"));
}

#[tokio::test]
async fn static_exporter_copies_public_vite_bundle_ignores_hot_and_excludes_cp_vendor() {
    let workspace = TempDir::new().expect("workspace");
    let root = workspace.path();

    let report_init = stoke_core::scaffold::init_workspace(
        root,
        &stoke_core::scaffold::ScaffoldOptions {
            name: "Vite Static Export".to_owned(),
            preset: stoke_core::scaffold::ScaffoldPreset::Editorial,
            frontend: stoke_core::scaffold::ScaffoldFrontend::Vite,
            force: true,
        },
    )
    .expect("scaffold vite workspace");
    assert!(!report_init.created.is_empty());

    // Simulate an active local Vite+ dev server (`public/hot`) AND isolated CP assets on disk.
    write_file(root, "public/hot", "http://127.0.0.1:5173\n");
    write_file(
        root,
        "public/vendor/stoke-cp/assets/cp-secret.js",
        "console.log('cp');",
    );
    write_file(root, "public/fonts/custom.woff2", "fake-woff2-bytes");
    // Colliding regular file at `/about` must NOT abort export over CMS `dist/about/index.html`.
    write_file(root, "public/about", "conflicting regular file");

    let config =
        stoke_core::config::StokeConfig::load_from_file_or_default(root.join("config/stoke.yaml"))
            .unwrap();
    let state = AppState::try_from_config_with_signing_key_and_hmr(
        root,
        config,
        Arc::from(&b"static-export-test-key-32-bytes!!"[..]),
        true,
    )
    .expect("load state with HMR enabled");
    let graph = state.content_store.load();
    let out_dir = TempDir::new().expect("out dir");
    let dist = out_dir.path().join("dist");

    let report = StaticExporter::new(
        Arc::clone(&graph),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_options(
        StaticExportOptions::default()
            .with_clean(true)
            .with_workspace_root(root),
    )
    .export()
    .await
    .expect("static export with Vite+ assets succeeds");

    assert!(report.broken_links.is_empty(), "{:#?}", report.broken_links);

    // Public compiled bundle + static files are copied into `dist/`.
    assert!(dist.join("build/assets/site-starter.css").is_file());
    assert!(dist.join("build/assets/site-starter.js").is_file());
    assert!(dist.join("favicon.svg").is_file());
    assert!(dist.join("fonts/custom.woff2").is_file());
    assert!(dist.join("about/index.html").is_file());
    assert!(
        report.warnings.iter().any(|w| w.contains("public/about")),
        "expected collision warning for public/about, got: {:#?}",
        report.warnings
    );

    // Dev hot file, manifest metadata, and CP vendor assets MUST NOT leak into `dist/`.
    assert!(!dist.join("hot").exists());
    assert!(!dist.join("build/manifest.json").exists());
    assert!(!dist.join("vendor/stoke-cp").exists());

    // Exported HTML references compiled `/build/assets/...`, NEVER `http://127.0.0.1:5173`.
    let index_html = fs::read_to_string(dist.join("index.html")).unwrap();
    assert!(index_html.contains("/build/assets/site-starter.css"));
    assert!(index_html.contains("/build/assets/site-starter.js"));
    assert!(index_html.contains("/favicon.svg"));
    assert!(
        !index_html.contains("5173") && !index_html.contains("@vite/client"),
        "static export must never leak local Vite HMR URLs into exported HTML"
    );
}

#[tokio::test]
async fn build_command_enforces_isolation_lock_when_output_dir_lock_is_held() {
    use laravel::time::ToSpan;

    let host_dir = TempDir::new().expect("host dir");
    let app = build_cli_app(host_dir.path());
    let workspace = TempDir::new().expect("workspace dir");
    let out_dir = TempDir::new().expect("out dir");
    let dist = out_dir.path().join("dist");

    app.command(&format!(
        "init --name \"Isolated Export\" --preset minimal --path {}",
        workspace.path().display()
    ))
    .await
    .assert_successful();

    // Compute the normalized cache isolation lock key used by `BuildCommand` (`isolated_exit_code = 1`).
    // Using a canonical parent path proves aliases like `./dist/` share the exact same lock key.
    let canonical_dist = fs::canonicalize(out_dir.path())
        .expect("canonical out_dir")
        .join("dist");
    let digest = blake3::hash(canonical_dist.to_string_lossy().as_bytes()).to_hex();
    let lock_key = format!("framework/command:5:build:{}", &digest[..16]);

    // Hold the isolation lock to simulate a concurrent `stoke build --static --out <dist>` run.
    let (owner_tx, owner_rx) = tokio::sync::oneshot::channel::<()>();
    let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<()>();

    let app_for_lock = app.clone();
    let lock_key_clone = lock_key.clone();
    let holder = tokio::spawn(async move {
        app_for_lock
            .scope(async move || {
                let lock =
                    laravel::cache::lock(&lock_key_clone, 5.minutes()).expect("create cache lock");
                let acquired = lock.acquire().await.expect("acquire cache lock");
                assert!(acquired, "test must acquire build isolation lock");
                let _ = acquired_tx.send(());
                let _ = owner_rx.await;
                let _ = lock.release().await;
            })
            .await;
    });

    acquired_rx.await.expect("lock acquired");

    // 1. While lock is held, `stoke build` (even via an alias like `./dist/`) MUST fail closed
    //    with exit code 1 and not touch `dist/`.
    let alias_dist = format!("{}/./dist/", out_dir.path().display());
    let blocked = app
        .command(&format!(
            "build --static --path {} --out {} --clean",
            workspace.path().display(),
            alias_dist
        ))
        .await;
    blocked
        .assert_exit_code(1)
        .assert_output_contains("The [build] command is already running.");
    assert!(
        !dist.join("index.html").exists(),
        "blocked isolated build must not write into dist/"
    );

    // 1b. While lock is held with `--json`, stdout MUST remain strictly valid JSON with exit 1.
    let blocked_json = app
        .command(&format!(
            "build --static --path {} --out {} --clean --json",
            workspace.path().display(),
            alias_dist
        ))
        .await;
    blocked_json.assert_exit_code(1);
    assert!(
        blocked_json.error_output().is_empty(),
        "expected empty stderr for contended build --json, got: {:?}",
        blocked_json.error_output()
    );
    let blocked_report: BuildCommandReport = serde_json::from_str(blocked_json.output())
        .expect("contended build --json must emit valid JSON");
    assert!(!blocked_report.ok);
    assert!(
        blocked_report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("already running")
    );
    assert!(!dist.join("index.html").exists());

    // 2. Release lock -> build now runs and succeeds cleanly.
    let _ = owner_tx.send(());
    holder.await.expect("lock holder finished");

    let ok = app
        .command(&format!(
            "build --static --path {} --out {} --clean --json",
            workspace.path().display(),
            dist.display()
        ))
        .await;
    ok.assert_successful();
    let parsed: BuildCommandReport = serde_json::from_str(ok.output()).expect("valid json report");
    assert!(parsed.ok);
    assert!(dist.join("index.html").is_file());
}

#[tokio::test]
async fn static_export_omits_templateless_archives_reports_broken_links_and_errors_on_missing_entry_template()
{
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    write_file(
        root,
        "config/stoke.yaml",
        "sites:\n  - handle: default\n    name: Export Archive Test\n    locale: en\n    url_prefix: /\n    url: https://example.com\n    default: true\n",
    );
    write_file(
        root,
        "content/collections/pages/collection.yaml",
        "title: Pages\nroute: /\ntemplate: pages/home.html\n",
    );
    write_file(
        root,
        "content/collections/pages/home.md",
        "---\nid: page_home\nslug: home\nstatus: published\ntitle: Home\n---\n",
    );
    write_file(
        root,
        "content/collections/docs/collection.yaml",
        "title: Docs\nroute: /docs/{slug}\ntemplate: docs/show.html\n",
    );
    write_file(
        root,
        "content/collections/docs/intro.md",
        "---\nid: doc_intro\nslug: intro\nstatus: published\ntitle: Intro\n---\n",
    );
    write_file(
        root,
        "content/taxonomies/tags/taxonomy.yaml",
        "title: Tags\nroute: /tags/{slug}\n",
    );
    write_file(
        root,
        "content/taxonomies/tags/rust.yaml",
        "id: term_rust\nslug: rust\ntitle: Rust\n",
    );
    write_file(
        root,
        "templates/pages/home.html",
        r#"<!doctype html><html><body>
<a href="/docs/intro">Intro</a>
<a href="/docs/">Broken Docs Archive</a>
<a href="/tags">Broken Tags Index</a>
<a href="/tags/rust">Broken Tag Term</a>
</body></html>"#,
    );
    write_file(
        root,
        "templates/docs/show.html",
        "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
    );

    let config =
        stoke_core::config::StokeConfig::load_from_file_or_default(root.join("config/stoke.yaml"))
            .unwrap();
    let state = AppState::from_config(root, config);
    let out_dir = TempDir::new().expect("out dir");
    let dist = out_dir.path().join("dist");

    let report = StaticExporter::new(
        state.content_store.load(),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_options(StaticExportOptions::default().with_clean(true).with_workspace_root(root))
    .export()
    .await
    .expect("export should succeed without crashing on templateless archives");

    assert!(!dist.join("docs/index.html").exists());
    assert!(!dist.join("tags/index.html").exists());
    assert!(!dist.join("tags/rust/index.html").exists());
    let broken: Vec<&str> = report
        .broken_links
        .iter()
        .map(|b| b.resolved_target.as_str())
        .collect();
    assert_eq!(broken, vec!["/docs", "/tags", "/tags/rust"]);

    // Adding an entry whose template is missing MUST fail export with `MissingTemplate`.
    write_file(
        root,
        "content/collections/notes/collection.yaml",
        "title: Notes\nroute: /notes/{slug}\n",
    );
    write_file(
        root,
        "content/collections/notes/broken.md",
        "---\nid: note_broken\nslug: broken\nstatus: published\ntitle: Broken\n---\n",
    );
    state.content_store.reload_full().await.expect("reload");

    let err = StaticExporter::new(
        state.content_store.load(),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_options(StaticExportOptions::default().with_clean(true).with_workspace_root(root))
    .export()
    .await
    .expect_err("entry with missing template must fail static export");
    assert!(
        matches!(err, StaticExportError::MissingTemplate { ref uri, .. } if uri == "/notes/broken"),
        "expected MissingTemplate for /notes/broken, got: {err:?}"
    );
}

#[tokio::test]
async fn static_export_discovers_audio_video_data_attrs_download_links_json_ld_and_include_all_assets()
{
    let workspace = TempDir::new().expect("workspace");
    let root = workspace.path();
    let dist_dir = TempDir::new().expect("dist dir");

    write_file(
        root,
        "config/stoke.yaml",
        "sites:\n  - handle: default\n    name: Media Site\n    url: https://media.example.com\n    locale: en\n    url_prefix: /\n    default: true\n",
    );
    write_file(
        root,
        "content/collections/home/collection.yaml",
        "title: Home\nroute: /\ntemplate: pages/home.html\n",
    );
    write_file(
        root,
        "content/collections/home/home.md",
        "---\nid: home_1\nslug: home\nstatus: published\ntitle: Media Home\n---\n",
    );

    // Raw assets referenced across `<audio src>`, `<video data-wide poster>`, `<a href>`, JSON-LD,
    // plus one unreferenced asset tested via `--include-all-assets`.
    let assets_dir = root.join("storage/app/public/assets");
    fs::create_dir_all(assets_dir.join("audio")).unwrap();
    fs::create_dir_all(assets_dir.join("video")).unwrap();
    fs::create_dir_all(assets_dir.join("docs")).unwrap();
    fs::write(assets_dir.join("audio/clip.m4a"), b"fake-m4a").unwrap();
    fs::write(assets_dir.join("video/hero.mp4"), b"fake-mp4").unwrap();
    fs::write(assets_dir.join("video/poster.png"), generate_test_png(64, 64)).unwrap();
    fs::write(assets_dir.join("docs/brochure.pdf"), b"%PDF-1.4\n").unwrap();
    fs::write(assets_dir.join("brand-logo.png"), generate_test_png(64, 64)).unwrap();
    fs::write(assets_dir.join("js-only.json"), br#"{"ok":true}"#).unwrap();

    write_file(
        root,
        "templates/pages/home.html",
        r#"<!doctype html>
<html>
<head>
  <script type="application/ld+json">{"@context":"https://schema.org","@type":"Organization","logo":"https://media.example.com/assets/brand-logo.png"}</script>
</head>
<body>
  <audio src="/assets/audio/clip.m4a" controls></audio>
  <video data-wide="/assets/video/hero.mp4" poster="/assets/video/poster.png" data-state="idle" data-route="/not-an-asset"></video>
  <a href="/assets/docs/brochure.pdf">Download Brochure</a>
</body>
</html>"#,
    );

    let config =
        stoke_core::config::StokeConfig::load_from_file_or_default(root.join("config/stoke.yaml"))
            .unwrap();
    let state = AppState::from_config(root, config);
    let renderer = Arc::new(MediaImageRenderer::new(
        Arc::clone(&state.image_transformer),
        app::state::resolve_media_signing_key(),
    ));

    let dist = dist_dir.path().join("dist");
    let report = StaticExporter::new(
        state.content_store.load(),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_image_renderer(renderer.clone())
    .with_options(StaticExportOptions::default().with_clean(true).with_workspace_root(root))
    .export()
    .await
    .expect("export should succeed");

    assert!(
        report.broken_links.is_empty(),
        "expected zero broken links (non-asset data-* ignored): {:#?}",
        report.broken_links
    );
    assert!(dist.join("assets/audio/clip.m4a").is_file());
    assert!(dist.join("assets/video/hero.mp4").is_file());
    assert!(dist.join("assets/video/poster.png").is_file());
    assert!(dist.join("assets/docs/brochure.pdf").is_file());
    assert!(dist.join("assets/brand-logo.png").is_file());
    assert!(
        !dist.join("assets/js-only.json").exists(),
        "unreferenced asset should not be copied without include_all_assets"
    );

    // Enabling `include_all_assets` copies unreferenced assets as well.
    let report_all = StaticExporter::new(
        state.content_store.load(),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_image_renderer(renderer.clone())
    .with_options(
        StaticExportOptions::default()
            .with_clean(true)
            .with_include_all_assets(true)
            .with_workspace_root(root),
    )
    .export()
    .await
    .expect("export with include_all_assets should succeed");
    assert!(report_all.broken_links.is_empty());
    assert!(dist.join("assets/js-only.json").is_file());

    // Missing asset in `data-wide` or `<audio src>` is reported (never silently omitted).
    write_file(
        root,
        "templates/pages/home.html",
        r#"<!doctype html><html><body><audio src="/assets/audio/missing.m4a"></audio><video data-wide="/assets/video/missing.mp4"></video></body></html>"#,
    );
    state.templates.reload().unwrap();
    let report_missing = StaticExporter::new(
        state.content_store.load(),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        &dist,
    )
    .with_image_renderer(renderer)
    .with_options(StaticExportOptions::default().with_clean(true).with_workspace_root(root))
    .export()
    .await
    .expect("export returns broken_links report");
    let broken_targets: Vec<&str> = report_missing
        .broken_links
        .iter()
        .map(|b| b.resolved_target.as_str())
        .collect();
    assert!(
        broken_targets.contains(&"/assets/audio/missing.m4a")
            && broken_targets.contains(&"/assets/video/missing.mp4"),
        "expected missing audio and data-wide assets to be reported, got: {broken_targets:?}"
    );
}

#[tokio::test]
async fn static_export_supports_file_html_style_and_trailing_slash_always_consistently() {
    let workspace = TempDir::new().expect("workspace");
    let root = workspace.path();
    let dist_dir = TempDir::new().expect("dist dir");

    write_file(
        root,
        "config/stoke.yaml",
        r#"
sites:
  - handle: el
    name: Ελληνικά
    locale: el
    url_prefix: /
    url: https://pages.example.com
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://pages.example.com
    fallback_site: el
"#,
    );
    write_file(
        root,
        "content/collections/home/collection.yaml",
        "title: Home\nroute: /\ntemplate: page.html\n",
    );
    write_file(
        root,
        "content/collections/pages/collection.yaml",
        "title: Pages\nroute: /{slug}\ntemplate: page.html\n",
    );
    write_file(
        root,
        "content/collections/home/el/home.md",
        "---\nid: h_el\nslug: home\nstatus: published\ntitle: Αρχική\n---\n",
    );
    write_file(
        root,
        "content/collections/home/en/home.md",
        "---\nid: h_en\norigin_id: h_el\nslug: home\nstatus: published\ntitle: Home\n---\n",
    );
    write_file(
        root,
        "content/collections/pages/el/support.md",
        "---\nid: s_el\nslug: support\nstatus: published\ntitle: Υποστήριξη\n---\n",
    );
    write_file(
        root,
        "content/collections/pages/en/support.md",
        "---\nid: s_en\norigin_id: s_el\nslug: support\nstatus: published\ntitle: Support\n---\n",
    );
    write_file(
        root,
        "templates/page.html",
        r#"<!doctype html>
<html>
<head>{{ seo_head() }}</head>
<body>
  <h1>{{ entry.title }}</h1>
  {% for p in collection('pages') %}<a class="page-link" href="{{ p.uri }}">{{ p.title }}</a>{% endfor %}
  {% for t in translations() %}<a class="lang-link" href="{{ t.uri }}">{{ t.name }}</a>{% endfor %}
</body>
</html>"#,
    );

    write_file(
        root,
        "templates/errors/404.html",
        r#"<!doctype html><html lang="{{ site.locale }}"><head>{{ seo_head() }}</head><body><h1>404 {{ site.name }}</h1></body></html>"#,
    );

    // 1. Default `trailing_slash: never` + `--html-style file` (Cloudflare Pages flat HTML).
    let cfg_never =
        stoke_core::config::StokeConfig::load_from_file_or_default(root.join("config/stoke.yaml"))
            .unwrap();
    let state_never = AppState::from_config(root, cfg_never);
    let file_dist = dist_dir.path().join("dist-file");
    let report_file = StaticExporter::new(
        state_never.content_store.load(),
        Arc::clone(&state_never.templates),
        Arc::clone(&state_never.site_router),
        Arc::clone(&state_never.config),
        &file_dist,
    )
    .with_options(
        StaticExportOptions::default()
            .with_clean(true)
            .with_html_style(stoke_templates::StaticHtmlStyle::File)
            .with_workspace_root(root),
    )
    .export()
    .await
    .expect("file-style export should succeed");
    assert!(
        report_file.broken_links.is_empty(),
        "unexpected broken links in file style: {:#?}",
        report_file.broken_links
    );
    assert!(file_dist.join("index.html").is_file());
    assert!(file_dist.join("support.html").is_file());
    assert!(file_dist.join("en.html").is_file());
    assert!(file_dist.join("en/support.html").is_file());
    assert!(file_dist.join("404.html").is_file());
    assert!(file_dist.join("en/404.html").is_file());
    assert!(
        fs::read_to_string(file_dist.join("404.html"))
            .unwrap()
            .contains(r#"<html lang="el">"#)
    );
    assert!(
        fs::read_to_string(file_dist.join("en/404.html"))
            .unwrap()
            .contains(r#"<html lang="en">"#)
    );
    assert!(!file_dist.join("support/index.html").exists());
    let en_sup_file_html = fs::read_to_string(file_dist.join("en/support.html")).unwrap();
    assert!(
        en_sup_file_html.contains(r#"<link rel="canonical" href="https://pages.example.com/en/support">"#),
        "got: {en_sup_file_html}"
    );

    // 2. `trailing_slash: always` + default `directory` style: links, canonicals, hreflang, sitemap, and files all agree.
    write_file(
        root,
        "config/stoke.yaml",
        r#"
trailing_slash: always
sites:
  - handle: el
    name: Ελληνικά
    locale: el
    url_prefix: /
    url: https://pages.example.com
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://pages.example.com
    fallback_site: el
"#,
    );
    let cfg_always =
        stoke_core::config::StokeConfig::load_from_file_or_default(root.join("config/stoke.yaml"))
            .unwrap();
    let state_always = AppState::from_config(root, cfg_always);
    let dir_dist = dist_dir.path().join("dist-dir");
    let report_dir = StaticExporter::new(
        state_always.content_store.load(),
        Arc::clone(&state_always.templates),
        Arc::clone(&state_always.site_router),
        Arc::clone(&state_always.config),
        &dir_dist,
    )
    .with_options(StaticExportOptions::default().with_clean(true).with_workspace_root(root))
    .export()
    .await
    .expect("directory-style export with trailing_slash: always should succeed");
    assert!(
        report_dir.broken_links.is_empty(),
        "unexpected broken links with trailing_slash: always: {:#?}",
        report_dir.broken_links
    );
    assert!(dir_dist.join("support/index.html").is_file());
    assert!(dir_dist.join("en/index.html").is_file());
    assert!(dir_dist.join("en/support/index.html").is_file());

    let en_sup_dir_html = fs::read_to_string(dir_dist.join("en/support/index.html")).unwrap();
    assert!(
        en_sup_dir_html.contains(r#"<link rel="canonical" href="https://pages.example.com/en/support/">"#),
        "expected trailing-slash canonical: {en_sup_dir_html}"
    );
    assert!(
        en_sup_dir_html.contains(r#"href="https://pages.example.com/support/""#),
        "expected trailing-slash hreflang: {en_sup_dir_html}"
    );
    assert!(
        en_sup_dir_html.contains(r#"href="/en/support/""#),
        "expected trailing-slash entry.uri / translations link: {en_sup_dir_html}"
    );

    let sitemap = fs::read_to_string(dir_dist.join("sitemap.xml")).unwrap();
    assert!(
        sitemap.contains("<loc>https://pages.example.com/support/</loc>")
            && sitemap.contains("<loc>https://pages.example.com/en/</loc>")
            && sitemap.contains("<loc>https://pages.example.com/en/support/</loc>"),
        "expected trailing-slash sitemap locs: {sitemap}"
    );
}
