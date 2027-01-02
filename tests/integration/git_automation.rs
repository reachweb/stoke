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

// =============================================================================
// Wave 3 (T12.7) — Stateless GitHub Data API Transport & Cross-Pod Mutations
// =============================================================================

#[derive(Debug, Clone)]
struct RecordedGitHubReq {
    method: String,
    path: String,
    body: String,
}

type GitHubMockHandler = std::sync::Arc<
    dyn Fn(&RecordedGitHubReq) -> (&'static str, String) + Send + Sync + 'static,
>;

async fn spawn_mock_github_api_server(
    handler: GitHubMockHandler,
) -> (
    String,
    std::sync::Arc<std::sync::Mutex<Vec<RecordedGitHubReq>>>,
    tokio::task::JoinHandle<()>,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<RecordedGitHubReq>::new()));
    let recorded_clone = std::sync::Arc::clone(&recorded);

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let handler = std::sync::Arc::clone(&handler);
            let recorded = std::sync::Arc::clone(&recorded_clone);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut chunk = [0u8; 8192];
                let header_end;
                loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = pos + 4;
                        break;
                    }
                }
                let head_str = String::from_utf8_lossy(&raw[..header_end]).into_owned();
                let mut content_length = 0usize;
                for line in head_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse().unwrap_or(0);
                    }
                }
                while raw.len() < header_end + content_length {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&chunk[..n]);
                }
                let first_line = head_str.lines().next().unwrap_or("");
                let mut parts = first_line.split_whitespace();
                let method = parts.next().unwrap_or("").to_owned();
                let path = parts.next().unwrap_or("").to_owned();
                let body = String::from_utf8_lossy(&raw[header_end..]).into_owned();
                let req = RecordedGitHubReq { method, path, body };
                recorded.lock().unwrap().push(req.clone());

                let (status, resp_body) = handler(&req);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), recorded, handle)
}

fn build_gitless_api_workspace(push_mode: &str, conflict_strategy: &str) -> TempDir {
    let dir = TempDir::new().expect("gitless workspace");
    let root = dir.path();
    assert!(!root.join(".git").exists(), "workspace must have NO .git directory");

    write_file(
        root,
        "config/stoke.yaml",
        &format!(
            r#"
brand:
  name: Fieldnotes Cloud
sites:
  - handle: default
    name: Fieldnotes Cloud
    locale: en
    url_prefix: /
    url: https://fieldnotes.dev
    default: true
git:
  enabled: true
  transport: github_api
  repository: acme/fieldnotes
  branch: main
  pr_branch: stoke/content
  push_mode: {push_mode}
  conflict_strategy: {conflict_strategy}
  auto_commit: true
  auto_push: true
  queue:
    enabled: true
    dispatch_delay_seconds: 0
  auth:
    method: pat
"#
        ),
    );
    write_file(
        root,
        "blueprints/collections/articles/article.yaml",
        "handle: article\nnamespace: collections/articles\ntitle: Article\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
    );
    dir
}

fn git_api_app(
    root: &Path,
    db_url: &str,
    mock_base_url: &str,
    secrets_token: &str,
    queue_connection: &str,
) -> Application {
    let automation = GitAutomationService::new();
    let secrets = GitAuthSecrets::default().with_token(secrets_token);
    automation.set_overrides(GitAutomationOverrides {
        allow_local_remotes_for_tests: false,
        github_client_override: Some(
            stoke_git::GitHubClient::for_loopback_test(mock_base_url).expect("loopback client"),
        ),
        secrets_override: Some(secrets),
    });

    app::app::configure_with_root(root)
        .for_testing(root)
        .with_envs([
            ("APP_ENV", "testing"),
            (
                "APP_KEY",
                "base64:dGVzdC1zdG9rZS1naXQtYXBpLXRyYW5zcG9ydC1rZXk=",
            ),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", db_url),
            ("QUEUE_CONNECTION", queue_connection),
            ("CACHE_STORE", "database"),
        ])
        .with_services(move |services| {
            services.instance(automation);
        })
        .create()
}

#[laravel::test]
async fn github_api_transport_syncs_across_isolated_pods_without_dot_git_and_stages_large_blobs()
-> laravel::Result<()> {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STD;

    // Two completely separate ephemeral workspaces (Web Pod A vs Worker Pod B) — NEITHER has `.git`.
    let web_pod = build_gitless_api_workspace("direct", "rebase_or_fail");
    let worker_pod = build_gitless_api_workspace("direct", "rebase_or_fail");
    assert!(!web_pod.path().join(".git").exists());
    assert!(!worker_pod.path().join(".git").exists());

    // Shared SQLite DB file bridging Web Pod A and Worker Pod B (just like Serverless Postgres).
    let shared_db_dir = TempDir::new().expect("shared db dir");
    let shared_db_path = shared_db_dir.path().join("shared.sqlite");
    fs::write(&shared_db_path, []).unwrap();
    let db_url = format!("sqlite://{}", shared_db_path.display());

    let blob_counter = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let blob_counter_srv = std::sync::Arc::clone(&blob_counter);
    let (mock_url, recorded, server) = spawn_mock_github_api_server(std::sync::Arc::new(
        move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes") => (
                "200 OK",
                r#"{"full_name":"acme/fieldnotes","html_url":"https://github.com/acme/fieldnotes","default_branch":"main","private":true,"permissions":{"push":true,"pull":true,"admin":false}}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"remote_tip_1"}}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/commits?sha=main&per_page=1") => (
                "200 OK",
                r#"[{"sha":"remote_tip_1","commit":{"message":"init","author":{"name":"Init","email":"init@fieldnotes.dev","date":"2026-01-01T00:00:00Z"}}}]"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/remote_tip_1") => (
                "200 OK",
                r#"{"sha":"remote_tip_1","tree":{"sha":"remote_tree_1"},"parents":[],"message":"init"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/remote_tree_1?recursive=1") => (
                "200 OK",
                r#"{"sha":"remote_tree_1","truncated":false,"tree":[{"path":"content/collections/articles/preexisting.md","mode":"100644","type":"blob","sha":"old_sha_1"}]}"#
                    .to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                let n = blob_counter_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                ("201 Created", format!(r#"{{"sha":"uploaded_blob_sha_{n}"}}"#))
            }
            ("POST", "/repos/acme/fieldnotes/git/trees") => {
                ("201 Created", r#"{"sha":"new_tree_sha_2"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/commits") => {
                ("201 Created", r#"{"sha":"new_commit_sha_2"}"#.to_owned())
            }
            ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"new_commit_sha_2"}}"#.to_owned(),
            ),
            other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
        },
    ))
    .await;

    let secret_token = "github_pat_statelessCloudSecret_9999999999";
    let web_app = git_api_app(web_pod.path(), &db_url, &mock_url, secret_token, "database");
    web_app.command("migrate --force").await.assert_successful();

    let final_first_body = "---\nid: 01JART000000000000000101\nblueprint: article\ntitle: First Revised\nslug: first\nstatus: published\n---\nRevised final body.\n";

    // Pod A performs create -> edit -> delete burst and tests remote connection + CLI status.
    web_app
        .scope(async || {
            let state = laravel::resolve::<AppState>().await?;
            let automation = laravel::resolve::<GitAutomationService>().await?;

            // `test_remote_connection` succeeds via GitHub API with zero `.git` directory.
            let conn_test = automation
                .test_remote_connection(&state)
                .await
                .expect("test_remote_connection via GitHub API");
            assert!(conn_test.ok);
            assert!(conn_test.branch_exists_on_remote);
            assert_eq!(conn_test.remote, "acme/fieldnotes");
            assert!(conn_test.github.as_ref().is_some_and(|g| g.can_push));

            // 1) Create `first.md` on Web Pod A.
            write_file(
                web_pod.path(),
                "content/collections/articles/first.md",
                "---\nid: 01JART000000000000000101\nblueprint: article\ntitle: First Draft\nslug: first\nstatus: draft\n---\nInitial draft.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/first.md".to_owned()],
                    "articles",
                    "create",
                    "first",
                    &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
                )
                .await;

            // 2) Edit `first.md` on Web Pod A.
            write_file(
                web_pod.path(),
                "content/collections/articles/first.md",
                final_first_body,
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/first.md".to_owned()],
                    "articles",
                    "update",
                    "first",
                    &GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev"),
                )
                .await;

            // 3) Create and delete `ephemeral.md` (never existed remotely) + delete `preexisting.md`.
            write_file(
                web_pod.path(),
                "content/collections/articles/ephemeral.md",
                "---\ntitle: Ephemeral\n---\nTemp.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/ephemeral.md".to_owned()],
                    "articles",
                    "create",
                    "ephemeral",
                    &GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev"),
                )
                .await;
            fs::remove_file(web_pod.path().join("content/collections/articles/ephemeral.md"))
                .unwrap();
            state
                .auto_commit_if_enabled(
                    &[
                        "content/collections/articles/ephemeral.md".to_owned(),
                        "content/collections/articles/preexisting.md".to_owned(),
                    ],
                    "articles",
                    "delete",
                    "cleanup",
                    &GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev"),
                )
                .await;

            // Verify snapshots were persisted inline in SQL (<= 512 KiB).
            let rows = GitPendingMutation::query()
                .order_by(GitPendingMutation::id.asc())
                .get()
                .await?;
            assert_eq!(rows.len(), 5);
            assert_eq!(rows[0].operation.as_deref(), Some("upsert"));
            assert!(rows[0].content_base64.is_some());
            assert!(rows[0].content_sha256.is_some());
            assert_eq!(rows[4].operation.as_deref(), Some("delete"));

            Ok::<_, laravel::Error>(())
        })
        .await?;

    // Check `stoke git:status --json` reports `github_api` transport with zero secret leakage.
    let status_out = web_app.command("git:status --json").await;
    status_out.assert_successful();
    assert!(!status_out.output().contains(secret_token));
    let status_report: GitStatusCliReport =
        serde_json::from_str(status_out.output()).expect("parse git:status JSON");
    assert_eq!(status_report.transport, "github_api");
    assert_eq!(status_report.resolved_transport, "github_api");
    assert_eq!(status_report.repository.as_deref(), Some("acme/fieldnotes"));
    assert_eq!(status_report.pending_mutations, 5);

    // Worker Pod B has NONE of Pod A's files on its local filesystem!
    assert!(!worker_pod.path().join("content/collections/articles/first.md").exists());
    let worker_app = git_api_app(worker_pod.path(), &db_url, &mock_url, secret_token, "database");
    worker_app
        .command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    // Verify the exact bytes committed via GitHub API came from SQL snapshots, with Co-authored-by and force:false.
    let reqs = recorded.lock().unwrap().clone();
    let blob_posts: Vec<_> = reqs
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/repos/acme/fieldnotes/git/blobs")
        .collect();
    assert_eq!(blob_posts.len(), 1, "only final first.md should be uploaded");
    let blob_json: serde_json::Value = serde_json::from_str(&blob_posts[0].body).unwrap();
    let decoded = BASE64_STD
        .decode(blob_json["content"].as_str().unwrap())
        .unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), final_first_body);

    let tree_post = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path == "/repos/acme/fieldnotes/git/trees")
        .expect("POST /git/trees");
    let tree_json: serde_json::Value = serde_json::from_str(&tree_post.body).unwrap();
    let tree_entries = tree_json["tree"].as_array().unwrap();
    assert_eq!(tree_entries.len(), 2, "expected first.md upsert + preexisting.md delete");
    assert!(
        tree_entries
            .iter()
            .any(|e| e["path"] == "content/collections/articles/first.md" && e["sha"].is_string())
    );
    assert!(
        tree_entries
            .iter()
            .any(|e| e["path"] == "content/collections/articles/preexisting.md" && e["sha"].is_null())
    );

    let commit_post = reqs
        .iter()
        .find(|r| r.method == "POST" && r.path == "/repos/acme/fieldnotes/git/commits")
        .expect("POST /git/commits");
    let commit_json: serde_json::Value = serde_json::from_str(&commit_post.body).unwrap();
    assert_eq!(commit_json["author"]["name"], "Theo Brennan");
    assert!(
        commit_json["message"]
            .as_str()
            .unwrap()
            .contains("Co-authored-by: Elena Vance <elena@fieldnotes.dev>")
    );

    let patch_ref = reqs
        .iter()
        .find(|r| r.method == "PATCH" && r.path == "/repos/acme/fieldnotes/git/refs/heads/main")
        .expect("PATCH /git/refs/heads/main");
    let patch_json: serde_json::Value = serde_json::from_str(&patch_ref.body).unwrap();
    assert_eq!(patch_json["force"], serde_json::json!(false));

    // Verify SQL state on worker_app: pending mutations cleared and run recorded as pushed.
    worker_app
        .scope(async || {
            assert_eq!(GitPendingMutation::query().count().await?, 0);
            let runs = GitSyncRun::query().order_by(GitSyncRun::id.desc()).get().await?;
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].status, "pushed");
            assert_eq!(runs[0].commit_hash.as_deref(), Some("new_commit_sha_2"));
            Ok::<_, laravel::Error>(())
        })
        .await?;

    // Part 2: Large (>512 KiB) file stages onto private StokeDisk and is cleaned up after sync!
    let large_body = format!(
        "---\nid: 01JART000000000000000202\nblueprint: article\ntitle: Large\nslug: large\nstatus: published\n---\n{}\n",
        "A".repeat(600 * 1024)
    );
    let large_len = large_body.len();
    assert!(large_len > 512 * 1024);

    let staged_key = web_app
        .scope(async || {
            let state = laravel::resolve::<AppState>().await?;
            write_file(
                web_pod.path(),
                "content/collections/articles/large.md",
                &large_body,
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/large.md".to_owned()],
                    "articles",
                    "create",
                    "large",
                    &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
                )
                .await;

            let rows = GitPendingMutation::query().get().await?;
            assert_eq!(rows.len(), 1);
            assert!(
                rows[0].content_base64.is_none(),
                ">512 KiB payload must stage onto private disk, not inline SQL"
            );
            let key = rows[0]
                .content_storage_key
                .clone()
                .expect("staged content_storage_key");
            assert!(key.starts_with("_private/git-staging/"));
            assert!(rows[0].content_sha256.is_some());
            assert!(
                state
                    .form_uploads
                    .raw_disk()
                    .expect("private disk")
                    .exists(&key)
                    .await?
            );
            Ok::<_, laravel::Error>(key)
        })
        .await?;

    // Run worker on web_app (which shares the local private disk in this single-host test).
    web_app
        .command("queue:work --queue=git --max-jobs=1 --stop-when-empty")
        .await
        .assert_successful();

    web_app
        .scope(async || {
            let state = laravel::resolve::<AppState>().await?;
            assert_eq!(GitPendingMutation::query().count().await?, 0);
            assert!(
                !state
                    .form_uploads
                    .raw_disk()
                    .expect("private disk")
                    .exists(&staged_key)
                    .await?,
                "staged >512 KiB payload must be deleted after successful GitHub API commit"
            );
            Ok::<_, laravel::Error>(())
        })
        .await?;

    let reqs_after = recorded.lock().unwrap().clone();
    let large_blob_post = reqs_after
        .iter()
        .rfind(|r| r.method == "POST" && r.path == "/repos/acme/fieldnotes/git/blobs")
        .expect("large blob upload");
    let large_blob_json: serde_json::Value = serde_json::from_str(&large_blob_post.body).unwrap();
    let decoded_large = BASE64_STD
        .decode(large_blob_json["content"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded_large.len(), large_len);

    server.abort();
    Ok(())
}

#[laravel::test]
async fn github_api_transport_pull_request_mode_and_rebase_then_pr_conflict_recovery()
-> laravel::Result<()> {
    // 1. `push_mode: pull_request` with zero `.git` dir opens a PR via GitHub API.
    let pr_ws = build_gitless_api_workspace("pull_request", "rebase_then_pr");
    let (pr_url, _recorded, pr_server) = spawn_mock_github_api_server(std::sync::Arc::new(
        move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/stoke/content") => {
                ("404 Not Found", r#"{"message":"Not Found"}"#.to_owned())
            }
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"main_tip_1"}}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/main_tip_1") => (
                "200 OK",
                r#"{"sha":"main_tip_1","tree":{"sha":"main_tree_1"},"parents":[],"message":"init"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/main_tree_1?recursive=1") => (
                "200 OK",
                r#"{"sha":"main_tree_1","truncated":false,"tree":[]}"#.to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                ("201 Created", r#"{"sha":"pr_blob_1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/trees") => {
                ("201 Created", r#"{"sha":"pr_tree_1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/commits") => {
                ("201 Created", r#"{"sha":"pr_commit_1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/refs") => (
                "201 Created",
                r#"{"ref":"refs/heads/stoke/content","object":{"sha":"pr_commit_1"}}"#.to_owned(),
            ),
            ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                ("200 OK", "[]".to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/pulls") => (
                "201 Created",
                r#"{"number":77,"html_url":"https://github.com/acme/fieldnotes/pull/77"}"#.to_owned(),
            ),
            other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
        },
    ))
    .await;

    let pr_app = git_api_app(
        pr_ws.path(),
        "sqlite::memory:",
        &pr_url,
        "github_pat_pr_secret_123456",
        "sync",
    );
    pr_app.command("migrate --force").await.assert_successful();

    pr_app
        .scope(async || {
            let state = laravel::resolve::<AppState>().await?;
            write_file(
                pr_ws.path(),
                "content/collections/articles/pr-post.md",
                "---\nid: 01JART000000000000000303\nblueprint: article\ntitle: PR Post\nslug: pr-post\nstatus: published\n---\nPR body.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/pr-post.md".to_owned()],
                    "articles",
                    "create",
                    "pr-post",
                    &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
                )
                .await;

            let runs = GitSyncRun::query().get().await?;
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].status, "pr_opened");
            assert_eq!(runs[0].pr_number, Some(77));
            assert_eq!(
                runs[0].pr_url.as_deref(),
                Some("https://github.com/acme/fieldnotes/pull/77")
            );
            assert_eq!(GitPendingMutation::query().count().await?, 0);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    pr_server.abort();

    // 2. `direct` + `rebase_then_pr` conflict fallback when `main` advances on the SAME file.
    let conflict_ws = build_gitless_api_workspace("direct", "rebase_then_pr");
    let ref_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ref_calls_srv = std::sync::Arc::clone(&ref_calls);
    let (conflict_url, _crec, conflict_server) = spawn_mock_github_api_server(std::sync::Arc::new(
        move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => {
                let n = ref_calls_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let sha = if n == 0 { "tip_old" } else { "tip_new" };
                ("200 OK", format!(r#"{{"ref":"refs/heads/main","object":{{"sha":"{sha}"}}}}"#))
            }
            ("GET", "/repos/acme/fieldnotes/git/commits/tip_old") => (
                "200 OK",
                r#"{"sha":"tip_old","tree":{"sha":"tree_old"},"parents":[],"message":"init"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/tip_new") => (
                "200 OK",
                r#"{"sha":"tip_new","tree":{"sha":"tree_new"},"parents":[{"sha":"tip_old"}],"message":"remote edit"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_old?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_old","truncated":false,"tree":[]}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_new?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_new","truncated":false,"tree":[{"path":"content/collections/articles/collide.md","mode":"100644","type":"blob","sha":"blob_remote_collide"}]}"#
                    .to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                ("201 Created", r#"{"sha":"blob_conflict_1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/trees") => {
                ("201 Created", r#"{"sha":"tree_conflict_1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/commits") => {
                ("201 Created", r#"{"sha":"commit_conflict_1"}"#.to_owned())
            }
            ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                "422 Unprocessable Entity",
                r#"{"message":"Update is not a fast forward"}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/compare/tip_old...tip_new") => (
                "200 OK",
                r#"{"files":[{"filename":"content/collections/articles/collide.md"}]}"#.to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/refs") => (
                "201 Created",
                r#"{"ref":"refs/heads/stoke/content-conflict-test","object":{"sha":"commit_conflict_1"}}"#
                    .to_owned(),
            ),
            ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                ("200 OK", "[]".to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/pulls") => (
                "201 Created",
                r#"{"number":88,"html_url":"https://github.com/acme/fieldnotes/pull/88"}"#.to_owned(),
            ),
            other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
        },
    ))
    .await;

    let conflict_app = git_api_app(
        conflict_ws.path(),
        "sqlite::memory:",
        &conflict_url,
        "github_pat_conflict_secret_123456",
        "sync",
    );
    conflict_app
        .command("migrate --force")
        .await
        .assert_successful();

    conflict_app
        .scope(async || {
            let state = laravel::resolve::<AppState>().await?;
            write_file(
                conflict_ws.path(),
                "content/collections/articles/collide.md",
                "---\nid: 01JART000000000000000404\nblueprint: article\ntitle: Collide\nslug: collide\nstatus: published\n---\nCMS edit.\n",
            );
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/collide.md".to_owned()],
                    "articles",
                    "update",
                    "collide",
                    &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
                )
                .await;

            let runs = GitSyncRun::query().get().await?;
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].status, "pr_opened");
            assert_eq!(runs[0].pr_number, Some(88));
            let conflicted: Vec<String> = serde_json::from_str(
                runs[0].conflicted_files.as_deref().expect("conflicted_files"),
            )
            .unwrap();
            assert_eq!(conflicted, vec!["content/collections/articles/collide.md"]);
            assert_eq!(GitPendingMutation::query().count().await?, 0);
            Ok::<_, laravel::Error>(())
        })
        .await?;
    conflict_server.abort();

    Ok(())
}

// =============================================================================
// Wave 6 (T12.13) — Signed Inbound GitHub Content-Sync Webhook
// =============================================================================

fn sign_github_webhook_body(secret: &str, body: &[u8]) -> String {
    use hmac::{Hmac, KeyInit as _, Mac as _};
    use sha2::Sha256;
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

#[laravel::test]
async fn signed_github_content_sync_webhook_enforces_hmac_allowlist_and_reloads_store()
-> laravel::Result<()> {
    let synced_markdown = "---\nid: 01JWEBHK000000000000000001\nblueprint: article\ntitle: Synced From GitHub\nslug: webhook-sync\nstatus: published\n---\nFresh from GitHub push webhook.\n";
    let synced_markdown_srv = synced_markdown.to_owned();

    let current_tip = std::sync::Arc::new(std::sync::Mutex::new("abc123def456".to_owned()));
    let current_tip_srv = std::sync::Arc::clone(&current_tip);

    let (mock_url, recorded, server) = spawn_mock_github_api_server(std::sync::Arc::new(
        move |req| match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => {
                let sha = current_tip_srv.lock().unwrap().clone();
                (
                    "200 OK",
                    format!(r#"{{"ref":"refs/heads/main","object":{{"sha":"{sha}"}}}}"#),
                )
            }
            ("GET", "/repos/acme/fieldnotes/git/commits/abc123def456") => (
                "200 OK",
                r#"{"sha":"abc123def456","tree":{"sha":"tree_abc"},"parents":[],"message":"sync"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_abc?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_abc","truncated":false,"tree":[
                  {"path":"content/collections/articles/webhook-sync.md","mode":"100644","type":"blob","sha":"blob_ws"},
                  {"path":"content/collections/articles/symlink-leak.md","mode":"120000","type":"blob","sha":"blob_sym"},
                  {"path":"content/collections/articles/subdir","mode":"040000","type":"tree","sha":"tree_sub"}
                ]}"#
                .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/def999888777") => (
                "200 OK",
                r#"{"sha":"def999888777","tree":{"sha":"tree_def"},"parents":[],"message":"del"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_def?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_def","truncated":false,"tree":[]}"#.to_owned(),
            ),
            (
                "GET",
                "/repos/acme/fieldnotes/contents/content/collections/articles/webhook-sync.md?ref=abc123def456",
            ) => ("200 OK", synced_markdown_srv.clone()),
            other => (
                "404 Not Found",
                format!(r#"{{"message":"unexpected {other:?}"}}"#),
            ),
        },
    ))
    .await;

    let ws = build_gitless_api_workspace("direct", "rebase_or_fail");
    // Ensure collection descriptor exists so ContentStore loads articles cleanly.
    write_file(
        ws.path(),
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ntemplate: default.html\ndefault_blueprint: article\n",
    );

    // 1. Disabled fail-closed (`403`) when `STOKE_GIT_WEBHOOK_SECRET` is unset.
    let disabled_app = git_api_app(
        ws.path(),
        "sqlite::memory:",
        &mock_url,
        "github_pat_webhook_secret_1234",
        "sync",
    );
    disabled_app
        .command("migrate --force")
        .await
        .assert_successful();
    let disabled_resp = disabled_app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-hub-signature-256", "sha256=deadbeef")
        .json(serde_json::json!({ "ref": "refs/heads/main", "commits": [] }))
        .await;
    assert_eq!(disabled_resp.status(), 403);

    // 2. Configure `STOKE_GIT_WEBHOOK_SECRET` in workspace `.env`.
    let webhook_secret = "whsec_stoke_cloud_sync_super_secret_2027";
    write_file(
        ws.path(),
        ".env",
        &format!("STOKE_GIT_WEBHOOK_SECRET={webhook_secret}\n"),
    );

    let app = git_api_app(
        ws.path(),
        "sqlite::memory:",
        &mock_url,
        "github_pat_webhook_secret_1234",
        "sync",
    );
    app.command("migrate --force").await.assert_successful();

    let push_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "abc123def456",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [
            {
                "added": [
                    "content/collections/articles/webhook-sync.md",
                    "content/collections/articles/symlink-leak.md",
                    "content/collections/articles/subdir",
                    ".env",
                    "../escape.md",
                    "storage/stoke.sqlite"
                ],
                "modified": [],
                "removed": []
            }
        ]
    }))
    .unwrap();

    // Missing signature -> 401 Unauthorized.
    let no_sig = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .body(push_body.clone())
        .await;
    assert_eq!(no_sig.status(), 401);

    // Invalid signature -> 403 Forbidden.
    let bad_sig = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body("wrong-secret", &push_body),
        )
        .body(push_body.clone())
        .await;
    assert_eq!(bad_sig.status(), 403);

    // Wrong branch -> ignored cleanly (`200 OK`, `ignored: true`).
    let wrong_branch_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/feature-branch",
        "after": "abc123def456",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [{ "added": ["content/collections/articles/webhook-sync.md"], "modified": [], "removed": [] }]
    }))
    .unwrap();
    let wrong_branch = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &wrong_branch_body),
        )
        .body(wrong_branch_body)
        .await;
    wrong_branch.assert_ok();
    assert_eq!(wrong_branch.json()["ignored"], true);
    assert!(!ws.path().join("content/collections/articles/webhook-sync.md").exists());

    // Wrong repository -> 403 Forbidden.
    let wrong_repo_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "abc123def456",
        "repository": { "full_name": "evil/hijack" },
        "commits": []
    }))
    .unwrap();
    let wrong_repo = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &wrong_repo_body),
        )
        .body(wrong_repo_body)
        .await;
    assert_eq!(wrong_repo.status(), 403);

    // Missing repository field when `git.repository` is configured -> fail closed 403 Forbidden.
    let missing_repo_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "abc123def456",
        "commits": []
    }))
    .unwrap();
    let missing_repo = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &missing_repo_body),
        )
        .body(missing_repo_body)
        .await;
    assert_eq!(missing_repo.status(), 403);

    // Valid signed push on `refs/heads/main` -> fetches ONLY allowlisted path, ignores `.env` /
    // `../escape.md` / `storage/stoke.sqlite`, writes atomically, and reloads `ContentStore`!
    let ok_push = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &push_body),
        )
        .body(push_body)
        .await;
    ok_push.assert_ok();
    let ok_json: serde_json::Value = ok_push.json();
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["reloaded"], true);
    assert_eq!(
        ok_json["updatedFiles"],
        serde_json::json!(["content/collections/articles/webhook-sync.md"])
    );
    let skipped = ok_json["skippedFiles"].as_array().unwrap();
    assert!(skipped.iter().any(|v| v == ".env"));
    assert!(skipped.iter().any(|v| v == "../escape.md"));
    assert!(skipped.iter().any(|v| v == "storage/stoke.sqlite"));
    assert!(
        skipped
            .iter()
            .any(|v| v == "content/collections/articles/symlink-leak.md"),
        "Git 120000 symlink must be skipped without fetching /contents/"
    );
    assert!(
        skipped
            .iter()
            .any(|v| v == "content/collections/articles/subdir"),
        "Git 040000 tree/directory must be skipped without fetching /contents/"
    );
    assert!(!ws.path().join("content/collections/articles/symlink-leak.md").exists());
    assert!(!ws.path().join("content/collections/articles/subdir").exists());

    // Verify zero HTTP requests were ever made to GitHub for non-allowlisted paths!
    let reqs = recorded.lock().unwrap().clone();
    assert!(
        reqs.iter()
            .any(|r| r.path.contains("/git/ref/heads/main")),
        "expected branch tip verification request, got: {reqs:?}"
    );
    let content_reqs: Vec<_> = reqs
        .iter()
        .filter(|r| r.path.contains("/contents/"))
        .collect();
    assert_eq!(content_reqs.len(), 1);
    assert!(content_reqs[0].path.contains("webhook-sync.md"));

    // Verify `ContentStore` immediately serves the synced entry in memory!
    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let graph = state.content_store.load();
        let entry = graph
            .entries_by_id
            .get("01JWEBHK000000000000000001")
            .expect("webhook-synced entry must be loaded into ContentStore");
        assert_eq!(entry.slug, "webhook-sync");
        assert_eq!(
            entry.data.get("title"),
            Some(&stoke_core::schema::FieldValue::String(
                "Synced From GitHub".to_owned()
            ))
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Valid signed push removing the file -> deletes atomically and removes from `ContentStore`!
    *current_tip.lock().unwrap() = "def999888777".to_owned();
    let delete_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "def999888777",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [
            {
                "added": [],
                "modified": [],
                "removed": ["content/collections/articles/webhook-sync.md", ".env"]
            }
        ]
    }))
    .unwrap();
    let del_push = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &delete_body),
        )
        .body(delete_body)
        .await;
    del_push.assert_ok();
    assert_eq!(
        del_push.json()["deletedFiles"],
        serde_json::json!(["content/collections/articles/webhook-sync.md"])
    );
    // `.env` was NOT deleted!
    assert!(ws.path().join(".env").is_file());
    assert!(!ws.path().join("content/collections/articles/webhook-sync.md").exists());
    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        assert!(
            !state
                .content_store
                .load()
                .entries_by_id
                .contains_key("01JWEBHK000000000000000001")
        );
        Ok::<_, laravel::Error>(())
    })
    .await?;

    // Replay with the same X-GitHub-Delivery header -> ignored as duplicate_delivery (#26).
    let replay_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "def999888777",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [{ "added": [], "modified": [], "removed": [] }]
    }))
    .unwrap();
    let replay_sig = sign_github_webhook_body(webhook_secret, &replay_body);
    let first_delivery = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "delivery-replay-guard-1")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", &replay_sig)
        .body(replay_body.clone())
        .await;
    first_delivery.assert_ok();

    let second_delivery = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "delivery-replay-guard-1")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", &replay_sig)
        .body(replay_body)
        .await;
    second_delivery.assert_ok();
    assert_eq!(second_delivery.json()["reason"], "duplicate_delivery");

    // Stale/out-of-order `after` SHA that does not match remote tip -> ignored as stale_commit (#26).
    let stale_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "111111122222",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [{ "added": ["content/collections/articles/webhook-sync.md"], "modified": [], "removed": [] }]
    }))
    .unwrap();
    let stale_resp = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "delivery-stale-commit-1")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &stale_body),
        )
        .body(stale_body)
        .await;
    stale_resp.assert_ok();
    assert_eq!(stale_resp.json()["reason"], "stale_commit");

    // Branch deletion (`deleted: true`, all-zero `after`) is ignored fail-closed without deleting files!
    let branch_del_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "0000000000000000000000000000000000000000",
        "deleted": true,
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [{ "added": [], "modified": [], "removed": ["content/collections/articles/collection.yaml"] }]
    }))
    .unwrap();
    let branch_del_resp = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "delivery-branch-deleted-1")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &branch_del_body),
        )
        .body(branch_del_body)
        .await;
    branch_del_resp.assert_ok();
    assert_eq!(branch_del_resp.json()["reason"], "branch_deleted");
    assert!(ws.path().join("content/collections/articles/collection.yaml").is_file());

    // Push touching > MAX_WEBHOOK_SYNC_PATHS (200) allowlisted files fails closed BEFORE hitting GitHub!
    let too_many_removed: Vec<String> = (0..205)
        .map(|i| format!("content/collections/articles/bulk-{i}.md"))
        .collect();
    let bulk_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "after": "def999888777",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [{ "added": [], "modified": [], "removed": too_many_removed }]
    }))
    .unwrap();
    let reqs_before_bulk = recorded.lock().unwrap().len();
    let bulk_resp = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "delivery-bulk-too-many-1")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &bulk_body),
        )
        .body(bulk_body)
        .await;
    assert_eq!(bulk_resp.status(), 422);
    assert_eq!(bulk_resp.json()["error"], "too_many_changed_files");
    assert_eq!(
        recorded.lock().unwrap().len(),
        reqs_before_bulk,
        "exceeding MAX_WEBHOOK_SYNC_PATHS must fail before making any GitHub API requests"
    );

    // Oversized (>1 MiB) webhook payload fails closed with 413 Payload Too Large (#28).
    let oversized_body = vec![b'a'; 1024 * 1024 + 64];
    let oversized_resp = app
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("content-type", "application/json")
        .header(
            "x-hub-signature-256",
            sign_github_webhook_body(webhook_secret, &oversized_body),
        )
        .body(oversized_body)
        .await;
    assert_eq!(oversized_resp.status(), 413);

    server.abort();
    Ok(())
}

#[laravel::test]
async fn github_api_hardening_symlinks_auto_push_false_conflict_quarantine_and_boot_sync()
-> laravel::Result<()> {
    // 1. In-workspace symlink inside `content/` MUST NOT be staged/exfiltrated (#3), and
    //    `auto_commit: true, auto_push: false` MUST NOT spin CommitOnly sync runs (#13).
    let ws = build_gitless_api_workspace("direct", "rebase_or_fail");
    let yaml_path = ws.path().join("config/stoke.yaml");
    let yaml_raw = std::fs::read_to_string(&yaml_path).unwrap();
    std::fs::write(&yaml_path, yaml_raw.replace("auto_push: true", "auto_push: false")).unwrap();
    write_file(ws.path(), ".env", "APP_KEY=super-secret-do-not-exfiltrate\n");

    #[cfg(unix)]
    {
        std::fs::create_dir_all(ws.path().join("content/collections/articles")).unwrap();
        std::os::unix::fs::symlink(
            ws.path().join(".env"),
            ws.path().join("content/collections/articles/leak.md"),
        )
        .expect("create in-workspace symlink");
    }

    let (mock_url, _, server) = spawn_mock_github_api_server(std::sync::Arc::new(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"tip_conflict_1"}}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/tip_conflict_1") => (
                "200 OK",
                r#"{"sha":"tip_conflict_1","tree":{"sha":"tree_c1"},"parents":[],"message":"c"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_c1?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_c1","truncated":false,"tree":[{"path":"blueprints/collections/articles/article.yaml","mode":"100644","type":"blob","sha":"blob_bp","size":120},{"path":"content/collections/articles/collection.yaml","mode":"100644","type":"blob","sha":"blob_col","size":100},{"path":"content/collections/articles/boot-fresh.md","mode":"100644","type":"blob","sha":"blob_bf","size":120}]}"#.to_owned(),
            ),
            (
                "GET",
                "/repos/acme/fieldnotes/contents/blueprints/collections/articles/article.yaml?ref=tip_conflict_1",
            ) => (
                "200 OK",
                "handle: article\nnamespace: collections/articles\ntitle: Article\nsections:\n  main:\n    display: Content\n    placement: main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n".to_owned(),
            ),
            (
                "GET",
                "/repos/acme/fieldnotes/contents/content/collections/articles/collection.yaml?ref=tip_conflict_1",
            ) => (
                "200 OK",
                "title: Articles\nroute: /articles/{slug}\ntemplate: default.html\ndefault_blueprint: article\n".to_owned(),
            ),
            (
                "GET",
                "/repos/acme/fieldnotes/contents/content/collections/articles/boot-fresh.md?ref=tip_conflict_1",
            ) => (
                "200 OK",
                "---\nid: 01JBTSYNC00000000000000001\nblueprint: article\ntitle: Boot Fresh\nslug: boot-fresh\nstatus: published\n---\nSynced on boot.\n".to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                ("201 Created", r#"{"sha":"blob_c1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/trees") => {
                ("201 Created", r#"{"sha":"tree_c2"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/commits") => {
                ("201 Created", r#"{"sha":"commit_c2"}"#.to_owned())
            }
            ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                "422 Unprocessable Entity",
                r#"{"message":"Update is not a fast forward"}"#.to_owned(),
            ),
            ("GET", p) if p.starts_with("/repos/acme/fieldnotes/compare/") => (
                "200 OK",
                r#"{"files":[{"filename":"content/collections/articles/safe.md"}]}"#.to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/refs") => {
                ("201 Created", r#"{"object":{"sha":"commit_c2"}}"#.to_owned())
            }
            ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                ("200 OK", "[]".to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/pulls") => (
                "201 Created",
                r#"{"number":77,"html_url":"https://github.com/acme/fieldnotes/pull/77"}"#.to_owned(),
            ),
            other => (
                "404 Not Found",
                format!(r#"{{"message":"unexpected {other:?}"}}"#),
            ),
        }
    }))
    .await;

    let app = git_api_app(ws.path(), "sqlite::memory:", &mock_url, "ghp_hardening_tok", "sync");
    app.command("migrate --force").await.assert_successful();

    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let automation = laravel::resolve::<GitAutomationService>().await?;

        #[cfg(unix)]
        {
            state
                .auto_commit_if_enabled(
                    &["content/collections/articles/leak.md".to_owned()],
                    "articles",
                    "update",
                    "leak",
                    &GitAuthor::new("Elena", "elena@fieldnotes.dev"),
                )
                .await;
            assert_eq!(
                GitPendingMutation::query().count().await?,
                0,
                "symlink inside content/ must not be snapshotted into git_pending_mutations"
            );
        }

        // Valid save with auto_push: false queues pending mutation WITHOUT spawning a CommitOnly sync run (#13).
        write_file(
            ws.path(),
            "content/collections/articles/safe.md",
            "---\nid: 01JSAFE0000000000000000001\nblueprint: article\ntitle: Safe\nslug: safe\nstatus: published\n---\nHello.\n",
        );
        state
            .auto_commit_if_enabled(
                &["content/collections/articles/safe.md".to_owned()],
                "articles",
                "create",
                "safe",
                &GitAuthor::new("Elena", "elena@fieldnotes.dev"),
            )
            .await;
        assert_eq!(GitPendingMutation::query().count().await?, 1);
        assert_eq!(
            GitSyncRun::query().count().await?,
            0,
            "auto_push: false in github_api mode must not dispatch CommitOnly sync runs"
        );

        // Manual push hits RebaseConflict -> quarantines row under `conflict:<run_id>` (#14).
        let push_err = automation
            .dispatch_manual_push(&state, GitSyncMode::PushOnly, None)
            .await
            .expect_err("expected RebaseConflict on overlapping remote edit");
        assert!(matches!(push_err, stoke_git::GitRemoteError::RebaseConflict { .. }));
        let quarantined = GitPendingMutation::query().get().await?;
        assert_eq!(quarantined.len(), 1);
        assert!(
            quarantined[0]
                .batch_id
                .as_deref()
                .is_some_and(|b| b.starts_with("conflict:")),
            "conflicting mutation must be quarantined under conflict:<run_id>, got: {:?}",
            quarantined[0].batch_id
        );

        // Pushing conflict branch in github_api mode claims quarantined rows and opens PR #77 (#17)!
        let pr_report = automation
            .push_conflict_branch_and_open_pr(
                &state,
                &["content/collections/articles/safe.md".to_owned()],
                Some("Resolve conflict via PR"),
                None,
            )
            .await
            .expect("push_conflict_branch_and_open_pr must succeed in github_api mode");
        assert_eq!(pr_report.status, "pr_opened");
        assert_eq!(pr_report.pr_number, Some(77));
        assert_eq!(GitPendingMutation::query().count().await?, 0);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    // 2. STOKE_GIT_SYNC_ON_BOOT=true + CACHE_STORE=database boots cleanly via `laravel::task::background`
    //    without `Context::unowned` panic and syncs remote files into ContentStore (#4)!
    let boot_ws = build_gitless_api_workspace("direct", "rebase_or_fail");
    write_file(
        boot_ws.path(),
        "content/collections/articles/collection.yaml",
        "title: Articles\nroute: /articles/{slug}\ntemplate: default.html\ndefault_blueprint: article\n",
    );
    write_file(
        boot_ws.path(),
        "content/collections/articles/removed-remotely.md",
        "---\nid: 01JRMVD0000000000000000001\nblueprint: article\ntitle: Removed Remotely\nslug: removed-remotely\nstatus: published\n---\nStale baked entry.\n",
    );
    let boot_automation = GitAutomationService::new();
    boot_automation.set_overrides(GitAutomationOverrides {
        allow_local_remotes_for_tests: false,
        github_client_override: Some(
            stoke_git::GitHubClient::for_loopback_test(&mock_url).expect("loopback"),
        ),
        secrets_override: Some(GitAuthSecrets::default().with_token("ghp_boot_sync_tok")),
    });
    let boot_app = app::app::configure_with_root(boot_ws.path())
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_ENV", "testing"),
            ("APP_KEY", "base64:dGVzdC1zdG9rZS1naXQtYXV0b21hdGlvbi1rZXktMzI="),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("CACHE_STORE", "database"),
            ("STOKE_GIT_SYNC_ON_BOOT", "true"),
        ])
        .with_services(move |services| {
            services.instance(boot_automation);
        })
        .create();
    boot_app.command("migrate --force").await.assert_successful();

    // Trigger the exact `spawn_boot_git_sync_task` background worker (`laravel::task::background`)
    // and assert it syncs `boot-fresh.md`, reloads `ContentStore`, AND runs the `on_finish_for`
    // distributed HTML cache epoch bump in `CACHE_STORE=database` without panicking (#4).
    boot_app
        .scope(async || {
            let st = (*laravel::resolve::<AppState>().await?).clone();
            let auto = (*laravel::resolve::<GitAutomationService>().await?).clone();
            app::app::spawn_boot_git_sync_task(st, auto);
            Ok::<_, laravel::Error>(())
        })
        .await?;

    // Wait briefly for background boot sync task to populate `boot-fresh.md` in ContentStore.
    let mut synced = false;
    let mut epoch_bumped = false;
    for _ in 0..40 {
        let (found, has_epoch) = boot_app
            .scope(async || {
                let st = laravel::resolve::<AppState>().await?;
                let found = st
                    .content_store
                    .load()
                    .entries_by_id
                    .contains_key("01JBTSYNC00000000000000001");
                let has_epoch = laravel::cache::get::<String>(
                    app::http::middleware::html_cache::DISTRIBUTED_HTML_CACHE_EPOCH_KEY,
                )
                .await
                .ok()
                .flatten()
                .is_some();
                Ok::<(bool, bool), laravel::Error>((found, has_epoch))
            })
            .await?;
        synced = found;
        epoch_bumped = has_epoch;
        if synced && epoch_bumped {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        synced,
        "STOKE_GIT_SYNC_ON_BOOT background task must sync and reload ContentStore (file_exists={}, epoch_bumped={epoch_bumped})",
        boot_ws.path().join("content/collections/articles/boot-fresh.md").is_file()
    );
    assert!(
        epoch_bumped,
        "STOKE_GIT_SYNC_ON_BOOT background task must flush distributed HTML cache epoch cleanly"
    );
    assert!(
        !boot_ws
            .path()
            .join("content/collections/articles/removed-remotely.md")
            .exists(),
        "STOKE_GIT_SYNC_ON_BOOT must delete stale baked allowlisted files absent from remote tree"
    );

    server.abort();
    Ok(())
}

#[laravel::test]
async fn github_api_quarantine_sql_exclusion_never_starves_500_rows_and_preserves_conflict_banner()
-> laravel::Result<()> {
    let ws = build_gitless_api_workspace("direct", "rebase_or_fail");
    write_file(
        ws.path(),
        "content/collections/articles/fresh.md",
        "---\nid: 01JFRSH0000000000000000001\nblueprint: article\ntitle: Fresh\nslug: fresh\nstatus: published\n---\nUnrelated.\n",
    );

    let (mock_url, _, server) = spawn_mock_github_api_server(std::sync::Arc::new(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"tip_q1"}}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/tip_q1") => (
                "200 OK",
                r#"{"sha":"tip_q1","tree":{"sha":"tree_q1"},"parents":[],"message":"init"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_q1?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_q1","truncated":false,"tree":[]}"#.to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                ("201 Created", r#"{"sha":"blob_q2"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/trees") => {
                ("201 Created", r#"{"sha":"tree_q2"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/commits") => {
                ("201 Created", r#"{"sha":"commit_q2"}"#.to_owned())
            }
            ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"commit_q2"}}"#.to_owned(),
            ),
            other => (
                "404 Not Found",
                format!(r#"{{"message":"unexpected {other:?}"}}"#),
            ),
        }
    }))
    .await;

    let app = git_api_app(ws.path(), "sqlite::memory:", &mock_url, "ghp_q_tok", "sync");
    app.command("migrate --force").await.assert_successful();

    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let automation = laravel::resolve::<GitAutomationService>().await?;

        // Seed 505 quarantined `conflict:*` rows (exceeding the 500-row claim window).
        laravel::db::transaction(async move |_tx| {
            for idx in 0..505usize {
                laravel::model::create!(GitPendingMutation {
                    batch_id: Some("conflict:01JCONFLICTRUN0000000000001".to_owned()),
                    path: format!("content/collections/articles/conflicted-{idx}.md"),
                    collection: "articles".to_owned(),
                    action: "update".to_owned(),
                    slug: format!("conflicted-{idx}"),
                    author_name: "Elena".to_owned(),
                    author_email: "elena@fieldnotes.dev".to_owned(),
                    actor_type: "cp_user".to_owned(),
                    operation: Some("upsert".to_owned()),
                    content_base64: Some("aGVsbG8=".to_owned()),
                    content_storage_key: None,
                    content_sha256: None,
                })
                .await?;
            }
            Ok::<(), laravel::Error>(())
        })
        .await?;

        // Enqueue 1 normal unrelated edit (id > 505) and verify normal sync pushes it cleanly
        // without being starved by the 505 quarantined rows!
        let dispatched = automation
            .enqueue_auto_mutation(
                &state,
                &state.content_store.config().git,
                &["content/collections/articles/fresh.md".to_owned()],
                "articles",
                "create",
                "fresh",
                &GitAuthor::new("Theo", "theo@fieldnotes.dev"),
                "cp_user",
            )
            .await?
            .expect("sync executed");
        assert_eq!(dispatched.status, "pushed");

        // Unrelated push succeeded, yet `has_conflict` MUST remain `true` while quarantined rows exist!
        let snapshot = app::services::git_automation::load_latest_git_sync_snapshot().await;
        assert!(
            snapshot.has_conflict,
            "unrelated successful push must never clear has_conflict while quarantined conflict:* rows remain"
        );
        let q_info = app::services::git_automation::load_active_quarantined_conflict_info()
            .await
            .expect("quarantined conflict info must remain visible");
        assert_eq!(q_info.0, "01JCONFLICTRUN0000000000001");

        // Follow-up edit to an already-quarantined path stays quarantined under conflict:*!
        write_file(
            ws.path(),
            "content/collections/articles/conflicted-0.md",
            "---\nid: 01JCONF0000000000000000001\nblueprint: article\ntitle: Conflicted Re-save\nslug: conflicted-0\nstatus: published\n---\nRe-saved.\n",
        );
        let _ = automation
            .enqueue_auto_mutation(
                &state,
                &state.content_store.config().git,
                &["content/collections/articles/conflicted-0.md".to_owned()],
                "articles",
                "update",
                "conflicted-0",
                &GitAuthor::new("Elena", "elena@fieldnotes.dev"),
                "cp_user",
            )
            .await?;
        let remaining_normal = GitPendingMutation::query()
            .filter(GitPendingMutation::batch_id.is_null())
            .count()
            .await?;
        assert_eq!(
            remaining_normal, 0,
            "re-saving an already-conflicted path must stay quarantined instead of entering normal queue"
        );

        Ok::<_, laravel::Error>(())
    })
    .await?;

    server.abort();
    Ok(())
}

#[laravel::test]
async fn p1_protected_branch_pr_recovery_and_conflict_claiming_invariants() -> laravel::Result<()> {
    use base64::Engine as _;
    use sha2::Digest as _;
    use std::sync::Arc;

    let ws = build_gitless_api_workspace("direct", "rebase_or_fail");
    let (mock_url, _recorded, server) = spawn_mock_github_api_server(Arc::new(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                "200 OK",
                r#"{"ref":"refs/heads/main","object":{"sha":"base_tip_prot"}}"#.to_owned(),
            ),
            ("GET", p) if p.starts_with("/repos/acme/fieldnotes/git/ref/heads/stoke/conflict-") => {
                ("404 Not Found", r#"{"message":"Not Found"}"#.to_owned())
            }
            ("GET", "/repos/acme/fieldnotes/git/commits/base_tip_prot") => (
                "200 OK",
                r#"{"sha":"base_tip_prot","tree":{"sha":"tree_prot"},"parents":[],"message":"init"}"#
                    .to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_prot?recursive=1") => (
                "200 OK",
                r#"{"sha":"tree_prot","truncated":false,"tree":[]}"#.to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                ("201 Created", r#"{"sha":"blob_prot_1"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/trees") => {
                ("201 Created", r#"{"sha":"tree_prot_2"}"#.to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/git/commits") => {
                ("201 Created", r#"{"sha":"commit_prot_2"}"#.to_owned())
            }
            ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                "422 Unprocessable Entity",
                r#"{"message":"Repository rule violations found: GH006 protected branch"}"#
                    .to_owned(),
            ),
            ("POST", "/repos/acme/fieldnotes/git/refs") => (
                "201 Created",
                r#"{"ref":"refs/heads/stoke/conflict-rec"}"#.to_owned(),
            ),
            ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                ("200 OK", "[]".to_owned())
            }
            ("POST", "/repos/acme/fieldnotes/pulls") => (
                "201 Created",
                r#"{"number":55,"html_url":"https://github.com/acme/fieldnotes/pull/55"}"#.to_owned(),
            ),
            other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
        }
    }))
    .await;

    let app = git_api_app(ws.path(), "sqlite::memory:", &mock_url, "ghp_prot_1234", "sync");
    app.command("migrate --force").await.assert_successful();

    app.scope(async || {
        let state = laravel::resolve::<AppState>().await?;
        let automation = laravel::resolve::<GitAutomationService>().await?;

        // 1. ProtectedBranch releases pending mutations (`batch_id = NULL`), yet clicking
        //    `push_conflict_branch_and_open_pr` MUST still claim them and open a PR (#10).
        write_file(
            ws.path(),
            "content/collections/articles/prot.md",
            "---\nid: 01JPROT0000000000000000001\nblueprint: article\ntitle: Protected\nslug: prot\nstatus: published\n---\nBody.\n",
        );
        let err = automation
            .enqueue_auto_mutation(
                &state,
                &state.content_store.config().git,
                &["content/collections/articles/prot.md".to_owned()],
                "articles",
                "create",
                "prot",
                &GitAuthor::new("Ada", "ada@fieldnotes.dev"),
                "cp_user",
            )
            .await;
        // Direct push hit ProtectedBranch, releasing rows to `batch_id = NULL`.
        assert!(err.is_ok(), "enqueue absorbs sync error into sync_run cleanly: {err:?}");
        let null_pending = GitPendingMutation::query()
            .filter(GitPendingMutation::batch_id.is_null())
            .count()
            .await?;
        assert_eq!(null_pending, 1);

        let rec = automation
            .push_conflict_branch_and_open_pr(
                &state,
                &["content/collections/articles/prot.md".to_owned()],
                Some("protected_branch"),
                None,
            )
            .await
            .expect("conflict PR recovery must claim released ProtectedBranch rows");
        assert_eq!(rec.status, "pr_opened");
        assert_eq!(rec.pr_number, Some(55));
        assert_eq!(GitPendingMutation::query().count().await?, 0);

        // 2. Simulate crashed in-flight PR recovery (`conflict:claiming:<orig_run>:<ulid>`):
        //    - MUST remain visible in `load_active_quarantined_conflict_info()` with `<orig_run>`
        //    - MUST NOT be reclaimed by normal `enqueue_auto_mutation`
        //    - Concurrent re-save on the same path MUST attach to canonical `conflict:<orig_run>`
        //      (NOT `conflict:claiming:...`) so finishing PR recovery does not drop the newer save (#11).
        write_file(
            ws.path(),
            "content/collections/articles/crashed.md",
            "---\nid: 01JCRSH0000000000000000001\nblueprint: article\ntitle: Crashed v1\nslug: crashed\nstatus: published\n---\nv1.\n",
        );
        let v1_bytes = std::fs::read(ws.path().join("content/collections/articles/crashed.md")).unwrap();
        let v1_b64 = base64::engine::general_purpose::STANDARD.encode(&v1_bytes);
        let v1_sha = hex::encode(sha2::Sha256::digest(&v1_bytes));
        create!(GitPendingMutation {
            batch_id: Some("conflict:claiming:01JORIGRUN0000000000000001:01JCRASHED0000000000000001".to_owned()),
            path: "content/collections/articles/crashed.md".to_owned(),
            collection: "articles".to_owned(),
            action: "update".to_owned(),
            slug: "crashed".to_owned(),
            author_name: "Ada".to_owned(),
            author_email: "ada@fieldnotes.dev".to_owned(),
            actor_type: "cp_user".to_owned(),
            operation: Some("upsert".to_owned()),
            content_base64: Some(v1_b64),
            content_storage_key: None,
            content_sha256: Some(v1_sha),
        })
        .await?;

        let active_q = app::services::git_automation::load_active_quarantined_conflict_info()
            .await
            .expect("crashed conflict:claiming:* batch must stay visible as active conflict");
        assert_eq!(active_q.0, "01JORIGRUN0000000000000001");
        assert_eq!(active_q.1, vec!["content/collections/articles/crashed.md"]);

        // Re-save `crashed.md` while `conflict:claiming:*` exists -> must get canonical `conflict:<orig>`!
        write_file(
            ws.path(),
            "content/collections/articles/crashed.md",
            "---\nid: 01JCRSH0000000000000000001\nblueprint: article\ntitle: Crashed v2\nslug: crashed\nstatus: published\n---\nv2.\n",
        );
        let _ = automation
            .enqueue_auto_mutation(
                &state,
                &state.content_store.config().git,
                &["content/collections/articles/crashed.md".to_owned()],
                "articles",
                "update",
                "crashed",
                &GitAuthor::new("Ada", "ada@fieldnotes.dev"),
                "cp_user",
            )
            .await?;
        let all_rows = GitPendingMutation::query()
            .order_by(GitPendingMutation::id.asc())
            .get()
            .await?;
        assert_eq!(all_rows.len(), 2);
        assert_eq!(
            all_rows[1].batch_id.as_deref(),
            Some("conflict:01JORIGRUN0000000000000001"),
            "follow-up edit during in-flight conflict:claiming:* must bind to canonical conflict:<orig_run>"
        );

        // PR recovery reclaims BOTH crashed `conflict:claiming:*` and canonical `conflict:*` rows cleanly.
        let rec2 = automation
            .push_conflict_branch_and_open_pr(
                &state,
                &["content/collections/articles/crashed.md".to_owned()],
                Some("rebase_conflict"),
                None,
            )
            .await
            .expect("PR recovery reclaims crashed conflict:claiming:* rows");
        assert_eq!(rec2.status, "pr_opened");
        assert_eq!(GitPendingMutation::query().count().await?, 0);

        Ok::<_, laravel::Error>(())
    })
    .await?;

    server.abort();
    Ok(())
}

#[laravel::test]
async fn p1_webhook_per_replica_tips_force_push_rollback_and_pending_mutation_protection()
-> laravel::Result<()> {
    use std::sync::Arc;

    let tip = Arc::new(std::sync::Mutex::new(
        "2222222222222222222222222222222222222222".to_owned(),
    ));
    let tip_s = Arc::clone(&tip);
    let c2_doc = "---\nid: 01JROLLBK00000000000000001\nblueprint: article\ntitle: Version C2\nslug: rollback-post\nstatus: published\n---\nBody C2.\n";
    let c1_doc = "---\nid: 01JROLLBK00000000000000001\nblueprint: article\ntitle: Version C1\nslug: rollback-post\nstatus: published\n---\nBody C1.\n";
    let c2_oid = stoke_git::compute_git_blob_sha1_hex(c2_doc.as_bytes());
    let c1_oid = stoke_git::compute_git_blob_sha1_hex(c1_doc.as_bytes());
    let c2_oid_s = c2_oid.clone();
    let c1_oid_s = c1_oid.clone();

    let (mock_url, _, server) = spawn_mock_github_api_server(Arc::new(move |req| {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => {
                let sha = tip_s.lock().unwrap().clone();
                (
                    "200 OK",
                    format!(r#"{{"ref":"refs/heads/main","object":{{"sha":"{sha}"}}}}"#),
                )
            }
            ("GET", "/repos/acme/fieldnotes/git/commits/2222222222222222222222222222222222222222") => (
                "200 OK",
                r#"{"sha":"2222222222222222222222222222222222222222","tree":{"sha":"tree_c2"},"parents":[],"message":"c2"}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_c2?recursive=1") => (
                "200 OK",
                format!(
                    r#"{{"sha":"tree_c2","truncated":false,"tree":[{{"path":"content/collections/articles/rollback-post.md","mode":"100644","type":"blob","sha":"{c2_oid_s}"}}]}}"#
                ),
            ),
            ("GET", "/repos/acme/fieldnotes/contents/content/collections/articles/rollback-post.md?ref=2222222222222222222222222222222222222222") => (
                "200 OK",
                c2_doc.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/commits/1111111111111111111111111111111111111111") => (
                "200 OK",
                r#"{"sha":"1111111111111111111111111111111111111111","tree":{"sha":"tree_c1"},"parents":[],"message":"c1"}"#.to_owned(),
            ),
            ("GET", "/repos/acme/fieldnotes/git/trees/tree_c1?recursive=1") => (
                "200 OK",
                format!(
                    r#"{{"sha":"tree_c1","truncated":false,"tree":[{{"path":"content/collections/articles/rollback-post.md","mode":"100644","type":"blob","sha":"{c1_oid_s}"}}]}}"#
                ),
            ),
            ("GET", "/repos/acme/fieldnotes/contents/content/collections/articles/rollback-post.md?ref=1111111111111111111111111111111111111111") => (
                "200 OK",
                c1_doc.to_owned(),
            ),
            other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
        }
    }))
    .await;

    let db_dir = tempfile::TempDir::new().unwrap();
    let db_file = db_dir.path().join("shared_webhook.sqlite");
    std::fs::write(&db_file, []).unwrap();
    let db_url = format!("sqlite://{}", db_file.display());
    let webhook_secret = "whsec_p1_multireplica_test_1234";

    let ws_a = build_gitless_api_workspace("direct", "rebase_or_fail");
    let ws_b = build_gitless_api_workspace("direct", "rebase_or_fail");
    for ws in [&ws_a, &ws_b] {
        write_file(
            ws.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ntemplate: default.html\ndefault_blueprint: article\n",
        );
    }

    let make_replica = |root: &Path| {
        let automation = GitAutomationService::new();
        automation.set_overrides(GitAutomationOverrides {
            allow_local_remotes_for_tests: false,
            github_client_override: Some(
                stoke_git::GitHubClient::for_loopback_test(&mock_url).expect("loopback client"),
            ),
            secrets_override: Some(GitAuthSecrets::default().with_token("ghp_webhook_replica_tok")),
        });
        app::app::configure_with_root(root)
            .for_testing(root)
            .with_envs([
                ("APP_ENV", "testing"),
                ("APP_KEY", "base64:dGVzdC1zdG9rZS1naXQtYXBpLWF1dG8tcmVwbGljYQ=="),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", db_url.as_str()),
                ("CACHE_STORE", "database"),
                ("QUEUE_CONNECTION", "sync"),
                ("STOKE_GIT_WEBHOOK_SECRET", webhook_secret),
            ])
            .with_services(move |services| {
                services.instance(automation);
            })
            .create()
    };

    let replica_a = make_replica(ws_a.path());
    replica_a.command("migrate --force").await.assert_successful();
    let replica_b = make_replica(ws_b.path());

    // 1. Push C2 lands on Replica A -> updates Replica A's disk.
    let push_c2 = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "before": "1111111111111111111111111111111111111111",
        "after": "2222222222222222222222222222222222222222",
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": [{ "added": ["content/collections/articles/rollback-post.md"], "modified": [], "removed": [] }]
    }))
    .unwrap();
    let resp_a = replica_a
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "deliv-replica-a-c2")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sign_github_webhook_body(webhook_secret, &push_c2))
        .body(push_c2.clone())
        .await;
    resp_a.assert_ok();
    assert_eq!(resp_a.json()["reloaded"], true);

    // 2. Replica B (sharing the same `CACHE_STORE=database`!) MUST NOT see Replica A's tip as
    //    `already_synced` — it must sync C2 onto its own disk (#12)!
    let resp_b = replica_b
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "deliv-replica-b-c2")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sign_github_webhook_body(webhook_secret, &push_c2))
        .body(push_c2)
        .await;
    resp_b.assert_ok();
    assert_eq!(
        resp_b.json()["reloaded"],
        true,
        "Replica B must sync onto its own disk instead of reading Replica A's tip from shared cache"
    );
    assert!(
        std::fs::read_to_string(ws_b.path().join("content/collections/articles/rollback-post.md"))
            .unwrap()
            .contains("Version C2")
    );

    // 3. Force-push rollback `C2 -> C1` (`forced: true`, `commits: []`) MUST reconcile the tree
    //    and roll back Replica A's disk + ContentStore to Version C1 (#13)!
    *tip.lock().unwrap() = "1111111111111111111111111111111111111111".to_owned();
    let rollback_body = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "before": "2222222222222222222222222222222222222222",
        "after": "1111111111111111111111111111111111111111",
        "forced": true,
        "deleted": false,
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": []
    }))
    .unwrap();
    let resp_rb = replica_a
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "deliv-rollback-c1")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sign_github_webhook_body(webhook_secret, &rollback_body))
        .body(rollback_body)
        .await;
    resp_rb.assert_ok();
    assert_eq!(resp_rb.json()["reloaded"], true);
    assert!(
        std::fs::read_to_string(ws_a.path().join("content/collections/articles/rollback-post.md"))
            .unwrap()
            .contains("Version C1"),
        "force-push rollback with empty commits must revert local content to C1"
    );

    // 4. Unpushed local CP edit queued in `git_pending_mutations` MUST NOT be deleted or
    //    overwritten by tree reconciliation (#16)!
    write_file(
        ws_b.path(),
        "content/collections/articles/local-unpushed.md",
        "---\nid: 01JUNPUSH00000000000000001\nblueprint: article\ntitle: Unpushed Draft\nslug: local-unpushed\nstatus: draft\n---\nKeep me.\n",
    );
    replica_b
        .scope(async || {
            create!(GitPendingMutation {
                batch_id: None,
                path: "content/collections/articles/local-unpushed.md".to_owned(),
                collection: "articles".to_owned(),
                action: "create".to_owned(),
                slug: "local-unpushed".to_owned(),
                author_name: "Ada".to_owned(),
                author_email: "ada@fieldnotes.dev".to_owned(),
                actor_type: "cp_user".to_owned(),
                operation: Some("upsert".to_owned()),
                content_base64: None,
                content_storage_key: None,
                content_sha256: None,
            })
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await?;

    let rollback_body_b = serde_json::to_vec(&serde_json::json!({
        "ref": "refs/heads/main",
        "before": "2222222222222222222222222222222222222222",
        "after": "1111111111111111111111111111111111111111",
        "forced": true,
        "deleted": false,
        "repository": { "full_name": "acme/fieldnotes" },
        "commits": []
    }))
    .unwrap();
    let resp_rb_b = replica_b
        .post("/api/v1/webhooks/github-content-sync")
        .header("x-github-event", "push")
        .header("x-github-delivery", "deliv-rollback-b-c1")
        .header("content-type", "application/json")
        .header("x-hub-signature-256", sign_github_webhook_body(webhook_secret, &rollback_body_b))
        .body(rollback_body_b)
        .await;
    resp_rb_b.assert_ok();
    assert!(
        ws_b.path().join("content/collections/articles/local-unpushed.md").is_file(),
        "unpushed local CP file queued in git_pending_mutations must NOT be deleted by remote tree sync"
    );

    server.abort();
    Ok(())
}
