//! Integration tests for `R8.1` Wave 3 — Editorial Intelligence:
//!
//! 1. `SeoAssistantAgent` (`Model::Cheapest`, `#[derive(ai::Schema)]` + `#[validate(...)]` bounds,
//!    `StokeTokenBudgetMiddleware` enforcement).
//! 2. Blueprint-aware `TranslatorAgent` + durable `AiTranslateEntryWorkflow` (`stoke.ai_translate`):
//!    strictly translates `localizable: true` fields + `body_markdown`, ignores LLM attempts to
//!    overwrite non-localizable fields, preserves Replicator & Aesop block `id`/`type`/`enabled`
//!    invariants, executes 1 automatic self-healing retry on validation failures, fails closed on
//!    unfixable Blueprint/V2.4 readback violations, writes localized entries strictly as
//!    `InReview`/`Draft` under `draft_only_policy`, persists `Revision` + `EditorialReview` +
//!    `AuditLog`, broadcasts `EditorialReviewUpdated` + `EntrySaved`, plus `stoke ai:translate` CLI.
//! 3. Multimodal media services (`src/ai/media.rs`) & bulk CLI `stoke ai:alt-text`:
//!    raster alt-text/caption generation + atomic `.meta/*.yaml` writes, dry-run-by-default CLI
//!    round-trip (`--missing`, `--apply`, `--json`), audio transcription (`.diarize()`),
//!    article narration (`ai::audio(...)`) with magic-byte enforcement, and AI image generation
//!    (`ai::image(...)`) piped through `stoke-media` sniff + pixel-count caps.
//! 4. Calibrated classification (`src/ai/classify.rs`): `#[derive(ai::Classify)] EditorialReadiness`,
//!    confidence-thresholded auto-taxonomy term suggestions grounded strictly in configured
//!    `Taxonomy` terms (zero hallucinated slugs), and multimodal image-to-alt verification.
//! 5. RBAC + CSRF + per-user rate-limited CP JSON endpoints (`/cp/api/ai/*`), returning
//!    `503 ai_not_configured` when disabled and `Cache-Control: private, no-store` everywhere.
//!
//! Uses all five `laravel::ai` test fakes (`ai::fake()`, `ai::fake_classification()`,
//! `ai::fake_images()`, `ai::fake_audio()`, `ai::fake_transcriptions()`) with `.prevent_stray_*()`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use app::ai::agents::{GeneratedSeoMeta, SeoAssistantAgent, TranslatedEntryPatch, TranslatorAgent};
use app::ai::classify::pick_best_taxonomy_term;
use app::ai::media::{AssetAltTextAgent, GeneratedAssetMeta};
use app::compat::ai::record_daily_token_usage;
use app::console::{AiAltTextCliReport, AiSeoFillCliReport, AiTranslateCliReport};
use app::events::{EditorialReviewUpdated, EntrySaved};
use app::models::{AiProposal, AuditLog, EditorialReview, Revision, Role, User};
use app::state::AppState;
use app::workflows::{
    AI_BULK_ALT_TEXT_WORKFLOW_NAME, AI_BULK_SEO_WORKFLOW_NAME, AiBulkAltTextOutcome,
    AiBulkAltTextWorkflow, AiBulkSeoMetaOutcome, AiBulkSeoMetaWorkflow, AiTranslateEntryWorkflow,
    AiTranslateOutcome,
};
use laravel::Application;
use laravel::ai::{
    self, Agent as _, ClassificationReply, GeneratedImage, Reply, TranscriptionSegment,
};
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::workflow;
use serde_json::{Value, json};
use stoke_core::codec::MAX_FRONTMATTER_BYTES;
use stoke_core::schema::{AesopNode, EntryStatus, FieldValue};
use tempfile::TempDir;

const ARTICLE_ID: &str = "01JW3ART000000000000000001";
const PAGE_ID: &str = "01JW3PAG000000000000000001";
const BLOCK_HERO_ID: &str = "01JW3BLK000000000000000001";
const AESOP_SET_ID: &str = "01JW3SET000000000000000001";

/// Minimal valid 4x4 RGB PNG image bytes.
fn tiny_png_bytes() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([27, 27, 31, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, image::ImageFormat::Png)
        .expect("encode png");
    buf.into_inner()
}

/// Minimal header-only PNG claiming massive dimensions to trigger `stoke-media` pixel-cap checks.
fn oversized_header_png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IEND", &[]);
    png
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Minimal valid RIFF/WAVE header bytes (16-bit mono PCM).
fn tiny_wav_bytes() -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&36u32.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&8000u32.to_le_bytes());
    out.extend_from_slice(&16000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// Minimal valid ID3v2 MP3 bytes.
fn tiny_mp3_bytes() -> Vec<u8> {
    let mut out = Vec::from(&b"ID3\x03\x00\x00\x00\x00\x00\x00"[..]);
    out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00, 0x00, 0x00]);
    out
}

fn build_wave3_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blocks")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
    fs::create_dir_all(root.join("blueprints/collections/pages")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/en")).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/fr")).unwrap();
    fs::create_dir_all(root.join("content/collections/pages/en")).unwrap();
    fs::create_dir_all(root.join("content/taxonomies/categories")).unwrap();
    fs::create_dir_all(root.join("content/taxonomies/tags")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets/heroes/.meta")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets/audio/.meta")).unwrap();
    fs::create_dir_all(root.join("templates/articles")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Journal
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
media:
  max_width: 2048
  max_height: 2048
  max_upload_bytes: 5242880
"##,
    )
    .unwrap();

    fs::write(
        root.join("blocks/callout.yaml"),
        r#"
handle: callout
namespace: blocks
title: Callout
sections:
  main:
    display: Callout
    placement: main
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: body
        display: Body
        type: textarea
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
        localizable: true
        validate:
          - rule: min_length
            value: 5
      - handle: summary
        display: Summary
        type: textarea
        required: true
        localizable: true
        validate:
          - rule: min_length
            value: 10
      - handle: author_handle
        display: Author Handle
        type: text
        required: true
        localizable: false
      - handle: featured_image
        display: Featured Image
        type: text
        localizable: false
      - handle: blocks
        display: Page Blocks
        type: replicator
        localizable: true
        config:
          blocks:
            - callout
      - handle: rich
        display: Rich Narrative
        type: aesop
        localizable: true
        config:
          sets:
            - callout
"#,
    )
    .unwrap();

    fs::write(
        root.join("blueprints/collections/pages/page.yaml"),
        r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Page
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
"#,
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\nsites:\n  - en\n  - fr\ntaxonomies:\n  - categories\n  - tags\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/collection.yaml"),
        "title: Pages\nroute: /{slug}\ndefault_blueprint: collections/pages/page\nsites:\n  - en\n",
    )
    .unwrap();

    fs::write(
        root.join("content/taxonomies/categories/taxonomy.yaml"),
        "title: Categories\nroute: /categories/{slug}\nsites:\n  - en\n  - fr\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/categories/engineering.yaml"),
        "title: Engineering\ndescription: Systems architecture, Rust, and backend design.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/categories/design.yaml"),
        "title: Design\ndescription: Typography, editorial craft, and visual systems.\n",
    )
    .unwrap();

    fs::write(
        root.join("content/taxonomies/tags/taxonomy.yaml"),
        "title: Tags\nroute: /tags/{slug}\nsites:\n  - en\n  - fr\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/tags/rust.yaml"),
        "title: Rust\ndescription: Rust programming language and ecosystem.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/tags/flat-files.yaml"),
        "title: Flat Files\ndescription: Git-backed Markdown and YAML content stores.\n",
    )
    .unwrap();
    fs::write(
        root.join("content/taxonomies/tags/photography.yaml"),
        "title: Photography\ndescription: Film and digital field photography.\n",
    )
    .unwrap();

    fs::write(
        root.join("content/collections/articles/en/flat-file-architecture.md"),
        format!(
            r#"---
id: {ARTICLE_ID}
blueprint: collections/articles/article
title: Flat-File CMS Architecture in Rust
slug: flat-file-architecture
status: published
published_at: 2026-12-10T09:00:00Z
updated_at: 2026-12-18T10:00:00Z
summary: How atomic Markdown and YAML stores deliver deterministic Git workflows without runtime database overhead.
author_handle: elena-vance
featured_image: heroes/forest-trail.png
blocks:
  - id: {BLOCK_HERO_ID}
    type: callout
    enabled: true
    heading: Deterministic Atomic Writes
    body: Every content write goes through SafePath and fsync rename.
rich:
  - kind: prose
    node:
      type: paragraph
      content:
        - type: text
          text: Flat files stay readable in Git diffs forever.
  - kind: set
    id: {AESOP_SET_ID}
    type: callout
    enabled: true
    values:
      heading: Key Invariant
      body: Never mutate block IDs during translation.
---
Stoke stores content as clean Markdown with YAML 1.2 frontmatter while isolating operational queues and reviews in SQL.
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("content/collections/pages/en/about.md"),
        format!(
            r#"---
id: {PAGE_ID}
blueprint: collections/pages/page
title: About Fieldnotes
slug: about
status: published
---
Independent publication on software craft.
"#
        ),
    )
    .unwrap();

    fs::write(
        root.join("templates/articles/show.html"),
        "<!doctype html><html><body><h1>{{ entry.title }}</h1></body></html>",
    )
    .unwrap();

    // Seed media assets: 2 raster PNGs (1 missing alt, 1 already annotated), 1 SVG, 1 WAV audio.
    let png = tiny_png_bytes();
    let png_hash = blake3::hash(&png).to_hex().to_string();
    fs::write(root.join("storage/app/public/assets/heroes/forest-trail.png"), &png).unwrap();
    fs::write(
        root.join("storage/app/public/assets/heroes/.meta/forest-trail.png.yaml"),
        format!(
            "focal_point:\n  - 0.5\n  - 0.5\nwidth: 4\nheight: 4\nmime_type: image/png\nbytes: {}\ncontent_hash: {png_hash}\n",
            png.len()
        ),
    )
    .unwrap();

    fs::write(root.join("storage/app/public/assets/heroes/annotated.png"), &png).unwrap();
    fs::write(
        root.join("storage/app/public/assets/heroes/.meta/annotated.png.yaml"),
        format!(
            "alt: Existing editorial hero photograph\nfocal_point:\n  - 0.5\n  - 0.5\nwidth: 4\nheight: 4\nmime_type: image/png\nbytes: {}\ncontent_hash: {png_hash}\n",
            png.len()
        ),
    )
    .unwrap();

    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>"#;
    fs::write(root.join("storage/app/public/assets/heroes/mark.svg"), svg).unwrap();
    fs::write(
        root.join("storage/app/public/assets/heroes/.meta/mark.svg.yaml"),
        format!("mime_type: image/svg+xml\nbytes: {}\n", svg.len()),
    )
    .unwrap();

    let wav = tiny_wav_bytes();
    fs::write(root.join("storage/app/public/assets/audio/interview.wav"), &wav).unwrap();
    fs::write(
        root.join("storage/app/public/assets/audio/.meta/interview.wav.yaml"),
        format!(
            "credit: Studio Recording\nmime_type: audio/wav\nbytes: {}\ncustom:\n  episode: '04'\n",
            wav.len()
        ),
    )
    .unwrap();

    dir
}

fn wave3_app(root: &Path, extra_envs: &[(&str, &str)]) -> Application {
    let mut envs: Vec<(&str, &str)> = vec![
        ("APP_ENV", "testing"),
        ("APP_KEY", "base64:dGVzdC1zdG9rZS1haS1mb3VuZGF0aW9uLWtleS0zMmI="),
        ("DB_CONNECTION", "sqlite"),
        ("DATABASE_URL", "sqlite::memory:"),
        ("CACHE_STORE", "memory"),
        ("BROADCAST_CONNECTION", "reverb"),
        ("REVERB_APP_ID", "stoke-w3-test"),
        ("REVERB_APP_KEY", "stoke-w3-key"),
        ("REVERB_APP_SECRET", "stoke-w3-secret"),
        ("REVERB_HOST", "127.0.0.1"),
        ("REVERB_PORT", "8080"),
        ("REVERB_SCHEME", "http"),
    ];
    envs.extend_from_slice(extra_envs);

    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(envs)
        .refresh_database()
        .create()
}

fn enabled_ai_envs() -> Vec<(&'static str, &'static str)> {
    vec![
        ("STOKE_AI_ENABLED", "true"),
        ("STOKE_AI_PROVIDER", "openai"),
        ("OPENAI_API_KEY", "sk-test-openai-wave3-secret-never-log"),
        ("AI_CLASSIFICATION_PROVIDER", "gemini"),
        ("GEMINI_API_KEY", "AIzaSyTestWave3SecretKey1234567890123"),
        ("STOKE_AI_ALT_TEXT_ENABLED", "true"),
        ("STOKE_AI_IMAGE_GENERATION_ENABLED", "true"),
        ("STOKE_AI_AUDIO_NARRATION_ENABLED", "true"),
        ("STOKE_AI_TRANSCRIPTION_ENABLED", "true"),
        ("STOKE_AI_DRAFT_ONLY", "true"),
    ]
}

async fn assign_role(user: &User, role: &Role) -> laravel::Result<()> {
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(())
}

fn assert_no_store_headers(resp: &laravel::testing::TestResponse) {
    assert_eq!(
        resp.header("cache-control"),
        Some("private, no-store"),
        "expected Cache-Control: private, no-store on CP AI endpoint"
    );
    assert_eq!(
        resp.header("x-content-type-options"),
        Some("nosniff"),
        "expected X-Content-Type-Options: nosniff on CP AI endpoint"
    );
}

// ---------------------------------------------------------------------------
// 1. Disabled 503 ai_not_configured, policy-disabled 403, RBAC 403, Guest 401,
//    CSRF 403, and per-user rate-limit 429
// ---------------------------------------------------------------------------

#[laravel::test]
async fn disabled_ai_returns_503_and_rbac_and_csrf_fail_closed() -> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let app = wave3_app(dir.path(), &[]);

    app.scope(async || {
        // Keep all 5 stray guards armed: disabled / denied requests must NEVER touch any AI fake.
        let ai_fake = ai::fake().prevent_stray_prompts();
        let cls_fake = ai::fake_classification().prevent_stray_classifications();
        let img_fake = ai::fake_images().prevent_stray_images();
        let aud_fake = ai::fake_audio().prevent_stray_audio();
        let trn_fake = ai::fake_transcriptions().prevent_stray_transcriptions();

        let admin = create!(User {
            name: "Super Admin",
            email: "admin@fieldnotes.dev",
            password: "Wave3AdminPassword2026!",
            is_super_admin: true,
        })
        .await?;

        let viewer_role = create!(Role {
            handle: "viewer",
            title: "Viewer",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let viewer = create!(User {
            name: "Viewer Only",
            email: "viewer@fieldnotes.dev",
            password: "ViewerPassword2026!",
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        let articles_editor_role = create!(Role {
            handle: "articles_editor",
            title: "Articles Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let articles_editor = create!(User {
            name: "Articles Editor",
            email: "editor@fieldnotes.dev",
            password: "EditorPassword2026!",
        })
        .await?;
        assign_role(&articles_editor, &articles_editor_role).await?;

        // A. Guest requests receive 401 across all 7 CP AI endpoints.
        for (path, body) in [
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/translate/fr"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/classify"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/narrate"), json!({})),
            ("/cp/api/ai/assets/alt-text".to_owned(), json!({ "path": "heroes/forest-trail.png" })),
            ("/cp/api/ai/assets/transcribe".to_owned(), json!({ "path": "audio/interview.wav" })),
            ("/cp/api/ai/assets/generate".to_owned(), json!({ "prompt": "minimal forest" })),
        ] {
            let resp = app
                .post(&path)
                .header("accept", "application/json")
                .json(body)
                .await;
            assert_eq!(resp.status(), 401, "expected 401 for guest on {path}");
        }

        // B. Cross-site CSRF protection returns 403 + X-CSRF-Error: token-mismatch + private no-store.
        let login_page = app.get("/cp/login").await;
        let login_resp = app
            .post("/cp/login")
            .with_cookies_from(&login_page)
            .form([
                ("email", admin.email.as_str()),
                ("password", "Wave3AdminPassword2026!"),
            ])
            .await;
        login_resp.assert_redirect();

        let csrf_resp = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"))
            .with_cookies_from(&login_resp)
            .header("sec-fetch-site", "cross-site")
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(csrf_resp.status(), 403);
        assert_eq!(csrf_resp.header("x-csrf-error"), Some("token-mismatch"));
        assert_no_store_headers(&csrf_resp);

        // C. RBAC runs BEFORE AI availability: unprivileged users receive 403 Forbidden even when AI is disabled.
        for (path, body) in [
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/translate/fr"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/narrate"), json!({})),
            ("/cp/api/ai/assets/alt-text".to_owned(), json!({ "path": "heroes/forest-trail.png" })),
            ("/cp/api/ai/assets/transcribe".to_owned(), json!({ "path": "audio/interview.wav" })),
            ("/cp/api/ai/assets/generate".to_owned(), json!({ "prompt": "forest sunrise" })),
        ] {
            let resp = app
                .post(&path)
                .acting_as(&viewer)
                .header("accept", "application/json")
                .json(body)
                .await;
            assert_eq!(resp.status(), 403, "viewer must be denied on {path}");
            assert_no_store_headers(&resp);
            let json_body: Value = resp.json();
            assert_eq!(json_body["error"], "forbidden");
        }

        // Collection-scoped RBAC: articles_editor cannot invoke SEO on `pages`.
        let cross_col = app
            .post(format!("/cp/api/ai/entries/pages/{PAGE_ID}/seo"))
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(cross_col.status(), 403);
        assert_no_store_headers(&cross_col);
        assert_eq!(cross_col.json()["error"], "forbidden");

        // D. Authorized super-admin gets 503 ai_not_configured + Cache-Control: private, no-store on ALL 7 endpoints when disabled.
        for (path, body) in [
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/translate/fr"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/classify"), json!({})),
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/narrate"), json!({})),
            ("/cp/api/ai/assets/alt-text".to_owned(), json!({ "path": "heroes/forest-trail.png" })),
            ("/cp/api/ai/assets/transcribe".to_owned(), json!({ "path": "audio/interview.wav" })),
            ("/cp/api/ai/assets/generate".to_owned(), json!({ "prompt": "forest sunrise" })),
        ] {
            let resp = app
                .post(&path)
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(body)
                .await;
            assert_eq!(resp.status(), 503, "expected 503 ai_not_configured on {path}");
            assert_no_store_headers(&resp);
            let body_json: Value = resp.json();
            assert_eq!(body_json["error"], "ai_not_configured", "body: {body_json}");
        }

        ai_fake.assert_nothing_prompted();
        cls_fake.assert_nothing_classified();
        img_fake.assert_nothing_generated();
        aud_fake.assert_nothing_generated();
        trn_fake.assert_nothing_generated();

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 2. SeoAssistantAgent + Token Budget + Per-User Rate Limiting
// ---------------------------------------------------------------------------

#[laravel::test]
async fn seo_assistant_endpoint_enforces_schema_cheapest_model_budget_and_rate_limit()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let mut envs = enabled_ai_envs();
    envs.push(("STOKE_AI_DAILY_TOKEN_BUDGET", "500"));
    envs.push(("STOKE_AI_RATE_LIMIT_RPM", "3"));
    let app = wave3_app(dir.path(), &envs);

    app.scope(async || {
        let editor_role = create!(Role {
            handle: "editor",
            title: "Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let editor = create!(User {
            name: "Elena Vance",
            email: "elena@fieldnotes.dev",
            password: "EditorPassword2026!",
        })
        .await?;
        assign_role(&editor, &editor_role).await?;

        let ai_fake = ai::fake()
            .reply::<SeoAssistantAgent>(GeneratedSeoMeta {
                seo_title: "Flat-File CMS Architecture in Rust | Fieldnotes".to_owned(),
                seo_description: "Learn how atomic Markdown and YAML flat-file stores deliver deterministic Git workflows in Rust without runtime database overhead.".to_owned(),
                excerpt: "Atomic Markdown and YAML storage paired with SQL operational queues delivers clean Git diffs and fast publishing.".to_owned(),
                suggested_keywords: vec![
                    "rust cms".to_owned(),
                    "flat-file cms".to_owned(),
                    "git workflow".to_owned(),
                ],
            })
            .reply::<SeoAssistantAgent>(GeneratedSeoMeta {
                seo_title: "Second Valid SEO Title for Rate Limit Test".to_owned(),
                seo_description: "A second valid SEO meta description exceeding forty characters cleanly for testing rate limits.".to_owned(),
                excerpt: "Short valid excerpt.".to_owned(),
                suggested_keywords: vec!["stoke".to_owned()],
            })
            .prevent_stray_prompts();

        // 1. Valid SEO generation returns 200 with structured GeneratedSeoMeta + no-store headers.
        let res = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        res.assert_ok();
        assert_no_store_headers(&res);
        let body: Value = res.json();
        assert_eq!(body["ok"], true);
        assert_eq!(body["entryId"], ARTICLE_ID);
        assert_eq!(
            body["meta"]["seo_title"],
            "Flat-File CMS Architecture in Rust | Fieldnotes"
        );
        assert_eq!(body["meta"]["suggested_keywords"].as_array().unwrap().len(), 3);

        // Confirm SeoAssistantAgent used cheapest tier model and passed entry content.
        let recorded = ai_fake.recorded();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].agent, "SeoAssistantAgent");
        assert!(recorded[0].text.contains("Flat-File CMS Architecture in Rust"));

        // 2. Exhaust daily token budget -> StokeTokenBudgetMiddleware halts BEFORE calling provider
        //    and endpoint returns 429 ai_budget_exhausted.
        record_daily_token_usage(500).await?;
        let budget_res = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(budget_res.status(), 429);
        assert_no_store_headers(&budget_res);
        assert_eq!(budget_res.json()["error"], "ai_budget_exhausted");

        // 3. Third request uses 3rd RPM slot (still hits budget), 4th exceeds RPM=3 -> 429 too_many_requests + Retry-After.
        let third = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(third.status(), 429);

        let limited = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/seo"))
            .acting_as(&editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(limited.status(), 429);
        assert_no_store_headers(&limited);
        assert!(limited.header("retry-after").is_some());
        assert_eq!(limited.json()["error"], "too_many_requests");

        // Budget exhaustion prevented any extra provider calls beyond the first valid call.
        assert_eq!(ai_fake.recorded().len(), 1);

        // Direct schema validation check: invalid bounds fail `Schema::validate()`.
        let too_short = GeneratedSeoMeta {
            seo_title: "Short".to_owned(),
            seo_description: "Too short".to_owned(),
            excerpt: "ok".to_owned(),
            suggested_keywords: (0..10).map(|i| format!("kw-{i}")).collect(),
        };
        let errs = laravel::ai::Schema::validate(&too_short).unwrap_err();
        assert!(errs.iter().any(|e| e.contains("seo_title")));
        assert!(errs.iter().any(|e| e.contains("seo_description")));
        assert!(errs.iter().any(|e| e.contains("suggested_keywords")));

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 3. Durable AiTranslateEntryWorkflow, Blueprint Localizable Isolation,
//    Immutable Block IDs/Types + 1 Self-Healing Retry, V2.4 Guard, Reviews,
//    Broadcasts, HTTP Dispatch & Isolated CLI `stoke ai:translate`
// ---------------------------------------------------------------------------

#[laravel::test]
async fn durable_translation_workflow_preserves_invariants_self_heals_and_writes_in_review()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let app = wave3_app(dir.path(), &enabled_ai_envs());

    app.scope(async || {
        let editor_role = create!(Role {
            handle: "editor",
            title: "Editor",
            permissions: json!(["entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let editor = create!(User {
            name: "Claire Moreau",
            email: "claire@fieldnotes.dev",
            password: "EditorPassword2026!",
        })
        .await?;
        assign_role(&editor, &editor_role).await?;

        // A. HTTP POST /cp/api/ai/entries/articles/{id}/translate/fr dispatches durable workflow
        //    and deduplicates concurrent triggers via `.unique(...)`.
        {
            let wf_fake = workflow::fake();
            let first = app
                .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/translate/fr"))
                .acting_as(&editor)
                .header("accept", "application/json")
                .json(json!({}))
                .await;
            assert_eq!(first.status(), 202);
            assert_no_store_headers(&first);
            let first_json: Value = first.json();
            assert_eq!(first_json["ok"], true);
            assert_eq!(first_json["targetSite"], "fr");
            assert_eq!(first_json["originSite"], "en");
            assert_eq!(first_json["draftOnlyPolicy"], true);
            assert_eq!(first_json["alreadyRunning"], false);
            assert!(first_json["workflowRunId"].as_str().is_some());
            wf_fake.assert_started::<AiTranslateEntryWorkflow>();
        }

        // B. Execute real durable `AiTranslateEntryWorkflow`:
        //    Attempt 1 deliberately mutates Replicator block ID AND tries to overwrite non-localizable
        //    `author_handle` / `featured_image`.
        //    Attempt 2 (automatic 1 self-healing retry) fixes block IDs/types while still trying to
        //    smuggle non-localizable `author_handle` (which MUST be stripped!).
        let broadcasts = broadcast::fake();

        let bad_attempt_1 = TranslatedEntryPatch {
            title: Some("Architecture CMS Fichiers Plats en Rust".to_owned()),
            slug: Some("architecture-fichiers-plats".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Architecture CMS Fichiers Plats en Rust")),
                (
                    "summary".to_owned(),
                    json!("Comment les fichiers Markdown et YAML atomiques offrent des workflows Git fiables."),
                ),
                // Adversarial attempt to mutate non-localizable field:
                ("author_handle".to_owned(), json!("hacked-author")),
                ("featured_image".to_owned(), json!("heroes/evil.png")),
                // Mutated block ID (MUST fail block invariant check and trigger self-healing retry!):
                (
                    "blocks".to_owned(),
                    json!([
                        {
                            "id": "WRONG_MUTATED_BLOCK_ID",
                            "type": "callout",
                            "enabled": true,
                            "heading": "Écritures Atomiques Déterministes",
                            "body": "Chaque écriture passe par SafePath et fsync."
                        }
                    ]),
                ),
                (
                    "rich".to_owned(),
                    json!([
                        {
                            "kind": "prose",
                            "node": {
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Les fichiers plats restent lisibles dans Git." }]
                            }
                        },
                        {
                            "kind": "set",
                            "id": AESOP_SET_ID,
                            "type": "callout",
                            "enabled": true,
                            "values": {
                                "heading": "Invariant Clé",
                                "body": "Ne jamais modifier les identifiants de bloc."
                            }
                        }
                    ]),
                ),
            ]),
            body_markdown: Some("Stoke stocke le contenu en Markdown propre avec YAML 1.2.".to_owned()),
            translator_notes: Some("Translated idioms naturally for French readers.".to_owned()),
        };

        let repaired_attempt_2 = TranslatedEntryPatch {
            title: Some("Architecture CMS Fichiers Plats en Rust".to_owned()),
            slug: Some("architecture-fichiers-plats".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Architecture CMS Fichiers Plats en Rust")),
                (
                    "summary".to_owned(),
                    json!("Comment les fichiers Markdown et YAML atomiques offrent des workflows Git déterministes."),
                ),
                // Still tries to sneak non-localizable field — MUST be stripped!
                ("author_handle".to_owned(), json!("sneaky-override")),
                (
                    "blocks".to_owned(),
                    json!([
                        {
                            "id": BLOCK_HERO_ID,
                            "type": "callout",
                            "enabled": true,
                            "heading": "Écritures Atomiques Déterministes",
                            "body": "Chaque écriture passe par SafePath et fsync."
                        }
                    ]),
                ),
                (
                    "rich".to_owned(),
                    json!([
                        {
                            "kind": "prose",
                            "node": {
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Les fichiers plats restent lisibles dans Git." }]
                            }
                        },
                        {
                            "kind": "set",
                            "id": AESOP_SET_ID,
                            "type": "callout",
                            "enabled": true,
                            "values": {
                                "heading": "Invariant Clé",
                                "body": "Ne jamais modifier les identifiants de bloc."
                            }
                        }
                    ]),
                ),
            ]),
            body_markdown: Some("Stoke stocke le contenu en Markdown propre avec YAML 1.2.".to_owned()),
            translator_notes: Some("Fixed block ID preservation on retry.".to_owned()),
        };

        let ai_fake = ai::fake()
            .script::<TranslatorAgent>([Reply::output(bad_attempt_1)])
            .script::<TranslatorAgent>([Reply::output(repaired_attempt_2)])
            .prevent_stray_prompts();

        let run = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(editor.id),
                requested_by_name: Some(editor.name.clone()),
                overwrite_existing: false,
            })
            .await;

        run.assert_completed()
            .assert_step_ran("translate_fields")
            .assert_step_ran("write_localized_draft");
        let outcome: AiTranslateOutcome = run
            .info()
            .expect("workflow info")
            .output()?
            .expect("workflow completed with outcome");
        assert_eq!(outcome.origin_entry_id, ARTICLE_ID);
        assert_eq!(outcome.origin_site, "en");
        assert_eq!(outcome.target_site, "fr");
        assert_eq!(outcome.slug, "architecture-fichiers-plats");
        assert_eq!(outcome.status, "in_review");
        assert!(outcome.policy_downgraded_to_draft);
        assert_eq!(outcome.attempts, 2, "expected 1 automatic self-healing retry");

        // Confirm repair prompt sent diagnostics back to TranslatorAgent on attempt 2.
        let prompts = ai_fake.recorded();
        assert_eq!(prompts.len(), 2);
        assert!(
            prompts[1].text.contains("immutable_block_structure"),
            "retry prompt must include block invariant diagnostic, got: {}",
            prompts[1].text
        );
        // Non-localizable fields must NEVER have been sent as localizable_fields in prompt 1.
        assert!(!prompts[0].text.contains("elena-vance"));
        assert!(!prompts[0].text.contains("heroes/forest-trail.png"));

        // Verify persisted flat-file entry invariants.
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let fr_entry = graph
            .entries_by_id
            .get(&outcome.entry_id)
            .expect("localized French entry in ContentGraph");
        assert_eq!(fr_entry.status, EntryStatus::InReview);
        assert_eq!(fr_entry.site, "fr");
        assert_eq!(fr_entry.origin_id.as_deref(), Some(ARTICLE_ID));
        assert_eq!(
            fr_entry.data.get("title"),
            Some(&FieldValue::String("Architecture CMS Fichiers Plats en Rust".to_owned()))
        );
        // Non-localizable fields MUST NOT be stored on the localized entry, and MUST resolve from origin!
        assert!(!fr_entry.data.contains_key("author_handle"));
        assert!(!fr_entry.data.contains_key("featured_image"));
        assert_eq!(
            graph.resolve_entry_field(fr_entry, "author_handle"),
            FieldValue::String("elena-vance".to_owned())
        );
        assert_eq!(
            graph.resolve_entry_field(fr_entry, "featured_image"),
            FieldValue::String("heroes/forest-trail.png".to_owned())
        );

        // Verify Replicator & Aesop block IDs and types stayed 100% verbatim.
        match fr_entry.data.get("blocks") {
            Some(FieldValue::Replicator(blocks)) => {
                assert_eq!(blocks.len(), 1);
                assert_eq!(blocks[0].id, BLOCK_HERO_ID);
                assert_eq!(blocks[0].block_type, "callout");
                assert!(blocks[0].enabled);
            }
            other => panic!("expected Replicator blocks, got {other:?}"),
        }
        match fr_entry.data.get("rich") {
            Some(FieldValue::Aesop(nodes)) => {
                assert_eq!(nodes.len(), 2);
                assert!(matches!(
                    &nodes[1],
                    AesopNode::Set { id, block_type, enabled: true, .. }
                        if id == AESOP_SET_ID && block_type == "callout"
                ));
            }
            other => panic!("expected Aesop nodes, got {other:?}"),
        }

        // Verify Revision, EditorialReview, and AuditLog rows were persisted.
        let rev = Revision::find(outcome.revision_id)
            .await?
            .expect("revision recorded");
        assert_eq!(rev.entry_id, outcome.entry_id);
        assert_eq!(rev.site, "fr");

        let review = EditorialReview::find(outcome.review_id)
            .await?
            .expect("editorial review recorded");
        assert_eq!(review.entry_id, outcome.entry_id);
        assert_eq!(review.status, "in_review");
        assert_eq!(
            review.base_revision_id, None,
            "brand-new translation must have base_revision_id == None so AI Inbox Reject discards it"
        );
        assert_eq!(
            review.base_etag, None,
            "brand-new translation must have base_etag == None"
        );
        assert!(
            review
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("AI translation from en -> fr"))
        );

        let audit = AuditLog::query()
            .filter(AuditLog::action.eq("ai.translate.write"))
            .first()
            .await?
            .expect("audit log recorded");
        assert_eq!(audit.actor_type, "ai_sdk");
        assert_eq!(audit.outcome, "ok");

        // Verify both EditorialReviewUpdated and EntrySaved were broadcast.
        broadcasts.assert_broadcasted::<EditorialReviewUpdated>();
        broadcasts.assert_broadcasted::<EntrySaved>();

        Ok(())
    })
    .await
}

#[laravel::test]
async fn translation_cli_supports_dry_run_and_apply_and_v24_readback_fails_closed()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let app = wave3_app(dir.path(), &enabled_ai_envs());

    app.scope(async || {
        // 1. V2.4 readback guard: frontmatter exceeding MAX_FRONTMATTER_BYTES (2 MiB) fails both
        //    attempts and writes ZERO files.
        let oversized_patch = TranslatedEntryPatch {
            title: Some("Oversized Entry".to_owned()),
            slug: Some("oversized-entry".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Oversized Entry Title")),
                ("summary".to_owned(), json!("x".repeat(MAX_FRONTMATTER_BYTES + 1024))),
                (
                    "blocks".to_owned(),
                    json!([{ "id": BLOCK_HERO_ID, "type": "callout", "enabled": true, "heading": "H", "body": "B" }]),
                ),
                (
                    "rich".to_owned(),
                    json!([
                        { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "ok" }] } },
                        { "kind": "set", "id": AESOP_SET_ID, "type": "callout", "enabled": true, "values": { "heading": "H", "body": "B" } }
                    ]),
                ),
            ]),
            body_markdown: Some("Short body".to_owned()),
            translator_notes: None,
        };

        let valid_patch = TranslatedEntryPatch {
            title: Some("Guide Architecture Fichiers Plats".to_owned()),
            slug: Some("guide-fichiers-plats".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Guide Architecture Fichiers Plats")),
                (
                    "summary".to_owned(),
                    json!("Résumé complet en français pour tester la commande CLI ai:translate."),
                ),
                (
                    "blocks".to_owned(),
                    json!([{ "id": BLOCK_HERO_ID, "type": "callout", "enabled": true, "heading": "Écritures", "body": "Atomiques." }]),
                ),
                (
                    "rich".to_owned(),
                    json!([
                        { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "Texte traduit." }] } },
                        { "kind": "set", "id": AESOP_SET_ID, "type": "callout", "enabled": true, "values": { "heading": "Clé", "body": "Invariant." } }
                    ]),
                ),
            ]),
            body_markdown: Some("Corps traduit proprement.".to_owned()),
            translator_notes: None,
        };

        let _ai_fake = ai::fake()
            // Two oversized attempts for V2.4 refusal test:
            .script::<TranslatorAgent>([Reply::output(oversized_patch.clone())])
            .script::<TranslatorAgent>([Reply::output(oversized_patch)])
            // One valid patch for CLI dry-run:
            .script::<TranslatorAgent>([Reply::output(valid_patch.clone())])
            // One valid patch for CLI actual write:
            .script::<TranslatorAgent>([Reply::output(valid_patch)])
            .prevent_stray_prompts();

        // Fail-closed V2.4 check via CLI:
        let v24_cmd = app
            .command_args(["ai:translate", "articles", ARTICLE_ID, "--to", "fr", "--json"])
            .await;
        v24_cmd.assert_exit_code(1);
        let v24_report: AiTranslateCliReport = serde_json::from_str(v24_cmd.output())
            .expect("valid json report");
        assert!(!v24_report.ok);
        assert_eq!(v24_report.failed, 1);
        assert!(
            fs::read_dir(dir.path().join("content/collections/articles/fr"))?.next().is_none(),
            "V2.4 refusal must write zero files"
        );

        // 2. CLI `--missing --dry-run --json` previews translation without writing files or SQL rows.
        let dry_cmd = app
            .command_args(["ai:translate", "articles", "--to", "fr", "--missing", "--dry-run", "--json"])
            .await;
        dry_cmd.assert_successful();
        let dry_report: AiTranslateCliReport = serde_json::from_str(dry_cmd.output())?;
        assert!(dry_report.ok);
        assert!(dry_report.dry_run);
        assert_eq!(dry_report.translated, 1);
        assert!(!dry_report.items[0].written);
        assert_eq!(dry_report.items[0].status, "dry_run");
        assert!(
            fs::read_dir(dir.path().join("content/collections/articles/fr"))?.next().is_none(),
            "dry-run must not write files"
        );
        assert_eq!(EditorialReview::query().get().await?.len(), 0);

        // 3. CLI `--missing --json` writes localized French draft + Revision + EditorialReview.
        let apply_cmd = app
            .command_args(["ai:translate", "articles", "--to", "fr", "--missing", "--json"])
            .await;
        apply_cmd.assert_successful();
        let apply_report: AiTranslateCliReport = serde_json::from_str(apply_cmd.output())?;
        assert!(apply_report.ok);
        assert!(!apply_report.dry_run);
        assert_eq!(apply_report.translated, 1);
        assert!(apply_report.items[0].written);
        assert_eq!(apply_report.items[0].status, "in_review");
        assert!(apply_report.items[0].review_id.is_some());
        assert!(apply_report.items[0].revision_id.is_some());
        assert_eq!(EditorialReview::query().get().await?.len(), 1);

        // 4. Subsequent `--missing --json` finds 0 untranslated entries (zero stray LLM calls!).
        let noop_cmd = app
            .command_args(["ai:translate", "articles", "--to", "fr", "--missing", "--json"])
            .await;
        noop_cmd.assert_successful();
        let noop_report: AiTranslateCliReport = serde_json::from_str(noop_cmd.output())?;
        assert!(noop_report.ok);
        assert_eq!(noop_report.translated, 0);
        assert!(noop_report.items.is_empty());

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 4. Multimodal Media Endpoints + Bulk CLI `stoke ai:alt-text` Round-Trip
//    + Image Pixel Caps / Malicious Audio Sniff Rejection
// ---------------------------------------------------------------------------

#[laravel::test]
async fn multimodal_media_endpoints_and_bulk_alt_text_cli_round_trip() -> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let app = wave3_app(dir.path(), &enabled_ai_envs());

    app.scope(async || {
        let media_role = create!(Role {
            handle: "media_editor",
            title: "Media Editor",
            permissions: json!([
                "entries.view:articles",
                "assets.view",
                "assets.edit",
                "assets.upload"
            ]),
        })
        .await?;
        let user = create!(User {
            name: "Maya Lin",
            email: "maya@fieldnotes.dev",
            password: "MediaPassword2026!",
        })
        .await?;
        assign_role(&user, &media_role).await?;

        let ai_fake = ai::fake()
            // 1. HTTP alt-text preview (apply=false)
            .reply::<AssetAltTextAgent>(GeneratedAssetMeta {
                alt: "Sunlit pine forest trail winding through misty hills".to_owned(),
                caption: Some("Early morning light along the northern ridge.".to_owned()),
            })
            // 2. CLI dry-run on forest-trail.png (still missing alt!)
            .reply::<AssetAltTextAgent>(GeneratedAssetMeta {
                alt: "Sunlit pine forest trail winding through misty hills".to_owned(),
                caption: Some("Morning fog above the cedar path.".to_owned()),
            })
            // 3. CLI --missing --apply on forest-trail.png
            .reply::<AssetAltTextAgent>(GeneratedAssetMeta {
                alt: "Sunlit pine forest trail winding through misty hills".to_owned(),
                caption: Some("Morning fog above the cedar path.".to_owned()),
            })
            .prevent_stray_prompts();

        let cls_fake = ai::fake_classification()
            .reply(ClassificationReply::new().decide(0.93))
            .prevent_stray_classifications();

        let trn_fake = ai::fake_transcriptions()
            .reply_segments(
                "Welcome to Fieldnotes. Today we explore flat-file CMS design.",
                [
                    TranscriptionSegment::new("Welcome to Fieldnotes.", "Speaker 1", 0.0, 2.4),
                    TranscriptionSegment::new(
                        "Today we explore flat-file CMS design.",
                        "Speaker 2",
                        2.5,
                        6.1,
                    ),
                ],
            )
            .prevent_stray_transcriptions();

        let aud_fake = ai::fake_audio()
            // 1. Valid MP3 audio bytes -> passes stoke-media magic-byte sniffing
            .reply_with_mime(tiny_mp3_bytes(), "audio/mpeg")
            // 2. Spoofed HTML script claiming audio/mpeg -> MUST be rejected!
            .reply_with_mime(b"<script>alert(1)</script>".to_vec(), "audio/mpeg")
            .prevent_stray_audio();

        let img_fake = ai::fake_images()
            // 1. Valid 4x4 PNG -> passes stoke-media sniff & dimension caps
            .reply(tiny_png_bytes())
            // 2. Oversized 10000x10000 pixel-bomb PNG -> rejected by stoke-media DimensionsExceeded
            .reply(oversized_header_png_bytes(10_000, 10_000))
            // 3. Disguised SVG payload -> rejected
            .reply_images([GeneratedImage::new(
                br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#.to_vec(),
                "image/svg+xml",
            )])
            .prevent_stray_images();

        // A. Alt-text HTTP preview (`apply: false`) + multimodal verification (`verify: true`).
        let alt_preview = app
            .post("/cp/api/ai/assets/alt-text")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({
                "path": "heroes/forest-trail.png",
                "apply": false,
                "verify": true
            }))
            .await;
        alt_preview.assert_ok();
        assert_no_store_headers(&alt_preview);
        let alt_json: Value = alt_preview.json();
        assert_eq!(alt_json["ok"], true);
        assert_eq!(alt_json["applied"], false);
        assert_eq!(
            alt_json["alt"],
            "Sunlit pine forest trail winding through misty hills"
        );
        assert_eq!(alt_json["verification"]["accurate"], true);
        assert!(alt_json["verification"]["probability"].as_f64().unwrap() >= 0.9);
        // Assert multimodal attachment reached classification fake:
        cls_fake.assert_classified(|req| req.input.is_multimodal());

        // SVG alt-text MUST be blocked by safe_asset_attachment (`422 svg_attachment_blocked`).
        let svg_alt = app
            .post("/cp/api/ai/assets/alt-text")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({ "path": "heroes/mark.svg", "apply": false }))
            .await;
        assert_eq!(svg_alt.status(), 422);
        assert_no_store_headers(&svg_alt);
        assert_eq!(svg_alt.json()["error"], "svg_attachment_blocked");

        // B. Bulk CLI `stoke ai:alt-text --folder heroes --missing --json` (dry-run default!).
        let dry_alt = app
            .command_args(["ai:alt-text", "--folder", "heroes", "--missing", "--json"])
            .await;
        dry_alt.assert_successful();
        let dry_report: AiAltTextCliReport = serde_json::from_str(dry_alt.output())?;
        assert!(dry_report.ok);
        assert!(dry_report.dry_run);
        assert_eq!(dry_report.scanned_raster, 2, "must scan 2 PNGs and ignore SVG");
        assert_eq!(dry_report.targeted, 1, "only forest-trail.png is missing alt");
        assert_eq!(dry_report.skipped, 1, "annotated.png already has alt");
        assert_eq!(dry_report.updated, 0, "dry-run must not write sidecars");

        // Confirm sidecar still has no `alt` after dry-run.
        let sidecar_before = fs::read_to_string(
            dir.path().join("storage/app/public/assets/heroes/.meta/forest-trail.png.yaml"),
        )?;
        assert!(!sidecar_before.contains("alt:"));

        // C. Bulk CLI `stoke ai:alt-text --folder heroes --missing --apply --json` writes deterministic sidecar.
        let apply_alt = app
            .command_args(["ai:alt-text", "--folder", "heroes", "--missing", "--apply", "--json"])
            .await;
        apply_alt.assert_successful();
        let apply_report: AiAltTextCliReport = serde_json::from_str(apply_alt.output())?;
        assert!(apply_report.ok);
        assert!(!apply_report.dry_run);
        assert_eq!(apply_report.updated, 1);

        let sidecar_after = fs::read_to_string(
            dir.path().join("storage/app/public/assets/heroes/.meta/forest-trail.png.yaml"),
        )?;
        assert!(sidecar_after.contains("alt: Sunlit pine forest trail winding through misty hills"));
        assert!(sidecar_after.contains("width: 4"));
        assert!(sidecar_after.contains("height: 4"));
        assert!(sidecar_after.contains("mime_type: image/png"));

        // Second `--missing --apply` run targets 0 assets (idempotent round-trip, 0 stray AI calls!).
        let second_apply = app
            .command_args(["ai:alt-text", "--folder", "heroes", "--missing", "--apply", "--json"])
            .await;
        second_apply.assert_successful();
        let second_report: AiAltTextCliReport = serde_json::from_str(second_apply.output())?;
        assert_eq!(second_report.targeted, 0);
        assert_eq!(second_report.skipped, 2);
        assert_eq!(ai_fake.recorded().len(), 3);

        // D. Audio transcription (`POST /cp/api/ai/assets/transcribe`) with diarization + `.meta/*.yaml` write.
        let trn_resp = app
            .post("/cp/api/ai/assets/transcribe")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({
                "path": "audio/interview.wav",
                "language": "en",
                "diarize": true,
                "saveToMeta": true
            }))
            .await;
        trn_resp.assert_ok();
        assert_no_store_headers(&trn_resp);
        let trn_json: Value = trn_resp.json();
        assert_eq!(trn_json["ok"], true);
        assert_eq!(trn_json["savedToMeta"], true);
        assert_eq!(trn_json["segments"].as_array().unwrap().len(), 2);
        trn_fake.assert_generated(|req| req.is_diarized() && req.language.as_deref() == Some("en"));

        let audio_sidecar = fs::read_to_string(
            dir.path().join("storage/app/public/assets/audio/.meta/interview.wav.yaml"),
        )?;
        assert!(audio_sidecar.contains("transcript: Welcome to Fieldnotes."));
        assert!(audio_sidecar.contains("episode: '04'") || audio_sidecar.contains("episode: \"04\""));
        assert!(audio_sidecar.contains("credit: Studio Recording"));

        // E. Article narration (`POST /cp/api/ai/entries/articles/{id}/narrate`).
        let narrate_ok = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/narrate"))
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({ "voice": "female", "instructions": "Read calmly." }))
            .await;
        assert_eq!(narrate_ok.status(), 201);
        assert_no_store_headers(&narrate_ok);
        let narrate_json: Value = narrate_ok.json();
        assert_eq!(
            narrate_json["path"],
            "audio/narrations/articles/flat-file-architecture.mp3"
        );
        assert_eq!(narrate_json["mimeType"], "audio/mpeg");
        assert!(dir
            .path()
            .join("storage/app/public/assets/audio/narrations/articles/flat-file-architecture.mp3")
            .is_file());
        let narration_meta = fs::read_to_string(
            dir.path()
                .join("storage/app/public/assets/audio/narrations/articles/.meta/flat-file-architecture.mp3.yaml"),
        )?;
        assert!(narration_meta.contains("credit: AI narrated"));
        assert!(narration_meta.contains(ARTICLE_ID));
        aud_fake.assert_generated(|req| req.is_female() && req.contains("Flat-File CMS Architecture"));

        // Malicious spoofed audio payload MUST be rejected by `stoke-media` magic-byte sniffer!
        let narrate_spoof = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/narrate"))
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(narrate_spoof.status(), 422);
        assert_no_store_headers(&narrate_spoof);
        assert_eq!(narrate_spoof.json()["error"], "disallowed_mime_type");

        // F. AI image generation (`POST /cp/api/ai/assets/generate`) piped through `stoke-media`.
        let gen_ok = app
            .post("/cp/api/ai/assets/generate")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({
                "prompt": "Minimalist editorial illustration of pine trees in mist",
                "size": "landscape",
                "quality": "medium",
                "folder": "generated",
                "filename": "pine-mist",
                "referencePath": "heroes/forest-trail.png"
            }))
            .await;
        assert_eq!(gen_ok.status(), 201);
        assert_no_store_headers(&gen_ok);
        let gen_json: Value = gen_ok.json();
        assert_eq!(gen_json["path"], "generated/pine-mist.png");
        assert_eq!(gen_json["width"], 4);
        assert_eq!(gen_json["height"], 4);
        assert_eq!(gen_json["credit"], "AI generated");
        let gen_meta = fs::read_to_string(
            dir.path().join("storage/app/public/assets/generated/.meta/pine-mist.png.yaml"),
        )?;
        assert!(gen_meta.contains("credit: AI generated"));
        assert!(gen_meta.contains("Minimalist editorial illustration"));
        img_fake.assert_generated(|req| req.is_landscape() && req.attachments.len() == 1);

        // Pixel-bomb PNG rejected by `stoke-media` DimensionsExceeded (writes nothing to disk).
        let gen_bomb = app
            .post("/cp/api/ai/assets/generate")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({
                "prompt": "Oversized bomb test",
                "folder": "generated",
                "filename": "bomb-should-not-exist"
            }))
            .await;
        assert_eq!(gen_bomb.status(), 422);
        assert_no_store_headers(&gen_bomb);
        assert_eq!(gen_bomb.json()["error"], "dimensions_exceeded");
        assert!(!dir
            .path()
            .join("storage/app/public/assets/generated/bomb-should-not-exist.png")
            .exists());

        // SVG returned by image provider rejected (writes nothing to disk).
        let gen_svg = app
            .post("/cp/api/ai/assets/generate")
            .acting_as(&user)
            .header("accept", "application/json")
            .json(json!({
                "prompt": "SVG attack test",
                "folder": "generated",
                "filename": "svg-should-not-exist"
            }))
            .await;
        assert_eq!(gen_svg.status(), 422);
        assert_no_store_headers(&gen_svg);
        assert_eq!(gen_svg.json()["error"], "disallowed_mime_type");
        assert!(!dir
            .path()
            .join("storage/app/public/assets/generated/svg-should-not-exist.svg")
            .exists());

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 5. Calibrated Classification: EditorialReadiness, Thresholded Auto-Taxonomy
//    (Zero Hallucinated Slugs), Multi-Tag Boolean Scoring & `pick_best_taxonomy_term`
// ---------------------------------------------------------------------------

#[laravel::test]
async fn calibrated_classification_readiness_and_grounded_auto_taxonomy() -> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let app = wave3_app(dir.path(), &enabled_ai_envs());

    app.scope(async || {
        let viewer_role = create!(Role {
            handle: "viewer",
            title: "Viewer",
            permissions: json!(["entries.view:articles"]),
        })
        .await?;
        let viewer = create!(User {
            name: "Sam Patel",
            email: "sam@fieldnotes.dev",
            password: "ViewerPassword2026!",
        })
        .await?;
        assign_role(&viewer, &viewer_role).await?;

        let cls_fake = ai::fake_classification()
            // 1. EditorialReadiness scorecard
            .reply(
                ClassificationReply::new()
                    .boolean("has_placeholders", 0.04)
                    .boolean("matches_tone", 0.94)
                    .score("clarity", 2.7, [0.02, 0.08, 0.18, 0.72])
                    .score("seo_readiness", 2.4, [0.05, 0.10, 0.30, 0.55]),
            )
            // 2. `categories` choice -> confident real slug `"engineering"` (0.91 >= 0.7)
            .reply(ClassificationReply::new().choose("engineering", 0.91))
            // 3. `tags` choice -> hallucinated slug `"invented-slug"` (0.99) MUST be dropped!
            .reply(ClassificationReply::new().choose("invented-slug", 0.99))
            // 4. Multi-tag run (`categories` + `tags`):
            //    `categories` multi-tag boolean: engineering=0.92, design=0.25
            .reply(
                ClassificationReply::new()
                    .boolean("engineering", 0.92)
                    .boolean("design", 0.25),
            )
            //    `tags` multi-tag boolean: rust=0.95, flat-files=0.84, photography=0.10
            .reply(
                ClassificationReply::new()
                    .boolean("rust", 0.95)
                    .boolean("flat-files", 0.84)
                    .boolean("photography", 0.10),
            )
            // 5. Direct `pick_best_taxonomy_term` below-threshold (0.45 < 0.7) -> Ok(None)
            .reply(ClassificationReply::new().choose("design", 0.45))
            .prevent_stray_classifications();

        // A. Single-choice + EditorialReadiness call (viewer has `entries.view` -> 200 OK).
        let resp = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/classify"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({
                "includeReadiness": true,
                "includeTaxonomies": true,
                "threshold": 0.7,
                "multiTag": false
            }))
            .await;
        resp.assert_ok();
        assert_no_store_headers(&resp);
        let body: Value = resp.json();
        assert_eq!(body["ok"], true);
        assert_eq!(body["readiness"]["has_placeholders"], false);
        assert_eq!(body["readiness"]["matches_tone"], true);
        assert!(body["readiness"]["clarity"]["score"].as_f64().unwrap() > 2.5);

        let taxonomies = body["taxonomies"].as_array().expect("taxonomies array");
        assert_eq!(taxonomies.len(), 2);
        // `categories` suggests real term `engineering` and reports non-truncated count
        assert_eq!(taxonomies[0]["taxonomy"], "categories");
        assert_eq!(taxonomies[0]["totalTerms"], 2);
        assert_eq!(taxonomies[0]["truncated"], false);
        assert_eq!(taxonomies[0]["suggestions"].as_array().unwrap().len(), 1);
        assert_eq!(taxonomies[0]["suggestions"][0]["slug"], "engineering");
        assert_eq!(taxonomies[0]["suggestions"][0]["title"], "Engineering");
        // `tags` strictly drops hallucinated `"invented-slug"`!
        assert_eq!(taxonomies[1]["taxonomy"], "tags");
        assert_eq!(taxonomies[1]["totalTerms"], 3);
        assert_eq!(taxonomies[1]["truncated"], false);
        assert!(
            taxonomies[1]["suggestions"].as_array().unwrap().is_empty(),
            "hallucinated taxonomy slug must never be returned"
        );

        // B. Multi-tag mode (`multiTag: true`, `includeReadiness: false`) scores all real tags.
        let multi_resp = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/classify"))
            .acting_as(&viewer)
            .header("accept", "application/json")
            .json(json!({
                "includeReadiness": false,
                "includeTaxonomies": true,
                "threshold": 0.75,
                "multiTag": true
            }))
            .await;
        multi_resp.assert_ok();
        assert_no_store_headers(&multi_resp);
        let multi_body: Value = multi_resp.json();
        assert!(multi_body["readiness"].is_null());
        let tag_suggestions = multi_body["taxonomies"][1]["suggestions"]
            .as_array()
            .expect("tag suggestions");
        let tag_slugs: Vec<&str> = tag_suggestions
            .iter()
            .filter_map(|t| t["slug"].as_str())
            .collect();
        assert_eq!(tag_slugs, vec!["rust", "flat-files"]);

        // C. Direct `pick_best_taxonomy_term` enforces threshold (`0.45 < 0.7` => `None`).
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let mut cat_terms: Vec<_> = graph
            .terms_by_id
            .values()
            .filter(|t| t.taxonomy == "categories")
            .map(|t| (**t).clone())
            .collect();
        cat_terms.sort_by(|a, b| a.slug.cmp(&b.slug));
        let picked = pick_best_taxonomy_term(&cat_terms, "Categories", "Short note", 0.7).await?;
        assert!(picked.is_none());

        cls_fake.assert_classified_times(6);
        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 6. Security Review Regression Coverage: Policy-Disabled 403s,
//    `draft_only_policy` Live Overwrite Guard, Omitted-Block Self-Healing,
//    Step-2 Idempotency & `verifyOnly` Alt-Text QA
// ---------------------------------------------------------------------------

#[laravel::test]
async fn security_review_policy_disabled_draft_protection_omitted_blocks_and_verify_only()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let app = wave3_app(
        dir.path(),
        &[
            ("STOKE_AI_ENABLED", "true"),
            ("STOKE_AI_PROVIDER", "openai"),
            ("OPENAI_API_KEY", "sk-test-openai-review-secret-never-log"),
            ("AI_CLASSIFICATION_PROVIDER", "gemini"),
            ("GEMINI_API_KEY", "AIzaSyTestReviewSecretKey123456789012"),
            ("STOKE_AI_ALT_TEXT_ENABLED", "false"),
            ("STOKE_AI_IMAGE_GENERATION_ENABLED", "false"),
            ("STOKE_AI_AUDIO_NARRATION_ENABLED", "false"),
            ("STOKE_AI_TRANSCRIPTION_ENABLED", "false"),
            ("STOKE_AI_DRAFT_ONLY", "true"),
        ],
    );

    app.scope(async || {
        let admin = create!(User {
            name: "Security Reviewer",
            email: "sec@fieldnotes.dev",
            password: "SecReviewPassword2026!",
            is_super_admin: true,
        })
        .await?;

        let cls_fake = ai::fake_classification()
            .reply(ClassificationReply::new().decide(0.89))
            .prevent_stray_classifications();
        let img_fake = ai::fake_images().prevent_stray_images();
        let aud_fake = ai::fake_audio().prevent_stray_audio();
        let trn_fake = ai::fake_transcriptions().prevent_stray_transcriptions();

        // 1. Policy-disabled capabilities return 403 ai_capability_disabled + private no-store
        //    even when AI is enabled and provider credentials are configured.
        for (path, body) in [
            (format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/narrate"), json!({})),
            ("/cp/api/ai/assets/alt-text".to_owned(), json!({ "path": "heroes/forest-trail.png" })),
            ("/cp/api/ai/assets/transcribe".to_owned(), json!({ "path": "audio/interview.wav" })),
            ("/cp/api/ai/assets/generate".to_owned(), json!({ "prompt": "landscape" })),
        ] {
            let resp = app
                .post(&path)
                .acting_as(&admin)
                .header("accept", "application/json")
                .json(body)
                .await;
            assert_eq!(resp.status(), 403, "expected 403 ai_capability_disabled on {path}");
            assert_no_store_headers(&resp);
            assert_eq!(resp.json()["error"], "ai_capability_disabled");
        }

        // 2. `verifyOnly: true` on `/cp/api/ai/assets/alt-text` uses Classification capability
        //    to verify existing stored sidecar alt text even when alt-text generation is disabled.
        let verify_only = app
            .post("/cp/api/ai/assets/alt-text")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({
                "path": "heroes/annotated.png",
                "verifyOnly": true
            }))
            .await;
        verify_only.assert_ok();
        assert_no_store_headers(&verify_only);
        let verify_json = verify_only.json();
        assert_eq!(verify_json["verification"]["accurate"], true);
        assert_eq!(
            verify_json["verification"]["alt"],
            "Existing editorial hero photograph"
        );
        cls_fake.assert_classified(|req| req.input.is_multimodal());

        // 3. Omitting a non-required Replicator field triggers `immutable_block_structure`
        //    self-healing retry instead of silently dropping blocks!
        let omitted_blocks_patch = TranslatedEntryPatch {
            title: Some("Architecture Fichiers Plats".to_owned()),
            slug: Some("architecture-fichiers-plats-v2".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Architecture Fichiers Plats")),
                (
                    "summary".to_owned(),
                    json!("Résumé complet qui omet par erreur les blocs Replicator."),
                ),
                // `blocks` intentionally omitted!
                (
                    "rich".to_owned(),
                    json!([
                        { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "ok" }] } },
                        { "kind": "set", "id": AESOP_SET_ID, "type": "callout", "enabled": true, "values": { "heading": "H", "body": "B" } }
                    ]),
                ),
            ]),
            body_markdown: Some("Corps traduit.".to_owned()),
            translator_notes: None,
        };
        let restored_blocks_patch = TranslatedEntryPatch {
            title: Some("Architecture Fichiers Plats".to_owned()),
            slug: Some("architecture-fichiers-plats-v2".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Architecture Fichiers Plats")),
                (
                    "summary".to_owned(),
                    json!("Résumé complet avec tous les blocs Replicator préservés."),
                ),
                (
                    "blocks".to_owned(),
                    json!([{ "id": BLOCK_HERO_ID, "type": "callout", "enabled": true, "heading": "Écritures", "body": "Atomiques." }]),
                ),
                (
                    "rich".to_owned(),
                    json!([
                        { "kind": "prose", "node": { "type": "paragraph", "content": [{ "type": "text", "text": "ok" }] } },
                        { "kind": "set", "id": AESOP_SET_ID, "type": "callout", "enabled": true, "values": { "heading": "H", "body": "B" } }
                    ]),
                ),
            ]),
            body_markdown: Some("Corps traduit.".to_owned()),
            translator_notes: None,
        };

        let ai_fake = ai::fake()
            .script::<TranslatorAgent>([Reply::output(omitted_blocks_patch)])
            .script::<TranslatorAgent>([Reply::output(restored_blocks_patch)])
            .prevent_stray_prompts();

        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let origin = graph.entries_by_id.get(ARTICLE_ID).cloned().unwrap();
        let app_cfg = laravel::config();
        let ai_cfg = app_cfg.section::<laravel::config::ai::Ai>();
        let validated = app::ai::agents::translate_entry_with_validation(
            &state, &origin, "fr", false, ai_cfg,
        )
        .await
        .expect("self-healing retry restores omitted Replicator block");
        assert_eq!(validated.attempts, 2);
        assert!(ai_fake.recorded()[1].text.contains("must not be omitted"));

        // 4. Step-2 idempotency: calling `persist_translated_draft` twice (simulating workflow
        //    step retry after flat-file write) never fails with `already_localized` and never
        //    duplicates `Revision` or `EditorialReview` rows!
        let first_persist = app::workflows::persist_translated_draft(
            &state,
            &validated,
            Some(admin.id),
            Some(admin.name.clone()),
            false,
        )
        .await
        .expect("first persist succeeds");
        let second_persist = app::workflows::persist_translated_draft(
            &state,
            &validated,
            Some(admin.id),
            Some(admin.name.clone()),
            false,
        )
        .await
        .expect("idempotent retry succeeds without duplicate rows");
        assert_eq!(first_persist.entry_id, second_persist.entry_id);
        assert_eq!(first_persist.review_id, second_persist.review_id);
        assert_eq!(first_persist.revision_id, second_persist.revision_id);
        assert_eq!(EditorialReview::query().get().await?.len(), 1);
        assert_eq!(Revision::query().get().await?.len(), 1);

        // 5. Publish the French localization, then verify `draft_only_policy` blocks
        //    `POST /cp/api/ai/entries/articles/{id}/translate/fr` with `overwrite: true` (`409 draft_only_protected`).
        let fr_entry = state
            .content_store
            .load()
            .entries_by_id
            .get(&first_persist.entry_id)
            .cloned()
            .unwrap();
        state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(fr_entry.id.clone()),
                collection: fr_entry.collection.clone(),
                blueprint: Some(fr_entry.blueprint.clone()),
                site: Some(fr_entry.site.clone()),
                origin_id: fr_entry.origin_id.clone(),
                slug: fr_entry.slug.clone(),
                status: EntryStatus::Published,
                published_at: Some(chrono::Utc::now()),
                updated_at: None,
                updated_by: Some("Publisher".to_owned()),
                data: fr_entry.data.clone(),
                body_markdown: fr_entry.body_markdown.clone(),
                expected_etag: Some(fr_entry.content_hash.clone()),
                coercion_options: stoke_core::schema::CoercionOptions::default(),
            })
            .await
            .expect("publish fr localization");

        let blocked_overwrite = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/translate/fr"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "overwrite": true }))
            .await;
        assert_eq!(blocked_overwrite.status(), 409);
        assert_no_store_headers(&blocked_overwrite);
        assert_eq!(blocked_overwrite.json()["error"], "draft_only_protected");

        img_fake.assert_nothing_generated();
        aud_fake.assert_nothing_generated();
        trn_fake.assert_nothing_generated();

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// 7. Code Review Regression Suite: Human-Draft Anti-Hijack (P1 #1),
//    Non-Root Localization Locale (`fr -> de`, P1 #2), Cross-Collection
//    Narration Isolation (P1 #4), Translate Pre-Flight Budget (P2 #6),
//    Unique Image Generation Without Overwrite (P2 #9), and Grid-Nested
//    Replicator Invariants (P2 #10)
// ---------------------------------------------------------------------------

#[laravel::test]
async fn code_review_regressions_anti_hijack_non_root_locale_narration_and_grid_blocks()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let root = dir.path();

    // Extend workspace with a 3rd site (`de`), a `pages` + `articles` shared slug (`about`),
    // and a localizable `grid` field containing a nested Replicator block.
    fs::create_dir_all(root.join("content/collections/articles/de")).unwrap();
    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Journal
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
  - handle: de
    name: German
    locale: de
    url_prefix: /de
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
media:
  max_width: 2048
  max_height: 2048
  max_upload_bytes: 5242880
"##,
    )
    .unwrap();
    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\nsites:\n  - en\n  - fr\n  - de\ntaxonomies:\n  - categories\n  - tags\n",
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
        validate:
          - rule: min_length
            value: 5
      - handle: summary
        display: Summary
        type: textarea
        required: true
        localizable: true
        validate:
          - rule: min_length
            value: 10
      - handle: author_handle
        display: Author Handle
        type: text
        required: true
        localizable: false
      - handle: featured_image
        display: Featured Image
        type: text
        localizable: false
      - handle: blocks
        display: Page Blocks
        type: replicator
        localizable: true
        config:
          blocks:
            - callout
      - handle: rich
        display: Rich Narrative
        type: aesop
        localizable: true
        config:
          sets:
            - callout
      - handle: group_section
        display: Group Section
        type: group
        localizable: true
        config:
          fields:
            - handle: label
              display: Label
              type: text
            - handle: nested_blocks
              display: Nested Blocks
              type: replicator
              config:
                blocks:
                  - callout
"#,
    )
    .unwrap();

    // Seed an `articles` entry with slug `about` (matching `pages/en/about.md`) to test narration isolation.
    const ARTICLE_ABOUT_ID: &str = "01JW3ART000000000000000002";
    const GROUP_BLOCK_ID: &str = "01JW3GRD000000000000000001";
    fs::write(
        root.join("content/collections/articles/en/about.md"),
        format!(
            r#"---
id: {ARTICLE_ABOUT_ID}
blueprint: collections/articles/article
title: About Articles Craft
slug: about
status: published
summary: An editorial essay about independent software journalism and flat-file publishing.
author_handle: elena-vance
group_section:
  label: Opening Section
  nested_blocks:
    - id: {GROUP_BLOCK_ID}
      type: callout
      enabled: true
      heading: Group Block Heading
      body: Group block copy.
---
Articles about independent publishing.
"#
        ),
    )
    .unwrap();

    let mut envs = enabled_ai_envs();
    envs.push(("STOKE_AI_DAILY_TOKEN_BUDGET", "10000"));
    let app = wave3_app(root, &envs);

    app.scope(async || {
        let admin = create!(User {
            name: "Review Admin",
            email: "review-admin@fieldnotes.dev",
            password: "ReviewAdminPassword2026!",
            is_super_admin: true,
        })
        .await?;

        let state = laravel::resolve::<AppState>().await?;
        let app_cfg = laravel::config();
        let ai_cfg = app_cfg.section::<laravel::config::ai::Ai>();

        // 1. P2 #10: Mutating a Replicator block nested inside a `Group` field triggers
        //    `immutable_block_structure` self-healing retry!
        let bad_grid_patch = TranslatedEntryPatch {
            title: Some("À propos de l'artisanat des articles".to_owned()),
            slug: Some("a-propos-articles".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("À propos de l'artisanat des articles")),
                (
                    "summary".to_owned(),
                    json!("Un essai éditorial sur le journalisme logiciel indépendant et les fichiers plats."),
                ),
                (
                    "group_section".to_owned(),
                    json!({
                        "label": "Section d'ouverture",
                        "nested_blocks": [
                            {
                                "id": "WRONG_GROUP_BLOCK_ID",
                                "type": "callout",
                                "enabled": true,
                                "heading": "Titre",
                                "body": "Texte."
                            }
                        ]
                    }),
                ),
            ]),
            body_markdown: Some("Articles sur l'édition indépendante.".to_owned()),
            translator_notes: None,
        };
        let fixed_grid_patch = TranslatedEntryPatch {
            title: Some("À propos de l'artisanat des articles".to_owned()),
            slug: Some("a-propos-articles".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("À propos de l'artisanat des articles")),
                (
                    "summary".to_owned(),
                    json!("Un essai éditorial sur le journalisme logiciel indépendant et les fichiers plats."),
                ),
                (
                    "group_section".to_owned(),
                    json!({
                        "label": "Section d'ouverture",
                        "nested_blocks": [
                            {
                                "id": GROUP_BLOCK_ID,
                                "type": "callout",
                                "enabled": true,
                                "heading": "Titre",
                                "body": "Texte."
                            }
                        ]
                    }),
                ),
            ]),
            body_markdown: Some("Articles sur l'édition indépendante.".to_owned()),
            translator_notes: None,
        };

        // Patch for P1 #2 (`fr` -> `de` non-root localization translation).
        let de_patch = TranslatedEntryPatch {
            title: Some("Über Artikel-Handwerk".to_owned()),
            slug: Some("ueber-artikel".to_owned()),
            fields: BTreeMap::from([
                ("title".to_owned(), json!("Über Artikel-Handwerk")),
                (
                    "summary".to_owned(),
                    json!("Ein redaktioneller Essay über unabhängigen Software-Journalismus."),
                ),
                (
                    "group_section".to_owned(),
                    json!({
                        "label": "Eröffnungsabschnitt",
                        "nested_blocks": [
                            {
                                "id": GROUP_BLOCK_ID,
                                "type": "callout",
                                "enabled": true,
                                "heading": "Überschrift",
                                "body": "Inhalt."
                            }
                        ]
                    }),
                ),
            ]),
            body_markdown: Some("Artikel über unabhängiges Publizieren.".to_owned()),
            translator_notes: None,
        };

        let ai_fake = ai::fake()
            .script::<TranslatorAgent>([Reply::output(bad_grid_patch)])
            .script::<TranslatorAgent>([Reply::output(fixed_grid_patch)])
            .script::<TranslatorAgent>([Reply::output(de_patch)])
            .prevent_stray_prompts();

        let en_about = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ABOUT_ID)
            .cloned()
            .unwrap();
        let fr_validated = app::ai::agents::translate_entry_with_validation(
            &state, &en_about, "fr", false, ai_cfg,
        )
        .await
        .expect("grid nested block self-healed on retry");
        assert_eq!(fr_validated.attempts, 2);
        assert!(ai_fake.recorded()[1].text.contains("immutable_block_structure"));

        // 2. P1 #1: Human creates a DIFFERENT `InReview` French draft with the exact same slug
        //    BEFORE `persist_translated_draft` runs -> MUST NOT hijack the human draft!
        let human_fr = state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: None,
                collection: "articles".to_owned(),
                blueprint: Some("collections/articles/article".to_owned()),
                site: Some("fr".to_owned()),
                origin_id: Some(ARTICLE_ABOUT_ID.to_owned()),
                slug: "a-propos-articles".to_owned(),
                status: EntryStatus::InReview,
                published_at: None,
                updated_at: None,
                updated_by: Some("Human Editor".to_owned()),
                data: indexmap::IndexMap::from([
                    (
                        "title".to_owned(),
                        FieldValue::String("Brouillon humain différent".to_owned()),
                    ),
                    (
                        "summary".to_owned(),
                        FieldValue::String(
                            "Résumé écrit entièrement à la main par un éditeur humain.".to_owned(),
                        ),
                    ),
                ]),
                body_markdown: Some("Texte humain original.".to_owned()),
                expected_etag: None,
                coercion_options: stoke_core::schema::CoercionOptions::default(),
            })
            .await
            .expect("human creates fr draft");

        let hijack_err = app::workflows::persist_translated_draft(
            &state,
            &fr_validated,
            Some(admin.id),
            Some(admin.name.clone()),
            false,
        )
        .await
        .expect_err("must refuse to hijack unrelated human draft with same slug/status");
        assert!(
            matches!(
                hijack_err,
                app::ai::AiServiceError::Conflict {
                    code: "already_localized",
                    ..
                }
            ),
            "expected Conflict(already_localized), got {hijack_err:?}"
        );
        assert_eq!(EditorialReview::query().get().await?.len(), 0);

        // 3. P1 #2: Translate FROM non-root French entry (`human_fr`) -> German (`de`).
        //    TranslatorAgent must receive French (`fr`) as source locale (not English `en`),
        //    EditorialReview note must say `fr -> de`, and `origin_id` must stay root `en`!
        let fr_with_grid = state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(human_fr.id.clone()),
                collection: human_fr.collection.clone(),
                blueprint: Some(human_fr.blueprint.clone()),
                site: Some("fr".to_owned()),
                origin_id: Some(ARTICLE_ABOUT_ID.to_owned()),
                slug: human_fr.slug.clone(),
                status: EntryStatus::InReview,
                published_at: None,
                updated_at: None,
                updated_by: Some("Human Editor".to_owned()),
                data: indexmap::IndexMap::from([
                    (
                        "title".to_owned(),
                        FieldValue::String("Brouillon français complet".to_owned()),
                    ),
                    (
                        "summary".to_owned(),
                        FieldValue::String(
                            "Résumé rédigé en français pour tester la traduction fr vers de.".to_owned(),
                        ),
                    ),
                    (
                        "group_section".to_owned(),
                        en_about.data.get("group_section").cloned().unwrap(),
                    ),
                ]),
                body_markdown: Some("Corps en français.".to_owned()),
                expected_etag: Some(human_fr.content_hash.clone()),
                coercion_options: stoke_core::schema::CoercionOptions::default(),
            })
            .await
            .expect("update fr entry");

        let de_validated = app::ai::agents::translate_entry_with_validation(
            &state, &fr_with_grid, "de", false, ai_cfg,
        )
        .await
        .expect("fr -> de translation succeeds");
        assert_eq!(de_validated.origin_entry_id, ARTICLE_ABOUT_ID);
        assert_eq!(de_validated.origin_site, "en");
        assert_eq!(de_validated.source_entry_id, fr_with_grid.id);
        assert_eq!(de_validated.source_site, "fr");
        assert!(
            ai_fake.recorded()[2].text.contains(r#""source_site": "fr""#),
            "prompt should identify fr as source_site"
        );

        let de_outcome = app::workflows::persist_translated_draft(
            &state,
            &de_validated,
            Some(admin.id),
            Some(admin.name.clone()),
            false,
        )
        .await
        .expect("persist de draft");
        assert_eq!(de_outcome.origin_entry_id, ARTICLE_ABOUT_ID);
        assert_eq!(de_outcome.source_site, "fr");
        let de_review = EditorialReview::find(de_outcome.review_id)
            .await?
            .expect("de review");
        assert!(
            de_review
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("AI translation from fr -> de")),
            "expected 'AI translation from fr -> de', got {:?}",
            de_review.notes
        );

        // 4. P1 #4: Narrating `articles/about` and `pages/about` uses distinct collection-scoped paths.
        let aud_fake = ai::fake_audio()
            .reply_with_mime(tiny_mp3_bytes(), "audio/mpeg")
            .reply_with_mime(tiny_mp3_bytes(), "audio/mpeg")
            .prevent_stray_audio();

        let narrate_article = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ABOUT_ID}/narrate"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(narrate_article.status(), 201);
        assert_eq!(
            narrate_article.json()["path"],
            "audio/narrations/articles/about.mp3"
        );

        let narrate_page = app
            .post(format!("/cp/api/ai/entries/pages/{PAGE_ID}/narrate"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(narrate_page.status(), 201);
        assert_eq!(
            narrate_page.json()["path"],
            "audio/narrations/pages/about.mp3"
        );
        assert!(root.join("storage/app/public/assets/audio/narrations/articles/about.mp3").is_file());
        assert!(root.join("storage/app/public/assets/audio/narrations/pages/about.mp3").is_file());
        aud_fake.assert_generated_times(2);

        // 5. P2 #9: Generating two images with the same explicit `filename` creates distinct files
        //    under `upload_new` without overwriting the first.
        let img_fake = ai::fake_images()
            .reply(tiny_png_bytes())
            .reply(tiny_png_bytes())
            .prevent_stray_images();

        let img1 = app
            .post("/cp/api/ai/assets/generate")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "prompt": "First pine", "folder": "generated", "filename": "shared-name" }))
            .await;
        assert_eq!(img1.status(), 201);
        assert_eq!(img1.json()["path"], "generated/shared-name.png");

        let img2 = app
            .post("/cp/api/ai/assets/generate")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "prompt": "Second pine", "folder": "generated", "filename": "shared-name" }))
            .await;
        assert_eq!(img2.status(), 201);
        assert_eq!(img2.json()["path"], "generated/shared-name-2.png");
        img_fake.assert_generated_times(2);

        // 6. P2 #6: Exhausting daily token budget causes `entry_translate` HTTP endpoint to fail
        //    synchronously with 429 `ai_budget_exhausted` without queuing a doomed workflow run.
        record_daily_token_usage(10_000).await?;
        let wf_fake = workflow::fake();
        let budget_translate = app
            .post(format!("/cp/api/ai/entries/articles/{ARTICLE_ID}/translate/fr"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        assert_eq!(budget_translate.status(), 429);
        assert_no_store_headers(&budget_translate);
        assert_eq!(budget_translate.json()["error"], "ai_budget_exhausted");
        wf_fake.assert_nothing_started();

        Ok(())
    })
    .await
}

// ============================================================================
// Wave 1 Fixer B Regression Suite (Translator Protection, ETag/Retry, Slug &
// Body Guards, Provider Overrides, Secret Redaction, Media/Classify, CLI --path)
// ============================================================================

#[laravel::test]
async fn wave1_fixer_b_translator_protection_etag_slug_body_and_provider_routing()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let root = dir.path();

    // Add a site handle containing an underscore (`fr_ca`) to verify slug collision sanitization.
    let cfg_path = root.join("config/stoke.yaml");
    let cfg_raw = fs::read_to_string(&cfg_path).unwrap().replace(
        "media:",
        "  - handle: fr_ca\n    name: French Canada\n    locale: fr-CA\n    url_prefix: /fr-ca\n    url: https://fieldnotes.dev\n    default: false\n    fallback_site: en\nmedia:",
    );
    fs::write(&cfg_path, cfg_raw).unwrap();
    fs::create_dir_all(root.join("content/collections/articles/fr_ca")).unwrap();
    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\nsites:\n  - en\n  - fr\n  - fr_ca\ntaxonomies:\n  - categories\n  - tags\n",
    )
    .unwrap();

    // Run with `STOKE_AI_DRAFT_ONLY=false`, primary provider `anthropic`, fallback `openai`.
    let mut envs = enabled_ai_envs();
    envs.retain(|(k, _)| *k != "STOKE_AI_DRAFT_ONLY" && *k != "STOKE_AI_PROVIDER");
    envs.push(("STOKE_AI_DRAFT_ONLY", "false"));
    envs.push(("STOKE_AI_PROVIDER", "anthropic"));
    envs.push(("STOKE_AI_FALLBACK_PROVIDERS", "openai"));
    envs.push(("ANTHROPIC_API_KEY", "sk-ant-test-wave1-fixer-b-secret"));

    let app = wave3_app(root, &envs);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;
        let app_cfg = laravel::config();
        let ai_cfg = app_cfg.section::<laravel::config::ai::Ai>();

        // 1. [P0 #1] Unconditionally protect Published & Scheduled localizations even when
        //    `draft_only_policy == false` (`live_localization_protected`), while still returning
        //    `draft_only_protected` when `draft_only_policy == true`.
        let published_fr_id = "01JW3FRPUB0000000000000001";
        fs::write(
            root.join("content/collections/articles/fr/pub-fr.md"),
            format!(
                "---\nid: {published_fr_id}\nblueprint: collections/articles/article\nsite: fr\norigin_id: {ARTICLE_ID}\nslug: pub-fr\nstatus: published\npublished_at: 2026-12-12T10:00:00Z\ntitle: Article Publié\nsummary: Résumé publié protégé contre écrasement.\n---\nCorps publié.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload");

        {
            let graph = state.content_store.load();
            let src = graph.entry(ARTICLE_ID).expect("origin").as_ref();

            let err_live = app::ai::agents::extract_localizable_source(
                &graph, src, "fr", true, false,
            )
            .expect_err("published localization must be protected even with draft_only=false");
            match err_live {
                app::ai::AiServiceError::Conflict { code, .. } => {
                    assert_eq!(code, "live_localization_protected");
                }
                other => panic!("expected Conflict live_localization_protected, got {other:?}"),
            }

            let err_draft_only = app::ai::agents::extract_localizable_source(
                &graph, src, "fr", true, true,
            )
            .expect_err("published localization protected under draft_only=true");
            match err_draft_only {
                app::ai::AiServiceError::Conflict { code, .. } => {
                    assert_eq!(code, "draft_only_protected");
                }
                other => panic!("expected Conflict draft_only_protected, got {other:?}"),
            }
        }

        // Also check Scheduled localization protection when draft_only_policy == false.
        fs::write(
            root.join("content/collections/articles/fr/pub-fr.md"),
            format!(
                "---\nid: {published_fr_id}\nblueprint: collections/articles/article\nsite: fr\norigin_id: {ARTICLE_ID}\nslug: pub-fr\nstatus: scheduled\npublished_at: 2027-06-01T10:00:00Z\ntitle: Article Planifié\nsummary: Résumé planifié protégé contre écrasement.\n---\nCorps planifié.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload");
        {
            let graph = state.content_store.load();
            let src = graph.entry(ARTICLE_ID).expect("origin").as_ref();
            let err_sched = app::ai::agents::extract_localizable_source(
                &graph, src, "fr", true, false,
            )
            .expect_err("scheduled localization must be protected even with draft_only=false");
            assert!(matches!(
                err_sched,
                app::ai::AiServiceError::Conflict {
                    code: "live_localization_protected",
                    ..
                }
            ));
        }

        // Convert `pub-fr.md` to a Draft localization so we can test overwrite ETag protection & retry.
        fs::write(
            root.join("content/collections/articles/fr/pub-fr.md"),
            format!(
                "---\nid: {published_fr_id}\nblueprint: collections/articles/article\nsite: fr\norigin_id: {ARTICLE_ID}\nslug: pub-fr\nstatus: draft\ntitle: Brouillon Initial\nsummary: Résumé brouillon initial avant traduction.\n---\nCorps brouillon initial.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload");

        // 2. [P1 #7 & #9] Translator honors workspace `ai.provider` (`anthropic`) AND rejects
        //    dropped `body_markdown` on attempt 1 (triggering repair loop on attempt 2)!
        let make_valid_fields = || {
            BTreeMap::from([
                ("title".to_owned(), json!("Architecture CMS Fichiers Plats")),
                (
                    "summary".to_owned(),
                    json!("Architecture déterministe pour fichiers Markdown et YAML atomiques."),
                ),
                (
                    "blocks".to_owned(),
                    json!([{
                        "id": BLOCK_HERO_ID,
                        "type": "callout",
                        "enabled": true,
                        "heading": "Écritures Atomiques",
                        "body": "Chaque écriture passe par SafePath."
                    }]),
                ),
                (
                    "rich".to_owned(),
                    json!([
                        {
                            "kind": "prose",
                            "node": {
                                "type": "paragraph",
                                "content": [{ "type": "text", "text": "Les fichiers plats restent lisibles." }]
                            }
                        },
                        {
                            "kind": "set",
                            "id": AESOP_SET_ID,
                            "type": "callout",
                            "enabled": true,
                            "values": {
                                "heading": "Invariant Clé",
                                "body": "Ne jamais muter les identifiants."
                            }
                        }
                    ]),
                ),
            ])
        };

        let dropped_body_patch = TranslatedEntryPatch {
            title: Some("Architecture CMS Fichiers Plats".to_owned()),
            slug: Some("pub-fr".to_owned()),
            fields: make_valid_fields(),
            body_markdown: Some("   ".to_owned()), // whitespace-only -> MUST fail guard!
            translator_notes: None,
        };
        let valid_patch = TranslatedEntryPatch {
            title: Some("Architecture CMS Fichiers Plats".to_owned()),
            slug: Some("pub-fr".to_owned()),
            fields: make_valid_fields(),
            body_markdown: Some("Stoke stocke le contenu en Markdown propre.".to_owned()),
            translator_notes: Some("Translated cleanly.".to_owned()),
        };

        let trans_fake = TranslatorAgent::fake()
            .script([Reply::output(dropped_body_patch)])
            .script([Reply::output(valid_patch.clone())])
            .prevent_stray_prompts();

        let src_entry = state.content_store.load().entry(ARTICLE_ID).unwrap().clone();
        let validated = app::ai::agents::translate_entry_with_validation(
            &state, &src_entry, "fr", true, ai_cfg,
        )
        .await
        .expect("attempt 2 should recover dropped body_markdown");
        assert_eq!(validated.attempts, 2);
        assert_eq!(
            trans_fake.recorded()[0].provider, "anthropic",
            "TranslatorAgent must pass workspace ai.provider onto PendingPrompt"
        );
        assert!(
            trans_fake.recorded()[1].text.contains("body_markdown"),
            "repair prompt must include body_markdown diagnostic"
        );

        // 3. [P1 #8] Overwrite ETag protection: if a human modifies the draft between Step 1 and
        //    Step 2, `persist_translated_draft(..., overwrite_existing = true)` fails closed with
        //    `409 etag_mismatch` instead of clobbering the human's edit!
        fs::write(
            root.join("content/collections/articles/fr/pub-fr.md"),
            format!(
                "---\nid: {published_fr_id}\nblueprint: collections/articles/article\nsite: fr\norigin_id: {ARTICLE_ID}\nslug: pub-fr\nstatus: draft\ntitle: Human Concurrent Edit\nsummary: Human edited this draft while LLM was running.\n---\nHuman markdown body.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload");

        let etag_err = app::workflows::persist_translated_draft(
            &state, &validated, None, None, true,
        )
        .await
        .expect_err("concurrent edit must fail closed with etag_mismatch");
        assert!(
            matches!(
                etag_err,
                app::ai::AiServiceError::Conflict {
                    code: "etag_mismatch",
                    ..
                }
            ),
            "expected Conflict etag_mismatch, got {etag_err:?}"
        );

        // Now re-translate cleanly (getting the latest ETag) and verify overwrite + Step-2 retry
        // idempotency (including when slug was disambiguated to `{base}-fr`!).
        let mut fresh_validated = validated.clone();
        fresh_validated.existing_target_etag = state
            .content_store
            .load()
            .entry(published_fr_id)
            .map(|e| e.content_hash.clone());
        let first_overwrite = app::workflows::persist_translated_draft(
            &state, &fresh_validated, None, None, true,
        )
        .await
        .expect("first overwrite succeeds");
        // Calling Step-2 persistence a second time with the SAME stale `existing_target_etag`
        // (simulating workflow retry after disk write) MUST detect content match and reuse cleanly!
        let second_overwrite = app::workflows::persist_translated_draft(
            &state, &fresh_validated, None, None, true,
        )
        .await
        .expect("overwrite retry must be idempotent");
        assert_eq!(first_overwrite.entry_id, second_overwrite.entry_id);
        assert_eq!(first_overwrite.review_id, second_overwrite.review_id);

        // Also verify disambiguated slug (`{base}-fr_ca` -> `{base}-fr-ca`, <= 160 chars)!
        let long_slug = "a".repeat(158);
        fs::write(
            root.join(format!("content/collections/articles/fr_ca/{long_slug}.md")),
            format!(
                "---\nid: 01JW3COLLIDE00000000000001\nblueprint: collections/articles/article\nsite: fr_ca\nslug: {long_slug}\nstatus: draft\ntitle: Colliding Article\nsummary: Occupies the long 158-char slug in fr_ca.\nauthor_handle: someone\n---\nCollision body.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload");
        {
            let graph = state.content_store.load();
            let col_cfg = graph.collections.get("articles").unwrap();
            let source_ca = app::ai::agents::extract_localizable_source(
                &graph, &src_entry, "fr_ca", false, false,
            )
            .expect("source_ca");
            let mut long_patch = valid_patch.clone();
            long_patch.slug = Some(long_slug.clone());
            let (_input, resolved_slug, diags) =
                app::ai::agents::apply_translated_patch_to_entry_input(
                    &graph, col_cfg, &source_ca, &long_patch, "fr_ca", false, None,
                )
                .expect("apply patch");
            assert!(diags.is_empty(), "unexpected diags: {diags:?}");
            assert!(
                resolved_slug.len() <= 160,
                "slug must stay <= 160 chars, got len {}",
                resolved_slug.len()
            );
            assert!(
                resolved_slug.ends_with("-fr-ca"),
                "expected sanitized -fr-ca suffix without underscore, got {resolved_slug}"
            );
            assert!(!resolved_slug.contains('_'));
        }

        // 4. [P1 #7 & P2 #13.5] AssetAltTextAgent honors workspace `ai.provider` (`anthropic`) and
        //    rejects whitespace-only generated alt text with `AiServiceError::Provider`.
        let alt_fake = AssetAltTextAgent::fake()
            .script([Reply::output(GeneratedAssetMeta {
                alt: "   \t  ".to_owned(),
                caption: None,
            })])
            .prevent_stray_prompts();
        let blank_alt_err = app::ai::media::generate_asset_alt_text(
            &state,
            "heroes/forest-trail.png",
            false,
            ai_cfg,
        )
        .await
        .expect_err("whitespace-only alt text must fail");
        assert!(matches!(blank_alt_err, app::ai::AiServiceError::Provider(_)));
        assert_eq!(alt_fake.recorded()[0].provider, "anthropic");

        // 5. [P1 #10] AiServiceError::provider redacts secrets before storage/logging.
        let redacted = app::ai::AiServiceError::provider(
            "401 Unauthorized: Bearer sk-secret-token-99999 from https://user:pw123@proxy.local/v1",
        );
        let msg = redacted.to_string();
        assert!(!msg.contains("sk-secret-token-99999"));
        assert!(!msg.contains("pw123"));

        // 6. [P2 #13.4] Non-default site narration uses `audio/narrations/{collection}/{site}/{slug}.{ext}`
        //    and preserves existing `custom["transcript"]` via `.with_custom_entry(...)`.
        let aud_fake = ai::fake_audio()
            .reply_with_mime(tiny_mp3_bytes(), "audio/mpeg")
            .reply_with_mime(tiny_mp3_bytes(), "audio/mpeg")
            .prevent_stray_audio();
        let fr_entry = state
            .content_store
            .load()
            .entry(published_fr_id)
            .unwrap()
            .clone();
        let first_narr = app::ai::media::narrate_entry_audio(
            &state,
            &fr_entry,
            app::ai::media::NarrateEntryOptions::default(),
            ai_cfg,
        )
        .await
        .expect("first narration");
        assert_eq!(first_narr.path, "audio/narrations/articles/fr/pub-fr.mp3");

        // Seed a custom transcript key on the narration sidecar, then re-narrate: transcript MUST remain!
        state
            .media_service
            .update_meta(
                &first_narr.path,
                stoke_media::AssetMetaUpdate::new().with_custom_entry(
                    "transcript",
                    FieldValue::String("Preserved transcript text.".to_owned()),
                ),
            )
            .await
            .expect("add custom transcript");
        let second_narr = app::ai::media::narrate_entry_audio(
            &state,
            &fr_entry,
            app::ai::media::NarrateEntryOptions::default(),
            ai_cfg,
        )
        .await
        .expect("second narration");
        let meta = state
            .media_service
            .get_meta(&second_narr.path)
            .await
            .expect("get meta")
            .expect("meta present");
        assert_eq!(
            meta.custom.get("transcript"),
            Some(&FieldValue::String("Preserved transcript text.".to_owned())),
            "re-narrating must preserve existing custom sidecar keys"
        );
        aud_fake.assert_generated_times(2);

        // 7. [P2 #13.6] `pick_best_taxonomy_term` rejects NaN threshold; `verify_asset_alt_text`
        //    enforces MAX_VERIFY_ALT_CHARS on stored `.meta/*.yaml` alt text.
        let nan_err = pick_best_taxonomy_term(&[], "Categories", "Some content", f64::NAN)
            .await
            .expect_err("NaN threshold must be rejected");
        assert!(matches!(
            nan_err,
            app::ai::AiServiceError::InvalidInput {
                field: Some(ref f),
                ..
            } if f == "threshold"
        ));

        state
            .media_service
            .update_meta(
                "heroes/annotated.png",
                stoke_media::AssetMetaUpdate::new().with_alt(Some("x".repeat(1_200))),
            )
            .await
            .expect("write oversized stored alt");
        let oversized_alt_err = app::ai::classify::verify_asset_alt_text(
            &state,
            "heroes/annotated.png",
            None,
            None,
            ai_cfg,
        )
        .await
        .expect_err("stored alt text > 1000 chars must be rejected");
        assert!(matches!(
            oversized_alt_err,
            app::ai::AiServiceError::InvalidInput {
                field: Some(ref f),
                ..
            } if f == "alt"
        ));

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave1_fixer_b_cli_external_path_isolation_and_dotenv_loading() -> laravel::Result<()> {
    let host_dir = build_wave3_workspace();
    // Do not enable `.refresh_database()` here because `refresh_database` wraps even dynamically
    // added `db::manager().add_connection(...)` pools in a rollback-on-close test transaction,
    // which would roll back the external SQLite file when `ScopedDatabaseConnection` drops.
    let mut host_envs: Vec<(&str, &str)> = vec![
        ("APP_ENV", "testing"),
        ("APP_KEY", "base64:dGVzdC1zdG9rZS1haS1mb3VuZGF0aW9uLWtleS0zMmI="),
        ("DB_CONNECTION", "sqlite"),
        ("DATABASE_URL", "sqlite::memory:"),
        ("CACHE_STORE", "memory"),
        ("BROADCAST_CONNECTION", "reverb"),
        ("REVERB_APP_ID", "stoke-w3-test"),
        ("REVERB_APP_KEY", "stoke-w3-key"),
        ("REVERB_APP_SECRET", "stoke-w3-secret"),
        ("REVERB_HOST", "127.0.0.1"),
        ("REVERB_PORT", "8080"),
        ("REVERB_SCHEME", "http"),
    ];
    host_envs.extend_from_slice(&enabled_ai_envs());
    let app = app::app::configure_with_root(host_dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs(host_envs)
        .create();
    app.command("migrate --force").await.assert_successful();

    // Build an external workspace in a separate TempDir.
    let ext_dir = build_wave3_workspace();
    let ext_root = ext_dir.path();
    fs::write(
        ext_root.join(".env"),
        "STOKE_AI_ENABLED=true\nSTOKE_AI_PROVIDER=openai\nSTOKE_AI_DRAFT_ONLY=true\n",
    )
    .unwrap();

    // 1. External workspace WITHOUT an operational SQLite DB fails cleanly BEFORE any disk write.
    let no_db_out = app
        .command(&format!(
            "ai:translate articles {ARTICLE_ID} --to fr --path {} --json",
            ext_root.display()
        ))
        .await;
    no_db_out.assert_exit_code(1);
    let no_db_report: AiTranslateCliReport =
        serde_json::from_str(no_db_out.output()).expect("valid json error report");
    assert!(!no_db_report.ok);
    assert!(
        no_db_report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("No existing operational database")
    );
    assert!(
        fs::read_dir(ext_root.join("content/collections/articles/fr"))
            .unwrap()
            .next()
            .is_none(),
        "must not write flat files when external SQL DB is missing"
    );
    assert!(!ext_root.join("storage/stoke.sqlite").exists());

    // 2. External workspace with an UNMIGRATED SQLite file (missing editorial_reviews/revisions)
    //    also fails cleanly BEFORE any disk write!
    let ext_db_path = ext_root.join("storage/stoke.sqlite");
    fs::create_dir_all(ext_db_path.parent().unwrap()).unwrap();
    app.scope(async || {
        let conn = db::manager()
            .connect(laravel::config::database::ConnectionConfig::sqlite(
                laravel::config::database::SqliteOptions::new()
                    .filename(&ext_db_path)
                    .create_if_missing(true),
            ))
            .expect("create empty ext sqlite");
        db::query!(&conn, "CREATE TABLE dummy_only (id INTEGER PRIMARY KEY)")
            .statement()
            .await
            .expect("materialize ext sqlite file");
        conn.close().await;
    })
    .await;

    let unmigrated_out = app
        .command(&format!(
            "ai:translate articles {ARTICLE_ID} --to fr --path {} --json",
            ext_root.display()
        ))
        .await;
    unmigrated_out.assert_exit_code(1);
    let unmigrated_report: AiTranslateCliReport =
        serde_json::from_str(unmigrated_out.output()).expect("valid json error report");
    assert!(!unmigrated_report.ok);
    assert!(
        unmigrated_report
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("missing required tables")
    );
    assert!(
        fs::read_dir(ext_root.join("content/collections/articles/fr"))
            .unwrap()
            .next()
            .is_none(),
        "must not write flat files when external SQL DB lacks editorial_reviews/revisions"
    );

    // 3. Migrate the external SQLite DB -> `stoke ai:translate --path <EXT>` writes flat file
    //    into <EXT>, writes EditorialReview/Revision/AuditLog strictly into <EXT>'s DB, leaves
    //    HOST DB untouched, and emits ZERO host Reverb broadcasts!
    let ext_app = app::app::configure_with_root(ext_root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:dGVzdC1zdG9rZS1leHQtZGIgbWlncmF0ZS1rZXk="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", &format!("sqlite:{}", ext_db_path.display())),
        ])
        .create();
    ext_app.command("migrate --force").await.assert_successful();

    let patch = TranslatedEntryPatch {
        title: Some("Architecture Fichiers Plats Externe".to_owned()),
        slug: Some("architecture-externe".to_owned()),
        fields: BTreeMap::from([
            ("title".to_owned(), json!("Architecture Fichiers Plats Externe")),
            (
                "summary".to_owned(),
                json!("Traduction isolée pour espace de travail externe."),
            ),
            (
                "blocks".to_owned(),
                json!([{
                    "id": BLOCK_HERO_ID,
                    "type": "callout",
                    "enabled": true,
                    "heading": "Écritures Atomiques",
                    "body": "Chaque écriture passe par SafePath."
                }]),
            ),
            (
                "rich".to_owned(),
                json!([
                    {
                        "kind": "prose",
                        "node": {
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Les fichiers plats restent lisibles." }]
                        }
                    },
                    {
                        "kind": "set",
                        "id": AESOP_SET_ID,
                        "type": "callout",
                        "enabled": true,
                        "values": {
                            "heading": "Invariant Clé",
                            "body": "Ne jamais muter les identifiants."
                        }
                    }
                ]),
            ),
        ]),
        body_markdown: Some("Contenu traduit pour le site externe.".to_owned()),
        translator_notes: None,
    };

    app.scope(async || {
        let broadcasts = broadcast::fake();
        let _fake = TranslatorAgent::fake()
            .script([Reply::output(patch)])
            .prevent_stray_prompts();

        let ok_out = app
            .command(&format!(
                "ai:translate articles {ARTICLE_ID} --to fr --path {} --json",
                ext_root.display()
            ))
            .await;
        ok_out.assert_successful();
        let report: AiTranslateCliReport =
            serde_json::from_str(ok_out.output()).expect("valid json report");
        assert!(report.ok);
        assert_eq!(report.translated, 1);
        assert_eq!(report.failed, 0);

        // External disk file was written; host disk has no French file.
        assert!(
            ext_root
                .join("content/collections/articles/fr/architecture-externe.md")
                .is_file()
        );
        assert!(
            fs::read_dir(host_dir.path().join("content/collections/articles/fr"))
                .unwrap()
                .next()
                .is_none()
        );

        // Host DB has ZERO editorial_reviews and ZERO audit_logs (ai_audit listeners stay
        // isolated on the external workspace connection too); external DB has 1 review + audit rows!
        assert_eq!(EditorialReview::query().count().await?, 0);
        assert_eq!(
            AuditLog::query().count().await?,
            0,
            "ai_audit listeners must not leak rows into host workspace DB during --path translation"
        );

        let ext_conn = db::manager()
            .connect(laravel::config::database::ConnectionConfig::sqlite(
                laravel::config::database::SqliteOptions::new()
                    .filename(&ext_db_path)
                    .create_if_missing(false),
            ))
            .expect("open ext sqlite");
        let ext_reviews: Vec<(i64,)> = db::query!(&ext_conn, "SELECT COUNT(*) FROM editorial_reviews")
            .select_as()
            .await?;
        let ext_audits: Vec<(i64,)> = db::query!(&ext_conn, "SELECT COUNT(*) FROM audit_logs")
            .select_as()
            .await?;
        ext_conn.close().await;
        assert_eq!(ext_reviews[0].0, 1);
        assert!(
            ext_audits[0].0 >= 1,
            "expected ai.translate.write + ai_audit rows in external DB"
        );

        // Host Reverb broadcasts were skipped for external workspace!
        assert!(broadcasts.broadcast_named("EditorialReviewUpdated").is_empty());
        assert!(broadcasts.broadcast_named("EntrySaved").is_empty());

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Wave 2 Fixer 3: AI Translation Pre-Edit Baseline & Reject Discard/Revert,
// Chained `origin_id` V2.3 Protection, and Live Workspace Provider Routing
// ---------------------------------------------------------------------------

#[laravel::test]
async fn wave2_fixer3_translation_baselines_chained_lineage_and_live_providers()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let root = dir.path();

    // Add a 3rd site (`fr_ca`) so we can test chained `en -> fr (Draft) -> fr_ca (Published)`.
    fs::create_dir_all(root.join("content/collections/articles/fr_ca")).unwrap();
    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Journal
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
  - handle: fr_ca
    name: French (Canada)
    locale: fr-CA
    url_prefix: /fr-ca
    url: https://fieldnotes.dev
    default: false
    fallback_site: fr
ai:
  enabled: true
  provider: openai
  draft_only_policy: true
  media:
    alt_text_enabled: true
    image_generation_enabled: true
    audio_narration_enabled: true
    transcription_enabled: true
media:
  max_width: 2048
  max_height: 2048
  max_upload_bytes: 5242880
"##,
    )
    .unwrap();
    fs::write(
        root.join("content/collections/articles/collection.yaml"),
        "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show\ndefault_blueprint: collections/articles/article\nsites:\n  - en\n  - fr\n  - fr_ca\ntaxonomies:\n  - categories\n  - tags\n",
    )
    .unwrap();

    let app = wave3_app(
        root,
        &[
            ("OPENAI_API_KEY", "sk-test-openai-w2f3"),
            ("ANTHROPIC_API_KEY", "sk-ant-test-w2f3"),
            ("GEMINI_API_KEY", "AIzaSyTestW2F3Key1234567890123456"),
            ("ELEVENLABS_API_KEY", "xi-test-elevenlabs-w2f3"),
            ("TYPESAFE_API_KEY", "ts-test-typesafe-w2f3"),
            ("AI_IMAGES_PROVIDER", "openai"),
            ("AI_AUDIO_PROVIDER", "openai"),
            ("AI_TRANSCRIPTION_PROVIDER", "openai"),
            ("AI_CLASSIFICATION_PROVIDER", "gemini"),
        ],
    );

    let make_patch = |title: &str, slug: &str, body: &str, note: &str| TranslatedEntryPatch {
        title: Some(title.to_owned()),
        slug: Some(slug.to_owned()),
        fields: BTreeMap::from([
            ("title".to_owned(), json!(title)),
            (
                "summary".to_owned(),
                json!("Architecture fichiers plats pour des diff Git propres et reproductibles."),
            ),
            (
                "blocks".to_owned(),
                json!([{
                    "id": BLOCK_HERO_ID,
                    "type": "callout",
                    "enabled": true,
                    "heading": "Écritures Atomiques",
                    "body": "Chaque écriture passe par SafePath."
                }]),
            ),
            (
                "rich".to_owned(),
                json!([
                    {
                        "kind": "prose",
                        "node": {
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Les fichiers plats restent lisibles." }]
                        }
                    },
                    {
                        "kind": "set",
                        "id": AESOP_SET_ID,
                        "type": "callout",
                        "enabled": true,
                        "values": {
                            "heading": "Invariant Clé",
                            "body": "Ne jamais muter les identifiants."
                        }
                    }
                ]),
            ),
        ]),
        body_markdown: Some(body.to_owned()),
        translator_notes: Some(note.to_owned()),
    };

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create!(User {
            name: "Wave2 Reviewer",
            email: "w2-reviewer@fieldnotes.dev",
            password: "Wave2ReviewerPassword!",
            is_super_admin: true,
        })
        .await?;
        let state = laravel::resolve::<AppState>().await?;

        // 1. Brand-new translation -> `base_revision_id == None`, `base_etag == None`,
        //    and AI Inbox Reject cleanly discards the newly created file from disk!
        let new_patch = make_patch(
            "Nouvelle Traduction IA",
            "nouvelle-traduction-ia",
            "Contenu traduit tout neuf.",
            "Fresh AI translation",
        );
        let new_fake = TranslatorAgent::fake()
            .script([Reply::output(new_patch)])
            .prevent_stray_prompts();

        let new_run = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(admin.id),
                requested_by_name: Some(admin.name.clone()),
                overwrite_existing: false,
            })
            .await;
        new_run.assert_completed();
        let new_outcome: AiTranslateOutcome = new_run.info().unwrap().output()?.unwrap();
        drop(new_fake);

        let new_review = EditorialReview::find(new_outcome.review_id)
            .await?
            .expect("brand-new review");
        assert_eq!(new_review.base_etag, None);
        assert_eq!(new_review.base_revision_id, None);
        assert!(
            state.content_store.load().entry(&new_outcome.entry_id).is_some(),
            "new localized draft should exist before reject"
        );

        let reject_new = app
            .post(format!("/cp/ai/reviews/{}/reject", new_outcome.review_id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Discard unwanted new translation" }))
            .await;
        reject_new.assert_ok();
        assert!(
            state.content_store.load().entry(&new_outcome.entry_id).is_none(),
            "rejecting a brand-new AI translation must cleanly discard the file from disk"
        );

        // 2. Overwrite of an existing human draft -> captures pre-edit `base_etag` &
        //    `base_revision_id`, second overwrite reuses the open review preserving the original
        //    pre-AI baseline, and Reject cleanly reverts to the human draft!
        let human_fr_id = "01JW2FRDRAFT00000000000001";
        fs::write(
            root.join("content/collections/articles/fr/brouillon-humain.md"),
            format!(
                "---\nid: {human_fr_id}\nblueprint: collections/articles/article\norigin_id: {ARTICLE_ID}\nslug: brouillon-humain\nstatus: draft\ntitle: Brouillon Humain Initial\nsummary: Un brouillon rédigé manuellement avant toute traduction IA.\n---\nTexte humain initial.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload human draft");
        let pre_edit_etag = state
            .content_store
            .load()
            .entry(human_fr_id)
            .expect("human draft loaded")
            .content_hash
            .clone();

        let v1_patch = make_patch(
            "Traduction IA V1",
            "brouillon-humain",
            "Version IA numéro un.",
            "First AI pass",
        );
        let v2_patch = make_patch(
            "Traduction IA V2",
            "brouillon-humain",
            "Version IA numéro deux.",
            "Second AI pass",
        );
        let ov_fake = TranslatorAgent::fake()
            .script([Reply::output(v1_patch)])
            .script([Reply::output(v2_patch)])
            .prevent_stray_prompts();

        let ov1_run = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(admin.id),
                requested_by_name: Some(admin.name.clone()),
                overwrite_existing: true,
            })
            .await;
        ov1_run.assert_completed();
        let ov1: AiTranslateOutcome = ov1_run.info().unwrap().output()?.unwrap();
        assert_eq!(ov1.entry_id, human_fr_id);

        let rev_after_ov1 = EditorialReview::find(ov1.review_id)
            .await?
            .expect("overwrite review 1");
        assert_eq!(
            rev_after_ov1.base_etag.as_deref(),
            Some(pre_edit_etag.as_str()),
            "overwrite review base_etag must match pre-edit human draft ETag"
        );
        let original_base_rev_id = rev_after_ov1
            .base_revision_id
            .expect("overwrite review must record pre-edit base_revision_id");
        assert_ne!(
            original_base_rev_id, ov1.revision_id,
            "base_revision_id must point to pre-edit baseline, not post-translation revision"
        );
        let base_rev = Revision::find(original_base_rev_id).await?.expect("base rev");
        assert!(base_rev.yaml_snapshot.contains("Brouillon Humain Initial"));

        // Second overwrite reuses the open review in place & preserves the original pre-AI baseline!
        let ov2_run = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(admin.id),
                requested_by_name: Some(admin.name.clone()),
                overwrite_existing: true,
            })
            .await;
        ov2_run.assert_completed();
        let ov2: AiTranslateOutcome = ov2_run.info().unwrap().output()?.unwrap();
        drop(ov_fake);

        assert_eq!(
            ov2.review_id, ov1.review_id,
            "second overwrite must reuse the existing open EditorialReview"
        );
        let open_reviews = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq(human_fr_id))
            .filter(EditorialReview::status.eq("in_review"))
            .get()
            .await?;
        assert_eq!(open_reviews.len(), 1);
        assert_eq!(
            open_reviews[0].base_etag.as_deref(),
            Some(pre_edit_etag.as_str()),
            "reused review must preserve original pre-AI base_etag"
        );
        assert_eq!(
            open_reviews[0].base_revision_id,
            Some(original_base_rev_id),
            "reused review must preserve original pre-AI base_revision_id"
        );
        assert!(
            open_reviews[0]
                .notes
                .as_deref()
                .is_some_and(|n| n.contains("Second AI pass"))
        );

        // Rejecting the review reverts cleanly to the original human draft!
        let reject_ov = app
            .post(format!("/cp/ai/reviews/{}/reject", ov2.review_id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Keep human draft" }))
            .await;
        reject_ov.assert_ok();
        let reverted = state
            .content_store
            .load()
            .entry(human_fr_id)
            .expect("human draft must still exist after revert")
            .clone();
        assert_eq!(reverted.status, EntryStatus::Draft);
        assert_eq!(
            reverted.data.get("title"),
            Some(&FieldValue::String("Brouillon Humain Initial".to_owned()))
        );

        // 3. Chained `origin_id` V2.3 protection: `en -> fr (Draft) -> fr_ca (Published)` MUST
        //    block overwriting `fr` even though `fr` itself is `Draft`!
        let fr_ca_pub_id = "01JW2FRCAPUB00000000000001";
        fs::write(
            root.join("content/collections/articles/fr_ca/edition-quebec.md"),
            format!(
                "---\nid: {fr_ca_pub_id}\nblueprint: collections/articles/article\norigin_id: {human_fr_id}\nslug: edition-quebec\nstatus: published\npublished_at: 2026-12-15T10:00:00Z\ntitle: Édition Québec Publiée\nsummary: Traduction publiée héritant du brouillon français.\n---\nContenu publié.\n"
            ),
        )
        .unwrap();
        state.content_store.reload_full().await.expect("reload fr_ca");
        {
            let graph = state.content_store.load();
            let en_entry = graph.entry(ARTICLE_ID).expect("en entry");
            let err_draft_only = app::ai::agents::extract_localizable_source(
                &graph, en_entry, "fr", true, true,
            )
            .expect_err("chained published descendant must block overwrite under draft_only_policy");
            assert!(
                matches!(
                    err_draft_only,
                    app::ai::AiServiceError::Conflict {
                        code: "draft_only_protected",
                        ..
                    }
                ),
                "unexpected error: {err_draft_only:?}"
            );

            let err_non_draft_only = app::ai::agents::extract_localizable_source(
                &graph, en_entry, "fr", true, false,
            )
            .expect_err("chained published descendant must block overwrite even when draft_only_policy is false");
            assert!(
                matches!(
                    err_non_draft_only,
                    app::ai::AiServiceError::Conflict {
                        code: "live_localization_protected",
                        ..
                    }
                ),
                "unexpected error: {err_non_draft_only:?}"
            );
        }

        // Remove the published `fr_ca` file so we can test live provider switching on `AiTranslateEntryWorkflow`.
        fs::remove_file(root.join("content/collections/articles/fr_ca/edition-quebec.md")).unwrap();

        // 4. Live workspace `ai.provider` / `ai.fallback_providers` routing across workflows,
        //    classify.rs, and media.rs (without rebooting!).
        let updated_yaml = fs::read_to_string(root.join("config/stoke.yaml"))
            .unwrap()
            .replace(
                "  provider: openai\n",
                "  provider: anthropic\n  fallback_providers:\n    - gemini\n",
            );
        fs::write(root.join("config/stoke.yaml"), updated_yaml).unwrap();
        state.content_store.reload_full().await.expect("reload live provider");

        let live_trans_fake = TranslatorAgent::fake()
            .script([Reply::output(make_patch(
                "Traduction Live Provider",
                "brouillon-humain",
                "Routé vers anthropic en direct.",
                "Live provider switch",
            ))])
            .prevent_stray_prompts();

        let live_run = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(admin.id),
                requested_by_name: Some(admin.name.clone()),
                overwrite_existing: true,
            })
            .await;
        live_run.assert_completed();
        assert_eq!(
            live_trans_fake.recorded()[0].provider, "anthropic",
            "AiTranslateEntryWorkflow must honor live reloaded config/stoke.yaml ai.provider"
        );
        drop(live_trans_fake);

        // Capability provider overrides for media.rs (`narrate_entry_audio`, `generate_image_asset`,
        // `transcribe_audio_asset`) when an explicit workspace `Ai` differs from boot-time defaults.
        let mut custom_ai = laravel::config().section::<laravel::config::ai::Ai>().clone();
        custom_ai.default_audio = "gemini".to_owned();
        custom_ai.default_images = "gemini".to_owned();
        custom_ai.default_transcription = "gemini".to_owned();
        custom_ai.default_classification = "typesafe".to_owned();

        let cls_fake = ai::fake_classification()
            .reply(
                ClassificationReply::new()
                    .boolean("has_placeholders", 0.05)
                    .boolean("matches_tone", 0.93)
                    .score("clarity", 3.0, [0.02, 0.03, 0.04, 0.91])
                    .score("seo_readiness", 3.0, [0.02, 0.03, 0.03, 0.92]),
            )
            .reply(ClassificationReply::new().boolean("answer", 0.95))
            .prevent_stray_classifications();
        let audio_fake = ai::fake_audio()
            .reply_with_mime(tiny_mp3_bytes(), "audio/mpeg")
            .prevent_stray_audio();
        let img_fake = ai::fake_images()
            .reply(tiny_png_bytes())
            .prevent_stray_images();
        let trn_fake = ai::fake_transcriptions()
            .reply_segments(
                "Hello live provider",
                vec![TranscriptionSegment::new("Hello live provider", "S1", 0.0, 1.0)],
            )
            .prevent_stray_transcriptions();

        let en_entry = state.content_store.load().entry(ARTICLE_ID).unwrap().clone();
        let readiness = app::ai::classify::evaluate_editorial_readiness(&state, &en_entry, &custom_ai)
            .await?;
        assert_eq!(readiness.provider, "typesafe");
        let alt_ver = app::ai::classify::verify_asset_alt_text(
            &state,
            "heroes/annotated.png",
            None,
            None,
            &custom_ai,
        )
        .await?;
        assert_eq!(alt_ver.provider, "typesafe");
        assert_eq!(cls_fake.recorded()[0].provider, "typesafe");
        assert_eq!(cls_fake.recorded()[1].provider, "typesafe");
        let narr = app::ai::media::narrate_entry_audio(
            &state,
            &en_entry,
            app::ai::media::NarrateEntryOptions::default(),
            &custom_ai,
        )
        .await?;
        assert_eq!(narr.provider, "gemini");
        assert_eq!(audio_fake.recorded()[0].provider, "gemini");

        let img = app::ai::media::generate_image_asset(
            &state,
            app::ai::media::GenerateImageOptions {
                prompt: "Minimal ink mountain illustration".to_owned(),
                ..Default::default()
            },
            &custom_ai,
        )
        .await?;
        assert_eq!(img.provider, "gemini");
        assert_eq!(img_fake.recorded()[0].provider, "gemini");

        let trn = app::ai::media::transcribe_audio_asset(
            &state,
            "audio/interview.wav",
            app::ai::media::TranscribeAudioOptions::default(),
            &custom_ai,
        )
        .await?;
        assert_eq!(trn.provider, "gemini");
        assert_eq!(trn_fake.recorded()[0].provider, "gemini");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave3_ai_translate_overwrite_crash_retry_preserves_baseline_and_reopens_after_reject()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let root = dir.path();

    let app = wave3_app(root, &enabled_ai_envs());

    let make_patch = |title: &str, slug: &str, body: &str, note: &str| TranslatedEntryPatch {
        title: Some(title.to_owned()),
        slug: Some(slug.to_owned()),
        fields: BTreeMap::from([
            ("title".to_owned(), json!(title)),
            (
                "summary".to_owned(),
                json!("Architecture fichiers plats pour des diff Git propres et reproductibles."),
            ),
            (
                "blocks".to_owned(),
                json!([{
                    "id": BLOCK_HERO_ID,
                    "type": "callout",
                    "enabled": true,
                    "heading": "Écritures Atomiques",
                    "body": "Chaque écriture passe par SafePath."
                }]),
            ),
            (
                "rich".to_owned(),
                json!([
                    {
                        "kind": "prose",
                        "node": {
                            "type": "paragraph",
                            "content": [{ "type": "text", "text": "Les fichiers plats restent lisibles." }]
                        }
                    },
                    {
                        "kind": "set",
                        "id": AESOP_SET_ID,
                        "type": "callout",
                        "enabled": true,
                        "values": {
                            "heading": "Invariant Clé",
                            "body": "Ne jamais muter les identifiants."
                        }
                    }
                ]),
            ),
        ]),
        body_markdown: Some(body.to_owned()),
        translator_notes: Some(note.to_owned()),
    };

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create!(User {
            name: "Wave3 Translator Admin",
            email: "w3-translator@fieldnotes.dev",
            password: "Wave3Password123!",
            is_super_admin: true,
        })
        .await?;
        let state = laravel::resolve::<AppState>().await?;

        // 1. Seed a hand-written Git-tracked human draft in `fr` with ZERO prior SQL `revisions`.
        let human_fr_id = "01JW3FRDRAFT00000000000001";
        fs::write(
            root.join("content/collections/articles/fr/brouillon-w3.md"),
            format!(
                "---\nid: {human_fr_id}\nblueprint: collections/articles/article\norigin_id: {ARTICLE_ID}\nslug: brouillon-w3\nstatus: draft\ntitle: Brouillon Humain W3\nsummary: Brouillon initial sans revision SQL.\n---\nTexte humain initial W3.\n"
            ),
        )
        .unwrap();
        state
            .content_store
            .reload_full()
            .await
            .expect("reload human draft");
        let pre_edit_etag = state
            .content_store
            .load()
            .entry(human_fr_id)
            .expect("human draft loaded")
            .content_hash
            .clone();

        // Step 1: validate & translate fields (captures `existing_target_etag == Some(pre_edit_etag)`).
        let translated_patch = make_patch(
            "Traduction IA W3",
            "brouillon-w3",
            "Contenu traduit par IA W3.",
            "Wave 3 retry test",
        );
        let step1_fake = TranslatorAgent::fake()
            .script([Reply::output(translated_patch.clone())])
            .prevent_stray_prompts();

        let en_entry = state.content_store.load().entry(ARTICLE_ID).unwrap().clone();
        let live_cfg = state.content_store.config();
        let effective_ai = app::compat::ai::build_ai_config_for_workspace(
            laravel::config().section::<laravel::config::ai::Ai>(),
            &live_cfg,
        )
        .expect("effective ai config");
        let translated = app::ai::agents::translate_entry_with_validation(
            &state,
            &en_entry,
            "fr",
            true,
            &effective_ai,
        )
        .await
        .expect("step 1 translation");
        drop(step1_fake);
        assert_eq!(
            translated.existing_target_etag.as_deref(),
            Some(pre_edit_etag.as_str())
        );

        // Run Step 2 (`persist_translated_draft`), which persists the pre-overwrite baseline
        // `Revision` BEFORE mutating disk, writes disk, and records post-write SQL rows.
        let first_outcome = app::workflows::persist_translated_draft(
            &state,
            &translated,
            Some(admin.id),
            Some(admin.name.clone()),
            true,
        )
        .await
        .expect("first persist");

        // Verify the pre-overwrite baseline Revision was persisted under `pre_edit_etag`.
        let baseline_rev = Revision::query()
            .filter(Revision::entry_id.eq(human_fr_id))
            .filter(Revision::content_hash.eq(pre_edit_etag.as_str()))
            .first()
            .await?
            .expect("pre-overwrite baseline Revision must be stored under pre_edit_etag");
        assert!(baseline_rev.yaml_snapshot.contains("Brouillon Humain W3"));

        // Simulate a crash between `content_store.upsert_entry` and the post-write SQL commit:
        // remove ONLY the post-write Revision, EditorialReview, and AuditLog while leaving the
        // mutated file on disk AND the pre-write baseline Revision intact!
        let post_rev_id = first_outcome.revision_id;
        let first_review_id = first_outcome.review_id;
        db::transaction(async move |_tx| {
            db::query!("DELETE FROM editorial_reviews WHERE id = {first_review_id}")
                .delete()
                .await?;
            db::query!("DELETE FROM revisions WHERE id = {post_rev_id}")
                .delete()
                .await?;
            db::query!("DELETE FROM audit_logs WHERE action = 'ai.translate.write'")
                .delete()
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

        // Re-run Step 2 (`persist_translated_draft`) with the memoized Step-1 `translated` payload.
        // This takes the `reused_saved` crash-recovery path and MUST resolve `base_revision_id`!
        let retry_outcome = app::workflows::persist_translated_draft(
            &state,
            &translated,
            Some(admin.id),
            Some(admin.name.clone()),
            true,
        )
        .await
        .expect("crash-recovery retry persist");

        let retry_review = EditorialReview::find(retry_outcome.review_id)
            .await?
            .expect("retry review created");
        assert_eq!(retry_review.status, "in_review");
        assert_eq!(retry_review.base_etag.as_deref(), Some(pre_edit_etag.as_str()));
        assert_eq!(
            retry_review.base_revision_id,
            Some(baseline_rev.id),
            "Step-2 crash retry via reused_saved must preserve pre-overwrite base_revision_id"
        );

        // Rejecting the crash-recovered review MUST cleanly revert disk to `Brouillon Humain W3`!
        let reject_retry = app
            .post(format!("/cp/ai/reviews/{}/reject", retry_outcome.review_id))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "reason": "Revert after crash retry" }))
            .await;
        reject_retry.assert_ok();
        assert_eq!(reject_retry.json()["action"], "reverted");
        let reverted = state
            .content_store
            .load()
            .entry(human_fr_id)
            .expect("entry reverted")
            .clone();
        assert_eq!(reverted.status, EntryStatus::Draft);
        assert_eq!(
            reverted.data.get("title"),
            Some(&FieldValue::String("Brouillon Humain W3".to_owned()))
        );

        // 2. Step-2 idempotency after prior rejection:
        //    Case A: prior translation `H0 -> H1` was rejected & reverted back to `H0`, and a new
        //    workflow run produces the exact same patch `H1` again -> MUST open a fresh `in_review`
        //    `EditorialReview` (NOT return the previously rejected review!).
        let re_run_fake = TranslatorAgent::fake()
            .script([Reply::output(translated_patch.clone())])
            .script([Reply::output(translated_patch.clone())])
            .prevent_stray_prompts();

        let run_after_revert = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(admin.id),
                requested_by_name: Some(admin.name.clone()),
                overwrite_existing: true,
            })
            .await;
        run_after_revert.assert_completed();
        let after_revert_out: AiTranslateOutcome = run_after_revert.info().unwrap().output()?.unwrap();
        assert_ne!(
            after_revert_out.review_id, retry_outcome.review_id,
            "fresh translation after reject+revert must open a new review"
        );
        let after_revert_rev = EditorialReview::find(after_revert_out.review_id)
            .await?
            .expect("fresh review after revert");
        assert_eq!(after_revert_rev.status, "in_review");

        //    Case B: mark `after_revert_out.review_id` as `rejected` WITHOUT reverting disk (so
        //    disk still holds hash `H1` in `in_review` status AND `AuditLog(after_hash=H1)` exists).
        //    A new workflow run where Step 1 observes `existing_target_etag == Some(H1)` and produces
        //    the same patch `H1` MUST open a fresh `in_review` `EditorialReview` instead of
        //    short-circuiting to the rejected review!
        let rejected_id = after_revert_out.review_id;
        db::transaction(async move |_tx| {
            db::query!("UPDATE editorial_reviews SET status = 'rejected' WHERE id = {rejected_id}")
                .update()
                .await
        })
        .await?;

        let run_same_hash = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(admin.id),
                requested_by_name: Some(admin.name.clone()),
                overwrite_existing: true,
            })
            .await;
        run_same_hash.assert_completed();
        let same_hash_out: AiTranslateOutcome = run_same_hash.info().unwrap().output()?.unwrap();
        drop(re_run_fake);

        assert_ne!(
            same_hash_out.review_id, rejected_id,
            "new translation observing H1 after prior review was rejected must NOT return the rejected review"
        );
        let fresh_review = EditorialReview::find(same_hash_out.review_id)
            .await?
            .expect("fresh open review");
        assert_eq!(
            fresh_review.status, "in_review",
            "new translation must open a fresh in_review EditorialReview"
        );

        //    Case C: verify true crash-retry idempotency STILL works when Step 1 observed `H0 != H1`
        //    and the review was already closed after SQL committed!
        let fresh_id = same_hash_out.review_id;
        db::transaction(async move |_tx| {
            db::query!("UPDATE editorial_reviews SET status = 'rejected' WHERE id = {fresh_id}")
                .update()
                .await
        })
        .await?;
        let true_crash_retry = app::workflows::persist_translated_draft(
            &state,
            &translated, // existing_target_etag == Some(pre_edit_etag) != Some(H1)
            Some(admin.id),
            Some(admin.name.clone()),
            true,
        )
        .await
        .expect("true crash retry idempotency");
        assert_eq!(
            true_crash_retry.review_id, fresh_id,
            "true Step-2 crash retry (Step 1 saw pre-edit ETag != current ETag) must short-circuit idempotently"
        );

        Ok(())
    })
    .await
}

// ---------------------------------------------------------------------------
// Phase 10 Wave 2 (`T10.3` & `T10.4`): Durable Bulk Alt-Text & Bulk SEO
// Workflows, Bulk Collection Translation, Cancel/Retry RBAC & `ai:seo-fill` CLI
// ---------------------------------------------------------------------------

#[laravel::test]
async fn durable_bulk_alt_text_workflow_stages_proposals_isolates_failures_and_enforces_cancel_rbac()
-> laravel::Result<()> {
    use app::compat::workflow::{WorkflowController, WorkflowRunStatus};

    let dir = build_wave3_workspace();
    // Enable AI alt-text via config/stoke.yaml (without STOKE_AI_ALT_TEXT_ENABLED env var) so
    // live toggling `cfg.ai.media.alt_text_enabled` takes effect immediately for retry testing.
    fs::write(
        dir.path().join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Journal
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
ai:
  enabled: true
  provider: openai
  daily_token_budget: 5000
  rate_limit_rpm: 300
  media:
    alt_text_enabled: true
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
media:
  max_width: 2048
  max_height: 2048
  max_upload_bytes: 5242880
"##,
    )
    .unwrap();
    let app = wave3_app(
        dir.path(),
        &[
            ("OPENAI_API_KEY", "sk-test-openai-wave10-secret"),
            ("QUEUE_CONNECTION", "database"),
            ("WORKFLOW_STORE", "database"),
        ],
    );

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;

        let admin = create!(User {
            name: "Batch Admin",
            email: "batch-admin@fieldnotes.dev",
            password: "Wave10Password2026!",
            is_super_admin: true,
        })
        .await?;
        let asset_editor_role = create!(Role {
            handle: "asset_editor_w10",
            title: "Asset Editor",
            permissions: json!(["ai.view", "assets.view", "assets.edit"]),
        })
        .await?;
        let asset_viewer_role = create!(Role {
            handle: "asset_viewer_w10",
            title: "Asset Viewer",
            permissions: json!(["ai.view", "assets.view"]),
        })
        .await?;
        let articles_only_role = create!(Role {
            handle: "articles_only_w10",
            title: "Articles Only",
            permissions: json!(["ai.view", "entries.view:articles"]),
        })
        .await?;

        let asset_editor = create!(User {
            name: "Asset Editor",
            email: "asset-editor-w10@fieldnotes.dev",
            password: "Wave10Password2026!",
        })
        .await?;
        let asset_viewer = create!(User {
            name: "Asset Viewer",
            email: "asset-viewer-w10@fieldnotes.dev",
            password: "Wave10Password2026!",
        })
        .await?;
        let articles_only = create!(User {
            name: "Articles Only",
            email: "articles-only-w10@fieldnotes.dev",
            password: "Wave10Password2026!",
        })
        .await?;
        assign_role(&asset_editor, &asset_editor_role).await?;
        assign_role(&asset_viewer, &asset_viewer_role).await?;
        assign_role(&articles_only, &articles_only_role).await?;

        // 1. RBAC fail-closed: viewer without `assets.edit` gets 403.
        app.post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .json(json!({ "folder": "heroes", "scope": "missing" }))
            .await
            .assert_forbidden();

        // 2. Dispatching durable bulk alt-text returns 202 Accepted and deduplicates on repeat.
        let dispatch = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&asset_editor)
            .header("accept", "application/json")
            .json(json!({ "folder": "heroes", "scope": "missing" }))
            .await;
        assert_eq!(dispatch.status(), 202);
        assert_no_store_headers(&dispatch);
        let dispatch_json: Value = dispatch.json();
        assert_eq!(dispatch_json["ok"], true);
        assert_eq!(dispatch_json["alreadyRunning"], false);
        assert_eq!(dispatch_json["totalCount"], 1);
        assert_eq!(dispatch_json["status"], "queued");
        assert_eq!(dispatch_json["inboxUrl"], "/cp/ai-inbox?tab=alt-text");
        let run_id_str = dispatch_json["workflowRunId"]
            .as_str()
            .expect("workflowRunId")
            .to_owned();

        let duplicate = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&asset_editor)
            .header("accept", "application/json")
            .json(json!({ "folder": "heroes", "scope": "missing" }))
            .await;
        duplicate.assert_ok();
        let dup_json: Value = duplicate.json();
        assert_eq!(dup_json["alreadyRunning"], true);
        assert_eq!(dup_json["workflowRunId"], run_id_str);

        // 3. `/cp/ai-inbox` projects the queued bulk alt-text run to asset viewers/editors, hides it
        //    from callers without `assets.view`, and cancel enforces fail-closed 404/403/200 RBAC.
        let viewer_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .await
            .json();
        let queued_wf = viewer_inbox["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["runId"] == run_id_str)
            .expect("asset viewer sees active bulk alt-text workflow");
        assert_eq!(queued_wf["workflow"], AI_BULK_ALT_TEXT_WORKFLOW_NAME);
        assert_eq!(queued_wf["kind"], "bulk_alt_text");
        assert_eq!(queued_wf["title"], "Bulk alt text · heroes");
        assert_eq!(queued_wf["totalItems"], 1);
        assert_eq!(queued_wf["processedItems"], 0);
        assert_eq!(queued_wf["canCancel"], false);

        let articles_only_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&articles_only)
            .header("accept", "application/json")
            .await
            .json();
        assert!(
            !articles_only_inbox["workflows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|w| w["runId"] == run_id_str),
            "caller lacking assets.view must not see bulk alt-text workflow"
        );

        // Non-enumeration 404 for caller lacking `assets.view`; 403 for `assets.view` lacking `assets.edit`.
        app.post(format!("/cp/ai/workflows/{run_id_str}/cancel"))
            .acting_as(&articles_only)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        app.post(format!("/cp/ai/workflows/{run_id_str}/cancel"))
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        let cancel_ok = app
            .post(format!("/cp/ai/workflows/{run_id_str}/cancel"))
            .acting_as(&asset_editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        cancel_ok.assert_ok();
        assert_eq!(cancel_ok.json()["cancelled"], true);
        let parsed_run_id = run_id_str.parse::<workflow::RunId>().unwrap();
        assert_eq!(
            WorkflowController::status(parsed_run_id).await?,
            Some(WorkflowRunStatus::Cancelled)
        );

        // 4. Execute `AiBulkAltTextWorkflow` with 1 valid raster asset + 1 missing asset:
        //    stages proposal for the valid image, isolates the failure without aborting the batch,
        //    records progress attributes, and leaves `.meta/forest-trail.png.yaml` untouched!
        let _alt_fake = ai::fake()
            .reply::<AssetAltTextAgent>(GeneratedAssetMeta {
                alt: "Sunlit dirt trail winding between tall evergreens".to_owned(),
                caption: Some("Early morning trail light".to_owned()),
            })
            .prevent_stray_prompts();

        let run = app
            .workflow(AiBulkAltTextWorkflow {
                paths: vec![
                    "heroes/forest-trail.png".to_owned(),
                    "heroes/does-not-exist.png".to_owned(),
                ],
                folder: "heroes".to_owned(),
                language: Some("en".to_owned()),
                requested_by_user_id: admin.id,
                requested_by_name: admin.name.clone(),
            })
            .await;
        run.assert_completed()
            .assert_step_ran("check_ai_ready")
            .assert_step_ran("alt_item_0")
            .assert_step_ran("alt_item_1")
            .assert_step_ran("record_audit_summary");

        let info = run.info().expect("workflow info");
        let outcome: AiBulkAltTextOutcome = info.output()?.expect("bulk alt outcome");
        assert_eq!(outcome.status, "partial");
        assert_eq!(outcome.total_items, 2);
        assert_eq!(outcome.processed_items, 2);
        assert_eq!(outcome.succeeded_items, 1);
        assert_eq!(outcome.failed_items, 1);
        assert_eq!(outcome.proposal_ids.len(), 1);
        assert_eq!(info.attributes().get("processed_items").map(String::as_str), Some("2"));
        assert_eq!(info.attributes().get("succeeded_items").map(String::as_str), Some("1"));
        assert_eq!(info.attributes().get("failed_items").map(String::as_str), Some("1"));
        assert_eq!(info.attributes().get("status").map(String::as_str), Some("partial"));

        // Verify `.meta/forest-trail.png.yaml` remained untouched while proposal waits in `ai_proposals`.
        assert!(
            state
                .media_service
                .get_meta("heroes/forest-trail.png")
                .await
                .unwrap()
                .and_then(|m| m.alt)
                .is_none(),
            "durable bulk alt-text workflow must not write directly to sidecar YAML before approval"
        );
        let staged = AiProposal::find_or_fail(outcome.proposal_ids[0]).await?;
        assert_eq!(staged.kind, "alt_text");
        assert_eq!(staged.status, "pending");
        assert_eq!(staged.target_key, "heroes/forest-trail.png");

        // Verify completed batch progress counters appear in `/cp/ai-inbox` `workflows`.
        let admin_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        let completed_wf = admin_inbox["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["runId"] == info.id().to_string())
            .expect("completed bulk alt-text workflow in inbox");
        assert_eq!(completed_wf["processedItems"], 2);
        assert_eq!(completed_wf["totalItems"], 2);
        assert_eq!(completed_wf["succeededItems"], 1);
        assert_eq!(completed_wf["failedItems"], 1);

        // 5. Retry RBAC check: disable AI live -> workflow fails in `check_ai_ready` ->
        //    re-enable AI -> unauthorized viewer gets 403, asset editor requeues cleanly!
        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.media.alt_text_enabled = false;
                Ok(())
            })
            .await
            .expect("disable alt_text live");
        let failed_run = app
            .workflow(AiBulkAltTextWorkflow {
                paths: vec!["heroes/forest-trail.png".to_owned()],
                folder: "heroes".to_owned(),
                language: None,
                requested_by_user_id: admin.id,
                requested_by_name: admin.name.clone(),
            })
            .await;
        failed_run.assert_failed();
        let failed_run_id = failed_run.info().unwrap().id();

        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.media.alt_text_enabled = true;
                Ok(())
            })
            .await
            .expect("re-enable alt_text live");

        app.post(format!("/cp/workflows/{failed_run_id}/retry"))
            .acting_as(&asset_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();

        let retry_ok = app
            .post(format!("/cp/workflows/{failed_run_id}/retry"))
            .acting_as(&asset_editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        retry_ok.assert_ok();
        assert_eq!(retry_ok.json()["ok"], true);

        // 6. Daily token budget exhaustion stops cleanly without calling the LLM (`budget_exhausted`).
        record_daily_token_usage(5_000).await?;
        let budget_run = app
            .workflow(AiBulkAltTextWorkflow {
                paths: vec!["heroes/forest-trail.png".to_owned()],
                folder: "heroes".to_owned(),
                language: None,
                requested_by_user_id: admin.id,
                requested_by_name: admin.name.clone(),
            })
            .await;
        budget_run.assert_completed();
        let budget_info = budget_run.info().unwrap();
        let budget_outcome: AiBulkAltTextOutcome = budget_info.output()?.unwrap();
        assert_eq!(budget_outcome.status, "budget_exhausted");
        assert_eq!(budget_outcome.processed_items, 0);
        assert_eq!(budget_outcome.succeeded_items, 0);
        assert!(budget_outcome.stopped_reason.is_some());
        assert_eq!(
            budget_info.attributes().get("status").map(String::as_str),
            Some("budget_exhausted")
        );

        // `/cp/ai-inbox` must surface `status: "failed"` (not `"completed"`) for a budget-exhausted batch.
        let budget_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        let surfaced_budget = budget_inbox["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["runId"] == budget_info.id().to_string())
            .expect("budget_exhausted workflow present in inbox");
        assert_eq!(surfaced_budget["status"], "failed");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn durable_bulk_seo_bulk_translate_etag_conflict_and_cli_seo_fill() -> laravel::Result<()> {
    use app::compat::workflow::{WorkflowController, WorkflowRunStatus};
    use stoke_core::schema::CoercionOptions;
    use stoke_core::store::UpsertEntryInput;

    let dir = build_wave3_workspace();
    // Declare optional `seo_title` and `seo_description` fields on the article Blueprint so
    // approved SEO proposals pass strict unknown-field Blueprint validation cleanly.
    let article_bp_path = dir.path().join("blueprints/collections/articles/article.yaml");
    let mut article_bp = fs::read_to_string(&article_bp_path).unwrap();
    article_bp.push_str(
        r#"      - handle: seo_title
        display: SEO Title
        type: text
        localizable: true
      - handle: seo_description
        display: SEO Description
        type: textarea
        localizable: true
"#,
    );
    fs::write(&article_bp_path, article_bp).unwrap();

    let mut envs = enabled_ai_envs();
    envs.push(("QUEUE_CONNECTION", "database"));
    envs.push(("WORKFLOW_STORE", "database"));
    envs.push(("STOKE_AI_RATE_LIMIT_RPM", "500"));
    let app = wave3_app(dir.path(), &envs);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;

        let admin = create!(User {
            name: "SEO Admin",
            email: "seo-admin@fieldnotes.dev",
            password: "Wave10Password2026!",
            is_super_admin: true,
        })
        .await?;
        let articles_editor_role = create!(Role {
            handle: "articles_editor_w10",
            title: "Articles Editor",
            permissions: json!(["ai.view", "entries.view:articles", "entries.edit:articles"]),
        })
        .await?;
        let articles_viewer_role = create!(Role {
            handle: "articles_viewer_w10",
            title: "Articles Viewer",
            permissions: json!(["ai.view", "entries.view:articles"]),
        })
        .await?;
        let pages_viewer_role = create!(Role {
            handle: "pages_viewer_w10",
            title: "Pages Viewer",
            permissions: json!(["ai.view", "entries.view:pages"]),
        })
        .await?;

        let articles_editor = create!(User {
            name: "Articles Editor",
            email: "articles-editor-w10@fieldnotes.dev",
            password: "Wave10Password2026!",
        })
        .await?;
        let articles_viewer = create!(User {
            name: "Articles Viewer",
            email: "articles-viewer-w10@fieldnotes.dev",
            password: "Wave10Password2026!",
        })
        .await?;
        let pages_viewer = create!(User {
            name: "Pages Viewer",
            email: "pages-viewer-w10@fieldnotes.dev",
            password: "Wave10Password2026!",
        })
        .await?;
        assign_role(&articles_editor, &articles_editor_role).await?;
        assign_role(&articles_viewer, &articles_viewer_role).await?;
        assign_role(&pages_viewer, &pages_viewer_role).await?;

        // 1. RBAC fail-closed on bulk SEO & bulk translate endpoints.
        app.post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&articles_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();
        app.post("/cp/api/ai/entries/articles/translate/bulk")
            .acting_as(&articles_viewer)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await
            .assert_forbidden();

        // Cross-collection entryId is rejected with 422.
        app.post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [PAGE_ID] }))
            .await
            .assert_unprocessable();

        // 2. Dispatch bulk SEO workflow -> 202 Accepted, deduplicated on second call, visible in
        //    `/cp/ai-inbox` `workflows`, and fail-closed on cancel RBAC.
        let seo_dispatch = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({ "site": "en", "onlyMissing": true }))
            .await;
        assert_eq!(seo_dispatch.status(), 202);
        assert_no_store_headers(&seo_dispatch);
        let seo_dispatch_json: Value = seo_dispatch.json();
        assert_eq!(seo_dispatch_json["ok"], true);
        assert_eq!(seo_dispatch_json["alreadyRunning"], false);
        assert_eq!(seo_dispatch_json["totalCount"], 1);
        assert_eq!(seo_dispatch_json["collection"], "articles");
        assert_eq!(seo_dispatch_json["status"], "queued");
        assert_eq!(seo_dispatch_json["inboxUrl"], "/cp/ai-inbox?tab=seo");
        let seo_run_id = seo_dispatch_json["workflowRunId"]
            .as_str()
            .expect("seo workflowRunId")
            .to_owned();

        let seo_dup = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({ "site": "en", "onlyMissing": true }))
            .await;
        seo_dup.assert_ok();
        assert_eq!(seo_dup.json()["alreadyRunning"], true);
        assert_eq!(seo_dup.json()["workflowRunId"], seo_run_id);

        let articles_viewer_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&articles_viewer)
            .header("accept", "application/json")
            .await
            .json();
        let seo_wf = articles_viewer_inbox["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["runId"] == seo_run_id)
            .expect("articles viewer sees bulk SEO workflow");
        assert_eq!(seo_wf["workflow"], AI_BULK_SEO_WORKFLOW_NAME);
        assert_eq!(seo_wf["kind"], "bulk_seo");
        assert_eq!(seo_wf["title"], "Bulk SEO metadata · Articles");
        assert_eq!(seo_wf["totalItems"], 1);
        assert_eq!(seo_wf["canCancel"], false);

        // Pages viewer cannot enumerate or cancel an `articles` bulk SEO workflow (404).
        app.post(format!("/cp/ai/workflows/{seo_run_id}/cancel"))
            .acting_as(&pages_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        // Articles viewer lacks `entries.edit:articles` -> 403.
        app.post(format!("/cp/ai/workflows/{seo_run_id}/cancel"))
            .acting_as(&articles_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_forbidden();
        // Articles editor (owner) cancels cleanly -> 200.
        let cancel_seo = app
            .post(format!("/cp/ai/workflows/{seo_run_id}/cancel"))
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        cancel_seo.assert_ok();
        assert_eq!(cancel_seo.json()["cancelled"], true);
        assert_eq!(
            WorkflowController::status(seo_run_id.parse().unwrap()).await?,
            Some(WorkflowRunStatus::Cancelled)
        );

        // 3. Execute `AiBulkSeoMetaWorkflow` -> stages proposal with `expectedEtag`, leaves live
        //    `Published` entry 100% live and unmodified on disk, isolates missing entry failure!
        let _seo_fake = ai::fake()
            .reply::<SeoAssistantAgent>(GeneratedSeoMeta {
                seo_title: "Flat-File Rust CMS Architecture Guide".to_owned(),
                seo_description: "Discover how atomic Markdown and YAML flat-file stores deliver deterministic Git workflows in Rust.".to_owned(),
                excerpt: "Atomic flat-file storage paired with SQL operational queues.".to_owned(),
                suggested_keywords: vec!["rust".to_owned(), "flat-file cms".to_owned()],
            })
            .reply::<SeoAssistantAgent>(GeneratedSeoMeta {
                seo_title: "Updated Flat-File Rust CMS Guide".to_owned(),
                seo_description: "Updated meta description matching the latest saved entry ETag cleanly without drift.".to_owned(),
                excerpt: "Updated excerpt.".to_owned(),
                suggested_keywords: vec!["stoke".to_owned()],
            })
            .reply::<SeoAssistantAgent>(GeneratedSeoMeta {
                seo_title: "CLI Dry-Run SEO Title for Article".to_owned(),
                seo_description: "Headless CLI dry-run generated meta description with sufficient length to pass schema validation.".to_owned(),
                excerpt: "CLI dry-run excerpt.".to_owned(),
                suggested_keywords: vec!["cli".to_owned()],
            })
            .prevent_stray_prompts();

        let original_article = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .expect("article exists");
        assert_eq!(original_article.status, EntryStatus::Published);

        let seo_run = app
            .workflow(AiBulkSeoMetaWorkflow {
                collection: "articles".to_owned(),
                site: Some("en".to_owned()),
                entry_ids: vec![ARTICLE_ID.to_owned(), "01JW3MISSING00000000000001".to_owned()],
                requested_by_user_id: admin.id,
                requested_by_name: admin.name.clone(),
            })
            .await;
        seo_run
            .assert_completed()
            .assert_step_ran("check_ai_ready")
            .assert_step_ran("seo_item_0")
            .assert_step_ran("seo_item_1")
            .assert_step_ran("record_audit_summary");

        let seo_outcome: AiBulkSeoMetaOutcome =
            seo_run.info().unwrap().output()?.expect("bulk seo outcome");
        assert_eq!(seo_outcome.status, "partial");
        assert_eq!(seo_outcome.total_items, 2);
        assert_eq!(seo_outcome.processed_items, 2);
        assert_eq!(seo_outcome.succeeded_items, 1);
        assert_eq!(seo_outcome.failed_items, 1);
        assert_eq!(seo_outcome.proposal_ids.len(), 1);
        let stale_proposal_id = seo_outcome.proposal_ids[0];

        // Live `Published` entry must remain untouched and live while proposal waits!
        let still_live = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .unwrap();
        assert_eq!(still_live.status, EntryStatus::Published);
        assert_eq!(still_live.content_hash, original_article.content_hash);
        assert!(!still_live.data.contains_key("seo_title"));

        // 4. Modify the entry on disk so `content_hash` drifts -> approving stale proposal MUST
        //    return 409 Conflict (`etag_mismatch`) without claiming the proposal!
        let mut drifted_data = still_live.data.clone();
        drifted_data.insert(
            "summary".to_owned(),
            FieldValue::String(
                "Updated summary edited concurrently by a human after SEO staging.".to_owned(),
            ),
        );
        let drifted = state
            .content_store
            .upsert_entry(UpsertEntryInput {
                id: Some(still_live.id.clone()),
                collection: still_live.collection.clone(),
                blueprint: Some(still_live.blueprint.clone()),
                site: Some(still_live.site.clone()),
                origin_id: still_live.origin_id.clone(),
                slug: still_live.slug.clone(),
                status: EntryStatus::Published,
                published_at: still_live.published_at,
                updated_at: None,
                updated_by: Some("Human Editor".to_owned()),
                data: drifted_data,
                body_markdown: still_live.body_markdown.clone(),
                expected_etag: Some(still_live.content_hash.clone()),
                coercion_options: CoercionOptions::default(),
            })
            .await
            .expect("drift entry on disk");
        assert_ne!(drifted.content_hash, original_article.content_hash);

        let stale_approve = app
            .post(format!("/cp/ai/proposals/{stale_proposal_id}/approve"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        stale_approve.assert_status(409);
        assert_eq!(stale_approve.json()["error"], "etag_mismatch");
        assert_eq!(
            AiProposal::find_or_fail(stale_proposal_id).await?.status,
            "pending",
            "stale ETag rejection must leave proposal unclaimed"
        );

        // 5. Run `stoke ai:seo-fill --collection articles --dry-run --json` CLI BEFORE approving
        //    (entry is still missing SEO fields) and verify dry-run JSON report & untouched disk!
        let cli_out = app
            .command("ai:seo-fill --collection articles --dry-run --json")
            .await;
        cli_out.assert_successful();
        let cli_report: AiSeoFillCliReport =
            serde_json::from_str(cli_out.output().trim()).expect("valid ai:seo-fill JSON report");
        assert!(cli_report.ok);
        assert!(cli_report.dry_run);
        assert_eq!(cli_report.mode, "dry_run");
        assert_eq!(cli_report.targeted, 1);
        assert_eq!(cli_report.processed, 1);
        assert_eq!(cli_report.applied, 0);
        assert_eq!(cli_report.staged, 0);
        assert_eq!(cli_report.items[0].entry_id, ARTICLE_ID);
        assert!(cli_report.items[0].seo_title.is_some());

        // `stoke ai:seo-fill --apply` refuses to mutate live Published entries under `draft_only_policy: true`
        // BEFORE invoking the LLM.
        let cli_apply_refused = app
            .command("ai:seo-fill --collection articles --apply --json")
            .await;
        cli_apply_refused.assert_exit_code(1);
        let cli_apply_report: AiSeoFillCliReport =
            serde_json::from_str(cli_apply_refused.output().trim())
                .expect("valid ai:seo-fill apply refusal JSON report");
        assert!(!cli_apply_report.ok);
        assert_eq!(cli_apply_report.applied, 0);
        assert_eq!(cli_apply_report.failed, 1);
        assert!(
            cli_apply_report.items[0]
                .error
                .as_deref()
                .is_some_and(|e| e.contains("draft_only_policy"))
        );

        // 6. Stage fresh SEO proposal matching current ETag -> approve updates frontmatter AND
        //    preserves `Published` status!
        let fresh_seo_run = app
            .workflow(AiBulkSeoMetaWorkflow {
                collection: "articles".to_owned(),
                site: Some("en".to_owned()),
                entry_ids: vec![ARTICLE_ID.to_owned()],
                requested_by_user_id: admin.id,
                requested_by_name: admin.name.clone(),
            })
            .await;
        fresh_seo_run.assert_completed();
        let fresh_outcome: AiBulkSeoMetaOutcome =
            fresh_seo_run.info().unwrap().output()?.unwrap();
        let fresh_proposal_id = fresh_outcome.proposal_ids[0];

        let approve_ok = app
            .post(format!("/cp/ai/proposals/{fresh_proposal_id}/approve"))
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        approve_ok.assert_ok();

        let after_approve = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .unwrap();
        assert_eq!(after_approve.status, EntryStatus::Published);
        assert!(
            matches!(
                after_approve.data.get("seo_title"),
                Some(FieldValue::String(s)) if !s.trim().is_empty()
            ),
            "approved SEO proposal must persist seo_title in frontmatter"
        );
        assert!(
            matches!(
                after_approve.data.get("seo_description"),
                Some(FieldValue::String(s)) if !s.trim().is_empty()
            ),
            "approved SEO proposal must persist seo_description in frontmatter"
        );

        // 7. `POST /cp/api/ai/entries/articles/translate/bulk` queues missing `fr` locale with
        //    202 Accepted and deduplicates on immediate repeat!
        let tr_first = app
            .post("/cp/api/ai/entries/articles/translate/bulk")
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await;
        assert_eq!(tr_first.status(), 202);
        assert_no_store_headers(&tr_first);
        let tr_first_json: Value = tr_first.json();
        assert_eq!(tr_first_json["ok"], true);
        assert_eq!(tr_first_json["queuedCount"], 1);
        assert_eq!(tr_first_json["alreadyRunningCount"], 0);
        assert_eq!(tr_first_json["failedCount"], 0);
        assert_eq!(tr_first_json["inboxUrl"], "/cp/ai-inbox?tab=drafts");
        assert_eq!(tr_first_json["runs"][0]["entryId"], ARTICLE_ID);
        assert_eq!(tr_first_json["runs"][0]["targetSite"], "fr");
        assert_eq!(tr_first_json["runs"][0]["alreadyRunning"], false);
        let tr_run_id = tr_first_json["runs"][0]["workflowRunId"]
            .as_str()
            .unwrap()
            .to_owned();

        let tr_dup = app
            .post("/cp/api/ai/entries/articles/translate/bulk")
            .acting_as(&articles_editor)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await;
        tr_dup.assert_ok();
        let tr_dup_json: Value = tr_dup.json();
        assert_eq!(tr_dup_json["queuedCount"], 0);
        assert_eq!(tr_dup_json["alreadyRunningCount"], 1);
        assert_eq!(tr_dup_json["runs"][0]["workflowRunId"], tr_run_id);
        assert_eq!(tr_dup_json["runs"][0]["alreadyRunning"], true);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_review_revoked_owner_rbac_non_enumeration_bulk_rpm_and_unique_key_hardening()
-> laravel::Result<()> {
    use app::workflows::ScheduledPublishWorkflow;

    let dir = build_wave3_workspace();
    let article_bp_path = dir.path().join("blueprints/collections/articles/article.yaml");
    let mut article_bp = fs::read_to_string(&article_bp_path).unwrap();
    article_bp.push_str(
        r#"      - handle: seo_title
        display: SEO Title
        type: text
        localizable: true
      - handle: seo_description
        display: SEO Description
        type: textarea
        localizable: true
"#,
    );
    fs::write(&article_bp_path, article_bp).unwrap();

    fs::write(
        dir.path().join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Journal
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
ai:
  enabled: true
  provider: openai
  daily_token_budget: 50000
  rate_limit_rpm: 500
  media:
    alt_text_enabled: true
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://fieldnotes.dev
    default: false
    fallback_site: en
media:
  max_width: 2048
  max_height: 2048
  max_upload_bytes: 5242880
"##,
    )
    .unwrap();

    let app = wave3_app(
        dir.path(),
        &[
            ("OPENAI_API_KEY", "sk-test-openai-wave2-review"),
            ("QUEUE_CONNECTION", "database"),
            ("WORKFLOW_STORE", "database"),
        ],
    );

    app.scope(async || {
        let broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;

        let editor_role = create!(Role {
            handle: "full_editor_rev",
            title: "Full Editor",
            permissions: json!([
                "ai.view",
                "assets.view",
                "assets.edit",
                "entries.view:articles",
                "entries.edit:articles"
            ]),
        })
        .await?;
        let viewer_role = create!(Role {
            handle: "viewer_only_rev",
            title: "Viewer Only",
            permissions: json!(["ai.view", "assets.view", "entries.view:articles"]),
        })
        .await?;
        let ai_only_role = create!(Role {
            handle: "ai_view_only_rev",
            title: "AI View Only",
            permissions: json!(["ai.view"]),
        })
        .await?;
        let ai_admin_role = create!(Role {
            handle: "ai_manage_only_rev",
            title: "AI Admin Only",
            permissions: json!(["ai.manage"]),
        })
        .await?;
        let assets_view_no_inbox_role = create!(Role {
            handle: "assets_view_no_inbox_rev",
            title: "Assets View No Inbox",
            permissions: json!(["assets.view", "entries.view:articles"]),
        })
        .await?;

        let owner = create!(User {
            name: "Revocable Owner",
            email: "rev-owner@fieldnotes.dev",
            password: "Wave2ReviewPassword!",
        })
        .await?;
        let ai_admin = create!(User {
            name: "AI Admin Only",
            email: "ai-admin-only@fieldnotes.dev",
            password: "Wave2ReviewPassword!",
        })
        .await?;
        let no_inbox_viewer = create!(User {
            name: "No Inbox Viewer",
            email: "no-inbox-viewer@fieldnotes.dev",
            password: "Wave2ReviewPassword!",
        })
        .await?;
        let rpm_user = create!(User {
            name: "RPM Tester",
            email: "rpm-tester@fieldnotes.dev",
            password: "Wave2ReviewPassword!",
        })
        .await?;

        assign_role(&owner, &editor_role).await?;
        assign_role(&ai_admin, &ai_admin_role).await?;
        assign_role(&no_inbox_viewer, &assets_view_no_inbox_role).await?;
        assign_role(&rpm_user, &editor_role).await?;

        // 1. Hardened `.unique(...)` keys & spoofed folder label defense:
        //    `scope: "selected"` ignores untrusted `payload.folder` and deduplicates across spoofed labels.
        let sel_alt_1 = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({
                "scope": "selected",
                "folder": "spoofed-a",
                "paths": ["heroes/forest-trail.png"]
            }))
            .await;
        assert_eq!(sel_alt_1.status(), 202);
        let sel_alt_1_json: Value = sel_alt_1.json();
        assert_eq!(sel_alt_1_json["folder"], "heroes");
        let active_alt_run_id = sel_alt_1_json["workflowRunId"].as_str().unwrap().to_owned();

        let sel_alt_2 = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({
                "scope": "selected",
                "folder": "spoofed-b",
                "paths": ["heroes/forest-trail.png"]
            }))
            .await;
        sel_alt_2.assert_ok();
        assert_eq!(sel_alt_2.json()["alreadyRunning"], true);
        assert_eq!(sel_alt_2.json()["workflowRunId"], active_alt_run_id);

        // `entry_seo_bulk` ignores optional `site` in `.unique(...)` key.
        let seo_1 = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await;
        assert_eq!(seo_1.status(), 202);
        let active_seo_run_id = seo_1.json()["workflowRunId"].as_str().unwrap().to_owned();

        let seo_2 = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID], "site": "en" }))
            .await;
        seo_2.assert_ok();
        assert_eq!(seo_2.json()["alreadyRunning"], true);
        assert_eq!(seo_2.json()["workflowRunId"], active_seo_run_id);

        // Also queue an active translate run owned by `owner`.
        let tr_active = app
            .post("/cp/api/ai/entries/articles/translate/bulk")
            .acting_as(&owner)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await;
        assert_eq!(tr_active.status(), 202);
        let active_tr_run_id = tr_active.json()["runs"][0]["workflowRunId"]
            .as_str()
            .unwrap()
            .to_owned();

        // Create failed runs owned by `owner` (while AI is temporarily disabled) so we can test `retry_run`.
        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.enabled = false;
                Ok(())
            })
            .await
            .unwrap();
        let failed_alt = app
            .workflow(AiBulkAltTextWorkflow {
                paths: vec!["heroes/forest-trail.png".to_owned()],
                folder: "heroes".to_owned(),
                language: None,
                requested_by_user_id: owner.id,
                requested_by_name: owner.name.clone(),
            })
            .await;
        failed_alt.assert_failed();
        let failed_alt_id = failed_alt.info().unwrap().id();

        let failed_seo = app
            .workflow(AiBulkSeoMetaWorkflow {
                collection: "articles".to_owned(),
                site: Some("en".to_owned()),
                entry_ids: vec![ARTICLE_ID.to_owned()],
                requested_by_user_id: owner.id,
                requested_by_name: owner.name.clone(),
            })
            .await;
        failed_seo.assert_failed();
        let failed_seo_id = failed_seo.info().unwrap().id();

        let failed_tr = app
            .workflow(AiTranslateEntryWorkflow {
                entry_id: ARTICLE_ID.to_owned(),
                collection: "articles".to_owned(),
                target_site: "fr".to_owned(),
                requested_by_user_id: Some(owner.id),
                requested_by_name: Some(owner.name.clone()),
                overwrite_existing: false,
            })
            .await;
        failed_tr.assert_failed();
        let failed_tr_run_id = failed_tr.info().unwrap().id();

        // Create a non-AI workflow run (`ScheduledPublishWorkflow`) for non-enumeration verification.
        let non_ai_run_id = ScheduledPublishWorkflow {
            entry_id: ARTICLE_ID.to_owned(),
            collection: "articles".to_owned(),
            site: "en".to_owned(),
            publish_at_rfc3339: "2030-01-01T00:00:00Z".to_owned(),
            schedule_nonce: "nonce-non-enum".to_owned(),
        }
        .start()
        .attribute("entry_id", ARTICLE_ID)
        .await?;

        // Re-enable AI live.
        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.enabled = true;
                Ok(())
            })
            .await
            .unwrap();

        // 2. Downgrade `owner` from editor -> viewer (retains view + ai.view, loses edit):
        //    must have `canCancel: false` in `/cp/ai-inbox` and receive 403 on cancel AND retry!
        let uid = owner.id;
        db::query!("DELETE FROM user_roles WHERE user_id = {uid}")
            .delete()
            .await?;
        assign_role(&owner, &viewer_role).await?;

        let viewer_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&owner)
            .header("accept", "application/json")
            .await
            .json();
        let workflows_arr = viewer_inbox["workflows"].as_array().unwrap();
        for run_id in [&active_alt_run_id, &active_seo_run_id, &active_tr_run_id] {
            let wf = workflows_arr
                .iter()
                .find(|w| w["runId"] == run_id.as_str())
                .unwrap_or_else(|| panic!("downgraded viewer should still view workflow {run_id}"));
            assert_eq!(
                wf["canCancel"], false,
                "revoked-edit owner must have canCancel=false on {run_id}"
            );
            app.post(format!("/cp/ai/workflows/{run_id}/cancel"))
                .acting_as(&owner)
                .header("accept", "application/json")
                .json(json!({}))
                .await
                .assert_forbidden();
        }
        for run_id in [failed_alt_id, failed_seo_id, failed_tr_run_id] {
            app.post(format!("/cp/workflows/{run_id}/retry"))
                .acting_as(&owner)
                .header("accept", "application/json")
                .json(json!({}))
                .await
                .assert_forbidden();
        }

        // 3. Strip ALL asset & collection permissions from `owner` (leaving only `ai.view`):
        //    `/cp/ai-inbox` must hide all three workflows; cancel returns 404; retry returns 403.
        db::query!("DELETE FROM user_roles WHERE user_id = {uid}")
            .delete()
            .await?;
        assign_role(&owner, &ai_only_role).await?;

        let stripped_inbox: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&owner)
            .header("accept", "application/json")
            .await
            .json();
        for run_id in [&active_alt_run_id, &active_seo_run_id, &active_tr_run_id] {
            assert!(
                !stripped_inbox["workflows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|w| w["runId"] == run_id.as_str()),
                "fully revoked owner must not see {run_id} in /cp/ai-inbox"
            );
            app.post(format!("/cp/ai/workflows/{run_id}/cancel"))
                .acting_as(&owner)
                .header("accept", "application/json")
                .json(json!({}))
                .await
                .assert_not_found();
        }
        for run_id in [failed_alt_id, failed_seo_id, failed_tr_run_id] {
            app.post(format!("/cp/workflows/{run_id}/retry"))
                .acting_as(&owner)
                .header("accept", "application/json")
                .json(json!({}))
                .await
                .assert_forbidden();
        }

        // 4. `retry_run` non-enumeration:
        //    (a) `ai.manage`-only admin hitting non-AI run receives 404 (matching missing run).
        app.post("/cp/workflows/00000000-0000-0000-0000-000000000000/retry")
            .acting_as(&ai_admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();
        app.post(format!("/cp/workflows/{non_ai_run_id}/retry"))
            .acting_as(&ai_admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await
            .assert_not_found();

        //    (b) Non-global caller lacking `AI_INBOX_VIEW_PERMISSIONS` receives uniform 403
        //        `workflows.manage` identical to missing run (no workflow kind or collection leak).
        let missing_403 = app
            .post("/cp/workflows/00000000-0000-0000-0000-000000000000/retry")
            .acting_as(&no_inbox_viewer)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        missing_403.assert_forbidden();
        let missing_body = missing_403.text();

        for run_id in [failed_alt_id, failed_seo_id, failed_tr_run_id] {
            let resp = app
                .post(format!("/cp/workflows/{run_id}/retry"))
                .acting_as(&no_inbox_viewer)
                .header("accept", "application/json")
                .json(json!({}))
                .await;
            resp.assert_forbidden();
            assert_eq!(
                resp.text(),
                missing_body,
                "caller without AI_INBOX_VIEW_PERMISSIONS must get uniform workflows.manage 403 on {run_id}"
            );
        }

        // 5. Shared `"ai.bulk"` RPM bucket scaled strictly by 50 (`rate_limit_rpm = 100` -> 2/min):
        //    validation failures (`422`) and empty-scope no-ops (`status: "empty"`) MUST NOT
        //    consume the user's bulk rate-limit slots before real dispatches.
        state
            .content_store
            .update_config(|cfg| {
                cfg.ai.rate_limit_rpm = 100;
                Ok(())
            })
            .await
            .unwrap();

        let invalid_seo = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&rpm_user)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [] }))
            .await;
        invalid_seo.assert_status(422);

        let empty_alt = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&rpm_user)
            .header("accept", "application/json")
            .json(json!({ "scope": "selected", "paths": ["../escape.png"] }))
            .await;
        empty_alt.assert_ok();
        assert_eq!(empty_alt.json()["status"], "empty");

        let b1 = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&rpm_user)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await;
        assert!(matches!(b1.status().as_u16(), 200 | 202));

        let b2 = app
            .post("/cp/api/ai/assets/alt-text/bulk")
            .acting_as(&rpm_user)
            .header("accept", "application/json")
            .json(json!({ "scope": "selected", "paths": ["heroes/forest-trail.png"] }))
            .await;
        assert!(matches!(b2.status().as_u16(), 200 | 202));

        let b3_translate = app
            .post("/cp/api/ai/entries/articles/translate/bulk")
            .acting_as(&rpm_user)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [ARTICLE_ID] }))
            .await;
        b3_translate.assert_status(429);
        assert!(
            b3_translate
                .json()["message"]
                .as_str()
                .unwrap_or_default()
                .contains("ai.bulk")
        );

        let b4_retry = app
            .post(format!("/cp/workflows/{failed_alt_id}/retry"))
            .acting_as(&rpm_user)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        b4_retry.assert_status(429);
        assert!(
            b4_retry
                .json()["message"]
                .as_str()
                .unwrap_or_default()
                .contains("ai.bulk")
        );

        // 6. Terminal AI workflow completion dispatches `McpActionLogged` (`ai.workflow.finished`)
        //    to `private-cp.ai.inbox`.
        let _alt_fake = ai::fake()
            .reply::<AssetAltTextAgent>(GeneratedAssetMeta {
                alt: "Sunlit evergreen trail".to_owned(),
                caption: None,
            })
            .prevent_stray_prompts();
        let completed_run = app
            .workflow(AiBulkAltTextWorkflow {
                paths: vec!["heroes/forest-trail.png".to_owned()],
                folder: "heroes".to_owned(),
                language: None,
                requested_by_user_id: rpm_user.id,
                requested_by_name: rpm_user.name.clone(),
            })
            .await;
        completed_run.assert_completed();

        broadcasts.assert_broadcasted_where::<app::events::McpActionLogged>(|sent| {
            sent.channels == vec!["private-cp.ai.inbox".to_owned()]
                && sent.payload["actor_type"] == "ai_sdk"
                && sent.payload["transport"] == "laravel_ai"
                && sent.payload["action"] == "ai.workflow.finished"
                && sent.payload["outcome"] == "completed"
        });

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_review_blueprint_seo_field_detection_empty_entry_ids_and_failed_inbox_status()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    // Configure `pages` collection with ONLY `sites: [en]` and NO SEO fields in `page.yaml`.
    fs::write(
        dir.path().join("content/collections/pages/collection.yaml"),
        "title: Pages\nroute: /{slug}\ntemplate: articles/show\ndefault_blueprint: collections/pages/page\nsites:\n  - en\n",
    )
    .unwrap();
    // Configure `articles` with ONLY `seo_title` (no `seo_description`) to test single-slot detection.
    let article_bp_path = dir.path().join("blueprints/collections/articles/article.yaml");
    let mut article_bp = fs::read_to_string(&article_bp_path).unwrap();
    article_bp.push_str(
        r#"      - handle: seo_title
        display: SEO Title
        type: text
        localizable: true
"#,
    );
    fs::write(&article_bp_path, article_bp).unwrap();

    let mut envs = enabled_ai_envs();
    envs.push(("QUEUE_CONNECTION", "database"));
    envs.push(("WORKFLOW_STORE", "database"));
    envs.push(("STOKE_AI_RATE_LIMIT_RPM", "500"));
    let app = wave3_app(dir.path(), &envs);

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let admin = create!(User {
            name: "SEO Guard Admin",
            email: "seo-guard-admin@fieldnotes.dev",
            password: "Wave2ReviewPassword!",
            is_super_admin: true,
        })
        .await?;

        // 1. Explicit empty `entryIds: []` returns 422 `invalid_input` (never scans collection).
        let empty_ids = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [] }))
            .await;
        empty_ids.assert_unprocessable();
        assert_eq!(empty_ids.json()["error"], "invalid_input");

        // 2. Site disabled for collection (`fr` on `pages`) returns 422 `invalid_site`.
        let disabled_site = app
            .post("/cp/api/ai/entries/pages/seo/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "site": "fr" }))
            .await;
        disabled_site.assert_unprocessable();
        assert_eq!(disabled_site.json()["error"], "invalid_site");

        // 3. Blueprint without SEO fields (`pages`):
        //    - Explicit `entryIds: [PAGE_ID]` returns 422 `no_seo_fields`.
        //    - Collection scan returns 200 `empty` without dispatching a workflow.
        let no_seo_explicit = app
            .post("/cp/api/ai/entries/pages/seo/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "entryIds": [PAGE_ID] }))
            .await;
        no_seo_explicit.assert_unprocessable();
        assert_eq!(no_seo_explicit.json()["error"], "no_seo_fields");

        let no_seo_scan = app
            .post("/cp/api/ai/entries/pages/seo/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({}))
            .await;
        no_seo_scan.assert_ok();
        assert_eq!(no_seo_scan.json()["status"], "empty");
        assert_eq!(no_seo_scan.json()["totalCount"], 0);

        // 4. Direct `AiBulkSeoMetaWorkflow` targeting `PAGE_ID` guards before calling the LLM
        //    (strict `prevent_stray_prompts()` with ZERO replies queued) and `/cp/ai-inbox`
        //    surfaces `status: "failed"` instead of `"completed"`.
        let _no_llm_fake = ai::fake().prevent_stray_prompts();
        let failed_seo_run = app
            .workflow(AiBulkSeoMetaWorkflow {
                collection: "pages".to_owned(),
                site: Some("en".to_owned()),
                entry_ids: vec![PAGE_ID.to_owned()],
                requested_by_user_id: admin.id,
                requested_by_name: admin.name.clone(),
            })
            .await;
        failed_seo_run.assert_completed();
        let run_info = failed_seo_run.info().unwrap();
        let outcome: AiBulkSeoMetaOutcome = run_info.output()?.unwrap();
        assert_eq!(outcome.status, "failed");
        assert_eq!(outcome.failed_items, 1);
        assert_eq!(outcome.succeeded_items, 0);

        let inbox_json: Value = app
            .get("/cp/ai-inbox")
            .acting_as(&admin)
            .header("accept", "application/json")
            .await
            .json();
        let surfaced = inbox_json["workflows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["runId"] == run_info.id().to_string())
            .expect("failed bulk SEO run present in inbox");
        assert_eq!(surfaced["status"], "failed");

        // 5. Blueprint declaring ONLY `seo_title`: once `seo_title` is populated, `onlyMissing`
        //    scan recognizes the entry as complete (`status: "empty"`), never failing on undeclared
        //    `seo_description`.
        let state = laravel::resolve::<AppState>().await?;
        let article = state
            .content_store
            .load()
            .entries_by_id
            .get(ARTICLE_ID)
            .cloned()
            .unwrap();
        let mut data = article.data.clone();
        data.insert(
            "seo_title".to_owned(),
            FieldValue::String("Already Written Human Title".to_owned()),
        );
        state
            .content_store
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(article.id.clone()),
                collection: article.collection.clone(),
                blueprint: Some(article.blueprint.clone()),
                site: Some(article.site.clone()),
                origin_id: article.origin_id.clone(),
                slug: article.slug.clone(),
                status: article.status,
                published_at: article.published_at,
                updated_at: None,
                updated_by: Some("Tester".to_owned()),
                data,
                body_markdown: article.body_markdown.clone(),
                expected_etag: Some(article.content_hash.clone()),
                coercion_options: stoke_core::schema::CoercionOptions::default(),
            })
            .await
            .unwrap();

        let single_slot_scan = app
            .post("/cp/api/ai/entries/articles/seo/bulk")
            .acting_as(&admin)
            .header("accept", "application/json")
            .json(json!({ "site": "en", "onlyMissing": true }))
            .await;
        single_slot_scan.assert_ok();
        assert_eq!(single_slot_scan.json()["status"], "empty");

        Ok(())
    })
    .await
}

#[laravel::test]
async fn wave2_review_cli_seo_fill_draft_origin_live_child_partial_missing_and_unmigrated_db()
-> laravel::Result<()> {
    let dir = build_wave3_workspace();
    let article_bp_path = dir.path().join("blueprints/collections/articles/article.yaml");
    let mut article_bp = fs::read_to_string(&article_bp_path).unwrap();
    article_bp.push_str(
        r#"      - handle: seo_title
        display: SEO Title
        type: text
        localizable: true
      - handle: seo_description
        display: SEO Description
        type: textarea
        localizable: true
"#,
    );
    fs::write(&article_bp_path, article_bp).unwrap();

    // Draft origin entry with a Published localized `fr` child (`origin_id` inheritance chain).
    const DRAFT_ORIGIN_ID: &str = "01JW2DRAFTORIGIN0000000001";
    const LIVE_FR_CHILD_ID: &str = "01JW2LIVEFRCHILD0000000002";
    const DRAFT_PARTIAL_ID: &str = "01JW2DRAFTPARTIAL000000003";

    fs::write(
        dir.path()
            .join("content/collections/articles/en/draft-origin.md"),
        format!(
            r#"---
id: {DRAFT_ORIGIN_ID}
blueprint: collections/articles/article
slug: draft-origin
status: draft
title: Draft Origin With Live Translation
summary: An origin entry currently in draft whose French localization is live.
author_handle: ada
---
Draft origin body.
"#
        ),
    )
    .unwrap();
    fs::write(
        dir.path()
            .join("content/collections/articles/fr/live-child.md"),
        format!(
            r#"---
id: {LIVE_FR_CHILD_ID}
blueprint: collections/articles/article
origin_id: {DRAFT_ORIGIN_ID}
slug: live-child
status: published
title: Traduction Francaise Publiee
summary: Traduction publiee qui herite des champs de l'entree d'origine.
author_handle: ada
---
Contenu publie en francais.
"#
        ),
    )
    .unwrap();
    fs::write(
        dir.path()
            .join("content/collections/articles/en/draft-partial.md"),
        format!(
            r#"---
id: {DRAFT_PARTIAL_ID}
blueprint: collections/articles/article
slug: draft-partial
status: draft
title: Draft Entry With Human SEO Title
summary: Draft entry that already has a human-authored SEO title and only needs a description.
author_handle: ada
seo_title: Human-Authored SEO Title Keep Me
---
Draft partial body.
"#
        ),
    )
    .unwrap();

    // Separate external workspace with NO operational DB for unmigrated `--stage-review` check.
    let unmigrated_external = build_wave3_workspace();
    let ext_bp_path = unmigrated_external
        .path()
        .join("blueprints/collections/articles/article.yaml");
    let mut ext_bp = fs::read_to_string(&ext_bp_path).unwrap();
    ext_bp.push_str(
        r#"      - handle: seo_title
        display: SEO Title
        type: text
      - handle: seo_description
        display: SEO Description
        type: textarea
"#,
    );
    fs::write(&ext_bp_path, ext_bp).unwrap();

    let app = wave3_app(dir.path(), &enabled_ai_envs());

    app.scope(async || {
        let _broadcasts = broadcast::fake();
        let state = laravel::resolve::<AppState>().await?;

        // 1. Draft origin with a live Published translation MUST be refused by `--apply` under
        //    `draft_only_policy: true` BEFORE calling the LLM!
        {
            let _strict_no_llm = ai::fake().prevent_stray_prompts();
            let cmd_str = format!(
                "ai:seo-fill --collection articles --entry {DRAFT_ORIGIN_ID} --apply --json"
            );
            let refused = app.command(&cmd_str).await;
            refused.assert_exit_code(1);
            let report: AiSeoFillCliReport =
                serde_json::from_str(refused.output().trim()).expect("refused JSON");
            assert!(!report.ok);
            assert_eq!(report.applied, 0);
            assert_eq!(report.failed, 1);
            assert!(
                report.items[0]
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("draft_only_policy"))
            );
            let origin_after = state
                .content_store
                .load()
                .entries_by_id
                .get(DRAFT_ORIGIN_ID)
                .cloned()
                .unwrap();
            assert!(!origin_after.data.contains_key("seo_title"));
        }

        // 2. Collection whose Blueprint declares NO SEO fields (`pages`) skips cleanly without LLM calls.
        {
            let _strict_no_llm = ai::fake().prevent_stray_prompts();
            let pages_out = app
                .command("ai:seo-fill --collection pages --dry-run --json")
                .await;
            pages_out.assert_successful();
            let report: AiSeoFillCliReport =
                serde_json::from_str(pages_out.output().trim()).expect("pages JSON");
            assert!(report.ok);
            assert_eq!(report.targeted, 0);
            assert_eq!(report.processed, 0);
        }

        // 3. `--missing --apply` on a Draft entry with human-authored `seo_title` populates ONLY
        //    the missing `seo_description` and preserves the human-authored `seo_title` verbatim!
        {
            let _seo_fake = ai::fake()
                .reply::<SeoAssistantAgent>(GeneratedSeoMeta {
                    seo_title: "AI Overwrite Title Should Not Be Written".to_owned(),
                    seo_description: "Generated SEO description filling only the missing slot cleanly without touching the title.".to_owned(),
                    excerpt: "Draft excerpt.".to_owned(),
                    suggested_keywords: vec!["seo".to_owned()],
                })
                .prevent_stray_prompts();

            let cmd_str = format!(
                "ai:seo-fill --collection articles --entry {DRAFT_PARTIAL_ID} --missing --apply --json"
            );
            let partial_out = app.command(&cmd_str).await;
            partial_out.assert_successful();
            let report: AiSeoFillCliReport =
                serde_json::from_str(partial_out.output().trim()).expect("partial JSON");
            assert!(report.ok);
            assert_eq!(report.applied, 1);

            let updated = state
                .content_store
                .load()
                .entries_by_id
                .get(DRAFT_PARTIAL_ID)
                .cloned()
                .unwrap();
            assert_eq!(
                updated.data.get("seo_title"),
                Some(&FieldValue::String(
                    "Human-Authored SEO Title Keep Me".to_owned()
                )),
                "--missing --apply must never overwrite an existing human-authored seo_title"
            );
            assert_eq!(
                updated.data.get("seo_description"),
                Some(&FieldValue::String(
                    "Generated SEO description filling only the missing slot cleanly without touching the title.".to_owned()
                ))
            );
        }

        // 4. `--stage-review` against an unmigrated external `--path` fails fast (exit 1) BEFORE
        //    calling the LLM, AND same-workspace unmigrated DB (missing `ai_proposals`) also fails
        //    fast (exit 1) BEFORE calling the LLM!
        {
            let _strict_no_llm = ai::fake().prevent_stray_prompts();
            let ext_cmd = format!(
                "ai:seo-fill --collection articles --stage-review --path {} --json",
                unmigrated_external.path().display()
            );
            let ext_out = app.command(&ext_cmd).await;
            ext_out.assert_exit_code(1);
            let ext_report: AiSeoFillCliReport =
                serde_json::from_str(ext_out.output().trim()).expect("ext error JSON");
            assert!(!ext_report.ok);
            assert!(ext_report.error.is_some());

            // Drop `ai_proposals` in same-workspace DB and verify fail-fast before LLM call.
            db::query!("DROP TABLE ai_proposals").statement().await?;
            let same_ws_out = app
                .command("ai:seo-fill --collection articles --stage-review --json")
                .await;
            same_ws_out.assert_exit_code(1);
            let same_report: AiSeoFillCliReport =
                serde_json::from_str(same_ws_out.output().trim()).expect("same-ws error JSON");
            assert!(!same_report.ok);
            assert!(
                same_report
                    .error
                    .as_deref()
                    .is_some_and(|e| e.contains("ai_proposals"))
            );
        }

        Ok(())
    })
    .await
}
