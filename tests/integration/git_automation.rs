//! Integration tests for Wave 2 (`T9.3`, `T9.4`) — durable `GitSyncJob`, burst coalescing,
//! multi-author `Co-authored-by:` attribution, trailing-edge follow-up, local bare-remote push,
//! non-fast-forward `rebase --abort` conflict handling, zero credential leakage in SQL, CLI
//! commands (`git:status`, `git:sync`, `git:push`), and `maintenance:prune` for `git_sync_runs`.

use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;

use app::console::{GitStatusCliReport, GitSyncCliReport, MaintenancePruneReport};
use app::events::GitSyncUpdated;
use app::models::{GitPendingMutation, GitSyncRun};
use app::services::git_automation::{
    GitAutomationOverrides, GitAutomationService, GitSyncMode, GitSyncTrigger,
};
use app::state::AppState;
use laravel::Application;
use laravel::broadcast;
use laravel::db;
use laravel::model::create;
use laravel::testing::prelude::*;
use laravel::time::ToSpan;
use stoke_git::{GitAuthSecrets, GitAuthor};
use tempfile::TempDir;

fn git_cmd(root: &Path, args: &[&str]) -> String {
    let output = StdCommand::new("git")
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "user.name=Init Bot", "-c", "user.email=init@stoke.test"])
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_file(root: &Path, rel: &str, body: &str) {
    let abs = root.join(rel);
    if let Some(parent) = abs.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&abs, body).unwrap();
}

fn build_git_workspace(auto_push: bool, delay_secs: u64, bot_name: Option<&str>) -> (TempDir, TempDir) {
    let bare = TempDir::new().expect("bare remote temp dir");
    git_cmd(bare.path(), &["init", "--bare", "-b", "main"]);

    let work = TempDir::new().expect("workspace temp dir");
    let root = work.path();
    git_cmd(root, &["init", "-b", "main"]);

    let bot_block = match bot_name {
        Some(name) => format!("    bot_name: \"{name}\"\n    bot_email: \"stoke-bot@fieldnotes.dev\"\n"),
        None => String::new(),
    };

    write_file(
        root,
        "config/stoke.yaml",
        &format!(
            r#"
brand:
  name: Fieldnotes
sites:
  - handle: default
    name: Fieldnotes
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
git:
  enabled: true
  branch: main
  remote: origin
  auto_commit: true
  auto_push: {auto_push}
  queue:
    enabled: true
    dispatch_delay_seconds: {delay_secs}
  conflict_strategy: rebase_or_fail
  auth:
    method: pat
{bot_block}"#
        ),
    );
    write_file(
        root,
        "blueprints/collections/articles/article.yaml",
        "handle: article\nnamespace: collections/articles\ntitle: Article\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
    );
    write_file(
        root,
        "content/collections/articles/hello.md",
        "---\nid: 01JART00000000000000000001\nblueprint: article\ntitle: Hello\nslug: hello\nstatus: published\n---\nLine 1.\n",
    );

    git_cmd(root, &["add", "."]);
    git_cmd(root, &["commit", "-m", "chore: initial site"]);
    let bare_url = bare.path().to_string_lossy().into_owned();
    git_cmd(root, &["remote", "add", "origin", &bare_url]);
    git_cmd(root, &["push", "-u", "origin", "main"]);

    (bare, work)
}

fn git_queue_app(
    root: &Path,
    secrets_token: Option<&str>,
    queue_connection: &str,
) -> Application {
    let automation = GitAutomationService::new();
    let mut secrets = GitAuthSecrets::default();
    if let Some(tok) = secrets_token {
        secrets = secrets.with_token(tok);
    }
    automation.set_overrides(GitAutomationOverrides {
        allow_local_remotes_for_tests: true,
        github_client_override: None,
        secrets_override: Some(secrets),
    });

    app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1naXQtYXV0b21hdGlvbi1rZXktMzI=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("QUEUE_CONNECTION", queue_connection),
            ("CACHE_STORE", "database"),
        ])
        .with_services(move |services| {
            services.instance(automation);
        })
        .create()
}

#[laravel::test]
async fn burst_coalescing_multi_author_push_unique_absorption_and_zero_secret_leakage()
-> laravel::Result<()> {
    let (bare, work) = build_git_workspace(true, 0, Some("Stoke Bot"));
    let secret_token = "github_pat_neverLeakThisIntoJobsOrSql1234567890";
    let app = git_queue_app(work.path(), Some(secret_token), "database");
    app.command("migrate --force").await.assert_successful();

    let broadcasts = app
        .scope(async || {
            let broadcasts = broadcast::fake();
            let state = laravel::resolve::<AppState>().await?;

            // Simulate a burst of 3 rapid saves by 2 human editors + 1 MCP agent.
            write_file(
                work.path(),
                "content/collections/articles/first.md",
                "---\nid: 01JART00000000000000000002\nblueprint: article\ntitle: First\nslug: first\nstatus: published\n---\nBody 1.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/first.md".to_owned()],
                    "articles",
                    "create",
                    "first",
                    &GitAuthor::mcp_agent(Some("Claude Studio")),
                )
                .await;

            write_file(
                work.path(),
                "content/collections/articles/second.md",
                "---\nid: 01JART00000000000000000003\nblueprint: article\ntitle: Second\nslug: second\nstatus: published\n---\nBody 2.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/second.md".to_owned()],
                    "articles",
                    "create",
                    "second",
                    &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
                )
                .await;

            write_file(
                work.path(),
                "content/collections/articles/third.md",
                "---\nid: 01JART00000000000000000004\nblueprint: article\ntitle: Third\nslug: third\nstatus: published\n---\nBody 3.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/third.md".to_owned()],
                    "articles",
                    "create",
                    "third",
                    &GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev"),
                )
                .await;

            // `unique_for` absorbed the 2nd & 3rd dispatches into ONE queued job and ONE `git_sync_runs` row.
            let job_payloads: Vec<String> = db::query!("SELECT payload FROM jobs")
                .select_as::<(String,)>()
                .await?
                .into_iter()
                .map(|(p,)| p)
                .collect();
            assert_eq!(job_payloads.len(), 1, "burst should coalesce to 1 queued job");
            assert!(
                !job_payloads[0].contains(secret_token),
                "Git secret MUST NEVER be serialized into jobs.payload"
            );

            let pending_count = GitPendingMutation::query().count().await?;
            assert_eq!(pending_count, 3, "all 3 mutations persisted for attribution");

            let queued_runs = GitSyncRun::query().get().await?;
            assert_eq!(queued_runs.len(), 1);
            assert_eq!(queued_runs[0].status, "queued");

            Ok::<_, laravel::Error>(broadcasts)
        })
        .await?;

    // Drain the `git` queue with a real Laravel queue worker.
    app.command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    // Verify ONE coalesced commit landed on BOTH local HEAD and bare remote with proper author,
    // bot committer, and Co-authored-by trailers!
    let log_info = git_cmd(work.path(), &["log", "-1", "--format=%an|%ae|%cn|%ce%n%B"]);
    assert!(
        log_info.starts_with("Theo Brennan|theo@fieldnotes.dev|Stoke Bot|stoke-bot@fieldnotes.dev\n"),
        "unexpected author/committer header: {log_info}"
    );
    assert!(
        log_info.contains("Co-authored-by: Elena Vance <elena@fieldnotes.dev>"),
        "missing Elena Co-authored-by trailer: {log_info}"
    );
    assert!(
        log_info.contains("Co-authored-by: Claude Studio <mcp@stoke.local>"),
        "missing MCP Co-authored-by trailer: {log_info}"
    );
    assert!(
        !log_info.contains("Co-authored-by: Theo Brennan"),
        "primary author should not be duplicated as co-author: {log_info}"
    );

    let local_head = git_cmd(work.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    let bare_head = git_cmd(bare.path(), &["rev-parse", "refs/heads/main"])
        .trim()
        .to_owned();
    assert_eq!(local_head, bare_head, "commit must be pushed to bare remote");

    // Verify SQL state & Reverb broadcast.
    app.scope(async || {
        assert_eq!(
            GitPendingMutation::query().count().await?,
            0,
            "claimed mutations deleted after successful commit"
        );
        let runs = GitSyncRun::query().get().await?;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "pushed");
        assert_eq!(runs[0].commits_pushed, 1);
        assert_eq!(runs[0].commit_hash.as_deref(), Some(local_head.as_str()));
        assert!(runs[0].completed_at.is_some());
        assert!(runs[0].error_message.is_none());

        broadcasts.assert_broadcasted_where::<GitSyncUpdated>(|b| {
            !b.queued
                && b.channels == ["private-cp.git"]
                && b.payload["status"] == "pushed"
                && b.payload["commitsPushed"] == 1
        });
        Ok::<_, laravel::Error>(())
    })
    .await?;

    Ok(())
}

#[laravel::test]
async fn trailing_edge_follow_up_dispatches_when_unclaimed_mutations_arrive_mid_flight()
-> laravel::Result<()> {
    let (_bare, work) = build_git_workspace(true, 0, None);
    let app = git_queue_app(work.path(), Some("github_pat_trailing1234567890123456"), "database");
    app.command("migrate --force").await.assert_successful();

    // Seed a push-only manual job AND an unclaimed pending mutation (simulating an edit arriving
    // while a push job is running). When the push job finishes (`JobProcessed`), the listener must
    // detect the unclaimed `git_pending_mutations` row and automatically schedule a follow-up `GitSyncJob`!
    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let automation = laravel::resolve::<GitAutomationService>().await?;

        // Create an uncommitted file + unclaimed mutation row directly.
        write_file(
            work.path(),
            "content/collections/articles/midflight.md",
            "---\nid: 01JART00000000000000000009\nblueprint: article\ntitle: Midflight\nslug: midflight\nstatus: published\n---\nArrived mid-flight.\n",
        );
        db::transaction(async |_tx| {
            create!(GitPendingMutation {
                batch_id: None,
                path: "content/collections/articles/midflight.md".to_owned(),
                collection: "articles".to_owned(),
                action: "create".to_owned(),
                slug: "midflight".to_owned(),
                author_name: "Midflight Editor".to_owned(),
                author_email: "mid@fieldnotes.dev".to_owned(),
                actor_type: "cp_user".to_owned(),
            })
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

        // Enqueue a push-only job (does NOT consume `git_pending_mutations`).
        let dispatch = automation
            .dispatch_manual_push(&state, GitSyncMode::PushOnly, None)
            .await
            .expect("dispatch push_only");
        assert!(dispatch.queued);
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Run job #1 (`GitManualPushJob` push-only). Its `JobProcessed` listener must queue job #2 (`GitSyncJob`)!
    app.command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    app.scope(async || {
        let remaining_jobs: i64 = db::query!("SELECT COUNT(*) FROM jobs")
            .scalar()
            .await?
            .unwrap_or(0);
        assert_eq!(
            remaining_jobs, 1,
            "trailing-edge listener must enqueue follow-up GitSyncJob for unclaimed mutation"
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Run job #2 (`GitSyncJob`) -> commits & pushes `midflight.md` cleanly!
    app.command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    let log_subject = git_cmd(work.path(), &["log", "-1", "--format=%s"]);
    assert_eq!(log_subject.trim(), "content(articles): create midflight");
    Ok(())
}

#[laravel::test]
async fn conflict_aborts_rebase_cleanly_records_conflict_status_and_does_not_retry()
-> laravel::Result<()> {
    let (bare, work) = build_git_workspace(true, 0, None);
    let app = git_queue_app(work.path(), Some("github_pat_conflict1234567890123456"), "database");
    app.command("migrate --force").await.assert_successful();

    // Advance bare remote on the exact same line of `hello.md`.
    let dev = TempDir::new().unwrap();
    let bare_url = bare.path().to_string_lossy().into_owned();
    git_cmd(dev.path(), &["clone", &bare_url, "."]);
    write_file(
        dev.path(),
        "content/collections/articles/hello.md",
        "---\nid: 01JART00000000000000000001\nblueprint: article\ntitle: Remote Title\nslug: hello\nstatus: published\n---\nRemote line 1.\n",
    );
    git_cmd(dev.path(), &["add", "."]);
    git_cmd(dev.path(), &["commit", "-m", "dev conflicting edit"]);
    git_cmd(dev.path(), &["push", "origin", "main"]);

    // Queue a conflicting CMS edit via `auto_commit_if_enabled`.
    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        write_file(
            work.path(),
            "content/collections/articles/hello.md",
            "---\nid: 01JART00000000000000000001\nblueprint: article\ntitle: CMS Title\nslug: hello\nstatus: published\n---\nCMS line 1.\n",
        );
        state
            .auto_commit_if_enabled(
                &["content/collections/articles/hello.md".to_owned()],
                "articles",
                "update",
                "hello",
                &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
            )
            .await;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Worker executes the job once, detects non-retryable conflict, aborts rebase cleanly, and marks terminal!
    app.command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    // Worktree MUST remain conflict-marker free!
    let disk_content =
        fs::read_to_string(work.path().join("content/collections/articles/hello.md")).unwrap();
    assert!(!disk_content.contains("<<<<<<<"), "conflict markers leaked: {disk_content}");
    assert!(!work.path().join(".git/rebase-merge").exists());

    app.scope(async || {
        // Queue is empty (terminal failure — NOT requeued for futile retries).
        let pending_jobs: i64 = db::query!("SELECT COUNT(*) FROM jobs")
            .scalar()
            .await?
            .unwrap_or(0);
        assert_eq!(pending_jobs, 0, "terminal conflict must not be retried");

        let runs = GitSyncRun::query().get().await?;
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, "conflict");
        assert_eq!(runs[0].error_code.as_deref(), Some("rebase_conflict"));
        assert!(runs[0].completed_at.is_some());
        let conflicted: Vec<String> = serde_json::from_str(
            runs[0].conflicted_files.as_deref().expect("conflicted_files JSON"),
        )
        .unwrap();
        assert_eq!(conflicted, vec!["content/collections/articles/hello.md"]);
        assert!(
            !runs[0]
                .error_message
                .as_deref()
                .unwrap_or("")
                .contains("github_pat_conflict")
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    Ok(())
}

#[laravel::test]
async fn cli_git_status_sync_push_and_prune_git_sync_runs_work_end_to_end() -> laravel::Result<()> {
    let (bare, work) = build_git_workspace(true, 0, None);
    let app = git_queue_app(work.path(), Some("github_pat_cliSecret1234567890123456"), "sync");
    app.command("migrate --force").await.assert_successful();

    // 1. `stoke git:status --json` reports repo, remote, secret presence, and zero raw secrets.
    let status_out = app.command("git:status --json").await;
    status_out.assert_successful();
    assert!(
        !status_out.output().contains("github_pat_cliSecret"),
        "git:status must never print raw tokens"
    );
    let status_report: GitStatusCliReport =
        serde_json::from_str(status_out.output()).expect("parse git:status JSON");
    assert!(status_report.ok);
    assert!(status_report.summary.is_repo);
    assert!(status_report.secrets.token_configured);
    assert!(!status_report.secrets.ssh_private_key_configured);

    // 2. Edit a file directly on disk, run `stoke git:sync --commit-only --json`, then `stoke git:push --json`.
    write_file(
        work.path(),
        "content/collections/articles/cli-post.md",
        "---\nid: 01JART00000000000000000010\nblueprint: article\ntitle: CLI Post\nslug: cli-post\nstatus: published\n---\nFrom CLI.\n",
    );
    let commit_out = app.command("git:sync --commit-only --json").await;
    commit_out.assert_successful();
    let commit_report: GitSyncCliReport =
        serde_json::from_str(commit_out.output()).expect("parse git:sync JSON");
    assert!(commit_report.ok);
    assert_eq!(commit_report.status, "committed");
    assert_eq!(
        commit_report.committed_files,
        vec!["content/collections/articles/cli-post.md"]
    );

    let push_out = app.command("git:push --json").await;
    push_out.assert_successful();
    let push_report: GitSyncCliReport =
        serde_json::from_str(push_out.output()).expect("parse git:push JSON");
    assert!(push_report.ok);
    assert_eq!(push_report.status, "pushed");
    assert_eq!(push_report.commits_pushed, 1);

    let local_head = git_cmd(work.path(), &["rev-parse", "HEAD"]).trim().to_owned();
    let bare_head = git_cmd(bare.path(), &["rev-parse", "refs/heads/main"])
        .trim()
        .to_owned();
    assert_eq!(local_head, bare_head);

    // 3. Seed an old `git_sync_runs` row (> 45 days old) and verify `maintenance:prune` prunes ONLY the old row.
    app.scope(async || {
        let old_ts = laravel::now().minus(45.days()).timestamp();
        let row = create!(GitSyncRun {
            run_id: ulid::Ulid::generate().to_string(),
            job_id: None,
            trigger: GitSyncTrigger::Cli.as_str().to_owned(),
            mode: GitSyncMode::PushOnly.as_str().to_owned(),
            status: "pushed".to_owned(),
            remote: "origin".to_owned(),
            branch: "main".to_owned(),
            target_branch: None,
            commit_hash: Some(local_head.clone()),
            commits_pushed: 1,
            pr_url: None,
            pr_number: None,
            conflicted_files: None,
            triggered_by_user_id: None,
            attempts: 1,
            duration_ms: Some(12),
            error_code: None,
            error_message: None,
            dispatched_at: old_ts,
            completed_at: Some(old_ts),
        })
        .await?;
        let row_id = row.id;
        db::query!("UPDATE git_sync_runs SET created_at = {old_ts} WHERE id = {row_id}")
            .update()
            .await?;
        Ok::<_, laravel::Error>(())
    })
    .await?;

    let prune_out = app
        .command("maintenance:prune --git-syncs-days 30 --json")
        .await;
    prune_out.assert_successful();
    let prune_report: MaintenancePruneReport =
        serde_json::from_str(prune_out.output()).expect("parse maintenance:prune JSON");
    assert!(prune_report.ok);
    assert!(prune_report.git_sync_runs.table_present);
    assert_eq!(prune_report.git_sync_runs.rows, 1);

    Ok(())
}

#[laravel::test]
async fn queue_disabled_commits_sync_drops_poison_paths_and_worker_health_respects_delay()
-> laravel::Result<()> {
    let (_bare, work) = build_git_workspace(true, 300, None);
    // Explicitly disable `git.queue.enabled: false` while leaving `dispatch_delay_seconds: 300`
    // and `auto_push: true` — saves must execute synchronously instead of stranding in `jobs`.
    let cfg_path = work.path().join("config/stoke.yaml");
    let updated_cfg = fs::read_to_string(&cfg_path)
        .unwrap()
        .replace("enabled: true\n    dispatch_delay_seconds: 300", "enabled: false\n    dispatch_delay_seconds: 300");
    fs::write(&cfg_path, updated_cfg).unwrap();

    let app = git_queue_app(work.path(), Some("github_pat_queueOff1234567890123456"), "database");
    app.command("migrate --force").await.assert_successful();

    write_file(
        work.path(),
        "content/collections/articles/sync-when-queue-off.md",
        "---\nid: 01JART00000000000000000077\nblueprint: article\ntitle: Direct\nslug: sync-when-queue-off\nstatus: published\n---\nDirect body.\n",
    );

    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let automation = laravel::resolve::<GitAutomationService>().await?;
        let git_cfg = state.content_store.config().git.clone();

        // Seed a poison disallowed path alongside a valid mutation before triggering sync.
        create!(GitPendingMutation {
            batch_id: None,
            path: ".env".to_owned(),
            collection: "secrets".to_owned(),
            action: "update".to_owned(),
            slug: "poison".to_owned(),
            author_name: "System".to_owned(),
            author_email: "cms@stoke.local".to_owned(),
            actor_type: "system".to_owned(),
        })
        .await?;

        let dispatch = automation
            .enqueue_auto_mutation(
                &state,
                &git_cfg,
                &["content/collections/articles/sync-when-queue-off.md".to_owned()],
                "articles",
                "create",
                "sync-when-queue-off",
                &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
                "cp_user",
            )
            .await?
            .expect("sync dispatch result");

        assert!(
            !dispatch.queued,
            "git.queue.enabled: false must execute synchronously, not queue: {dispatch:?}"
        );
        assert_eq!(dispatch.status, "pushed");

        // Poison `.env` row must have been dropped cleanly without blocking the batch.
        let remaining = GitPendingMutation::query().count().await?;
        assert_eq!(remaining, 0);

        // A healthy `auto_debounced` queued run aged 150s under `dispatch_delay_seconds = 300`
        // must NOT trigger `worker_likely_idle = true` (threshold is 300 + 120 = 420s).
        let ts_150s_ago = laravel::now().minus(150.seconds()).timestamp();
        create!(GitSyncRun {
            run_id: ulid::Ulid::generate().to_string(),
            job_id: Some("job-delay-test".to_owned()),
            trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
            mode: GitSyncMode::CommitAndPush.as_str().to_owned(),
            status: "queued".to_owned(),
            remote: "origin".to_owned(),
            branch: "main".to_owned(),
            target_branch: None,
            commit_hash: None,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: None,
            triggered_by_user_id: None,
            attempts: 0,
            duration_ms: None,
            error_code: None,
            error_message: None,
            dispatched_at: ts_150s_ago,
            completed_at: None,
        })
        .await?;
        let health = app::services::git_automation::check_git_worker_health().await;
        assert!(
            !health.worker_likely_idle,
            "300s debounced run aged 150s must not be flagged as idle: {health:?}"
        );

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Verify `resolve_workspace_git_secrets` does NOT bleed CWD `.env` secrets into another workspace.
    let other_ws = TempDir::new().expect("other workspace");
    write_file(other_ws.path(), ".env", "STOKE_GIT_TOKEN=ghp_other_workspace_only\n");
    let resolved = app::services::git_automation::resolve_workspace_git_secrets(other_ws.path());
    assert_eq!(resolved.resolve_token().ok(), Some("ghp_other_workspace_only"));

    Ok(())
}
