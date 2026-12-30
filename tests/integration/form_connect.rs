//! Integration tests for Phase 11 Wave 2 (`T11.4`):
//! - Queued Connect email notifications & conditional visitor auto-responders (`laravel::mail::fake()`)
//! - Strict CRLF / multi-recipient header-injection rejection
//! - `ephemeral_email_only` attachment delivery & immediate post-settlement deletion
//! - Slack Block Kit delivery (`laravel::slack` markdown escaping) to local mock server
//! - Form-scoped HMAC-SHA256 webhook delivery & signature verification
//! - Spam quarantine rescue (`Not spam`) retroactive idempotent dispatch
//! - Custom `smtp` transport registration verified via `mail_health_summary`

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use app::compat::mail::mail_health_summary;
use app::models::{FormDelivery, FormSubmissionFile};
use app::services::form_connect::{FormConnectConfig, FormConnectService};
use app::services::form_submissions::{CreateSubmissionInput, FormSubmissionService, SpamReason};
use app::services::form_uploads::FormUploadService;
use app::services::webhooks::{
    HEADER_WEBHOOK_EVENT, HEADER_WEBHOOK_SIGNATURE, HEADER_WEBHOOK_TIMESTAMP,
    verify_webhook_signature,
};
use app::state::AppState;
use indexmap::IndexMap;
use laravel::Application;
use laravel::mail;
use laravel::testing::prelude::*;
use serde_json::{Value, json};
use stoke_core::models::{
    EmailBodyMode, FormEmailRule, FormSlackRule, FormStarterPreset, FormWebhookRule,
};
use stoke_core::schema::{ConditionExpr, FieldDefinition, FieldType, FieldValue};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const TEST_APP_KEY: &str = "base64:dGVzdC1zdG9rZS1mb3JtLWNvbm5lY3Qta2V5LTMyYnl0";

fn build_connect_app(root: &std::path::Path, connect_cfg: FormConnectConfig) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", TEST_APP_KEY),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "memory"),
            ("QUEUE_CONNECTION", "sync"),
            ("MAIL_MAILER", "log"),
        ])
        .with_services(move |services| {
            services.instance(connect_cfg);
        })
        .create()
}

fn valid_pdf_bytes() -> Vec<u8> {
    b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog >>\nendobj\n%%EOF\n".to_vec()
}

#[tokio::test]
async fn conditional_emails_autoresponders_attachments_and_ephemeral_cleanup() {
    let dir = TempDir::new().expect("temp dir");
    let app = build_connect_app(dir.path(), FormConnectConfig::default());
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;
        let health = mail_health_summary(&laravel::config());
        assert!(
            health.available_mailers.iter().any(|m| m == "smtp"),
            "custom smtp mailer must be registered at boot"
        );

        let mail = mail::fake();

        let (mut form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        form.connect.emails = vec![
            FormEmailRule {
                id: "editorial_alert".to_owned(),
                name: "Editorial alert".to_owned(),
                enabled: true,
                to: vec!["editorial@fieldnotes.dev".to_owned()],
                cc: vec![],
                bcc: vec![],
                reply_to: Some("{email}".to_owned()),
                subject: "New contact from {name}".to_owned(),
                body_mode: EmailBodyMode::Summary,
                markdown_body: None,
                template: None,
                attach_files: true,
                max_attachment_mb: 10,
                mailer: None,
                send_when: None,
            },
            FormEmailRule {
                id: "visitor_receipt".to_owned(),
                name: "Visitor auto-responder".to_owned(),
                enabled: true,
                to: vec!["{email}".to_owned()],
                cc: vec![],
                bcc: vec![],
                reply_to: None,
                subject: "We received your note, {name}".to_owned(),
                body_mode: EmailBodyMode::Markdown,
                markdown_body: Some("Thanks **{name}**, we will reply soon.".to_owned()),
                template: None,
                attach_files: false,
                max_attachment_mb: 10,
                mailer: None,
                send_when: Some(ConditionExpr::Truthy {
                    field: "consent".to_owned(),
                }),
            },
        ];
        let _ = state
            .content_store
            .create_form(form.clone(), bp)
            .await
            .unwrap();

        // Store an `ephemeral_email_only` PDF upload.
        let file_field = FieldDefinition {
            handle: "brief".to_owned(),
            display: "Brief".to_owned(),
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
                ("storage_mode".to_owned(), json!("ephemeral_email_only")),
                ("allowed_extensions".to_owned(), json!(["pdf"])),
                ("allowed_mimes".to_owned(), json!(["application/pdf"])),
            ]),
        };
        let uploads = FormUploadService::new(state.root_dir.as_ref());
        let stored = uploads
            .store_upload("contact", &file_field, "brief.pdf", &valid_pdf_bytes(), None)
            .await
            .unwrap();
        let disk_path = uploads
            .resolve_stored_file(&stored.record.stored_path)
            .unwrap();
        assert!(disk_path.as_path().is_file());

        let data = IndexMap::from([
            ("name".to_owned(), FieldValue::String("Clara Osei".to_owned())),
            (
                "email".to_owned(),
                FieldValue::String("clara@studiokind.co".to_owned()),
            ),
            ("message".to_owned(), FieldValue::String("Hello!".to_owned())),
            ("consent".to_owned(), FieldValue::Bool(true)),
        ]);

        let sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: false,
            spam_reasons: vec![],
            data: data.clone(),
            client_ip: Some("203.0.113.5".to_owned()),
            ip_hash_key: b"test-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![stored.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .unwrap();

        let report = FormConnectService::dispatch_for_submission(&form, &sub, &data)
            .await
            .unwrap();
        assert_eq!(report.delivery_ids.len(), 2);

        let sent = mail.sent::<mail::Message>();
        assert_eq!(sent.len(), 2);
        mail.assert_sent_where::<mail::Message>(|m| {
            m.has_to("editorial@fieldnotes.dev")
                && m.subject() == "New contact from Clara Osei"
                && m.attachments().len() == 1
        });
        mail.assert_sent_where::<mail::Message>(|m| {
            m.has_to("clara@studiokind.co")
                && m.subject() == "We received your note, Clara Osei"
                && m.attachments().is_empty()
        });

        // Ephemeral attachment MUST be deleted immediately once all email jobs settle!
        assert!(
            !disk_path.as_path().exists(),
            "ephemeral attachment must be deleted after settled email delivery"
        );
        let refreshed_file = FormSubmissionFile::query()
            .filter(FormSubmissionFile::file_id.eq(stored.record.file_id.as_str()))
            .first()
            .await?
            .unwrap();
        assert!(refreshed_file.deleted_at.is_some());

        // Conditional rule skipped when `consent == false`.
        let data_no_consent = IndexMap::from([
            ("name".to_owned(), FieldValue::String("NoConsent".to_owned())),
            (
                "email".to_owned(),
                FieldValue::String("noconsent@example.com".to_owned()),
            ),
            ("consent".to_owned(), FieldValue::Bool(false)),
        ]);
        let sub2 = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            is_spam: false,
            spam_reasons: vec![],
            data: data_no_consent.clone(),
            client_ip: None,
            ip_hash_key: b"test-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: true,
        })
        .await
        .unwrap();
        let report2 = FormConnectService::dispatch_for_submission(&form, &sub2, &data_no_consent)
            .await
            .unwrap();
        assert_eq!(report2.delivery_ids.len(), 1);
        assert_eq!(report2.skipped_rules, 1);

        // CRLF header-injection attempt MUST fail cleanly and send ZERO emails!
        let evil_data = IndexMap::from([
            (
                "name".to_owned(),
                FieldValue::String("Mallory\r\nBcc: spy@evil.com".to_owned()),
            ),
            (
                "email".to_owned(),
                FieldValue::String("evil@example.com, victim@example.com".to_owned()),
            ),
            ("consent".to_owned(), FieldValue::Bool(true)),
        ]);
        let sub3 = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            is_spam: false,
            spam_reasons: vec![],
            data: evil_data.clone(),
            client_ip: None,
            ip_hash_key: b"test-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: true,
        })
        .await
        .unwrap();
        let before_count = mail.sent::<mail::Message>().len();
        let _ = FormConnectService::dispatch_for_submission(&form, &sub3, &evil_data).await;
        assert_eq!(
            mail.sent::<mail::Message>().len(),
            before_count,
            "CRLF/multi-recipient injection must never send an email"
        );
        let failed_deliveries = FormDelivery::query()
            .filter(
                FormDelivery::submission_id.eq(sub3.id) & FormDelivery::status.eq("failed"),
            )
            .count()
            .await?;
        assert!(failed_deliveries >= 1);

        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn slack_block_kit_webhooks_and_spam_rescue_idempotent_dispatch() {
    let slack_hits = Arc::new(AtomicUsize::new(0));
    let slack_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let webhook_hits = Arc::new(AtomicUsize::new(0));
    let webhook_valid_sigs = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let s_hits = Arc::clone(&slack_hits);
    let s_bodies = Arc::clone(&slack_bodies);
    let w_hits = Arc::clone(&webhook_hits);
    let w_sigs = Arc::clone(&webhook_valid_sigs);

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let s_hits = Arc::clone(&s_hits);
            let s_bodies = Arc::clone(&s_bodies);
            let w_hits = Arc::clone(&w_hits);
            let w_sigs = Arc::clone(&w_sigs);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16_384];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
                let first_line = head.lines().next().unwrap_or("");
                if first_line.contains("/slack-hook") {
                    s_hits.fetch_add(1, Ordering::SeqCst);
                    s_bodies.lock().await.push(body.to_owned());
                } else if first_line.contains("/crm-hook") {
                    w_hits.fetch_add(1, Ordering::SeqCst);
                    let mut sig = None;
                    let mut ts = None;
                    let mut ev = None;
                    for line in head.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case(HEADER_WEBHOOK_SIGNATURE) {
                                sig = Some(v.trim().to_owned());
                            } else if k.eq_ignore_ascii_case(HEADER_WEBHOOK_TIMESTAMP) {
                                ts = v.trim().parse::<i64>().ok();
                            } else if k.eq_ignore_ascii_case(HEADER_WEBHOOK_EVENT) {
                                ev = Some(v.trim().to_owned());
                            }
                        }
                    }
                    if ev.as_deref() == Some("form.submitted")
                        && let (Some(sig_h), Some(ts_v)) = (sig, ts)
                        && verify_webhook_signature("crm-secret-999", ts_v, body.as_bytes(), &sig_h)
                    {
                        w_sigs.fetch_add(1, Ordering::SeqCst);
                    }
                }
                let resp = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });

    let connect_cfg = FormConnectConfig::default().with_allow_loopback_for_tests(true);
    connect_cfg.set_env_override(
        "STOKE_SLACK_TEST_WEBHOOK",
        format!("http://{addr}/slack-hook"),
    );
    connect_cfg.set_env_override("STOKE_FORM_CRM_WEBHOOK_SECRET", "crm-secret-999");

    let dir = TempDir::new().expect("temp dir");
    let app = build_connect_app(dir.path(), connect_cfg);
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        let state = laravel::resolve::<AppState>().await?;
        let (mut form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        form.connect.slack.push(FormSlackRule {
            id: "slack_ed".to_owned(),
            name: "Editorial Slack".to_owned(),
            enabled: true,
            channel: Some("#editorial".to_owned()),
            webhook_env: Some("STOKE_SLACK_TEST_WEBHOOK".to_owned()),
            message: Some("Contact from {name}".to_owned()),
            include_fields: true,
            send_when: None,
        });
        form.connect.webhooks.push(FormWebhookRule {
            id: "crm_hook".to_owned(),
            name: "CRM".to_owned(),
            enabled: true,
            url: format!("http://{addr}/crm-hook"),
            secret_env: Some("STOKE_FORM_CRM_WEBHOOK_SECRET".to_owned()),
            timeout_ms: 5000,
            send_when: None,
        });
        let _ = state
            .content_store
            .create_form(form.clone(), bp)
            .await
            .unwrap();

        // Create a quarantined spam submission with an injection payload (`<!channel>`).
        let spam_sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: true,
            spam_reasons: vec![SpamReason::TooFast {
                elapsed_ms: 500,
                min_seconds: 2,
            }],
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("<!channel> Clara".to_owned())),
                (
                    "email".to_owned(),
                    FieldValue::String("clara@example.com".to_owned()),
                ),
            ]),
            client_ip: None,
            ip_hash_key: b"test-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: false,
        })
        .await
        .unwrap();

        // Spam starts with zero deliveries.
        assert_eq!(slack_hits.load(Ordering::SeqCst), 0);
        assert_eq!(webhook_hits.load(Ordering::SeqCst), 0);

        // Rescue spam ("Not spam") -> retroactively dispatches Slack + Webhook ONCE!
        let (rescued, report1) =
            FormConnectService::rescue_spam_and_dispatch(&form, &spam_sub.submission_id, true)
                .await
                .unwrap();
        assert_eq!(rescued.status, "unread");
        assert_eq!(report1.delivery_ids.len(), 2);
        assert_eq!(slack_hits.load(Ordering::SeqCst), 1);
        assert_eq!(webhook_hits.load(Ordering::SeqCst), 1);
        assert_eq!(webhook_valid_sigs.load(Ordering::SeqCst), 1);

        // Verify Slack Block Kit payload escaped `<!channel>` via `laravel::slack::IntoMarkdown`!
        let bodies = slack_bodies.lock().await;
        let slack_json: Value = serde_json::from_str(&bodies[0]).unwrap();
        assert!(slack_json["blocks"].is_array());
        assert!(
            !bodies[0].contains("<!channel>"),
            "laravel::slack must escape <!channel> mention injection"
        );
        assert!(bodies[0].contains("&lt;!channel&gt;"));

        // Second rescue call MUST be idempotent (zero duplicate deliveries!).
        let (_, report2) =
            FormConnectService::rescue_spam_and_dispatch(&form, &spam_sub.submission_id, true)
                .await
                .unwrap();
        assert!(report2.delivery_ids.is_empty());
        assert_eq!(slack_hits.load(Ordering::SeqCst), 1);
        assert_eq!(webhook_hits.load(Ordering::SeqCst), 1);

        Ok(())
    })
    .await
    .unwrap();
}
