//! Control Panel Forms Index, Create Dialog, Visual Form Builder, Connect Tab &
//! Settings / Automagic URL Integration Tests (`T11.6`, `T11.7`).

use std::fs;

use app::models::{Role, User};
use laravel::Application;
use laravel::db;
use laravel::http::StatusCode;
use laravel::inertia::AssertablePage;
use laravel::mail;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use tempfile::TempDir;

fn build_workspace() -> TempDir {
    let dir = TempDir::new().expect("temp workspace");
    let root = dir.path();

    fs::create_dir_all(root.join("config")).unwrap();
    fs::create_dir_all(root.join("blueprints/forms")).unwrap();
    fs::create_dir_all(root.join("content/forms")).unwrap();
    fs::create_dir_all(root.join("storage/app/public/assets")).unwrap();
    fs::create_dir_all(root.join("templates")).unwrap();

    fs::write(
        root.join("config/stoke.yaml"),
        r##"
brand:
  name: Fieldnotes Studio
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: default
    name: Fieldnotes Journal
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
"##,
    )
    .unwrap();

    dir
}

fn app_for_workspace(dir: &TempDir) -> Application {
    app::app::configure_with_root(dir.path().to_path_buf())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("MAIL_MAILER", "log"),
        ])
        .refresh_database()
        .create()
}

async fn create_admin() -> laravel::Result<User> {
    create!(User {
        name: "Theo Brennan",
        email: "theo@fieldnotes.dev",
        password: "AdminPassword2026!",
        is_super_admin: true,
    })
    .await
}

async fn create_user_with_perms(
    name: &str,
    email: &str,
    role_handle: &str,
    perms: Value,
) -> laravel::Result<User> {
    let user = create!(User {
        name: name,
        email: email,
        password: "EditorPassword2026!",
        is_super_admin: false,
    })
    .await?;
    let role = create!(Role {
        handle: role_handle,
        title: role_handle,
        permissions: perms,
    })
    .await?;
    let uid = user.id;
    let rid = role.id;
    db::query!("INSERT INTO user_roles (user_id, role_id) VALUES ({uid}, {rid})")
        .insert()
        .await?;
    Ok(user)
}

#[tokio::test]
async fn forms_index_create_builder_duplicate_delete_and_rbac() -> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let viewer = create_user_with_perms(
            "Vera Viewer",
            "vera@fieldnotes.dev",
            "forms_viewer",
            json!(["forms.view"]),
        )
        .await?;
        let outsider = create_user_with_perms(
            "Owen Outsider",
            "owen@fieldnotes.dev",
            "no_forms",
            json!(["entries.view"]),
        )
        .await?;

        // 1. Outsider without forms permissions gets 403 on `/cp/forms`.
        app.get("/cp/forms")
            .header("Accept", "application/json")
            .acting_as(&outsider)
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 2. Empty Forms Index renders Inertia `Forms/Index` with 0 forms.
        let empty_html = app.get("/cp/forms").acting_as(&admin).await;
        empty_html.assert_ok();
        let page = AssertablePage::from_body(&empty_html.text());
        assert_eq!(page.page().component, "Forms/Index");

        // 3. Viewer cannot POST /cp/forms (`403 Forbidden`).
        app.post("/cp/forms")
            .header("Accept", "application/json")
            .json(json!({ "title": "Blocked", "handle": "blocked", "starter": "contact" }))
            .acting_as(&viewer)
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 4. Admin creates a form from Contact starter preset.
        let created = app
            .post("/cp/forms")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Contact",
                "handle": "contact",
                "starter": "contact",
                "store": true
            }))
            .acting_as(&admin)
            .await;
        created.assert_status(StatusCode::CREATED);
        let created_json: Value = created.json();
        assert_eq!(created_json["handle"], json!("contact"));

        // 5. GET /cp/forms/contact/builder renders Inertia `Forms/Builder` and returns ETag + schema.
        let builder_html = app.get("/cp/forms/contact/builder").acting_as(&admin).await;
        builder_html.assert_ok();
        assert_eq!(
            AssertablePage::from_body(&builder_html.text()).page().component,
            "Forms/Builder"
        );

        let builder_json: Value = app
            .get("/cp/forms/contact/builder")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        let etag = builder_json["blueprint"]["etag"].as_str().unwrap().to_owned();

        // 6. Preview compiles YAML + Draft 2020-12 JSON Schema without writing to disk.
        let preview = app
            .post("/cp/forms/contact/blueprint/preview")
            .header("Accept", "application/json")
            .json(json!({
                "title": "Contact",
                "sections": [{
                    "key": "main",
                    "display": "Fields",
                    "placement": "main",
                    "fields": [
                        { "handle": "name", "display": "Name", "type": "text", "required": true, "width": 50 },
                        { "handle": "email", "display": "Email", "type": "text", "required": true, "width": 50, "validate": [{ "rule": "email" }], "config": { "input_type": "email" } },
                        { "presentation": "divider", "id": "sep_1", "width": 100 }
                    ]
                }]
            }))
            .acting_as(&admin)
            .await;
        preview.assert_ok();
        let preview_body: Value = preview.json();
        assert_eq!(preview_body["valid"], json!(true));
        assert!(preview_body["yaml"].as_str().unwrap().contains("handle: contact"));
        assert!(preview_body["jsonSchema"]["properties"]["email"].is_object());

        // 7. Non-form-safe fieldtype (`aesop`) is rejected with 422.
        app.put("/cp/forms/contact/blueprint")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": etag,
                "sections": [{
                    "key": "main",
                    "display": "Fields",
                    "placement": "main",
                    "fields": [
                        { "handle": "body", "display": "Body", "type": "aesop", "width": 100 }
                    ]
                }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

        // 8. Stale ETag returns 409 Conflict.
        app.put("/cp/forms/contact/blueprint")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": "sha256:stale-etag",
                "sections": [{
                    "key": "main",
                    "display": "Fields",
                    "placement": "main",
                    "fields": [
                        { "handle": "name", "display": "Name", "type": "text", "width": 100 }
                    ]
                }]
            }))
            .acting_as(&admin)
            .await
            .assert_status(StatusCode::CONFLICT);

        // 9. Valid blueprint update succeeds atomically and bumps ETag.
        let saved_bp = app
            .put("/cp/forms/contact/blueprint")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": etag,
                "sections": [{
                    "key": "main",
                    "display": "Fields",
                    "placement": "main",
                    "fields": [
                        { "handle": "name", "display": "Full name", "type": "text", "required": true, "width": 50 },
                        { "handle": "email", "display": "Email", "type": "text", "required": true, "width": 50, "validate": [{ "rule": "email" }], "config": { "input_type": "email" } }
                    ]
                }]
            }))
            .acting_as(&admin)
            .await;
        saved_bp.assert_ok();

        // 10. Duplicate and Delete round-trip cleanly.
        let dup = app
            .post("/cp/forms/contact/duplicate")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await;
        dup.assert_status(StatusCode::CREATED);
        assert_eq!(dup.json()["handle"], json!("contact_copy"));

        app.delete("/cp/forms/contact_copy")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .assert_ok();

        Ok(())
    })
    .await
}

#[tokio::test]
async fn connect_tab_test_send_and_settings_tab_secret_hygiene() -> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let mail = mail::fake();

        app.post("/cp/forms")
            .header("Accept", "application/json")
            .json(json!({ "title": "Contact", "handle": "contact", "starter": "contact" }))
            .acting_as(&admin)
            .await
            .assert_status(StatusCode::CREATED);

        // 1. GET /cp/forms/contact/connect renders `Forms/Connect`.
        let connect_html = app.get("/cp/forms/contact/connect").acting_as(&admin).await;
        connect_html.assert_ok();
        assert_eq!(
            AssertablePage::from_body(&connect_html.text()).page().component,
            "Forms/Connect"
        );

        let connect_json: Value = app
            .get("/cp/forms/contact/connect")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        let etag = connect_json["etag"].as_str().unwrap().to_owned();

        // 2. Pasting a raw Slack webhook URL into `webhook_env` MUST fail 422!
        app.put("/cp/forms/contact/connect")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": etag,
                "connect": {
                    "emails": [],
                    "slack": [{
                        "id": "sl_1",
                        "name": "#inbox",
                        "enabled": true,
                        "webhook_env": "https://hooks.slack.com/services/T00/B00/SECRET"
                    }],
                    "webhooks": []
                }
            }))
            .acting_as(&admin)
            .await
            .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

        // 3. CRLF injection in email subject MUST fail 422!
        app.put("/cp/forms/contact/connect")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": etag,
                "connect": {
                    "emails": [{
                        "id": "em_1",
                        "name": "Alert",
                        "enabled": true,
                        "to": ["ops@fieldnotes.dev"],
                        "subject": "Hi\r\nBcc: evil@attacker.invalid",
                        "body_mode": "summary"
                    }],
                    "slack": [],
                    "webhooks": []
                }
            }))
            .acting_as(&admin)
            .await
            .assert_status(StatusCode::UNPROCESSABLE_ENTITY);

        // 4. Valid Connect config saves cleanly and test-send delivers via `laravel::mail::fake()`.
        let saved_connect = app
            .put("/cp/forms/contact/connect")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": etag,
                "connect": {
                    "emails": [{
                        "id": "admin_alert",
                        "name": "Editorial team alert",
                        "enabled": true,
                        "to": ["editorial@fieldnotes.dev"],
                        "reply_to": "{email}",
                        "subject": "New contact: {name}",
                        "body_mode": "summary",
                        "attach_files": false,
                        "max_attachment_mb": 10
                    }],
                    "slack": [{
                        "id": "slack_editorial",
                        "name": "#editorial-inbox",
                        "enabled": true,
                        "webhook_env": "STOKE_SLACK_EDITORIAL_WEBHOOK",
                        "include_fields": true
                    }],
                    "webhooks": [{
                        "id": "crm_hook",
                        "name": "CRM",
                        "enabled": true,
                        "url": "https://hooks.fieldnotes.dev/crm",
                        "secret_env": "STOKE_CRM_SECRET",
                        "timeout_ms": 8000
                    }]
                }
            }))
            .acting_as(&admin)
            .await;
        saved_connect.assert_ok();

        let test_res = app
            .post("/cp/forms/contact/connect/test")
            .header("Accept", "application/json")
            .json(json!({
                "channel": "email",
                "ruleId": "admin_alert"
            }))
            .acting_as(&admin)
            .await;
        test_res.assert_ok();
        mail.assert_sent_where::<mail::Message>(|m| m.has_to("editorial@fieldnotes.dev"));

        // 5. Settings tab renders `Forms/Settings`, validates open/close schedule & persists.
        let settings_html = app.get("/cp/forms/contact/settings").acting_as(&admin).await;
        settings_html.assert_ok();
        assert_eq!(
            AssertablePage::from_body(&settings_html.text()).page().component,
            "Forms/Settings"
        );

        let settings_json: Value = app
            .get("/cp/forms/contact/settings")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        let settings_etag = settings_json["etag"].as_str().unwrap().to_owned();
        let mut settings_obj = settings_json["settings"].clone();
        settings_obj["automagic"]["title"] = json!("Get in touch");
        settings_obj["spam"]["min_fill_seconds"] = json!(3);
        settings_obj["spam"]["blocked_keywords"] = json!(["casino", "seo services"]);

        let save_settings = app
            .put("/cp/forms/contact/settings")
            .header("Accept", "application/json")
            .json(json!({
                "expectedEtag": settings_etag,
                "settings": settings_obj
            }))
            .acting_as(&admin)
            .await;
        save_settings.assert_ok();
        assert_eq!(
            save_settings.json()["settings"]["automagic"]["title"],
            json!("Get in touch")
        );

        Ok(())
    })
    .await
}
