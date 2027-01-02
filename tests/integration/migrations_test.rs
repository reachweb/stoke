//! Integration tests for T0.4 operational database migrations, models, RBAC, and SQLite FTS5.

use app::models::{AuditLog, EditorialReview, McpToken, Revision, Role, User};
use laravel::Application;
use laravel::db;
use laravel::model::{create, update};
use laravel::testing::prelude::*;
use laravel::time::ToSpan;

/// Build an isolated test application with all Stoke migrations and SQLite in-memory database.
fn db_test_app() -> Application {
    app::testing::create()
}

// ---------------------------------------------------------------------------
// 1. Migrations verification
// ---------------------------------------------------------------------------

#[laravel::test(app = db_test_app)]
async fn all_migrations_execute_cleanly_on_sqlite(_app: Application) -> laravel::Result<()> {
    let conn = db::default_connection()?;

    let expected_tables = [
        "sessions",
        "cache",
        "cache_locks",
        "jobs",
        "failed_jobs",
        "job_batches",
        "job_batch_jobs",
        "workflow_runs",
        "workflow_steps",
        "workflow_waits",
        "workflow_resumes",
        "workflow_attributes",
        "users",
        "roles",
        "user_roles",
        "mcp_tokens",
        "audit_logs",
        "editorial_reviews",
        "revisions",
        "draft_autosaves",
        "entry_schedules",
        "entry_localization_field_states",
        "content_fts",
        "webhook_deliveries",
        "agent_conversations",
        "agent_conversation_messages",
        "entry_embeddings",
        "ai_proposals",
        "git_pending_mutations",
        "git_sync_runs",
        "form_submissions",
        "form_submission_files",
        "form_deliveries",
        "form_submission_notes",
    ];

    for table in expected_tables {
        assert!(
            conn.schema().has_table(table).await?,
            "expected migration table `{table}` to exist"
        );
    }

    // Confirm `content_fts` was created as a SQLite FTS5 virtual table with Porter stemmer.
    let fts_sql: Option<String> =
        db::query!("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'content_fts'")
            .scalar()
            .await?;
    let fts_sql = fts_sql.expect("content_fts definition in sqlite_master");
    assert!(
        fts_sql.to_ascii_lowercase().contains("using fts5"),
        "expected FTS5 virtual table, got: {fts_sql}"
    );
    assert!(
        fts_sql.contains("porter unicode61"),
        "expected porter unicode61 tokenizer, got: {fts_sql}"
    );

    // Verify `user_roles` uses a composite PRIMARY KEY (user_id, role_id).
    let user_roles_sql: Option<String> =
        db::query!("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'user_roles'")
            .scalar()
            .await?;
    let user_roles_sql = user_roles_sql.expect("user_roles definition in sqlite_master");
    assert!(
        user_roles_sql.to_ascii_lowercase().contains("primary key"),
        "expected composite primary key on user_roles, got: {user_roles_sql}"
    );

    // Verify expected secondary indexes exist and redundant `revisions_entry_id_index` was removed.
    #[derive(laravel::db::FromRow)]
    struct IndexRow {
        name: String,
    }

    let index_names: Vec<String> =
        db::query!("SELECT name FROM sqlite_master WHERE type = 'index' AND name IS NOT NULL")
            .select_as::<IndexRow>()
            .await?
            .into_iter()
            .map(|row| row.name)
            .collect();

    for expected_index in [
        "jobs_queue_id_index",
        "user_roles_role_id_index",
        "mcp_tokens_user_id_index",
        "audit_logs_actor_type_actor_id_index",
        "audit_logs_target_path_index",
        "audit_logs_action_index",
        "audit_logs_created_at_index",
        "editorial_reviews_workflow_run_id_index",
        "editorial_reviews_author_id_index",
        "editorial_reviews_reviewer_id_index",
        "revisions_entry_id_created_at_index",
        "revisions_entry_id_content_hash_index",
        "revisions_author_id_index",
        "draft_autosaves_entry_id_user_id_unique",
        "draft_autosaves_collection_site_index",
        "draft_autosaves_user_id_index",
        "entry_schedules_entry_id_site_unique",
        "entry_schedules_collection_site_index",
        "entry_schedules_schedule_nonce_index",
        "entry_schedules_workflow_run_id_index",
        "entry_schedules_created_by_index",
        "entry_localization_field_states_entry_id_field_handle_unique",
        "entry_localization_field_states_origin_entry_id_is_outdated_index",
        "entry_localization_field_states_entry_id_is_outdated_index",
        "entry_localization_field_states_collection_site_index",
        "webhook_deliveries_job_id_index",
        "webhook_deliveries_endpoint_id_index",
        "webhook_deliveries_status_index",
        "webhook_deliveries_created_at_index",
        "agent_conversations_participant_index",
        "agent_conversations_updated_at_index",
        "agent_conversation_messages_conversation_id_id_index",
        "agent_conversation_messages_status_index",
        "entry_embeddings_entry_id_site_unique",
        "entry_embeddings_collection_site_status_index",
        "git_pending_mutations_batch_id_index",
        "git_pending_mutations_created_at_index",
        "git_pending_mutations_batch_id_id_index",
        "git_sync_runs_job_id_index",
        "git_sync_runs_status_index",
        "git_sync_runs_created_at_index",
        "git_sync_runs_triggered_by_user_id_index",
        "form_submissions_user_id_index",
        "form_submissions_form_handle_status_id_index",
        "form_submissions_form_handle_entry_id_status_id_index",
        "form_submissions_form_handle_created_at_index",
        "form_submission_files_submission_id_index",
        "form_submission_files_ephemeral_idx",
        "form_deliveries_submission_id_id_index",
        "form_submission_notes_submission_id_id_index",
        "form_submission_notes_user_id_index",
    ] {
        assert!(
            index_names.iter().any(|name| name == expected_index),
            "expected index `{expected_index}` to exist; found: {index_names:?}"
        );
    }

    assert!(
        !index_names
            .iter()
            .any(|name| name == "revisions_entry_id_index"),
        "redundant standalone `revisions_entry_id_index` should be removed"
    );
    assert!(
        !index_names.iter().any(|name| name == "jobs_queue_index"),
        "legacy single-column `jobs_queue_index` should not exist after upgrade migration"
    );

    Ok(())
}

#[laravel::test(app = db_test_app)]
async fn jobs_queue_id_index_migration_upgrades_legacy_0_1_5_schema_idempotently(
    app: Application,
) -> laravel::Result<()> {
    let conn = db::default_connection()?;

    // Simulate a `laravel-rust v0.1.5` `jobs` table that only had `jobs_queue_index (queue)`
    // and has not yet applied migration `2026_12_20_000011_add_jobs_queue_id_index`.
    conn.schema()
        .alter("jobs", |table| {
            table.drop_index("jobs_queue_id_index");
            table.index("queue");
        })
        .await?;
    db::query!(
        "DELETE FROM migrations WHERE migration = '2026_12_20_000011_add_jobs_queue_id_index'"
    )
    .delete()
    .await?;

    assert!(conn.schema().has_index("jobs", "jobs_queue_index").await?);
    assert!(!conn.schema().has_index("jobs", ["queue", "id"]).await?);

    // Running the real `migrate --force` command executes `2026_12_20_000011_add_jobs_queue_id_index`,
    // adding `(queue, id)` and dropping the legacy single-column index.
    app.command("migrate --force").await.assert_successful();

    assert!(conn.schema().has_index("jobs", ["queue", "id"]).await?);
    assert!(!conn.schema().has_index("jobs", "jobs_queue_index").await?);

    // Re-running migration `000011` a second time on an already-upgraded DB stays idempotent.
    db::query!(
        "DELETE FROM migrations WHERE migration = '2026_12_20_000011_add_jobs_queue_id_index'"
    )
    .delete()
    .await?;
    app.command("migrate --force").await.assert_successful();

    assert!(conn.schema().has_index("jobs", ["queue", "id"]).await?);
    assert!(!conn.schema().has_index("jobs", "jobs_queue_index").await?);

    Ok(())
}

#[laravel::test(app = db_test_app)]
async fn git_mutation_payloads_migration_is_idempotent(app: Application) -> laravel::Result<()> {
    let conn = db::default_connection()?;

    for col in [
        "operation",
        "content_base64",
        "content_storage_key",
        "content_sha256",
    ] {
        assert!(
            conn.schema().has_column("git_pending_mutations", col).await?,
            "expected column `{col}` on `git_pending_mutations`"
        );
    }

    // Re-running migration 000019 on an already-upgraded DB must be a safe no-op.
    db::query!(
        "DELETE FROM migrations WHERE migration = '2027_01_01_000019_add_git_mutation_payloads'"
    )
    .delete()
    .await?;
    app.command("migrate --force").await.assert_successful();

    for col in [
        "operation",
        "content_base64",
        "content_storage_key",
        "content_sha256",
    ] {
        assert!(conn.schema().has_column("git_pending_mutations", col).await?);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// 2. CRUD on User, Role, user_roles attachment & serialization safety
// ---------------------------------------------------------------------------

#[laravel::test(app = db_test_app)]
async fn user_role_crud_attachment_and_cascade_delete(_app: Application) -> laravel::Result<()> {
    let mut user = create!(User {
        name: "Ada Lovelace",
        email: "ada@stoke.test",
        password: "super-secret-password",
    })
    .await?;

    assert!(!user.is_super_admin);
    assert_eq!(user.email, "ada@stoke.test");

    // Secrets must never appear in serialized JSON/Inertia responses.
    let serialized = serde_json::to_value(&user)?;
    assert!(serialized.get("password").is_none());
    assert!(serialized.get("remember_token").is_none());
    assert_eq!(serialized["email"], "ada@stoke.test");

    update!(user {
        name: "Ada King",
        email_verified_at: laravel::now(),
    })
    .await?;
    assert_eq!(user.name, "Ada King");
    assert!(user.email_verified_at.is_some());

    let mut role = create!(Role {
        handle: "editor",
        title: "Content Editor",
        permissions: json!(["entries.view", "entries.edit:articles"]),
    })
    .await?;
    assert_eq!(
        role.permission_list(),
        vec![
            "entries.view".to_owned(),
            "entries.edit:articles".to_owned()
        ]
    );

    update!(role {
        title: "Senior Content Editor",
    })
    .await?;
    assert_eq!(role.title, "Senior Content Editor");

    // Attach and eager-load via `user_roles`.
    user.roles().attach(&role).await?;

    let hydrated = User::query()
        .with(User::roles)
        .find_or_fail(user.id)
        .await?;
    assert_eq!(hydrated.roles.len(), 1);
    assert_eq!(hydrated.roles[0].handle, "editor");

    // Verify cascade delete removes pivot rows when user is deleted.
    let user_id = user.id;
    user.delete().await?;
    assert!(User::find(user_id).await?.is_none());

    let pivot_count: i64 = db::query!("SELECT COUNT(*) FROM user_roles WHERE user_id = {user_id}")
        .scalar()
        .await?
        .unwrap_or(0);
    assert_eq!(pivot_count, 0);

    // Role itself still exists and can be deleted independently.
    let role_id = role.id;
    role.delete().await?;
    assert!(Role::find(role_id).await?.is_none());

    Ok(())
}

// ---------------------------------------------------------------------------
// 3. CRUD on McpToken, scope matching & revocation/expiration checks
// ---------------------------------------------------------------------------

#[laravel::test(app = db_test_app)]
async fn mcp_token_crud_scopes_expiration_and_revocation(app: Application) -> laravel::Result<()> {
    let owner = create!(User {
        name: "Agent Owner",
        email: "owner@stoke.test",
        password: "secret-password",
    })
    .await?;

    let secret_hash = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    let mut token = create!(McpToken {
        user_id: Some(owner.id),
        name: "CI Content Bot",
        token_hash: secret_hash,
        token_prefix: "stk_live_ab12",
        scopes: json!(["content:read", "entries.*", "media:*", ":*", ".*"]),
        expires_at: laravel::now().plus(2.hours()).timestamp(),
    })
    .await?;

    // Check schema defaults, Debug redaction, and JSON serialization safety.
    assert!(!token.draft_only);
    assert_eq!(token.rate_limit_rpm, 120);
    assert!(token.is_active());
    assert_eq!(token.token_hash.as_str(), secret_hash);

    let debug_output = format!("{token:?}");
    assert!(
        !debug_output.contains(secret_hash),
        "token_hash must be redacted in Debug output: {debug_output}"
    );
    assert!(
        debug_output.contains("TokenHash([redacted])"),
        "expected TokenHash([redacted]) in Debug output: {debug_output}"
    );

    // Lookup by `token_hash` works seamlessly with `&str`.
    let by_hash = McpToken::query()
        .filter(McpToken::token_hash.eq(secret_hash))
        .first_or_fail()
        .await?;
    assert_eq!(by_hash.id, token.id);

    let serialized = serde_json::to_value(&token)?;
    assert!(
        serialized.get("token_hash").is_none(),
        "token_hash must be skipped during serialization"
    );

    // Scope checks: exact, dot wildcard, colon wildcard, negative, and malformed wildcard rejection.
    assert!(token.has_scope("content:read"));
    assert!(!token.has_scope("content:write"));
    assert!(token.has_scope("entries.publish"));
    assert!(token.has_scope("media:upload"));
    assert!(!token.has_scope("users:delete"));
    assert!(!token.has_scope(":*"));
    assert!(!token.has_scope(".*"));
    assert!(!token.has_scope(":read"));
    assert!(!token.has_scope(".publish"));
    assert!(!token.has_scope("media::"));
    assert!(!token.has_scope("media: "));
    assert!(!token.has_scope("entries.."));
    assert!(!token.has_scope("entries. publish"));
    assert!(!token.has_scope(""));
    assert!(!token.has_scope("   "));

    // Time-travel past `expires_at` -> token becomes inactive.
    app.travel(3.hours());
    assert!(!token.is_active());

    // Extend expiration, then explicitly revoke.
    update!(token {
        expires_at: laravel::now().plus(1.days()).timestamp(),
        draft_only: true,
    })
    .await?;
    assert!(token.draft_only);
    assert!(token.is_active());

    update!(token {
        revoked_at: laravel::now().timestamp(),
    })
    .await?;
    assert!(!token.is_active());

    // Deleting owner sets `user_id` to NULL (FK `null_on_delete`).
    let token_id = token.id;
    owner.delete().await?;
    let reloaded = McpToken::find_or_fail(token_id).await?;
    assert!(reloaded.user_id.is_none());

    reloaded.delete().await?;
    assert!(McpToken::find(token_id).await?.is_none());

    Ok(())
}

// ---------------------------------------------------------------------------
// 4. CRUD on EditorialReview, Revision, and AuditLog
// ---------------------------------------------------------------------------

#[laravel::test(app = db_test_app)]
async fn editorial_review_revision_and_audit_log_crud(_app: Application) -> laravel::Result<()> {
    let author = create!(User {
        name: "Author One",
        email: "author@stoke.test",
        password: "secret-password",
    })
    .await?;

    let reviewer = create!(User {
        name: "Reviewer One",
        email: "reviewer@stoke.test",
        password: "secret-password",
    })
    .await?;

    // EditorialReview CRUD
    let mut review = create!(EditorialReview {
        entry_id: "01JFM202600000000000000001",
        collection: "articles",
        site: "en",
        workflow_run_id: "wf-run-001",
        author_id: Some(author.id),
        reviewer_id: Some(reviewer.id),
        notes: "Initial draft ready for review.",
    })
    .await?;
    assert_eq!(review.status, "pending");
    assert!(review.decided_at.is_none());

    update!(review {
        status: "approved",
        notes: "Looks great, approved to publish.",
        decided_at: laravel::now().timestamp(),
    })
    .await?;

    let loaded_review = EditorialReview::query()
        .with((EditorialReview::author, EditorialReview::reviewer))
        .find_or_fail(review.id)
        .await?;
    assert_eq!(loaded_review.status, "approved");
    assert!(loaded_review.decided_at.is_some());
    assert_eq!(
        loaded_review.author.as_ref().map(|u| u.email.as_str()),
        Some("author@stoke.test")
    );
    assert_eq!(
        loaded_review.reviewer.as_ref().map(|u| u.email.as_str()),
        Some("reviewer@stoke.test")
    );

    // Revision CRUD
    let revision = create!(Revision {
        entry_id: "01JFM202600000000000000001",
        collection: "articles",
        site: "en",
        content_hash: "blake3:abcdef1234567890",
        yaml_snapshot: "---\ntitle: Hello Stoke\nslug: hello-stoke\n---\nBody content.",
        author_id: Some(author.id),
        message: "Initial publish",
    })
    .await?;

    let revisions = Revision::query()
        .filter(Revision::entry_id.eq("01JFM202600000000000000001"))
        .with(Revision::author)
        .get()
        .await?;
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0].id, revision.id);
    assert_eq!(
        revisions[0].author.as_ref().map(|u| u.name.as_str()),
        Some("Author One")
    );

    // AuditLog CRUD
    let audit = create!(AuditLog {
        actor_type: "mcp",
        actor_id: "token:1",
        transport: "streamable_http",
        action: "entries.update",
        target_path: "content/collections/articles/hello-stoke.md",
        diff_summary: "Updated title and hero_image",
        before_hash: "hash-before",
        after_hash: "hash-after",
        outcome: "ok",
        duration_ms: 18_i64,
    })
    .await?;

    let found_audit = AuditLog::query()
        .filter(AuditLog::actor_type.eq("mcp") & AuditLog::action.eq("entries.update"))
        .first_or_fail()
        .await?;
    assert_eq!(found_audit.id, audit.id);
    assert_eq!(found_audit.duration_ms, Some(18));

    // Clean delete verification
    review.delete().await?;
    revision.delete().await?;
    audit.delete().await?;
    assert_eq!(EditorialReview::query().count().await?, 0);
    assert_eq!(Revision::query().count().await?, 0);
    assert_eq!(AuditLog::query().count().await?, 0);

    Ok(())
}

// ---------------------------------------------------------------------------
// 5. RBAC Permission Matching (Unit + DB-backed `User::can` / `has_role`)
// ---------------------------------------------------------------------------

#[laravel::test]
fn rbac_permission_matcher_handles_exact_scoped_and_wildcards() {
    // Exact unscoped match
    assert!(User::permission_matches(
        "entries.publish",
        "entries.publish",
        None
    ));
    assert!(User::permission_matches(
        "entries.publish",
        "entries.publish",
        Some("articles")
    ));
    assert!(!User::permission_matches(
        "entries.edit",
        "entries.publish",
        None
    ));

    // Exact scoped match
    assert!(User::permission_matches(
        "entries.publish:articles",
        "entries.publish",
        Some("articles")
    ));
    assert!(!User::permission_matches(
        "entries.publish:articles",
        "entries.publish",
        Some("pages")
    ));
    assert!(!User::permission_matches(
        "entries.publish:articles",
        "entries.publish",
        None
    ));

    // Global wildcard
    assert!(User::permission_matches(
        "*",
        "entries.publish",
        Some("articles")
    ));
    assert!(User::permission_matches("*", "users.delete", None));

    // Namespace wildcard
    assert!(User::permission_matches(
        "entries.*",
        "entries.publish",
        Some("articles")
    ));
    assert!(User::permission_matches("entries.*", "entries.view", None));
    assert!(!User::permission_matches("entries.*", "assets.view", None));
    assert!(!User::permission_matches(
        "entries.*",
        "entries_archive.view",
        None
    ));

    // Scoped namespace wildcard
    assert!(User::permission_matches(
        "entries.*:articles",
        "entries.publish",
        Some("articles")
    ));
    assert!(User::permission_matches(
        "entries.*:articles",
        "entries.edit",
        Some("articles")
    ));
    assert!(!User::permission_matches(
        "entries.*:articles",
        "entries.publish",
        Some("pages")
    ));
    assert!(!User::permission_matches(
        "entries.*:articles",
        "entries.publish",
        None
    ));
    assert!(!User::permission_matches(
        "entries.*:articles",
        "assets.upload",
        Some("articles")
    ));

    // Empty, whitespace, colon-injection, and malformed dot-segment inputs never match.
    assert!(!User::permission_matches("", "entries.view", None));
    assert!(!User::permission_matches("   ", "entries.view", None));
    assert!(!User::permission_matches("entries.view", "", None));
    assert!(!User::permission_matches("entries.view", "   ", None));
    assert!(!User::permission_matches(
        "entries.*:pages",
        "entries.publish:articles",
        Some("pages")
    ));
    assert!(!User::permission_matches(
        "entries.*",
        "entries.publish",
        Some("   ")
    ));
    assert!(!User::permission_matches(".*", ".foo", None));
    assert!(!User::permission_matches(".*", "foo", None));
    assert!(!User::permission_matches("entries.*", "entries..", None));
    assert!(!User::permission_matches("entries.*", "entries. ", None));
    assert!(!User::permission_matches("*", ".foo", None));
    assert!(!User::permission_matches("*", "entries..", None));
    assert!(!User::permission_matches(
        "entries.publish:",
        "entries.publish",
        None
    ));
}

#[laravel::test(app = db_test_app)]
async fn user_rbac_checks_scoped_wildcard_and_super_admin(
    _app: Application,
) -> laravel::Result<()> {
    let articles_editor = create!(Role {
        handle: "articles_editor",
        title: "Articles Editor",
        permissions: json!(["entries.view", "entries.publish:articles", "entries.*:news"]),
    })
    .await?;

    let global_entries_role = create!(Role {
        handle: "entries_manager",
        title: "Entries Manager",
        permissions: json!(["entries.*"]),
    })
    .await?;

    let editor = create!(User {
        name: "Sam Editor",
        email: "sam@stoke.test",
        password: "secret-password",
    })
    .await?;
    editor.roles().attach(&articles_editor).await?;

    // Unloaded roles (queries DB)
    assert!(editor.has_role("articles_editor").await?);
    assert!(!editor.has_role("entries_manager").await?);
    assert!(editor.can("entries.publish", Some("articles")).await?);
    assert!(!editor.can("entries.publish", Some("pages")).await?);
    assert!(editor.can("entries.delete", Some("news")).await?);
    assert!(!editor.can("entries.delete", Some("articles")).await?);
    assert!(editor.can("entries.view", None).await?);
    assert!(editor.can("entries.view", Some("pages")).await?);
    assert!(!editor.can("users.manage", None).await?);

    // Eager-loaded roles (uses in-memory roles without panicking)
    let eager_editor = User::query()
        .with(User::roles)
        .find_or_fail(editor.id)
        .await?;
    assert!(eager_editor.has_role("articles_editor").await?);
    assert!(!eager_editor.has_role("admin").await?);
    assert!(
        eager_editor
            .can("entries.publish", Some("articles"))
            .await?
    );
    assert!(!eager_editor.can("entries.publish", Some("pages")).await?);

    // Wildcard `"entries.*"` role grants across collections but not other namespaces.
    let manager = create!(User {
        name: "Pat Manager",
        email: "pat@stoke.test",
        password: "secret-password",
    })
    .await?;
    manager.roles().attach(&global_entries_role).await?;
    assert!(manager.can("entries.publish", Some("pages")).await?);
    assert!(manager.can("entries.delete", Some("articles")).await?);
    assert!(!manager.can("roles.delete", None).await?);

    // Super-admin bypasses all permission checks even with zero roles attached.
    let super_admin = create!(User {
        name: "Root Admin",
        email: "root@stoke.test",
        password: "secret-password",
        is_super_admin: true,
    })
    .await?;
    assert!(super_admin.is_super_admin);
    assert!(super_admin.can("entries.publish", Some("articles")).await?);
    assert!(super_admin.can("system.nuke", None).await?);
    assert!(!super_admin.can("", None).await?);
    assert!(!super_admin.can("   ", None).await?);
    assert!(!super_admin.can("entries.publish", Some("")).await?);
    assert!(!super_admin.can("entries.publish", Some("   ")).await?);
    assert!(
        !super_admin
            .can("entries.publish:articles", Some("pages"))
            .await?
    );
    assert!(!super_admin.has_role("articles_editor").await?);

    Ok(())
}

// ---------------------------------------------------------------------------
// 6. SQLite FTS5 Insert, MATCH, Porter Stemming & BM25 Ranking
// ---------------------------------------------------------------------------

#[derive(Debug, db::FromRow)]
struct FtsMatch {
    entry_id: String,
    collection: String,
    site: String,
    title: String,
    rank: f64,
}

#[laravel::test(app = db_test_app)]
async fn sqlite_fts5_insert_match_and_bm25_query(_app: Application) -> laravel::Result<()> {
    let docs = [
        (
            "01JFM000000000000000000001",
            "articles",
            "en",
            "Building Flat-File CMS Engines in Rust",
            "building-flat-file-cms-rust",
            "Stoke builds blazing fast Rust sites with MiniJinja templates and SQLite FTS5 search.",
        ),
        (
            "01JFM000000000000000000002",
            "articles",
            "en",
            "Design Systems Guide",
            "design-systems-guide",
            "A practical overview of typography and color tokens, plus a brief mention of Rust.",
        ),
        (
            "01JFM000000000000000000003",
            "pages",
            "en",
            "About Our Studio",
            "about",
            "We craft editorial experiences for independent publishers.",
        ),
    ];

    for (entry_id, collection, site, title, slug, body_text) in docs {
        db::query!(
            "INSERT INTO content_fts (entry_id, collection, site, title, slug, body_text) \
             VALUES ({entry_id}, {collection}, {site}, {title}, {slug}, {body_text})"
        )
        .insert()
        .await?;
    }

    // BM25 ranking: entry #1 mentions Rust in title, slug, and body so it must outrank entry #2.
    let q = "rust";
    let results: Vec<FtsMatch> = db::query!(
        "SELECT entry_id, collection, site, title, bm25(content_fts) AS rank \
         FROM content_fts \
         WHERE content_fts MATCH {q} \
         ORDER BY bm25(content_fts)"
    )
    .select_as()
    .await?;

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].entry_id, "01JFM000000000000000000001");
    assert_eq!(results[0].collection, "articles");
    assert_eq!(results[0].site, "en");
    assert_eq!(results[1].entry_id, "01JFM000000000000000000002");
    assert!(
        results[0].rank < results[1].rank,
        "SQLite bm25() returns more negative scores for better matches: {} vs {}",
        results[0].rank,
        results[1].rank
    );

    // Porter stemmer verification: querying "build" matches "Building" / "builds".
    let stemmed_query = "build";
    let stemmed: Vec<FtsMatch> = db::query!(
        "SELECT entry_id, collection, site, title, bm25(content_fts) AS rank \
         FROM content_fts \
         WHERE content_fts MATCH {stemmed_query} \
         ORDER BY bm25(content_fts)"
    )
    .select_as()
    .await?;
    assert_eq!(stemmed.len(), 1);
    assert_eq!(stemmed[0].title, "Building Flat-File CMS Engines in Rust");

    Ok(())
}

#[laravel::test(app = db_test_app)]
async fn maintenance_prune_uses_chunk_by_id_is_scheduled_daily_and_search_reindex_syncs_fts(
    app: Application,
) -> laravel::Result<()> {
    use app::console::{MaintenancePruneReport, SearchReindexReport};
    use app::models::{DraftAutosave, WebhookDelivery};
    use laravel::time::Dates as _;

    // 1. Verify `with_schedule` registers daily `maintenance:prune` in `schedule:list`.
    app.command("schedule:list")
        .await
        .assert_successful()
        .assert_output_contains("maintenance:prune");

    // 2. Seed aged and fresh rows across `draft_autosaves`, `webhook_deliveries`, and `audit_logs`.
    let user = create!(User {
        name: "Prune Tester",
        email: "prune@fieldnotes.dev",
        password: "StrongPrunePassword2026!",
        is_super_admin: true,
    })
    .await?;

    let old_45d = laravel::now().minus(45.days()).timestamp();
    let old_120d = laravel::now().minus(120.days()).timestamp();
    let recent_1d = laravel::now().minus(1.days()).timestamp();

    // 5 expired autosaves (45d old) + 2 recent autosaves (1d old).
    for i in 0..5 {
        let entry_id = format!("01JPRUNEAUTOOLD0000000000{i}");
        let ts = old_45d.to_string();
        let uid = user.id;
        db::query!(
            "INSERT INTO draft_autosaves (entry_id, collection, site, user_id, payload_json, content_hash, created_at, updated_at) \
             VALUES ({entry_id}, 'articles', 'default', {uid}, '{{}}', 'hash', {ts}, {ts})"
        )
        .insert()
        .await?;
    }
    for i in 0..2 {
        let entry_id = format!("01JPRUNEAUTONEW0000000000{i}");
        let ts = recent_1d.to_string();
        let uid = user.id;
        db::query!(
            "INSERT INTO draft_autosaves (entry_id, collection, site, user_id, payload_json, content_hash, created_at, updated_at) \
             VALUES ({entry_id}, 'articles', 'default', {uid}, '{{}}', 'hash', {ts}, {ts})"
        )
        .insert()
        .await?;
    }

    // 4 expired webhook deliveries (45d old) + 1 recent delivery (1d old).
    for i in 0..4 {
        let delivery_id = format!("01JPRUNEWHOLD000000000000{i}");
        let ts = old_45d.to_string();
        db::query!(
            "INSERT INTO webhook_deliveries (delivery_id, endpoint_id, event, status, attempts, dispatched_at, created_at, updated_at) \
             VALUES ({delivery_id}, 'deploy', 'entry.published', 'delivered', 1, {ts}, {ts}, {ts})"
        )
        .insert()
        .await?;
    }
    {
        let ts = recent_1d.to_string();
        db::query!(
            "INSERT INTO webhook_deliveries (delivery_id, endpoint_id, event, status, attempts, dispatched_at, created_at, updated_at) \
             VALUES ('01JPRUNEWHNEW0000000000001', 'deploy', 'entry.published', 'delivered', 1, {ts}, {ts}, {ts})"
        )
        .insert()
        .await?;
    }

    // 5 aged audit logs (120d old) + 2 recent audit logs (1d old).
    for i in 0..5 {
        let ts = old_120d.to_string();
        let summary = format!("old-audit-{i}");
        db::query!(
            "INSERT INTO audit_logs (actor_type, action, diff_summary, outcome, created_at) \
             VALUES ('system', 'test.old', {summary}, 'ok', {ts})"
        )
        .insert()
        .await?;
    }
    for i in 0..2 {
        let ts = recent_1d.to_string();
        let summary = format!("new-audit-{i}");
        db::query!(
            "INSERT INTO audit_logs (actor_type, action, diff_summary, outcome, created_at) \
             VALUES ('system', 'test.new', {summary}, 'ok', {ts})"
        )
        .insert()
        .await?;
    }

    // 3. Dry-run with `--chunk-size 2` scans multiple chunks without deleting anything.
    let dry_res = app
        .command(
            "maintenance:prune --autosaves-days 30 --webhooks-days 30 --audit-days 90 --chunk-size 2 --dry-run --json",
        )
        .await;
    dry_res.assert_successful();
    let dry_report: MaintenancePruneReport =
        serde_json::from_str(dry_res.output()).expect("parse dry-run prune json");
    assert!(dry_report.ok);
    assert!(dry_report.dry_run);
    assert_eq!(dry_report.draft_autosaves.rows, 5);
    assert_eq!(dry_report.draft_autosaves.chunks, 3);
    assert_eq!(dry_report.webhook_deliveries.rows, 4);
    assert_eq!(dry_report.webhook_deliveries.chunks, 2);
    assert_eq!(dry_report.audit_logs.rows, 5);
    assert_eq!(dry_report.audit_logs.chunks, 3);
    assert_eq!(DraftAutosave::query().count().await?, 7);
    assert_eq!(WebhookDelivery::query().count().await?, 5);
    assert_eq!(AuditLog::query().count().await?, 7);

    // 4. Live prune deletes strictly expired rows across multiple `chunk_by_id` pages and preserves recent rows.
    let live_res = app
        .command(
            "maintenance:prune --autosaves-days 30 --webhooks-days 30 --audit-days 90 --chunk-size 2 --json",
        )
        .await;
    live_res.assert_successful();
    let live_report: MaintenancePruneReport =
        serde_json::from_str(live_res.output()).expect("parse live prune json");
    assert!(live_report.ok);
    assert!(!live_report.dry_run);
    assert_eq!(live_report.draft_autosaves.rows, 5);
    assert_eq!(live_report.webhook_deliveries.rows, 4);
    assert_eq!(live_report.audit_logs.rows, 5);

    assert_eq!(DraftAutosave::query().count().await?, 2);
    assert_eq!(WebhookDelivery::query().count().await?, 1);
    assert_eq!(AuditLog::query().count().await?, 2);

    // 5. Verify isolated `search:reindex` runs cleanly and synchronizes `content_fts`.
    let reindex_res = app.command("search:reindex --json").await;
    reindex_res.assert_successful();
    let reindex_report: SearchReindexReport =
        serde_json::from_str(reindex_res.output()).expect("parse reindex json");
    assert!(reindex_report.ok);
    assert!(reindex_report.sql_fts_synced);

    Ok(())
}

#[tokio::test]
async fn maintenance_prune_honors_laravel_env_retention_and_fails_closed_on_invalid_values() {
    use app::console::MaintenancePruneReport;
    use laravel::time::Dates as _;
    use tempfile::TempDir;

    // 1. `STOKE_PRUNE_AUDIT_LOGS_DAYS=0` provided via Laravel `Env` (`.env` / `.with_env`) must
    //    disable audit-log deletion even when no CLI `--audit-days` flag is passed.
    let dir_zero = TempDir::new().expect("temp dir");
    let app_zero = app::app::configure_with_root(dir_zero.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1wcnVuZS1lbnYta2V5LTMyYnl0ZXM=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("STOKE_PRUNE_AUDIT_LOGS_DAYS", "0"),
        ])
        .create();
    app_zero
        .command("migrate --force")
        .await
        .assert_successful();

    app_zero
        .scope(async || {
            let old_180d = laravel::now().minus(180.days()).timestamp().to_string();
            db::query!(
                "INSERT INTO audit_logs (actor_type, action, diff_summary, outcome, created_at) \
                 VALUES ('system', 'compliance.keep', 'must not be deleted', 'ok', {old_180d})"
            )
            .insert()
            .await
            .expect("insert old audit log");
        })
        .await;

    let zero_res = app_zero.command("maintenance:prune --json").await;
    zero_res.assert_successful();
    let zero_report: MaintenancePruneReport =
        serde_json::from_str(zero_res.output()).expect("parse zero prune json");
    assert_eq!(zero_report.audit_logs.retention_days, 0);
    assert_eq!(zero_report.audit_logs.rows, 0);

    app_zero
        .scope(async || {
            assert_eq!(
                AuditLog::query().count().await.expect("count audit_logs"),
                1,
                "STOKE_PRUNE_AUDIT_LOGS_DAYS=0 from Laravel Env must preserve aged audit logs"
            );
        })
        .await;

    // 2. Malformed retention env value must fail closed (exit code 1) and delete zero rows.
    let dir_bad = TempDir::new().expect("temp dir");
    let app_bad = app::app::configure_with_root(dir_bad.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1wcnVuZS1iYWQta2V5LTMyYnl0ZXM=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("STOKE_PRUNE_AUDIT_LOGS_DAYS", "never"),
        ])
        .create();
    app_bad.command("migrate --force").await.assert_successful();

    app_bad
        .scope(async || {
            let old_180d = laravel::now().minus(180.days()).timestamp().to_string();
            db::query!(
                "INSERT INTO audit_logs (actor_type, action, diff_summary, outcome, created_at) \
                 VALUES ('system', 'compliance.keep', 'must survive bad env', 'ok', {old_180d})"
            )
            .insert()
            .await
            .expect("insert old audit log");
        })
        .await;

    let bad_res = app_bad.command("maintenance:prune").await;
    bad_res.assert_exit_code(1);
    assert!(
        bad_res
            .error_output()
            .contains("STOKE_PRUNE_AUDIT_LOGS_DAYS"),
        "expected invalid env error on stderr, got: {:?}",
        bad_res.error_output()
    );

    app_bad
        .scope(async || {
            assert_eq!(
                AuditLog::query().count().await.expect("count audit_logs"),
                1,
                "malformed retention env must fail closed without deleting audit logs"
            );
        })
        .await;
}
