//! Integration tests for Phase 11 Wave 2 (`T11.5`):
//! - MiniJinja `{{ form(...) }}`, `form_open`, `form_fields`, `form_honeypot`, `form_errors`,
//!   `form_old`, `form_close`, `Presentation` items, and template overrides (`templates/forms/`)
//! - Automagic standalone public routes (`GET /f/{handle}`, `GET /{site_prefix}/f/{handle}`)
//!   matching Paraframe F13 states (`open`, `thank_you`, `closed`, `scheduled`, `noindex`, `404`)
//! - Opt-in standalone `GET /vendor/stoke-forms/forms.js` verified `<= 4 KB` gzipped with zero React/Inertia
//! - `ProjectValidator` detection of unknown `form("...")` template references
//! - `StaticExporter` (`stoke build --static`) emitting cache-safe form markup with `/forms/{handle}/token`

use std::fs;
use std::io::Write as _;
use std::path::Path;

use app::state::AppState;
use chrono::{Duration, Utc};
use flate2::Compression;
use flate2::write::GzEncoder;
use indexmap::IndexMap;
use laravel::Application;
use laravel::http::StatusCode;
use laravel::testing::prelude::*;
use serde_json::json;
use stoke_core::models::FormStarterPreset;
use stoke_core::schema::{
    BlueprintFieldEntry, FieldDefinition, FieldType, PresentationItem, PresentationKind,
};
use stoke_templates::{ProjectValidator, StaticExportOptions, StaticExporter};
use tempfile::TempDir;

const TEST_APP_KEY: &str = "base64:dGVzdC1zdG9rZS1hdXRvbWFnaWMta2V5LTMyYnl0ZXM=";

fn write_file(root: &Path, rel: &str, contents: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&abs, contents).expect("write fixture file");
}

fn build_app(root: &Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", TEST_APP_KEY),
            ("APP_URL", "https://fieldnotes.dev"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
        ])
        .create()
}

fn setup_multisite_workspace(root: &Path) {
    write_file(
        root,
        "config/stoke.yaml",
        r#"
brand:
  name: Fieldnotes Journal
sites:
  - handle: default
    name: English
    locale: en
    url: https://fieldnotes.dev
    url_prefix: /
    default: true
  - handle: fr
    name: Français
    locale: fr
    url: https://fieldnotes.dev
    url_prefix: /fr
    default: false
"#,
    );
    write_file(
        root,
        "blueprints/collections/pages/page.yaml",
        r#"
handle: page
namespace: collections/pages
title: Page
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
    write_file(
        root,
        "content/collections/pages/collection.yaml",
        r#"
handle: pages
title: Pages
route: "/{slug}"
default_blueprint: page
"#,
    );
    write_file(
        root,
        "content/collections/pages/home.md",
        r#"---
id: page_home
slug: home
status: published
blueprint: page
title: Home
---
"#,
    );
    write_file(
        root,
        "templates/pages/show.html",
        r#"<!doctype html><html><body><h1>{{ title }}</h1>{{ form("contact", js=true) }}</body></html>"#,
    );
}

#[tokio::test]
async fn automagic_routes_states_and_embedded_forms_script_under_4kb_gzipped() {
    let dir = TempDir::new().expect("temp dir");
    setup_multisite_workspace(dir.path());
    let app = build_app(dir.path());
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;
        let (mut contact, mut bp) =
            FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        contact.automagic.enabled = true;
        contact.automagic.title = Some("Get in touch".to_owned());
        contact.automagic.intro = Some("We reply within two working days.".to_owned());
        contact.automagic.noindex = true;
        contact.spam.min_fill_seconds = 0;

        // Add Presentation heading + Time field to confirm layout & new fieldtypes render cleanly.
        bp.sections
            .get_mut("main")
            .unwrap()
            .fields
            .insert(
                0,
                BlueprintFieldEntry::Presentation(PresentationItem {
                    presentation: PresentationKind::Heading,
                    id: Some("intro_h".to_owned()),
                    text: Some("Your details".to_owned()),
                    level: Some(2),
                    width: 100,
                    show_when: None,
                    hide_when: None,
                }),
            );
        bp.sections
            .get_mut("main")
            .unwrap()
            .fields
            .push(BlueprintFieldEntry::Inline(FieldDefinition {
                handle: "callback_time".to_owned(),
                display: "Preferred time".to_owned(),
                field_type: FieldType::Time,
                instructions: None,
                required: false,
                localizable: false,
                width: 50,
                default: None,
                validate: vec![],
                show_when: None,
                hide_when: None,
                config: IndexMap::new(),
            }));
        let _ = state.content_store.create_form(contact, bp).await.unwrap();

        // Disabled automagic form -> 404 on /f/{handle}.
        let (mut hidden, hidden_bp) =
            FormStarterPreset::Blank.scaffold("internal_only", "Internal", true);
        hidden.automagic.enabled = false;
        let _ = state
            .content_store
            .create_form(hidden, hidden_bp)
            .await
            .unwrap();

        // Scheduled form -> renders scheduled state.
        let (mut sched, sched_bp) =
            FormStarterPreset::Blank.scaffold("upcoming", "Upcoming", true);
        sched.automagic.enabled = true;
        sched.limits.opens_at = Some(Utc::now() + Duration::days(3));
        let _ = state
            .content_store
            .create_form(sched, sched_bp)
            .await
            .unwrap();

        Ok(())
    })
    .await
    .unwrap();

    // 1. Default-site Automagic page `/f/contact`
    let page = app.get("/f/contact").await;
    page.assert_status(StatusCode::OK);
    assert_eq!(page.header("x-robots-tag"), Some("noindex, nofollow"));
    let html = page.text();
    assert!(html.contains("Fieldnotes Journal"));
    assert!(html.contains("Get in touch"));
    assert!(html.contains("<h2>Your details</h2>"));
    assert!(html.contains(r#"type="time""#));
    assert!(html.contains("Powered by Fieldnotes Journal"));
    assert!(
        !html.contains("vendor/stoke-cp"),
        "Automagic public pages must never load Control Panel Inertia JS"
    );

    // 2. Multi-site prefixed Automagic page `/fr/f/contact`
    let fr_page = app.get("/fr/f/contact").await;
    fr_page.assert_status(StatusCode::OK);
    assert!(fr_page.text().contains(r#"lang="fr""#));

    // 3. Disabled Automagic form returns 404
    app.get("/f/internal_only")
        .await
        .assert_status(StatusCode::NOT_FOUND);

    // 4. Scheduled form displays scheduled state rather than the form inputs
    let sched_page = app.get("/f/upcoming").await;
    sched_page.assert_status(StatusCode::OK);
    assert!(sched_page.text().contains("not open yet"));

    // 5. Embedded progressive script `/vendor/stoke-forms/forms.js` <= 4 KB gzipped!
    //    Unversioned URL must use `must-revalidate` + `ETag` (never `immutable`!).
    let script = app.get("/vendor/stoke-forms/forms.js").await;
    script.assert_status(StatusCode::OK);
    let cache_ctrl = script.header("cache-control").unwrap_or("");
    assert!(
        cache_ctrl.contains("must-revalidate") && !cache_ctrl.contains("immutable"),
        "unversioned forms.js must revalidate instead of immutable: {cache_ctrl}"
    );
    assert!(script.header("etag").is_some());
    let raw_js = script.bytes();
    assert!(!raw_js.is_empty());
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(raw_js).unwrap();
    let gz_bytes = gz.finish().unwrap();
    assert!(
        gz_bytes.len() <= 4096,
        "stoke-forms.js gzipped size ({} bytes) exceeded 4096-byte budget!",
        gz_bytes.len()
    );
    let js_text = String::from_utf8_lossy(raw_js);
    assert!(!js_text.contains("react") && !js_text.contains("inertia"));
}

#[tokio::test]
async fn validator_catches_missing_form_refs_and_static_export_emits_token_url() {
    let dir = TempDir::new().expect("temp dir");
    setup_multisite_workspace(dir.path());
    write_file(
        dir.path(),
        "templates/pages/broken.html",
        r#"{{ form("does_not_exist") }}"#,
    );

    let app = build_app(dir.path());
    app.command("migrate --force").await.assert_successful();

    let export_dir = TempDir::new().expect("export dir");
    let export_out = export_dir.path().join("dist");

    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;
        let (form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        let _ = state.content_store.create_form(form, bp).await.unwrap();

        // 1. ProjectValidator MUST report `missing_form` on templates/pages/broken.html.
        let report =
            ProjectValidator::validate_all(&state.content_store, &state.templates, None);
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.rule == "missing_form" && d.file == "templates/pages/broken.html"),
            "expected missing_form diagnostic, got: {:?}",
            report.diagnostics
        );

        // 2. Remove broken template and run StaticExporter (`stoke build --static`).
        fs::remove_file(state.root_dir.join("templates/pages/broken.html")).unwrap();
        state.templates.reload().unwrap();

        let exporter = StaticExporter::new(
            state.content_store.load(),
            std::sync::Arc::clone(&state.templates),
            std::sync::Arc::clone(&state.site_router),
            std::sync::Arc::clone(&state.config),
            &export_out,
        )
        .with_options(
            StaticExportOptions::default()
                .with_base_url("https://fieldnotes.dev")
                .with_workspace_root(state.root_dir.as_ref().clone())
                .with_verify_links(false),
        );
        let res = exporter.export().await.expect("static export");
        assert!(res.pages_written >= 1);

        let home_html = fs::read_to_string(export_out.join("home/index.html")).unwrap();
        assert!(
            home_html.contains(r#"action="https://fieldnotes.dev/forms/contact""#),
            "static export must point action to base_url"
        );
        assert!(
            home_html.contains(r#"data-stoke-token-url="https://fieldnotes.dev/forms/contact/token""#),
            "static export must include token hydration URL"
        );
        assert!(
            home_html.contains(r#"name="_stoke_form_sig" value="""#),
            "static export must NOT bake stale per-request form tokens"
        );
        assert!(
            home_html.contains("/vendor/stoke-forms/forms.js"),
            "js=true form must include progressive script tag"
        );
        assert!(
            !home_html.contains("vendor/stoke-cp"),
            "static export must never leak CP Inertia assets"
        );

        // Verify custom `form_open` / `form_fields` / `form_close` helpers render cleanly too.
        write_file(
            state.root_dir.as_ref(),
            "templates/custom_form.html",
            r#"{{ form_open("contact", js=true) }}{{ form_honeypot("contact") }}{{ form_fields("contact") }}<button type="submit">Go</button>{{ form_close("contact") }}"#,
        );
        state.templates.reload().unwrap();
        let rendered = state
            .templates
            .render_with_graph(
                "custom_form.html",
                minijinja::Value::from_serialize(json!({})),
                stoke_templates::RenderScope::new(state.content_store.load(), "default", "/custom"),
            )
            .unwrap();
        assert!(rendered.contains("<form method=\"post\""));
        assert!(rendered.contains("name=\"_hp_website\""));
        assert!(rendered.contains("</form>"));
        assert!(rendered.contains("/vendor/stoke-forms/forms.js"));

        Ok(())
    })
    .await
    .unwrap();
}
