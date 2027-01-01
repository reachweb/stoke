//! Integration tests for Phase 11 Wave 2 (`T11.3`):
//! - Zero-JS `POST /forms/{handle}` PRG redirects, signed 60s `stoke_form_flash` cookie,
//!   errors + preserved old input, and `StaticHtmlCacheMiddleware` bypass ONLY on flash cookie
//! - JSON API `POST /api/v1/forms/{handle}`
//! - `Precognition: true` + `Precognition-Validate-Only` (`204`/`422`) with zero side effects
//! - 5-layer Anti-Spam: honeypot silent fake-success, signed min fill-time, IPv6 `/64` rate limit,
//!   keyword/email/IP blocklist, mocked Cloudflare Turnstile, and pure-Rust Altcha PoW + replay block
//! - Multipart private file upload & magic-byte rejection
//! - Entry-scoped forms (`GET /forms/{handle}/token?entry_id=...`, draft rejection, per-entry cap isolation)
//! - `store: false` pass-through mode, closed schedule (`410`), and cross-site `Origin` `403`

use std::fs;
use std::path::Path;
use std::sync::Arc;

use app::models::{FormSubmission, FormSubmissionFile};
use app::services::form_spam::{
    AltchaChallenge, AltchaSolution, FORM_FLASH_COOKIE_NAME, FormSpamConfig,
    compute_altcha_challenge_hash, sign_form_token,
};
use app::state::AppState;
use base64::Engine as _;
use chrono::{Duration, Utc};
use indexmap::IndexMap;
use laravel::Application;
use laravel::http::StatusCode;
use laravel::mail;
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_core::models::{
    CaptchaConfig, CaptchaProvider, CollectionConfig, EmailBodyMode, FormCapMode, FormEmailRule,
    FormStarterPreset,
};
use stoke_core::schema::{EntryStatus, FieldDefinition, FieldType, FieldValue};
use stoke_core::store::UpsertEntryInput;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

const TEST_APP_KEY: &str = "base64:dGVzdC1zdG9rZS1wdWJsaWMtZm9ybXMta2V5LTMyYnl0";

fn write_file(root: &Path, rel: &str, contents: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&abs, contents).expect("write fixture file");
}

fn build_app(root: &Path, spam_cfg: Option<FormSpamConfig>) -> Application {
    let mut builder = app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", TEST_APP_KEY),
            ("APP_URL", "http://localhost"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("MAIL_MAILER", "log"),
        ]);
    if let Some(cfg) = spam_cfg {
        builder = builder.with_services(move |services| {
            services.instance(cfg);
        });
    }
    builder.create()
}

fn setup_contact_site(root: &Path) {
    write_file(
        root,
        "config/stoke.yaml",
        r#"
brand:
  name: Fieldnotes Journal
cache:
  enabled: true
  ttl_seconds: 300
sites:
  - handle: default
    name: English
    locale: en
    url: http://localhost
    url_prefix: /
    default: true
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
        "content/collections/pages/contact.md",
        r#"---
id: page_contact
slug: contact
status: published
blueprint: page
title: Contact Us
---
"#,
    );
    write_file(
        root,
        "templates/pages/show.html",
        r#"<!doctype html><html><body><h1>{{ title }}</h1>{{ form("contact") }}</body></html>"#,
    );
}

fn extract_set_cookie_pair(resp: &TestResponse, cookie_name: &str) -> Option<String> {
    for val in resp.headers().get_all("set-cookie") {
        if let Ok(s) = val.to_str()
            && let Some(first) = s.split(';').next()
            && first.trim().starts_with(&format!("{cookie_name}="))
        {
            return Some(first.trim().to_owned());
        }
    }
    None
}

fn valid_1x1_png() -> Vec<u8> {
    let mut img = image::RgbaImage::new(1, 1);
    img.put_pixel(0, 0, image::Rgba([255, 90, 77, 255]));
    let mut buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
}

#[tokio::test]
async fn zero_js_prg_flash_cookie_preserves_old_input_and_bypasses_static_html_cache() {
    let dir = TempDir::new().expect("temp dir");
    setup_contact_site(dir.path());
    let app = build_app(dir.path(), None);
    app.command("migrate --force").await.assert_successful();

    // Seed contact form with min_fill_seconds = 0 for immediate test posts.
    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;
        let (mut form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        form.spam.min_fill_seconds = 0;
        let _ = state.content_store.create_form(form, bp).await.unwrap();
        Ok(())
    })
    .await
    .unwrap();

    // 1. Pages embedding a live `{{ form(...) }}` carry per-request single-use `_stoke_form_sig`
    //    nonces, so they MUST emit `Cache-Control: private, no-store` and bypass `StaticHtmlCache`
    //    on every GET (preventing single-use nonce replay DoS and `min_fill_seconds` bypasses).
    let first = app.get("/contact").await;
    first.assert_status(StatusCode::OK);
    assert_eq!(first.header("x-cache"), Some("BYPASS"));
    assert!(
        first
            .header("cache-control")
            .unwrap_or("")
            .contains("no-store"),
        "embedded live form page must emit Cache-Control: private, no-store"
    );
    let second = app.get("/contact").await;
    second.assert_status(StatusCode::OK);
    assert_eq!(second.header("x-cache"), Some("BYPASS"));
    assert_ne!(
        first.text(),
        second.text(),
        "consecutive GETs to an embedded form page must issue distinct single-use form tokens"
    );

    // 2. Mint signed token from /forms/contact/token.
    let tok_resp = app.get("/forms/contact/token").await;
    tok_resp.assert_status(StatusCode::OK);
    assert!(
        tok_resp
            .header("cache-control")
            .unwrap_or("")
            .contains("no-store")
    );
    let tok_json: Value = tok_resp.json();
    let sig = tok_json["token"].as_str().expect("token").to_owned();

    // 3. Submit invalid email via Zero-JS URL-encoded POST -> 303 PRG + signed flash cookie.
    let bad_post = app
        .post("/forms/contact")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("referer", "http://localhost/contact")
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("_stoke_form_sig", &sig)
                .append_pair("_stoke_redirect", "/contact")
                .append_pair("name", "Clara Osei")
                .append_pair("email", "not-an-email")
                .append_pair("message", "Hello there")
                .finish(),
        )
        .await;
    bad_post.assert_status(StatusCode::SEE_OTHER);
    assert_eq!(bad_post.header("location"), Some("/contact"));
    let flash_cookie =
        extract_set_cookie_pair(&bad_post, FORM_FLASH_COOKIE_NAME).expect("flash cookie set");

    // 4. Following redirect WITH flash cookie MUST bypass StaticHtmlCache, display inline error +
    //    old value, and clear the cookie (`Max-Age=0`).
    let err_page = app
        .get("/contact")
        .header("cookie", &flash_cookie)
        .await;
    err_page.assert_status(StatusCode::OK);
    assert_eq!(err_page.header("x-cache"), Some("BYPASS"));
    let html = err_page.text();
    assert!(html.contains("Clara Osei"), "old name should be preserved");
    assert!(
        html.contains(r#"aria-invalid="true""#),
        "invalid field must have aria-invalid=true"
    );
    assert!(
        err_page
            .headers()
            .get_all("set-cookie")
            .iter()
            .any(|v| v.to_str().unwrap_or("").contains("Max-Age=0")),
        "flash cookie must clear after one-shot render"
    );

    // 5. Meanwhile, another anonymous visitor WITHOUT the cookie gets a clean non-cached render
    //    with fresh token and ZERO trace of Clara Osei's flash errors or old input!
    let anon_hit = app.get("/contact").await;
    anon_hit.assert_status(StatusCode::OK);
    assert_eq!(anon_hit.header("x-cache"), Some("BYPASS"));
    assert!(!anon_hit.text().contains("Clara Osei"));

    // 6. Valid Zero-JS submission persists row and redirects with success flash.
    let ok_post = app
        .post("/forms/contact")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("_stoke_form_sig", &sig)
                .append_pair("_stoke_redirect", "/contact")
                .append_pair("name", "Clara Osei")
                .append_pair("email", "clara@studiokind.co")
                .append_pair("topic", "General inquiry")
                .append_pair("message", "Let us collaborate.")
                .append_pair("consent", "true")
                .finish(),
        )
        .await;
    ok_post.assert_status(StatusCode::SEE_OTHER);

    app.scope(async move || -> laravel::Result<()> {
        let count = FormSubmission::query()
            .filter(FormSubmission::form_handle.eq("contact"))
            .count()
            .await?;
        assert_eq!(count, 1);
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn precognition_json_api_origin_csrf_and_passthrough_mode_work_end_to_end() {
    let dir = TempDir::new().expect("temp dir");
    let app = build_app(dir.path(), None);
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;
        let (mut form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        form.spam.min_fill_seconds = 0;
        let _ = state.content_store.create_form(form, bp).await.unwrap();

        let (mut pt, pt_bp) =
            FormStarterPreset::Contact.scaffold("passthrough", "Passthrough", false);
        pt.spam.min_fill_seconds = 0;
        pt.connect.emails.push(FormEmailRule {
            id: "admin".to_owned(),
            name: "Admin Alert".to_owned(),
            enabled: true,
            to: vec!["ops@example.com".to_owned()],
            cc: vec![],
            bcc: vec![],
            reply_to: Some("{email}".to_owned()),
            subject: "Passthrough from {name}".to_owned(),
            body_mode: EmailBodyMode::Summary,
            markdown_body: None,
            template: None,
            attach_files: false,
            max_attachment_mb: 10,
            mailer: None,
            send_when: None,
        });
        let _ = state.content_store.create_form(pt, pt_bp).await.unwrap();
        Ok(())
    })
    .await
    .unwrap();

    // 1. Cross-site Origin must be rejected 403 Forbidden.
    let evil = app
        .post("/api/v1/forms/contact")
        .header("origin", "https://evil.example")
        .header("sec-fetch-site", "cross-site")
        .json(json!({ "name": "Eve", "email": "eve@example.com", "message": "Hi" }))
        .await;
    evil.assert_status(StatusCode::FORBIDDEN);

    // 2. Precognition partial validation: invalid email fails 422; valid email passes 204 even
    //    without required `name`/`message`, and creates ZERO rows!
    let pre_err = app
        .post("/api/v1/forms/contact")
        .header("precognition", "true")
        .header("precognition-validate-only", "email")
        .json(json!({ "email": "bad" }))
        .await;
    pre_err.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(pre_err.header("precognition"), Some("true"));
    let pre_json: Value = pre_err.json();
    assert!(pre_json["errors"]["email"].is_array());
    assert!(pre_json["errors"]["name"].is_null());

    let pre_ok = app
        .post("/api/v1/forms/contact")
        .header("precognition", "true")
        .header("precognition-validate-only", "email")
        .json(json!({ "email": "clara@example.com" }))
        .await;
    pre_ok.assert_status(StatusCode::NO_CONTENT);
    assert_eq!(pre_ok.header("precognition-success"), Some("true"));

    // 3. Headless JSON API submit persists cleanly.
    let api_ok = app
        .post("/api/v1/forms/contact")
        .json(json!({
            "name": "Henrik Lind",
            "email": "henrik@example.com",
            "topic": "General inquiry",
            "message": "Hello from JSON API",
            "consent": true
        }))
        .await;
    api_ok.assert_status(StatusCode::OK);
    let body: Value = api_ok.json();
    assert_eq!(body["ok"], json!(true));
    assert!(body["submission_id"].as_str().unwrap().starts_with("sub_"));

    // 4. `store: false` pass-through fires email via Connect without inserting any DB row!
    let mail = app.scope(async || mail::fake()).await;
    let pt_resp = app
        .post("/api/v1/forms/passthrough")
        .json(json!({
            "name": "NoStore User",
            "email": "nostore@example.com",
            "topic": "General inquiry",
            "message": "Do not persist me",
            "consent": true
        }))
        .await;
    pt_resp.assert_status(StatusCode::OK);
    assert!(pt_resp.json()["submission_id"].is_null());

    mail.assert_sent_where::<mail::Message>(|sent| {
        sent.has_to("ops@example.com") && sent.subject() == "Passthrough from NoStore User"
    });

    app.scope(async move || -> laravel::Result<()> {
        assert_eq!(
            FormSubmission::query()
                .filter(FormSubmission::form_handle.eq("passthrough"))
                .count()
                .await?,
            0
        );
        assert_eq!(
            FormSubmission::query()
                .filter(FormSubmission::form_handle.eq("contact"))
                .count()
                .await?,
            1
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn five_layer_antispam_covers_honeypot_fill_time_rate_limit_blocklist_turnstile_and_altcha() {
    // Local mock Turnstile verification server.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let ok = req.contains("response=valid-turnstile-token");
                let body = if ok {
                    r#"{"success":true}"#
                } else {
                    r#"{"success":false,"error-codes":["invalid-input-response"]}"#
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let spam_cfg = FormSpamConfig::default()
        .with_turnstile_verify_url(format!("http://{mock_addr}/siteverify"))
        .with_allow_loopback_for_tests(true);
    spam_cfg.set_env_override("TURNSTILE_SECRET_KEY", "ts-secret-123");
    spam_cfg.set_env_override("ALTCHA_HMAC_KEY", "altcha-secret-456");

    let dir = TempDir::new().expect("temp dir");
    let app = build_app(dir.path(), Some(spam_cfg));
    app.command("migrate --force").await.assert_successful();

    let signing_key: Arc<[u8]> = app
        .scope(async move || -> laravel::Result<Arc<[u8]>> {
            let state = laravel::resolve::<AppState>().await?;

            // Form A: Honeypot + Fill-time + Blocklist + Rate-limit (2 / 10 min)
            let (mut f_spam, bp_a) =
                FormStarterPreset::Contact.scaffold("guarded", "Guarded", true);
            f_spam.spam.min_fill_seconds = 5;
            f_spam.spam.rate_limit_max = 4;
            f_spam.spam.blocked_keywords = vec!["crypto-giveaway".to_owned()];
            f_spam.spam.blocked_emails = vec!["*@spammer.invalid".to_owned()];
            let _ = state.content_store.create_form(f_spam, bp_a).await.unwrap();

            // Form B: Turnstile CAPTCHA
            let (mut f_ts, bp_b) =
                FormStarterPreset::Contact.scaffold("ts_form", "Turnstile", true);
            f_ts.spam.min_fill_seconds = 0;
            f_ts.spam.captcha = CaptchaConfig {
                provider: CaptchaProvider::Turnstile,
                site_key_env: None,
                secret_key_env: Some("TURNSTILE_SECRET_KEY".to_owned()),
                quarantine_on_failure: false,
            };
            let _ = state.content_store.create_form(f_ts, bp_b).await.unwrap();

            // Form C: Altcha PoW
            let (mut f_alt, bp_c) =
                FormStarterPreset::Contact.scaffold("altcha_form", "Altcha", true);
            f_alt.spam.min_fill_seconds = 0;
            f_alt.spam.captcha = CaptchaConfig {
                provider: CaptchaProvider::Altcha,
                site_key_env: None,
                secret_key_env: Some("ALTCHA_HMAC_KEY".to_owned()),
                quarantine_on_failure: false,
            };
            let _ = state.content_store.create_form(f_alt, bp_c).await.unwrap();

            Ok(Arc::from(state.signing_key()))
        })
        .await
        .unwrap();

    let old_sig =
        sign_form_token(&signing_key, "guarded", None, Utc::now() - Duration::seconds(10)).unwrap();
    let fresh_sig = sign_form_token(&signing_key, "guarded", None, Utc::now()).unwrap();

    // Layer 1: Honeypot -> fake 200 success, stored as `spam`.
    let hp = app
        .post("/api/v1/forms/guarded")
        .json(json!({
            "_stoke_form_sig": old_sig,
            "_hp_website": "https://bot.example",
            "name": "Bot",
            "email": "bot@example.com",
            "topic": "General inquiry",
            "message": "Buy now",
            "consent": true
        }))
        .await;
    hp.assert_status(StatusCode::OK);
    assert!(hp.json()["submission_id"].is_null());

    // Layer 2: Too fast (< 5s) -> quarantined as `spam`.
    let fast = app
        .post("/api/v1/forms/guarded")
        .json(json!({
            "_stoke_form_sig": fresh_sig,
            "name": "Speedy",
            "email": "speedy@example.com",
            "topic": "General inquiry",
            "message": "Instant post",
            "consent": true
        }))
        .await;
    fast.assert_status(StatusCode::OK);

    // Layer 4: Blocked keyword + blocked email wildcard -> quarantined as `spam`.
    let kw = app
        .post("/api/v1/forms/guarded")
        .json(json!({
            "_stoke_form_sig": old_sig,
            "name": "Promo",
            "email": "user@spammer.invalid",
            "topic": "General inquiry",
            "message": "Free crypto-giveaway today!",
            "consent": true
        }))
        .await;
    kw.assert_status(StatusCode::OK);

    // 4th valid submission hits remaining rate-limit slot.
    let fourth = app
        .post("/api/v1/forms/guarded")
        .json(json!({
            "_stoke_form_sig": old_sig,
            "name": "Legit",
            "email": "legit@example.com",
            "topic": "General inquiry",
            "message": "Real message",
            "consent": true
        }))
        .await;
    fourth.assert_status(StatusCode::OK);

    // Layer 3: 5th attempt exceeds `rate_limit_max = 4` -> 429 Too Many Requests + Retry-After!
    let limited = app
        .post("/api/v1/forms/guarded")
        .json(json!({
            "_stoke_form_sig": old_sig,
            "name": "TooMany",
            "email": "many@example.com",
            "topic": "General inquiry",
            "message": "Over limit",
            "consent": true
        }))
        .await;
    limited.assert_status(StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.header("retry-after").is_some());

    // Verify 3 spam + 1 unread in DB.
    app.scope(async move || -> laravel::Result<()> {
        let spam_count = FormSubmission::query()
            .filter(
                FormSubmission::form_handle.eq("guarded") & FormSubmission::status.eq("spam"),
            )
            .count()
            .await?;
        let unread_count = FormSubmission::query()
            .filter(
                FormSubmission::form_handle.eq("guarded") & FormSubmission::status.eq("unread"),
            )
            .count()
            .await?;
        assert_eq!(spam_count, 3);
        assert_eq!(unread_count, 1);
        Ok(())
    })
    .await
    .unwrap();

    // Layer 5A: Turnstile reject vs accept.
    let ts_fail = app
        .post("/api/v1/forms/ts_form")
        .json(json!({
            "name": "Clara",
            "email": "clara@example.com",
            "topic": "General inquiry",
            "message": "Hello from Turnstile test",
            "consent": true,
            "cf-turnstile-response": "bad-token"
        }))
        .await;
    ts_fail.assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    let ts_ok = app
        .post("/api/v1/forms/ts_form")
        .json(json!({
            "name": "Clara",
            "email": "clara@example.com",
            "topic": "General inquiry",
            "message": "Hello from Turnstile test",
            "consent": true,
            "cf-turnstile-response": "valid-turnstile-token"
        }))
        .await;
    ts_ok.assert_status(StatusCode::OK);

    // Layer 5B: Altcha pure-Rust PoW challenge -> solve -> accept -> replay blocked!
    let alt_tok: Value = app.get("/forms/altcha_form/token").await.json();
    let ch: AltchaChallenge =
        serde_json::from_value(alt_tok["captcha"]["altcha_challenge"].clone()).unwrap();
    let number = (0..=ch.maxnumber)
        .find(|&n| compute_altcha_challenge_hash(&ch.salt, n) == ch.challenge)
        .expect("solve Altcha challenge");
    let sol = AltchaSolution {
        algorithm: ch.algorithm,
        challenge: ch.challenge,
        number,
        salt: ch.salt,
        signature: ch.signature,
    };
    let alt_b64 = base64::engine::general_purpose::STANDARD
        .encode(serde_json::to_vec(&sol).unwrap());

    let alt_ok = app
        .post("/api/v1/forms/altcha_form")
        .json(json!({
            "name": "Altcha User",
            "email": "altcha@example.com",
            "topic": "General inquiry",
            "message": "Solved Altcha PoW challenge",
            "consent": true,
            "altcha": alt_b64
        }))
        .await;
    alt_ok.assert_status(StatusCode::OK);

    // Replaying the exact same Altcha solution must fail closed!
    let alt_replay = app
        .post("/api/v1/forms/altcha_form")
        .json(json!({
            "name": "Replay User",
            "email": "replay@example.com",
            "topic": "General inquiry",
            "message": "Reused Altcha PoW challenge",
            "consent": true,
            "altcha": alt_b64
        }))
        .await;
    alt_replay.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn entry_scoped_caps_closed_schedule_and_multipart_uploads_enforced() {
    let dir = TempDir::new().expect("temp dir");
    let app = build_app(dir.path(), None);
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;

        // Create events collection + 2 published entries + 1 draft entry.
        let col = CollectionConfig::from_yaml_str(
            "handle: events\ntitle: Events\nroute: /events/{slug}\ndefault_blueprint: event\n",
        )
        .unwrap();
        state.content_store.save_collection(col, None).await.unwrap();
        let ev_bp = stoke_core::schema::Blueprint {
            handle: "event".to_owned(),
            namespace: "collections/events".to_owned(),
            title: "Event".to_owned(),
            description: None,
            icon: None,
            color: None,
            sections: IndexMap::from([(
                "main".to_owned(),
                stoke_core::schema::BlueprintSection {
                    display: "Main".to_owned(),
                    placement: stoke_core::schema::SectionPlacement::Main,
                    fields: vec![stoke_core::schema::BlueprintFieldEntry::Inline(
                        FieldDefinition {
                            handle: "title".to_owned(),
                            display: "Title".to_owned(),
                            field_type: FieldType::Text,
                            instructions: None,
                            required: true,
                            localizable: false,
                            width: 100,
                            default: None,
                            validate: vec![],
                            show_when: None,
                            hide_when: None,
                            config: IndexMap::new(),
                        },
                    )],
                },
            )]),
        };
        state.content_store.save_blueprint(ev_bp, None).await.unwrap();

        for (id, slug, status) in [
            ("ent_ev_a", "event-a", EntryStatus::Published),
            ("ent_ev_b", "event-b", EntryStatus::Published),
            ("ent_ev_draft", "event-draft", EntryStatus::Draft),
        ] {
            let mut input = UpsertEntryInput::new("events", slug);
            input.id = Some(id.to_owned());
            input.site = Some("default".to_owned());
            input.blueprint = Some("event".to_owned());
            input.status = status;
            input.data = IndexMap::from([(
                "title".to_owned(),
                FieldValue::String(slug.to_owned()),
            )]);
            state.content_store.upsert_entry(input).await.unwrap();
        }

        // Entry-scoped RSVP form with per-entry cap = 1.
        let (mut rsvp, rsvp_bp) =
            FormStarterPreset::EventRsvp.scaffold("rsvp", "Event RSVP", true);
        rsvp.entry_scoped = true;
        rsvp.spam.min_fill_seconds = 0;
        rsvp.limits.cap_mode = FormCapMode::PerEntry;
        rsvp.limits.cap_count = Some(1);
        let _ = state.content_store.create_form(rsvp, rsvp_bp).await.unwrap();

        // Closed form (closes_at in the past).
        let (mut closed, closed_bp) =
            FormStarterPreset::Contact.scaffold("closed_form", "Closed", true);
        closed.spam.min_fill_seconds = 0;
        closed.limits.closes_at = Some(Utc::now() - Duration::hours(1));
        let _ = state.content_store.create_form(closed, closed_bp).await.unwrap();

        // Upload-enabled form.
        let (mut up_form, mut up_bp) =
            FormStarterPreset::Contact.scaffold("uploads", "Uploads", true);
        up_form.spam.min_fill_seconds = 0;
        up_bp
            .sections
            .get_mut("main")
            .unwrap()
            .fields
            .push(stoke_core::schema::BlueprintFieldEntry::Inline(
                FieldDefinition {
                    handle: "attachment".to_owned(),
                    display: "Attachment".to_owned(),
                    field_type: FieldType::File,
                    instructions: None,
                    required: false,
                    localizable: false,
                    width: 100,
                    default: None,
                    validate: vec![],
                    show_when: None,
                    hide_when: None,
                    config: IndexMap::from([
                        ("max_files".to_owned(), json!(1)),
                        ("max_size_mb".to_owned(), json!(5)),
                        ("allowed_extensions".to_owned(), json!(["png"])),
                        ("allowed_mimes".to_owned(), json!(["image/png"])),
                    ]),
                },
            ));
        let _ = state.content_store.create_form(up_form, up_bp).await.unwrap();
        Ok(())
    })
    .await
    .unwrap();

    // Draft entry token mint MUST fail 404 (never leaks draft existence).
    app.get("/forms/rsvp/token?entry_id=ent_ev_draft")
        .await
        .assert_status(StatusCode::NOT_FOUND);

    // Mint valid tokens for Event A & Event B.
    let tok_a = app
        .get("/forms/rsvp/token?entry_id=ent_ev_a")
        .await
        .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let tok_b = app
        .get("/forms/rsvp/token?entry_id=ent_ev_b")
        .await
        .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    // Event A first RSVP succeeds; second RSVP (with fresh token) hits per-entry cap (410 Gone); Event B still succeeds!
    app.post("/api/v1/forms/rsvp")
        .json(json!({
            "_stoke_form_sig": tok_a,
            "name": "Alice",
            "email": "alice@example.com",
            "attending": "yes",
            "guests": 1
        }))
        .await
        .assert_status(StatusCode::OK);

    let tok_a_2 = app
        .get("/forms/rsvp/token?entry_id=ent_ev_a")
        .await
        .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    app.post("/api/v1/forms/rsvp")
        .json(json!({
            "_stoke_form_sig": tok_a_2,
            "name": "Bob",
            "email": "bob@example.com",
            "attending": "yes",
            "guests": 1
        }))
        .await
        .assert_status(StatusCode::GONE);

    app.post("/api/v1/forms/rsvp")
        .json(json!({
            "_stoke_form_sig": tok_b,
            "name": "Carol",
            "email": "carol@example.com",
            "attending": "yes",
            "guests": 2
        }))
        .await
        .assert_status(StatusCode::OK);

    // Closed schedule returns 410 Gone.
    app.post("/api/v1/forms/closed_form")
        .json(json!({ "name": "Late", "email": "late@example.com", "message": "Too late" }))
        .await
        .assert_status(StatusCode::GONE);

    // Multipart upload: valid PNG succeeds and links file to submission; spoofed EXE fails 422!
    let up_tok = app
        .get("/forms/uploads/token")
        .await
        .json()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let boundary = "StokeFormBoundary123";
    let build_multipart = |fname: &str, bytes: &[u8]| -> Vec<u8> {
        let mut body = Vec::new();
        for (k, v) in [
            ("_stoke_form_sig", up_tok.as_str()),
            ("name", "Uploader"),
            ("email", "up@example.com"),
            ("topic", "General inquiry"),
            ("message", "See attached"),
            ("consent", "true"),
        ] {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"attachment\"; filename=\"{fname}\"\r\nContent-Type: image/png\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        body
    };

    let bad_mp = app
        .post("/forms/uploads")
        .header("accept", "application/json")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(build_multipart("fake.png", b"MZ\x90\x00\x03\x00\x00\x00"))
        .await;
    bad_mp.assert_status(StatusCode::UNPROCESSABLE_ENTITY);

    let ok_mp = app
        .post("/forms/uploads")
        .header("accept", "application/json")
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(build_multipart("photo.png", &valid_1x1_png()))
        .await;
    ok_mp.assert_status(StatusCode::OK);

    app.scope(async move || -> laravel::Result<()> {
        let files = FormSubmissionFile::query()
            .filter(FormSubmissionFile::form_handle.eq("uploads"))
            .get()
            .await?;
        assert_eq!(files.len(), 1);
        assert!(files[0].submission_id.is_some());
        assert_eq!(files[0].mime_type, "image/png");
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn single_use_form_token_replay_rejected_and_expired_cookie_session_rejected() {
    use app::models::User;
    use laravel::crypt::{Cipher, Encrypter};
    use laravel::model::create;

    const COOKIE_TEST_APP_KEY: &str = "base64:dGVzdC1zdG9rZS1wdWJsaWMtZm9ybXMta2V5LTMyYnQ=";
    let dir = TempDir::new().expect("temp dir");
    setup_contact_site(dir.path());
    let app = app::app::configure_with_root(dir.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", COOKIE_TEST_APP_KEY),
            ("APP_URL", "http://localhost"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("MAIL_MAILER", "log"),
            ("SESSION_DRIVER", "cookie"),
        ])
        .create();
    app.command("migrate --force").await.assert_successful();

    let (signing_key, user_id, cookie_name, encrypter_key_bytes): (Vec<u8>, i64, String, Vec<u8>) =
        app.scope(async || -> laravel::Result<(Vec<u8>, i64, String, Vec<u8>)> {
            let state = laravel::resolve::<AppState>().await?;
            let (mut contact, contact_bp) =
                FormStarterPreset::Contact.scaffold("contact", "Contact", true);
            contact.spam.min_fill_seconds = 0;
            let _ = state.content_store.create_form(contact, contact_bp).await.unwrap();

            let (mut members, members_bp) =
                FormStarterPreset::Contact.scaffold("members", "Members Only", true);
            members.spam.min_fill_seconds = 0;
            members.require_login = true;
            let _ = state.content_store.create_form(members, members_bp).await.unwrap();

            let user = create!(User {
                name: "Member One",
                email: "member@example.com",
                password: "MemberPassword2026!",
                is_super_admin: false,
            })
            .await?;

            let cfg = laravel::config();
            let raw_key = base64::engine::general_purpose::STANDARD
                .decode(COOKIE_TEST_APP_KEY.trim_start_matches("base64:"))
                .expect("decode APP_KEY");
            Ok((
                state.signing_key().to_vec(),
                user.id,
                cfg.session.cookie.clone(),
                raw_key,
            ))
        })
        .await
        .unwrap();

    // 1. Single-use `_stoke_form_sig` nonce: first valid submission succeeds, replay returns 422.
    let single_tok =
        sign_form_token(&signing_key, "contact", None, Utc::now() - Duration::seconds(10))
            .expect("sign token");

    app.post("/api/v1/forms/contact")
        .json(json!({
            "_stoke_form_sig": single_tok,
            "name": "Alice",
            "email": "alice@example.com",
            "topic": "General inquiry",
            "message": "First submission with this token",
            "consent": true
        }))
        .await
        .assert_status(StatusCode::OK);

    let replay = app
        .post("/api/v1/forms/contact")
        .json(json!({
            "_stoke_form_sig": single_tok,
            "name": "Alice Replay",
            "email": "alice@example.com",
            "topic": "General inquiry",
            "message": "Replaying the same token must fail",
            "consent": true
        }))
        .await;
    replay.assert_status(StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(replay.json()["error"], json!("invalid_token"));

    // 2. `require_login: true` with `SESSION_DRIVER=cookie`: expired cookie payload -> 401,
    //    valid unexpired cookie payload -> 200.
    let enc = Encrypter::new(&encrypter_key_bytes, Cipher::Aes256Cbc).expect("encrypter");
    // Build the exact HMAC-SHA1 cookie-name binding prefix (`laravel-rust-http` EncryptCookies v2)
    // using an authenticated session cookie format with past vs future `expires`.
    let make_cookie = |expires_secs: i64| -> String {
        let payload = json!({
            "expires": expires_secs,
            "data": {
                "_auth": { "web": { "id": user_id } }
            }
        });
        let prefix = app::http::handlers::forms::laravel_cookie_prefix_hex_for_test(
            &cookie_name,
            &encrypter_key_bytes,
        );
        let encrypted = enc
            .encrypt_string(&format!("{prefix}|{payload}"))
            .expect("encrypt session cookie");
        format!("{cookie_name}={encrypted}")
    };

    let expired_cookie = make_cookie((Utc::now() - Duration::seconds(120)).timestamp());
    app.get("/forms/members/token")
        .header("Cookie", &expired_cookie)
        .await
        .assert_status(StatusCode::UNAUTHORIZED);

    let fresh_cookie = make_cookie((Utc::now() + Duration::seconds(3600)).timestamp());
    app.get("/forms/members/token")
        .header("Cookie", &fresh_cookie)
        .await
        .assert_status(StatusCode::OK);
}
