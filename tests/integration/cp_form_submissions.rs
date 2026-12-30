//! Control Panel Submissions Inbox (`.live()`), Spam Quarantine & Rescue Flow,
//! Detail Slideout, Private Attachment Downloads & CSV/JSON Exports Integration Tests (`T11.8`).

use std::fs;
use std::io::Cursor;

use app::models::{Role, User};
use app::services::form_submissions::{CreateSubmissionInput, FormSubmissionService, SpamReason};
use app::services::form_uploads::FormUploadService;
use app::state::AppState;
use indexmap::IndexMap;
use laravel::Application;
use laravel::db;
use laravel::http::StatusCode;
use laravel::inertia::AssertablePage;
use laravel::mail;
use laravel::model::create;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_core::models::{EmailBodyMode, FormEmailRule, FormStarterPreset};
use stoke_core::schema::{BlueprintFieldEntry, FieldDefinition, FieldType, FieldValue};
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

fn valid_1x1_png() -> Vec<u8> {
    let img = image::RgbaImage::from_pixel(1, 1, image::Rgba([238, 68, 54, 255]));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut buf, image::ImageFormat::Png)
        .unwrap();
    buf.into_inner()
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
async fn submissions_inbox_detail_notes_spam_rescue_private_download_and_exports()
-> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let reader = create_user_with_perms(
            "Rita Reader",
            "rita@fieldnotes.dev",
            "sub_reader",
            json!(["submissions.view"]),
        )
        .await?;
        let mail = mail::fake();

        let state = laravel::resolve::<AppState>().await?;
        let (mut form, mut bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        form.connect.emails.push(FormEmailRule {
            id: "editorial".to_owned(),
            name: "Editorial team alert".to_owned(),
            enabled: true,
            to: vec!["editorial@fieldnotes.dev".to_owned()],
            cc: vec![],
            bcc: vec![],
            reply_to: Some("{email}".to_owned()),
            subject: "New inquiry from {name}".to_owned(),
            body_mode: EmailBodyMode::Summary,
            markdown_body: None,
            template: None,
            attach_files: false,
            max_attachment_mb: 10,
            mailer: None,
            send_when: None,
        });
        let attachment_field = FieldDefinition {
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
        };
        bp.sections
            .get_mut("main")
            .unwrap()
            .fields
            .push(BlueprintFieldEntry::Inline(attachment_field.clone()));
        let (form_arc, _, _) = state.content_store.create_form(form, bp).await.unwrap();

        // Store a private PNG upload and attach it to Submission 1.
        let uploads = FormUploadService::new(state.root_dir.as_ref());
        let stored_file = uploads
            .store_upload(
                "contact",
                &attachment_field,
                "brief.png",
                &valid_1x1_png(),
                None,
            )
            .await
            .unwrap();

        // Submission 1 (clean, unread, formula payload in message to test CSV escaping!)
        let sub1 = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form_arc,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("Clara Osei".to_owned())),
                (
                    "email".to_owned(),
                    FieldValue::String("clara@studiokind.co".to_owned()),
                ),
                (
                    "topic".to_owned(),
                    FieldValue::String("Partnerships".to_owned()),
                ),
                (
                    "message".to_owned(),
                    FieldValue::String("=SUM(1,2) collaboration proposal".to_owned()),
                ),
                ("consent".to_owned(), FieldValue::Bool(true)),
                (
                    "attachment".to_owned(),
                    FieldValue::String(stored_file.record.file_id.clone()),
                ),
            ]),
            client_ip: Some("203.0.113.42".to_owned()),
            ip_hash_key: state.signing_key(),
            user_agent: Some("StokeTest/1.0".to_owned()),
            user_id: None,
            file_ids: vec![stored_file.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .unwrap();

        // Submission 2 (quarantined spam, NOT dispatched yet)
        let sub2_spam = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form_arc,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: true,
            spam_reasons: vec![SpamReason::BlockedKeyword {
                keyword: "casino".to_owned(),
            }],
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("Priya Raman".to_owned())),
                (
                    "email".to_owned(),
                    FieldValue::String("priya@ramanwrites.in".to_owned()),
                ),
                (
                    "topic".to_owned(),
                    FieldValue::String("General inquiry".to_owned()),
                ),
                (
                    "message".to_owned(),
                    FieldValue::String("An essay about calm casino interfaces.".to_owned()),
                ),
                ("consent".to_owned(), FieldValue::Bool(true)),
            ]),
            client_ip: Some("198.51.100.7".to_owned()),
            ip_hash_key: state.signing_key(),
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: false,
        })
        .await
        .unwrap();

        // 1. Live Inbox page renders `Forms/Submissions` & JSON inbox excludes spam from `All`.
        let html_resp = app.get("/cp/forms/contact/submissions").acting_as(&admin).await;
        html_resp.assert_ok();
        assert_eq!(
            AssertablePage::from_body(&html_resp.text()).page().component,
            "Forms/Submissions"
        );

        let all_json: Value = app
            .get("/cp/forms/contact/submissions")
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(all_json["inbox"]["items"].as_array().unwrap().len(), 1);
        assert_eq!(all_json["inbox"]["counts"]["unread"], json!(1));
        assert_eq!(all_json["inbox"]["counts"]["spam"], json!(1));

        // 2. Detail JSON returns answers, attachment metadata, and context.
        let detail: Value = app
            .get(format!(
                "/cp/forms/contact/submissions/{}",
                sub1.submission_id
            ))
            .header("Accept", "application/json")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(detail["submissionId"], json!(sub1.submission_id));
        assert_eq!(detail["attachments"].as_array().unwrap().len(), 1);

        // 3. Authenticated private attachment download sets attachment + nosniff + sandbox CSP;
        //    cross-submission IDOR request returns 404!
        let dl = app
            .get(format!(
                "/cp/forms/contact/submissions/{}/files/{}",
                sub1.submission_id, stored_file.record.file_id
            ))
            .acting_as(&reader)
            .await;
        dl.assert_ok();
        assert!(
            dl.header("content-disposition")
                .unwrap_or("")
                .contains("attachment")
        );
        assert_eq!(dl.header("x-content-type-options"), Some("nosniff"));
        assert!(
            dl.header("content-security-policy")
                .unwrap_or("")
                .contains("sandbox")
        );

        // IDOR check: requesting sub1's file through sub2_spam's URL MUST fail 404!
        app.get(format!(
            "/cp/forms/contact/submissions/{}/files/{}",
            sub2_spam.submission_id, stored_file.record.file_id
        ))
        .acting_as(&admin)
        .await
        .assert_status(StatusCode::NOT_FOUND);

        // 4. Reader without `submissions.manage` / `submissions.export` / `submissions.delete` gets 403.
        app.get("/cp/forms/contact/submissions/export.csv")
            .header("Accept", "application/json")
            .acting_as(&reader)
            .await
            .assert_status(StatusCode::FORBIDDEN);
        app.post("/cp/forms/contact/submissions/bulk")
            .header("Accept", "application/json")
            .json(json!({ "action": "delete", "ids": [sub1.submission_id] }))
            .acting_as(&reader)
            .await
            .assert_status(StatusCode::FORBIDDEN);

        // 5. Internal note & status update work cleanly.
        let note_resp = app
            .post(format!(
                "/cp/forms/contact/submissions/{}/notes",
                sub1.submission_id
            ))
            .header("Accept", "application/json")
            .json(json!({ "body": "Good fit for January issue." }))
            .acting_as(&admin)
            .await;
        note_resp.assert_status(StatusCode::CREATED);
        assert_eq!(
            note_resp.json()["note"]["body"],
            json!("Good fit for January issue.")
        );

        app.put(format!(
            "/cp/forms/contact/submissions/{}/status",
            sub1.submission_id
        ))
        .header("Accept", "application/json")
        .json(json!({ "status": "replied" }))
        .acting_as(&admin)
        .await
        .assert_ok();

        // 6. Spam Rescue (`Not spam`) moves sub2_spam -> unread and dispatches Connect email ONCE!
        let rescue_resp = app
            .post(format!(
                "/cp/forms/contact/submissions/{}/rescue",
                sub2_spam.submission_id
            ))
            .header("Accept", "application/json")
            .json(json!({ "dispatchNotifications": true }))
            .acting_as(&admin)
            .await;
        rescue_resp.assert_ok();
        assert_eq!(rescue_resp.json()["dispatchedDeliveries"], json!(1));
        mail.assert_sent_where::<mail::Message>(|m| {
            m.has_to("editorial@fieldnotes.dev") && m.subject() == "New inquiry from Priya Raman"
        });

        // 7. CSV export neutralizes leading `=` formula injection!
        let csv_resp = app
            .get("/cp/forms/contact/submissions/export.csv")
            .acting_as(&admin)
            .await;
        csv_resp.assert_ok();
        let csv_text = csv_resp.text();
        assert!(csv_text.contains("'=SUM(1,2) collaboration proposal"));
        assert_eq!(csv_resp.header("x-content-type-options"), Some("nosniff"));

        // 8. JSON export returns structured submissions.
        let json_export = app
            .get("/cp/forms/contact/submissions/export.json")
            .acting_as(&admin)
            .await;
        json_export.assert_ok();
        let parsed_export: Value = json_export.json();
        assert_eq!(parsed_export["total"], json!(2));

        Ok(())
    })
    .await
}

#[tokio::test]
async fn non_ascii_attachment_download_active_mime_and_large_export_over_200_rows_with_csv_pii_redaction()
-> laravel::Result<()> {
    let dir = build_workspace();
    let app = app_for_workspace(&dir);

    app.scope(async || {
        let admin = create_admin().await?;
        let state = laravel::resolve::<AppState>().await?;
        let (form, mut bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        let attachment_field = FieldDefinition {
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
                ("allowed_extensions".to_owned(), json!(["pdf"])),
                ("allowed_mimes".to_owned(), json!(["application/pdf"])),
            ]),
        };
        bp.sections
            .get_mut("main")
            .unwrap()
            .fields
            .push(BlueprintFieldEntry::Inline(attachment_field.clone()));
        let (form_arc, _, _) = state.content_store.create_form(form, bp).await.unwrap();

        // 1. Non-ASCII UTF-8 filename preserves `Content-Disposition: attachment; ... filename*=UTF-8''...`
        //    and active MIME types stored in DB are coerced to `application/octet-stream`.
        let uploads = FormUploadService::new(state.root_dir.as_ref());
        let stored_utf8 = uploads
            .store_upload(
                "contact",
                &attachment_field,
                "résumé_履歴書.pdf",
                b"%PDF-1.4\n%utf8-test\n",
                None,
            )
            .await
            .unwrap();
        let sub_with_file = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form_arc,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact?token=secret123".to_owned()),
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("Kenji Sato".to_owned())),
                (
                    "email".to_owned(),
                    FieldValue::String("kenji@example.jp".to_owned()),
                ),
                (
                    "message".to_owned(),
                    FieldValue::String("Call me at +1 415-555-0199 from 203.0.113.88 on 2026-12-30".to_owned()),
                ),
                (
                    "attachment".to_owned(),
                    FieldValue::String(stored_utf8.record.file_id.clone()),
                ),
            ]),
            client_ip: Some("203.0.113.88".to_owned()),
            ip_hash_key: state.signing_key(),
            user_agent: None,
            user_id: None,
            file_ids: vec![stored_utf8.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .unwrap();

        let dl_utf8 = app
            .get(format!(
                "/cp/forms/contact/submissions/{}/files/{}",
                sub_with_file.submission_id, stored_utf8.record.file_id
            ))
            .acting_as(&admin)
            .await;
        dl_utf8.assert_ok();
        let cd = dl_utf8.header("content-disposition").unwrap_or("");
        assert!(
            cd.starts_with("attachment;") && cd.contains("filename*=UTF-8''"),
            "non-ASCII filename must keep RFC 6266 attachment + RFC 5987 filename*: {cd}"
        );
        assert_eq!(dl_utf8.header("x-content-type-options"), Some("nosniff"));

        // Force DB `mime_type` to an active type (`text/html`) to confirm fail-closed coercion!
        let fid = stored_utf8.record.file_id.clone();
        db::query!("UPDATE form_submission_files SET mime_type = 'text/html' WHERE file_id = {fid}")
            .update()
            .await?;
        let dl_coerced = app
            .get(format!(
                "/cp/forms/contact/submissions/{}/files/{}",
                sub_with_file.submission_id, stored_utf8.record.file_id
            ))
            .acting_as(&admin)
            .await;
        dl_coerced.assert_ok();
        assert_eq!(
            dl_coerced.header("content-type"),
            Some("application/octet-stream")
        );

        // 2. Seed 204 additional submissions (205 total) to verify exports stream past the old 200-row cap!
        for i in 0..204 {
            FormSubmissionService::create_submission(CreateSubmissionInput {
                form: &form_arc,
                site: "default".to_owned(),
                entry_id: None,
                origin_uri: Some("/contact".to_owned()),
                is_spam: false,
                spam_reasons: vec![],
                data: IndexMap::from([
                    ("name".to_owned(), FieldValue::String(format!("Visitor {i}"))),
                    (
                        "email".to_owned(),
                        FieldValue::String(format!("visitor{i}@example.com")),
                    ),
                    (
                        "message".to_owned(),
                        FieldValue::String(format!("Submission number {i}")),
                    ),
                ]),
                client_ip: None,
                ip_hash_key: state.signing_key(),
                user_agent: None,
                user_id: None,
                file_ids: vec![],
                mark_connect_dispatched: true,
            })
            .await
            .unwrap();
        }

        let csv_full = app
            .get("/cp/forms/contact/submissions/export.csv")
            .acting_as(&admin)
            .await;
        csv_full.assert_ok();
        let csv_full_text = csv_full.text();
        let csv_lines: Vec<&str> = csv_full_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        assert_eq!(csv_lines.len(), 206, "header + all 205 submissions must export");

        let json_full: Value = app
            .get("/cp/forms/contact/submissions/export.json")
            .acting_as(&admin)
            .await
            .json();
        assert_eq!(json_full["total"], json!(205));
        assert_eq!(json_full["submissions"].as_array().unwrap().len(), 205);

        // 3. CSV `?redact_pii=true` redacts emails, phone numbers, IPv4s, and origin query strings
        //    while preserving ISO dates (`2026-12-30`).
        let csv_redacted = app
            .get("/cp/forms/contact/submissions/export.csv?redact_pii=true")
            .acting_as(&admin)
            .await;
        csv_redacted.assert_ok();
        let redacted_text = csv_redacted.text();
        assert!(!redacted_text.contains("kenji@example.jp"));
        assert!(!redacted_text.contains("415-555-0199"));
        assert!(!redacted_text.contains("203.0.113.88"));
        assert!(!redacted_text.contains("token=secret123"));
        assert!(redacted_text.contains("2026-12-30"));

        Ok(())
    })
    .await
}
