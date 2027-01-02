//! Integration tests for Phase 11 Wave 1 (`T11.1`, `T11.2`):
//! - Transactional form submission persistence & atomic submission cap enforcement under concurrency
//! - Private upload magic-byte verification (rejecting disguised executables/SVG/HTML)
//! - `ephemeral_email_only` upload cleanup once email deliveries settle & expired orphan sweep
//! - Form retention auto-pruning (regular + spam retention windows + disk file cleanup)
//! - Formula-injection-safe CSV export & PII-redacted JSON export
//! - Spam quarantine rescue idempotency (`connect_dispatched_at` stamped once)

use app::models::{FormSubmission, FormSubmissionFile};
use app::services::form_submissions::{
    CreateSubmissionInput, FormSubmissionError, FormSubmissionService, SpamReason,
    SubmissionQueryParams, escape_csv_cell,
};
use app::services::form_uploads::{FormUploadError, FormUploadService};
use app::state::AppState;
use indexmap::IndexMap;
use laravel::Application;
use laravel::db;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use serde_json::json;
use stoke_core::models::{FormCapMode, FormStarterPreset};
use stoke_core::schema::{FieldDefinition, FieldType, FieldValue};
use tempfile::TempDir;

fn test_workspace_app(root: &std::path::Path) -> Application {
    app::app::configure_with_root(root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1mb3Jtcy1zdG9yZS1rZXktMzJieXRl",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
        ])
        .create()
}

fn make_file_field(storage_mode: &str, allowed_extensions: &[&str], allowed_mimes: &[&str]) -> FieldDefinition {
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
            ("max_files".to_owned(), json!(2)),
            ("max_size_mb".to_owned(), json!(5)),
            ("storage_mode".to_owned(), json!(storage_mode)),
            ("allowed_extensions".to_owned(), json!(allowed_extensions)),
            ("allowed_mimes".to_owned(), json!(allowed_mimes)),
        ]),
    }
}

#[tokio::test]
async fn atomic_submission_caps_enforce_total_and_per_entry_limits_and_ignore_spam() {
    let dir = TempDir::new().expect("temp dir");
    let app = test_workspace_app(dir.path());
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        let (mut form, bp) = FormStarterPreset::EventRsvp.scaffold("rsvp", "Event RSVP", true);
        form.limits.cap_mode = FormCapMode::PerEntry;
        form.limits.cap_count = Some(3);

        let state = laravel::resolve::<AppState>().await?;
        let _ = state.content_store.create_form(form.clone(), bp).await.unwrap();

        // Spam submissions must NOT consume cap slots.
        let spam = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: Some("entry_event_a".to_owned()),
            origin_uri: Some("/events/a".to_owned()),
            is_spam: true,
            spam_reasons: vec![SpamReason::Honeypot],
            data: IndexMap::from([("name".to_owned(), FieldValue::String("Bot".to_owned()))]),
            client_ip: Some("203.0.113.10".to_owned()),
            ip_hash_key: b"test-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: false,
        })
        .await
        .expect("spam insert succeeds");
        assert_eq!(spam.status, "spam");

        // Fire 6 concurrent submission attempts against a cap of 3 for entry_event_a.
        let mut futures = Vec::new();
        for idx in 0..6 {
            let f = form.clone();
            futures.push(async move {
                FormSubmissionService::create_submission(CreateSubmissionInput {
                    form: &f,
                    site: "default".to_owned(),
                    entry_id: Some("entry_event_a".to_owned()),
                    origin_uri: Some("/events/a".to_owned()),
                    is_spam: false,
                    spam_reasons: vec![],
                    data: IndexMap::from([(
                        "name".to_owned(),
                        FieldValue::String(format!("Guest {idx}")),
                    )]),
                    client_ip: Some("203.0.113.11".to_owned()),
                    ip_hash_key: b"test-key",
                    user_agent: None,
                    user_id: None,
                    file_ids: vec![],
                    mark_connect_dispatched: true,
                })
                .await
            });
        }
        let results = futures_util::future::join_all(futures).await;
        let succeeded = results.iter().filter(|r| r.is_ok()).count();
        let cap_rejected = results
            .iter()
            .filter(|r| matches!(r, Err(FormSubmissionError::LimitReached { cap: 3, .. })))
            .count();
        assert_eq!(succeeded, 3, "exactly 3 submissions must succeed under cap=3");
        assert_eq!(cap_rejected, 3, "remaining 3 must fail with LimitReached");

        // A different entry (`entry_event_b`) has its own isolated per_entry cap!
        let other_entry = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: Some("entry_event_b".to_owned()),
            origin_uri: Some("/events/b".to_owned()),
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([("name".to_owned(), FieldValue::String("Event B Guest".to_owned()))]),
            client_ip: None,
            ip_hash_key: b"test-key",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: true,
        })
        .await;
        assert!(other_entry.is_ok(), "per_entry cap must isolate entry_event_b from entry_event_a");

        // Spam rescue idempotency: first rescue claims dispatch; second rescue does not re-dispatch.
        let rescue1 = FormSubmissionService::rescue_spam("rsvp", &spam.submission_id, true)
            .await
            .expect("first rescue succeeds");
        assert_eq!(rescue1.submission.status, "unread");
        assert!(rescue1.should_dispatch_connect);

        let rescue2 = FormSubmissionService::rescue_spam("rsvp", &spam.submission_id, true)
            .await
            .expect("second rescue succeeds");
        assert!(!rescue2.should_dispatch_connect, "connect dispatch must be idempotent");

        Ok(())
    })
    .await
    .expect("scope ok");
}

#[tokio::test]
async fn private_and_ephemeral_uploads_verify_magic_bytes_and_cleanup_after_delivery() {
    let dir = TempDir::new().expect("temp dir");
    let app = test_workspace_app(dir.path());
    app.command("migrate --force").await.assert_successful();
    let root = dir.path().to_path_buf();

    app.scope(async move || -> laravel::Result<()> {
        let uploads = FormUploadService::new(&root);
        let private_field = make_file_field("private", &["pdf", "png"], &["application/pdf", "image/png"]);

        // Disguised PE executable renamed `.pdf` MUST be rejected.
        let exe_err = uploads
            .store_upload("contact", &private_field, "invoice.pdf", b"MZ\x90\x00\x03\x00fake-pe", None)
            .await
            .expect_err("MZ binary disguised as .pdf must be rejected");
        assert!(matches!(exe_err, FormUploadError::DisallowedContent { .. }));

        // Disguised ELF binary MUST be rejected.
        let elf_err = uploads
            .store_upload("contact", &private_field, "notes.pdf", b"\x7fELF\x02\x01\x01\x00", None)
            .await
            .expect_err("ELF binary must be rejected");
        assert!(matches!(elf_err, FormUploadError::DisallowedContent { .. }));

        // Raw SVG / HTML XSS payload MUST be rejected even with `.png` extension.
        let svg_err = uploads
            .store_upload(
                "contact",
                &private_field,
                "avatar.png",
                b"<svg xmlns=\"http://www.w3.org/2000/svg\" onload=\"alert(1)\"></svg>",
                None,
            )
            .await
            .expect_err("SVG disguised as .png must be rejected");
        assert!(matches!(svg_err, FormUploadError::DisallowedContent { .. }));

        // Valid PDF succeeds and lands strictly in private storage (never `public/`).
        let stored_pdf = uploads
            .store_upload(
                "contact",
                &private_field,
                "../../brief.pdf",
                b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n",
                None,
            )
            .await
            .expect("valid PDF should store privately");
        assert_eq!(stored_pdf.record.original_name, "brief.pdf");
        assert_eq!(stored_pdf.record.mime_type, "application/pdf");
        assert_eq!(stored_pdf.record.storage_mode, "private");
        let abs_pdf = root
            .join("storage/app/private/form-uploads")
            .join(&stored_pdf.record.stored_path);
        assert!(abs_pdf.is_file(), "private PDF must exist on disk");
        assert!(!root.join("public").join(&stored_pdf.record.stored_path).exists());

        // Ephemeral email-only upload stays while email delivery is pending, then deletes immediately once settled.
        let (form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        let state = laravel::resolve::<AppState>().await?;
        let _ = state.content_store.create_form(form.clone(), bp).await.unwrap();

        let eph_field = make_file_field("ephemeral_email_only", &["pdf"], &["application/pdf"]);
        let eph = uploads
            .store_upload("contact", &eph_field, "temp.pdf", b"%PDF-1.7\nephemeral\n", None)
            .await
            .expect("ephemeral PDF stores");
        let abs_eph = root
            .join("storage/app/private/form-uploads")
            .join(&eph.record.stored_path);
        assert!(abs_eph.is_file());

        let sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("Clara".to_owned())),
                ("attachment".to_owned(), FieldValue::String(eph.record.file_id.clone())),
            ]),
            client_ip: None,
            ip_hash_key: b"k",
            user_agent: None,
            user_id: None,
            file_ids: vec![eph.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .expect("create submission");

        let delivery = FormSubmissionService::record_delivery(
            Some(sub.id),
            "contact",
            "email",
            "editorial_alert",
            "Editorial Alert",
            "editorial@fieldnotes.dev",
            Some(&format!("form:{}:email:editorial_alert", sub.submission_id)),
        )
        .await
        .expect("record delivery")
        .expect("new delivery row");

        // While delivery is still `pending`, cleanup MUST keep the ephemeral file intact.
        assert_eq!(uploads.cleanup_ephemeral_if_settled(Some(sub.id), &[]).await.unwrap(), 0);
        assert!(abs_eph.is_file());

        // Once delivery settles (`delivered`), cleanup immediately removes the ephemeral file!
        FormSubmissionService::update_delivery_result(
            &delivery.delivery_id,
            "delivered",
            1,
            None,
            Some("msg_123"),
            None,
        )
        .await
        .expect("mark delivered");
        assert_eq!(uploads.cleanup_ephemeral_if_settled(Some(sub.id), &[]).await.unwrap(), 1);
        assert!(!abs_eph.exists(), "ephemeral file must be deleted after email delivery settles");

        let reloaded_file = FormSubmissionFile::find_or_fail(eph.record.id).await?;
        assert!(reloaded_file.deleted_at.is_some());

        // IDOR regression check: a second submission passing an already-bound private `file_id`
        // MUST NOT re-link or hijack the first submission's private attachment.
        let victim_sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([("name".to_owned(), FieldValue::String("Victim".to_owned()))]),
            client_ip: None,
            ip_hash_key: b"k",
            user_agent: None,
            user_id: None,
            file_ids: vec![stored_pdf.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .expect("victim submission");

        let _attacker_sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([("name".to_owned(), FieldValue::String("Attacker".to_owned()))]),
            client_ip: None,
            ip_hash_key: b"k",
            user_agent: None,
            user_id: None,
            file_ids: vec![stored_pdf.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .expect("attacker submission");

        let pdf_row = FormSubmissionFile::find_or_fail(stored_pdf.record.id).await?;
        assert_eq!(
            pdf_row.submission_id,
            Some(victim_sub.id),
            "already-bound private file MUST stay owned by victim submission"
        );

        Ok(())
    })
    .await
    .expect("scope ok");
}

#[tokio::test]
async fn csv_export_neutralizes_formula_injection_and_retention_pruner_cleans_aged_rows_and_files() {
    assert_eq!(escape_csv_cell("=CMD|' /C calc'!A0"), "'=CMD|' /C calc'!A0");
    assert_eq!(escape_csv_cell("+1+1"), "'+1+1");
    assert_eq!(escape_csv_cell("-2+3"), "'-2+3");
    assert_eq!(escape_csv_cell("@SUM(A1:A2)"), "'@SUM(A1:A2)");
    assert_eq!(escape_csv_cell("\t=1+1"), "'\t=1+1");
    assert_eq!(escape_csv_cell("  =HYPERLINK(\"http://evil\")"), "\"'  =HYPERLINK(\"\"http://evil\"\")\"");
    assert_eq!(escape_csv_cell("Normal, text"), "\"Normal, text\"");

    let dir = TempDir::new().expect("temp dir");
    let app = test_workspace_app(dir.path());
    app.command("migrate --force").await.assert_successful();
    let root = dir.path().to_path_buf();

    let app_handle = app.clone();
    app.scope(async move || -> laravel::Result<()> {
        let (mut form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        form.privacy.retention_days = Some(30);
        form.privacy.spam_retention_days = 7;

        let state = laravel::resolve::<AppState>().await?;
        let _ = state.content_store.create_form(form.clone(), bp.clone()).await.unwrap();

        let uploads = FormUploadService::new(&root);
        let priv_field = make_file_field("private", &["pdf"], &["application/pdf"]);
        let old_file = uploads
            .store_upload("contact", &priv_field, "old.pdf", b"%PDF-1.7\nold\n", None)
            .await
            .expect("store old file");
        let abs_old_file = root
            .join("storage/app/private/form-uploads")
            .join(&old_file.record.stored_path);

        // Insert a submission carrying a spreadsheet formula injection payload.
        let old_sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: Some("/contact".to_owned()),
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([
                ("name".to_owned(), FieldValue::String("=HYPERLINK(\"http://evil.test\",\"Click\")".to_owned())),
                ("email".to_owned(), FieldValue::String("clara@studiokind.co".to_owned())),
                ("message".to_owned(), FieldValue::String("Hello!".to_owned())),
            ]),
            client_ip: Some("198.51.100.5".to_owned()),
            ip_hash_key: b"k",
            user_agent: None,
            user_id: None,
            file_ids: vec![old_file.record.file_id.clone()],
            mark_connect_dispatched: true,
        })
        .await
        .expect("create old submission");

        let graph = state.content_store.load();
        let csv = FormSubmissionService::export_csv(
            &form,
            Some(&bp),
            &graph,
            SubmissionQueryParams::default(),
        )
        .await
        .expect("export csv");
        assert!(
            csv.contains("\"'=HYPERLINK(\"\"http://evil.test\"\",\"\"Click\"\")\""),
            "CSV must neutralize leading '=' formula injection: {csv}"
        );

        let redacted_json = FormSubmissionService::export_json(
            &form,
            SubmissionQueryParams::default(),
            true,
        )
        .await
        .expect("export redacted json");
        assert!(!redacted_json.contains("clara@studiokind.co"));
        assert!(redacted_json.contains("c***@studiokind.co"));

        // Age `old_sub` by 40 days directly via SQL and insert a fresh submission.
        let aged_ts = app::compat::workflow::chrono_to_jiff(
            chrono::Utc::now() - chrono::Duration::days(40),
        )?;
        let old_id = old_sub.id;
        db::query!("UPDATE form_submissions SET created_at = {aged_ts} WHERE id = {old_id}")
            .update()
            .await?;

        // Also insert an aged spam submission (10 days old > 7-day spam retention).
        let old_spam = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            is_spam: true,
            spam_reasons: vec![SpamReason::Honeypot],
            data: IndexMap::from([("name".to_owned(), FieldValue::String("Spammer".to_owned()))]),
            client_ip: None,
            ip_hash_key: b"k",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: false,
        })
        .await
        .expect("create spam");
        let spam_ts = app::compat::workflow::chrono_to_jiff(
            chrono::Utc::now() - chrono::Duration::days(10),
        )?;
        let spam_id = old_spam.id;
        db::query!("UPDATE form_submissions SET created_at = {spam_ts} WHERE id = {spam_id}")
            .update()
            .await?;

        // Insert a fresh submission that MUST survive pruning.
        let fresh_sub = FormSubmissionService::create_submission(CreateSubmissionInput {
            form: &form,
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            is_spam: false,
            spam_reasons: vec![],
            data: IndexMap::from([("name".to_owned(), FieldValue::String("Fresh".to_owned()))]),
            client_ip: None,
            ip_hash_key: b"k",
            user_agent: None,
            user_id: None,
            file_ids: vec![],
            mark_connect_dispatched: true,
        })
        .await
        .expect("create fresh submission");

        let dry = FormSubmissionService::prune_retention(&uploads, &graph, true)
            .await
            .expect("dry run prune");
        assert_eq!(dry.submissions_deleted, 1);
        assert_eq!(dry.spam_deleted, 1);
        assert!(abs_old_file.is_file(), "dry-run must not delete private file");

        let real = FormSubmissionService::prune_retention(&uploads, &graph, false)
            .await
            .expect("real prune");
        assert_eq!(real.submissions_deleted, 1);
        assert_eq!(real.spam_deleted, 1);
        assert_eq!(real.files_deleted, 1);
        assert!(!abs_old_file.exists(), "pruned submission's private file must be deleted from disk");
        assert!(FormSubmission::find(old_sub.id).await?.is_none());
        assert!(FormSubmission::find(old_spam.id).await?.is_none());
        assert!(FormSubmission::find(fresh_sub.id).await?.is_some());

        // Also test time-travel orphan ephemeral file sweep via `maintenance:prune`.
        let eph_field = make_file_field("ephemeral_email_only", &["pdf"], &["application/pdf"]);
        let orphan_eph = uploads
            .store_upload("contact", &eph_field, "orphan.pdf", b"%PDF-1.7\norphan\n", None)
            .await
            .expect("orphan ephemeral");
        let abs_orphan = root
            .join("storage/app/private/form-uploads")
            .join(&orphan_eph.record.stored_path);
        assert!(abs_orphan.is_file());

        app_handle.travel(25.hours());
        let swept = uploads.prune_expired_ephemeral(false).await.expect("sweep");
        assert_eq!(swept, 1);
        assert!(!abs_orphan.exists(), "expired orphan ephemeral file must be removed");

        Ok(())
    })
    .await
    .expect("scope ok");
}

#[tokio::test]
async fn form_uploads_support_remote_laravel_storage_disk_and_fail_closed_on_unconfigured_cloud() {
    use app::services::form_uploads::{FormUploadBackend, FormUploadError};

    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().to_path_buf();
    let app = app::app::configure_with_root(&root)
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1mb3Jtcy1zdG9yZS1rZXktMzJieXRl",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("LARAVEL_CLOUD", "1"),
            (
                "LARAVEL_CLOUD_DISK_CONFIG",
                r#"[{"disk":"private_cloud","access_key_id":"k","access_key_secret":"s","bucket":"priv-bucket","url":null,"endpoint":"https://acct.r2.cloudflarestorage.com","region":"auto","is_default":false}]"#,
            ),
        ])
        .create();
    app.command("migrate --force").await.assert_successful();

    app.scope(async move || -> laravel::Result<()> {
        // 0. LocalFsDisk backend preserves owner-only `0o600` file permissions on Unix.
        let local_uploads = FormUploadService::new(&root);
        let private_field = make_file_field("private", &["pdf"], &["application/pdf"]);
        let pdf_bytes = b"%PDF-1.7\nremote-cloud-attachment\n";
        let local_stored = local_uploads
            .store_upload("contact", &private_field, "local.pdf", pdf_bytes, None)
            .await
            .expect("store upload on local private disk");
        let local_abs = local_uploads
            .resolve_stored_file(&local_stored.record.stored_path)
            .expect("resolve local stored path");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(local_abs.as_path())?.permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "local private form upload must be owner-only 0600");
        }
        assert!(local_uploads.delete_upload_file(&local_stored.record).await.unwrap());

        // 1. Remote private Laravel Cloud bucket auto-wired into `AppState::form_uploads`
        //    and backed by `laravel::storage::fake("private_cloud")`.
        let fake_disk = laravel::storage::fake("private_cloud")?;
        let state = laravel::resolve::<AppState>().await?;
        let remote_uploads = state.form_uploads.as_ref();
        assert!(remote_uploads.is_remote());

        let stored = remote_uploads
            .store_upload("contact", &private_field, "brief.pdf", pdf_bytes, None)
            .await
            .expect("store upload on remote fake disk");

        // Stored DB path stays clean and relative; object key includes the private prefix.
        assert!(!stored.record.stored_path.starts_with("_private/"));
        let expected_key = format!("_private/form-uploads/{}", stored.record.stored_path);
        assert!(
            fake_disk.exists(&expected_key).await?,
            "expected remote object at {expected_key}"
        );

        let loaded = remote_uploads
            .read_upload_bytes(&stored.record, 1024 * 1024)
            .await
            .expect("read upload bytes from remote fake disk");
        assert_eq!(loaded, pdf_bytes);

        // Defense-in-depth (Finding #1): `_private/*` paths are strictly reserved and excluded
        // from CMS MediaService listing and path normalization even when sharing a private bucket.
        assert!(
            stoke_media::normalize_asset_rel_path(&expected_key).is_err(),
            "MediaService path normalizer must reject reserved _private/ paths"
        );
        let listed_assets = state
            .media_service
            .list_folder("", true)
            .await
            .expect("list media folder");
        assert!(
            !listed_assets
                .iter()
                .any(|item| item.path.starts_with("_private")),
            "MediaService::list_folder must exclude _private/form-uploads/*: {listed_assets:?}"
        );

        // Traversal in DB stored_path must still fail closed on remote disks!
        let mut bad_row = stored.record.clone();
        bad_row.stored_path = "../secrets/.env".to_owned();
        assert!(matches!(
            remote_uploads.read_upload_bytes(&bad_row, 1024).await,
            Err(FormUploadError::UnsafePath(_))
        ));

        // Ephemeral upload stores under `_private/form-uploads/_ephemeral/...` and cleans up cleanly.
        let eph_field = make_file_field("ephemeral_email_only", &["pdf"], &["application/pdf"]);
        let eph = remote_uploads
            .store_upload("contact", &eph_field, "temp.pdf", pdf_bytes, None)
            .await
            .expect("store ephemeral upload on remote disk");
        let eph_key = format!("_private/form-uploads/{}", eph.record.stored_path);
        assert!(fake_disk.exists(&eph_key).await?);

        let cleaned = remote_uploads
            .cleanup_ephemeral_if_settled(None, std::slice::from_ref(&eph.record.file_id))
            .await
            .expect("cleanup ephemeral on remote disk");
        assert_eq!(cleaned, 1);
        assert!(
            !fake_disk.exists(&eph_key).await?,
            "ephemeral attachment must be deleted from remote object storage"
        );

        // Deleting private upload removes remote object and stamps deleted_at.
        assert!(remote_uploads.delete_upload_file(&stored.record).await.unwrap());
        assert!(!fake_disk.exists(&expected_key).await?);

        // 2. UnconfiguredPrivateCloud fails closed on BOTH private and ephemeral uploads without touching storage.
        let cloud_unconfigured =
            FormUploadService::from_backend(FormUploadBackend::UnconfiguredPrivateCloud);
        assert!(cloud_unconfigured.is_unconfigured_private_cloud());

        let priv_err = cloud_unconfigured
            .store_upload("contact", &private_field, "secret.pdf", pdf_bytes, None)
            .await
            .expect_err("private upload on unconfigured ephemeral cloud must fail closed");
        assert!(matches!(
            priv_err,
            FormUploadError::PrivateStorageUnavailable(_)
        ));

        let eph_err = cloud_unconfigured
            .store_upload("contact", &eph_field, "temp.pdf", pdf_bytes, None)
            .await
            .expect_err("ephemeral upload on unconfigured ephemeral cloud must fail closed");
        assert!(matches!(
            eph_err,
            FormUploadError::PrivateStorageUnavailable(_)
        ));

        // 3. `assets_count_cached()` MUST exclude `_private/form-uploads/*` on shared buckets (#3).
        let eph_keep = remote_uploads
            .store_upload("contact", &private_field, "keep.pdf", pdf_bytes, None)
            .await
            .expect("store private upload");
        state.invalidate_assets_count_cache();
        assert_eq!(
            state.assets_count_cached().await,
            0,
            "CP sidebar asset count must not count _private/form-uploads/* objects"
        );

        // 4. `remove_physical_files_batch` MUST skip malformed stored_path rows instead of
        //    aborting deletion of the remaining valid PII files in the batch (#6).
        let eph_keep_2 = remote_uploads
            .store_upload("contact", &private_field, "keep2.pdf", pdf_bytes, None)
            .await
            .expect("store second private upload");
        let k1 = format!("_private/form-uploads/{}", eph_keep.record.stored_path);
        let k2 = format!("_private/form-uploads/{}", eph_keep_2.record.stored_path);
        assert!(fake_disk.exists(&k1).await?);
        assert!(fake_disk.exists(&k2).await?);

        let batch_removed = remote_uploads
            .remove_physical_files_batch(&[
                eph_keep.record.stored_path.clone(),
                "../malformed/escape.pdf".to_owned(),
                eph_keep_2.record.stored_path.clone(),
            ])
            .await
            .expect("one bad stored_path must not abort remaining batch deletes");
        assert_eq!(batch_removed, 2);
        assert!(!fake_disk.exists(&k1).await?);
        assert!(!fake_disk.exists(&k2).await?);

        // UnconfiguredPrivateCloud still fails closed on batch deletion.
        let uncfg_batch_err = cloud_unconfigured
            .remove_physical_files_batch(std::slice::from_ref(&eph_keep.record.stored_path))
            .await
            .expect_err("UnconfiguredPrivateCloud batch delete must fail closed");
        assert!(matches!(
            uncfg_batch_err,
            FormUploadError::PrivateStorageUnavailable(_)
        ));

        Ok(())
    })
    .await
    .expect("scope ok");
}
