//! Stoke Git CLI commands (`stoke git:status`, `stoke git:sync`, `stoke git:push`) (`T9.4`).
//!
//! All commands operate cleanly for cron jobs, CI pipelines, and operators without ever printing
//! secret tokens or private keys to stdout/stderr.

use std::path::PathBuf;

use laravel::console::{Console, clap};
use serde::{Deserialize, Serialize};
use stoke_git::{
    EffectiveGitTransport, GitRemoteInfo, GitSecretPresence, GitSummary, PushOutcome,
    sanitize_git_error_message,
};

use crate::console::load_cli_workspace_state_async;
use crate::console::workspace_db::is_same_workspace;
use crate::models::GitSyncRun;
use crate::services::git_automation::{
    GitAutomationService, GitSyncMode, GitSyncTrigger, GitWorkerHealth, check_git_worker_health,
    count_pending_mutations, create_sync_run_row, effective_sync_branches,
    resolve_effective_transport_for_state, resolve_optional_bot_committer, sync_status_for_error,
};
use crate::state::AppState;

/// Secret-free diagnostic snapshot emitted by `stoke git:status --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitStatusCliReport {
    pub ok: bool,
    pub transport: String,
    pub resolved_transport: String,
    pub repository: Option<String>,
    pub summary: GitSummary,
    pub remote: Option<GitRemoteInfo>,
    pub enabled: bool,
    pub auto_commit: bool,
    pub auto_push: bool,
    pub queue_enabled: bool,
    pub dispatch_delay_seconds: u64,
    pub push_mode: String,
    pub conflict_strategy: String,
    pub auth_method: String,
    pub secrets: GitSecretPresence,
    pub pending_mutations: usize,
    pub worker_health: Option<GitWorkerHealth>,
    pub recent_runs: Vec<GitSyncRunCliSummary>,
}

/// Compact summary of a `git_sync_runs` record for CLI diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSyncRunCliSummary {
    pub run_id: String,
    pub trigger: String,
    pub mode: String,
    pub status: String,
    pub branch: String,
    pub commits_pushed: i32,
    pub pr_url: Option<String>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

/// Structured output emitted by `stoke git:sync --json` and `stoke git:push --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSyncCliReport {
    pub ok: bool,
    pub run_id: String,
    pub status: String,
    pub mode: String,
    pub remote: String,
    pub branch: String,
    pub target_branch: Option<String>,
    pub commit_hash: Option<String>,
    pub committed_files: Vec<String>,
    pub commits_pushed: usize,
    pub pr_url: Option<String>,
    pub pr_number: Option<u64>,
    pub conflicted_files: Vec<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
}

/// CLI command inspecting Git repository, remote, auth readiness, pending mutations, and sync health.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "git:status",
    alias = "stoke:git:status",
    about = "Show Git repository status, configured remote, auth secret presence, and sync queue health"
)]
pub struct GitStatusCommand {
    /// Optional workspace directory override (defaults to current directory).
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit structured JSON status report to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl GitStatusCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let (state, using_default_workspace) = match resolve_workspace_state(self.path.as_deref()).await {
            Ok(pair) => pair,
            Err(err) => {
                if self.json {
                    console.line(
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": false,
                            "error": err,
                        }))
                        .unwrap_or_default(),
                    );
                } else {
                    console.error(err);
                }
                return Ok(1);
            }
        };

        let automation = resolve_git_automation().await;
        let git_cfg = state.content_store.config().git.clone();
        let resolved_transport = resolve_effective_transport_for_state(&state, &git_cfg).await;
        let summary = if using_default_workspace {
            automation.summary_for_transport(&state).await
        } else if resolved_transport == EffectiveGitTransport::GithubApi {
            let opts = automation.build_remote_options(&state.root_dir, git_cfg.clone());
            stoke_git::summary_api(&opts, 0).await
        } else {
            state.git_service.summary(&git_cfg.branch).await
        };
        let remote = match resolved_transport {
            EffectiveGitTransport::LocalCli => state
                .git_service
                .inspect_remote(&git_cfg.remote)
                .await
                .ok()
                .flatten(),
            EffectiveGitTransport::GithubApi => None,
        };
        let secrets = automation.resolve_secrets(&state.root_dir).presence();

        let (pending_mutations, worker_health, recent_runs) = if using_default_workspace {
            let pending = count_pending_mutations().await;
            let health = Some(check_git_worker_health().await);
            let runs = GitSyncRun::query()
                .order_by(GitSyncRun::id.desc())
                .limit(5)
                .get()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|r| GitSyncRunCliSummary {
                    run_id: r.run_id,
                    trigger: r.trigger,
                    mode: r.mode,
                    status: r.status,
                    branch: r.branch,
                    commits_pushed: r.commits_pushed,
                    pr_url: r.pr_url,
                    error_code: r.error_code,
                    error_message: r.error_message,
                })
                .collect();
            (pending, health, runs)
        } else {
            (0, None, Vec::new())
        };

        let report = GitStatusCliReport {
            ok: true,
            transport: git_cfg.transport.as_str().to_owned(),
            resolved_transport: resolved_transport.as_str().to_owned(),
            repository: git_cfg.repository.clone(),
            summary,
            remote,
            enabled: git_cfg.enabled,
            auto_commit: git_cfg.auto_commit,
            auto_push: git_cfg.auto_push,
            queue_enabled: git_cfg.queue.enabled,
            dispatch_delay_seconds: git_cfg.queue.dispatch_delay_seconds,
            push_mode: git_cfg.push_mode.as_str().to_owned(),
            conflict_strategy: git_cfg.conflict_strategy.as_str().to_owned(),
            auth_method: git_cfg.auth.method.as_str().to_owned(),
            secrets,
            pending_mutations,
            worker_health,
            recent_runs,
        };

        if self.json {
            let payload = serde_json::to_string_pretty(&report).map_err(|err| {
                std::io::Error::other(format!("failed to serialize git status report: {err}"))
            })?;
            console.line(payload);
        } else {
            render_human_status(console, &report);
        }

        Ok(0)
    }
}

/// CLI command committing allowlisted content changes and pushing to the configured remote.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "git:sync",
    alias = "stoke:git:sync",
    about = "Commit pending allowlisted content changes and push to the configured remote"
)]
pub struct GitSyncCommand {
    /// Only commit pending changes locally without pushing to the remote.
    #[arg(long)]
    pub commit_only: bool,

    /// Only push existing local commits without creating a new commit.
    #[arg(long)]
    pub push_only: bool,

    /// Optional workspace directory override (defaults to current directory).
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit structured JSON sync report to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl GitSyncCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if self.commit_only && self.push_only {
            return emit_cli_error(
                console,
                self.json,
                "Cannot specify both '--commit-only' and '--push-only'.",
            );
        }

        let (state, using_default_workspace) =
            match resolve_workspace_state(self.path.as_deref()).await {
                Ok(pair) => pair,
                Err(err) => return emit_cli_error(console, self.json, &err),
            };
        let automation = resolve_git_automation().await;
        let git_cfg = state.content_store.config().git.clone();
        let resolved_transport = resolve_effective_transport_for_state(&state, &git_cfg).await;

        if self.commit_only && resolved_transport == EffectiveGitTransport::GithubApi {
            return emit_cli_error(
                console,
                self.json,
                "Cannot use '--commit-only' with 'git.transport: github_api' (no local Git repository exists; omit '--commit-only' to commit and push directly via GitHub API).",
            );
        }

        let mode = if self.commit_only {
            GitSyncMode::CommitOnly
        } else if self.push_only {
            // Keep `--push-only` strictly push-only even when `git.push_mode == pull_request`.
            GitSyncMode::PushOnly
        } else if git_cfg.push_mode == stoke_core::config::GitPushMode::PullRequest {
            GitSyncMode::PullRequest
        } else {
            GitSyncMode::CommitAndPush
        };

        let run_id = ulid::Ulid::generate().to_string();
        if !using_default_workspace {
            return run_isolated_cli_sync(
                console,
                self.json,
                &state,
                &automation,
                &run_id,
                mode,
                !self.push_only,
                !self.commit_only,
            )
            .await;
        }

        let uses_pr_branch = mode == GitSyncMode::PullRequest
            || (mode.should_push()
                && git_cfg.push_mode == stoke_core::config::GitPushMode::PullRequest);
        let branch = if uses_pr_branch {
            git_cfg.pr_branch.clone()
        } else {
            git_cfg.branch.clone()
        };
        let target = uses_pr_branch.then(|| git_cfg.branch.clone());
        let _ = create_sync_run_row(
            &run_id,
            None,
            GitSyncTrigger::Cli,
            mode,
            "queued",
            &git_cfg.remote,
            &branch,
            target.as_deref(),
            None,
        )
        .await;

        let result = automation
            .execute_sync_run(
                &state,
                &run_id,
                GitSyncTrigger::Cli,
                mode,
                None,
                1,
                !self.push_only,
                false,
            )
            .await;

        let secrets = automation.resolve_secrets(&state.root_dir);
        let secret_vals = secrets.active_redaction_values();
        emit_sync_outcome(console, self.json, &run_id, mode, &git_cfg, &secret_vals, result)
    }
}

/// CLI command pushing committed local `HEAD` to the configured remote/branch without force-pushing.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "git:push",
    alias = "stoke:git:push",
    about = "Push committed local content to the configured Git remote (strictly no force-push)"
)]
pub struct GitPushCommand {
    /// Optional remote name override (defaults to `git.remote` from config/stoke.yaml).
    #[arg(long)]
    pub remote: Option<String>,

    /// Optional target branch override (defaults to `git.branch` from config/stoke.yaml).
    #[arg(long)]
    pub branch: Option<String>,

    /// Optional workspace directory override (defaults to current directory).
    #[arg(long)]
    pub path: Option<PathBuf>,

    /// Emit structured JSON push report to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl GitPushCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let (state, using_default_workspace) =
            match resolve_workspace_state(self.path.as_deref()).await {
                Ok(pair) => pair,
                Err(err) => return emit_cli_error(console, self.json, &err),
            };
        let automation = resolve_git_automation().await;
        let mut git_cfg = state.content_store.config().git.clone();

        if let Some(ref remote) = self.remote {
            git_cfg.remote = remote.clone();
        }
        if let Some(ref branch) = self.branch {
            git_cfg.branch = branch.clone();
        }

        // `stoke git:push` is strictly push-only (never commits pending mutations even in PR mode;
        // `execute_sync_run` and `sync_and_push` still honor `git.push_mode == pull_request`).
        let mode = GitSyncMode::PushOnly;

        let run_id = ulid::Ulid::generate().to_string();
        if using_default_workspace {
            let (branch, target) = effective_sync_branches(&git_cfg, mode);
            let _ = create_sync_run_row(
                &run_id,
                None,
                GitSyncTrigger::Cli,
                mode,
                "queued",
                &git_cfg.remote,
                &branch,
                target.as_deref(),
                None,
            )
            .await;
            let result = automation
                .execute_sync_run_with_overrides(
                    &state,
                    &run_id,
                    GitSyncTrigger::Cli,
                    mode,
                    None,
                    1,
                    false,
                    false,
                    self.remote.clone(),
                    self.branch.clone(),
                )
                .await;
            let secrets = automation.resolve_secrets(&state.root_dir);
            let secret_vals = secrets.active_redaction_values();
            return emit_sync_outcome(
                console,
                self.json,
                &run_id,
                mode,
                &git_cfg,
                &secret_vals,
                result,
            );
        }

        // Isolated push against an external `--path <OTHER_DIR>` workspace.
        if resolve_effective_transport_for_state(&state, &git_cfg).await
            == EffectiveGitTransport::GithubApi
        {
            return emit_cli_error(
                console,
                self.json,
                "Cannot run `stoke git:push --path <OTHER_DIR>` with `github_api` transport because pending mutations live in that workspace's database; run `stoke git:push` from that workspace directory.",
            );
        }
        let mut opts = automation.build_remote_options(&state.root_dir, git_cfg.clone());
        opts.committer = resolve_optional_bot_committer(&state.git_service, &opts).await;
        let secret_vals_owned: Vec<String> = opts
            .secrets
            .active_redaction_values()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let secret_vals: Vec<&str> = secret_vals_owned.iter().map(String::as_str).collect();
        match state.git_service.sync_and_push(&opts).await {
            Ok(outcome) => {
                let report = match outcome {
                    PushOutcome::UpToDate {
                        remote,
                        branch,
                        head_hash,
                    } => GitSyncCliReport {
                        ok: true,
                        run_id,
                        status: "up_to_date".to_owned(),
                        mode: mode.as_str().to_owned(),
                        remote,
                        branch,
                        target_branch: None,
                        commit_hash: Some(head_hash),
                        committed_files: Vec::new(),
                        commits_pushed: 0,
                        pr_url: None,
                        pr_number: None,
                        conflicted_files: Vec::new(),
                        error_code: None,
                        error: None,
                    },
                    PushOutcome::Pushed {
                        remote,
                        branch,
                        head_hash,
                        commits_pushed,
                    } => GitSyncCliReport {
                        ok: true,
                        run_id,
                        status: "pushed".to_owned(),
                        mode: mode.as_str().to_owned(),
                        remote,
                        branch,
                        target_branch: None,
                        commit_hash: Some(head_hash),
                        committed_files: Vec::new(),
                        commits_pushed,
                        pr_url: None,
                        pr_number: None,
                        conflicted_files: Vec::new(),
                        error_code: None,
                        error: None,
                    },
                    PushOutcome::PullRequestOpened {
                        remote,
                        branch,
                        target_branch,
                        head_hash,
                        commits_pushed,
                        pr_url,
                        pr_number,
                        conflicted_files,
                        ..
                    } => GitSyncCliReport {
                        ok: true,
                        run_id,
                        status: "pr_opened".to_owned(),
                        mode: mode.as_str().to_owned(),
                        remote,
                        branch,
                        target_branch: Some(target_branch),
                        commit_hash: Some(head_hash),
                        committed_files: Vec::new(),
                        commits_pushed,
                        pr_url: Some(pr_url),
                        pr_number: Some(pr_number),
                        conflicted_files,
                        error_code: None,
                        error: None,
                    },
                };
                print_sync_report(console, self.json, &report)?;
                Ok(0)
            }
            Err(err) => {
                let safe_msg = sanitize_git_error_message(&err.to_string(), &secret_vals, 512);
                let conflicted = match &err {
                    stoke_git::GitRemoteError::RebaseConflict {
                        conflicted_files, ..
                    } => conflicted_files.clone(),
                    _ => Vec::new(),
                };
                let (effective_branch, target_branch) = effective_sync_branches(&git_cfg, mode);
                let report = GitSyncCliReport {
                    ok: false,
                    run_id,
                    status: sync_status_for_error(&err).to_owned(),
                    mode: mode.as_str().to_owned(),
                    remote: git_cfg.remote,
                    branch: effective_branch,
                    target_branch,
                    commit_hash: None,
                    committed_files: Vec::new(),
                    commits_pushed: 0,
                    pr_url: None,
                    pr_number: None,
                    conflicted_files: conflicted,
                    error_code: Some(err.error_code().to_owned()),
                    error: Some(safe_msg),
                };
                print_sync_report(console, self.json, &report)?;
                Ok(1)
            }
        }
    }
}

/// Executes `stoke git:sync --path <OTHER_DIR>` strictly against the target workspace without
/// touching the CWD application's SQL tables, cache lock, or Reverb broker.
#[allow(clippy::too_many_arguments)]
async fn run_isolated_cli_sync(
    console: &mut Console,
    as_json: bool,
    state: &AppState,
    automation: &GitAutomationService,
    run_id: &str,
    mode: GitSyncMode,
    should_commit: bool,
    should_push: bool,
) -> laravel::Result<u8> {
    let git_cfg = state.content_store.config().git.clone();
    if resolve_effective_transport_for_state(state, &git_cfg).await
        == EffectiveGitTransport::GithubApi
    {
        return emit_cli_error(
            console,
            as_json,
            "Cannot run `stoke git:sync --path <OTHER_DIR>` with `github_api` transport because pending mutations live in that workspace's database; run `stoke git:sync` from that workspace directory.",
        );
    }
    let mut opts = automation.build_remote_options(&state.root_dir, git_cfg.clone());
    let committer = resolve_optional_bot_committer(&state.git_service, &opts).await;
    opts.committer = committer.clone();
    let secret_vals_owned: Vec<String> = opts
        .secrets
        .active_redaction_values()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let secret_vals: Vec<&str> = secret_vals_owned.iter().map(String::as_str).collect();
    let (effective_branch, target_branch) = effective_sync_branches(&git_cfg, mode);

    let mut committed_hash: Option<String> = None;
    let mut committed_files: Vec<String> = Vec::new();

    if should_commit {
        match state.git_service.status().await {
            Ok(changes) if !changes.is_empty() => {
                let paths: Vec<String> = changes.into_iter().map(|c| c.path).collect();
                let author = stoke_git::GitAuthor::stoke_default();
                let total_chunks = paths.len().div_ceil(stoke_git::repo::MAX_STAGE_PATHS);
                for (idx, chunk) in paths
                    .chunks(stoke_git::repo::MAX_STAGE_PATHS)
                    .enumerate()
                {
                    let summary = if chunk.len() == 1 {
                        format!("content: update {}", chunk[0])
                    } else {
                        format!("content: sync {} files", chunk.len())
                    };
                    let msg = if total_chunks > 1 {
                        format!("{summary} (part {}/{total_chunks})", idx + 1)
                    } else {
                        summary
                    };
                    let msg = if git_cfg.commit_ci_skip && !msg.contains("[skip ci]") {
                        format!("{msg} [skip ci]")
                    } else {
                        msg
                    };
                    match state
                        .git_service
                        .stage_and_commit_with_committer(chunk, &msg, &author, committer.as_ref())
                        .await
                    {
                        Ok(res) => {
                            committed_hash = Some(res.hash);
                            committed_files.extend(res.committed_files);
                        }
                        Err(stoke_git::GitError::NothingToCommit) => {}
                        Err(err) => {
                            let safe = sanitize_git_error_message(&err.to_string(), &secret_vals, 512);
                            let report = GitSyncCliReport {
                                ok: false,
                                run_id: run_id.to_owned(),
                                status: "failed".to_owned(),
                                mode: mode.as_str().to_owned(),
                                remote: git_cfg.remote,
                                branch: effective_branch,
                                target_branch,
                                commit_hash: committed_hash,
                                committed_files,
                                commits_pushed: 0,
                                pr_url: None,
                                pr_number: None,
                                conflicted_files: Vec::new(),
                                error_code: Some("local_git_error".to_owned()),
                                error: Some(safe),
                            };
                            print_sync_report(console, as_json, &report)?;
                            return Ok(1);
                        }
                    }
                }
            }
            Ok(_) => {}
            Err(err) => {
                let safe = sanitize_git_error_message(&err.to_string(), &secret_vals, 512);
                return emit_cli_error(console, as_json, &safe);
            }
        }
    }

    if !should_push {
        let status = if committed_hash.is_some() {
            "committed"
        } else {
            "up_to_date"
        };
        let report = GitSyncCliReport {
            ok: true,
            run_id: run_id.to_owned(),
            status: status.to_owned(),
            mode: mode.as_str().to_owned(),
            remote: git_cfg.remote,
            branch: git_cfg.branch,
            target_branch: None,
            commit_hash: committed_hash,
            committed_files,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: Vec::new(),
            error_code: None,
            error: None,
        };
        print_sync_report(console, as_json, &report)?;
        return Ok(0);
    }

    if mode == GitSyncMode::PullRequest {
        opts.git_config.push_mode = stoke_core::config::GitPushMode::PullRequest;
    }

    match state.git_service.sync_and_push(&opts).await {
        Ok(outcome) => {
            let report = match outcome {
                PushOutcome::UpToDate {
                    remote,
                    branch,
                    head_hash,
                } => GitSyncCliReport {
                    ok: true,
                    run_id: run_id.to_owned(),
                    status: if committed_hash.is_some() {
                        "committed".to_owned()
                    } else {
                        "up_to_date".to_owned()
                    },
                    mode: mode.as_str().to_owned(),
                    remote,
                    branch,
                    target_branch: None,
                    commit_hash: committed_hash.or(Some(head_hash)),
                    committed_files,
                    commits_pushed: 0,
                    pr_url: None,
                    pr_number: None,
                    conflicted_files: Vec::new(),
                    error_code: None,
                    error: None,
                },
                PushOutcome::Pushed {
                    remote,
                    branch,
                    head_hash,
                    commits_pushed,
                } => GitSyncCliReport {
                    ok: true,
                    run_id: run_id.to_owned(),
                    status: "pushed".to_owned(),
                    mode: mode.as_str().to_owned(),
                    remote,
                    branch,
                    target_branch: None,
                    commit_hash: committed_hash.or(Some(head_hash)),
                    committed_files,
                    commits_pushed,
                    pr_url: None,
                    pr_number: None,
                    conflicted_files: Vec::new(),
                    error_code: None,
                    error: None,
                },
                PushOutcome::PullRequestOpened {
                    remote,
                    branch,
                    target_branch,
                    head_hash,
                    commits_pushed,
                    pr_url,
                    pr_number,
                    conflicted_files,
                    ..
                } => GitSyncCliReport {
                    ok: true,
                    run_id: run_id.to_owned(),
                    status: "pr_opened".to_owned(),
                    mode: mode.as_str().to_owned(),
                    remote,
                    branch,
                    target_branch: Some(target_branch),
                    commit_hash: committed_hash.or(Some(head_hash)),
                    committed_files,
                    commits_pushed,
                    pr_url: Some(pr_url),
                    pr_number: Some(pr_number),
                    conflicted_files,
                    error_code: None,
                    error: None,
                },
            };
            print_sync_report(console, as_json, &report)?;
            Ok(0)
        }
        Err(err) => {
            let safe_msg = sanitize_git_error_message(&err.to_string(), &secret_vals, 512);
            let conflicted = match &err {
                stoke_git::GitRemoteError::RebaseConflict {
                    conflicted_files, ..
                } => conflicted_files.clone(),
                _ => Vec::new(),
            };
            let report = GitSyncCliReport {
                ok: false,
                run_id: run_id.to_owned(),
                status: sync_status_for_error(&err).to_owned(),
                mode: mode.as_str().to_owned(),
                remote: git_cfg.remote,
                branch: effective_branch,
                target_branch,
                commit_hash: committed_hash,
                committed_files,
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: conflicted,
                error_code: Some(err.error_code().to_owned()),
                error: Some(safe_msg),
            };
            print_sync_report(console, as_json, &report)?;
            Ok(1)
        }
    }
}

async fn resolve_workspace_state(path: Option<&std::path::Path>) -> Result<(AppState, bool), String> {
    if let Some(dir) = path {
        if is_same_workspace(dir).await
            && let Ok(state) = laravel::resolve::<AppState>().await
        {
            return Ok(((*state).clone(), true));
        }
        let state = load_cli_workspace_state_async(dir).await?;
        return Ok((state, false));
    }
    match laravel::resolve::<AppState>().await {
        Ok(state) => Ok(((*state).clone(), true)),
        Err(_) => {
            let cwd = std::env::current_dir()
                .map_err(|err| format!("failed to determine current directory: {err}"))?;
            let state = load_cli_workspace_state_async(&cwd).await?;
            Ok((state, false))
        }
    }
}

async fn resolve_git_automation() -> GitAutomationService {
    match laravel::resolve::<GitAutomationService>().await {
        Ok(svc) => (*svc).clone(),
        Err(_) => GitAutomationService::new(),
    }
}

fn emit_cli_error(console: &mut Console, as_json: bool, msg: &str) -> laravel::Result<u8> {
    if as_json {
        console.line(
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": false,
                "error": msg,
            }))
            .unwrap_or_default(),
        );
    } else {
        console.error(msg);
    }
    Ok(1)
}

fn emit_sync_outcome(
    console: &mut Console,
    as_json: bool,
    run_id: &str,
    mode: GitSyncMode,
    git_cfg: &stoke_core::config::GitConfig,
    secret_vals: &[&str],
    result: Result<crate::services::git_automation::GitSyncExecutionReport, stoke_git::GitRemoteError>,
) -> laravel::Result<u8> {
    match result {
        Ok(exec) => {
            let report = GitSyncCliReport {
                ok: true,
                run_id: exec.run_id,
                status: exec.status,
                mode: exec.mode,
                remote: exec.remote,
                branch: exec.branch,
                target_branch: exec.target_branch,
                commit_hash: exec.commit_hash,
                committed_files: exec.committed_files,
                commits_pushed: exec.commits_pushed,
                pr_url: exec.pr_url,
                pr_number: exec.pr_number,
                conflicted_files: exec.conflicted_files,
                error_code: None,
                error: None,
            };
            print_sync_report(console, as_json, &report)?;
            Ok(0)
        }
        Err(err) => {
            let conflicted = match &err {
                stoke_git::GitRemoteError::RebaseConflict {
                    conflicted_files, ..
                } => conflicted_files.clone(),
                _ => Vec::new(),
            };
            let (effective_branch, target_branch) = effective_sync_branches(git_cfg, mode);
            let report = GitSyncCliReport {
                ok: false,
                run_id: run_id.to_owned(),
                status: sync_status_for_error(&err).to_owned(),
                mode: mode.as_str().to_owned(),
                remote: git_cfg.remote.clone(),
                branch: effective_branch,
                target_branch,
                commit_hash: None,
                committed_files: Vec::new(),
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: conflicted,
                error_code: Some(err.error_code().to_owned()),
                error: Some(sanitize_git_error_message(&err.to_string(), secret_vals, 512)),
            };
            print_sync_report(console, as_json, &report)?;
            Ok(1)
        }
    }
}

fn print_sync_report(
    console: &mut Console,
    as_json: bool,
    report: &GitSyncCliReport,
) -> laravel::Result<()> {
    if as_json {
        let payload = serde_json::to_string_pretty(report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize git sync report: {err}"))
        })?;
        console.line(payload);
        return Ok(());
    }

    if report.ok {
        match report.status.as_str() {
            "up_to_date" => console.info(format!(
                "Git repository is already up to date ({}/{}).",
                report.remote, report.branch
            )),
            "committed" => console.info(format!(
                "Committed {} file(s) locally on `{}` ({}).",
                report.committed_files.len(),
                report.branch,
                report.commit_hash.as_deref().unwrap_or("HEAD")
            )),
            "pushed" => console.info(format!(
                "Pushed {} commit(s) to `{}/{}`.",
                report.commits_pushed, report.remote, report.branch
            )),
            "pr_opened" => console.info(format!(
                "Pushed `{}` and opened/updated PR #{} -> `{}`: {}",
                report.branch,
                report.pr_number.unwrap_or(0),
                report.target_branch.as_deref().unwrap_or("main"),
                report.pr_url.as_deref().unwrap_or("")
            )),
            other => console.info(format!("Git sync finished with status `{other}`.")),
        }
    } else {
        console.error(format!(
            "Git sync failed ({}): {}",
            report.error_code.as_deref().unwrap_or("error"),
            report.error.as_deref().unwrap_or("unknown error")
        ));
        if !report.conflicted_files.is_empty() {
            console.line(format!(
                "  Conflicted files: {}",
                report.conflicted_files.join(", ")
            ));
        }
    }
    Ok(())
}

fn render_human_status(console: &mut Console, report: &GitStatusCliReport) {
    console.line("Stoke Git Status");
    console.line(format!(
        "  Transport:          {} (resolved: {})",
        report.transport, report.resolved_transport
    ));
    if let Some(ref repo) = report.repository {
        console.line(format!("  Repository:         {repo}"));
    }
    console.line(format!(
        "  Git repository:     {}",
        if report.summary.is_repo { "yes" } else { "no" }
    ));
    console.line(format!(
        "  Branch:             {} ({})",
        report.summary.branch, report.summary.synced_label
    ));
    if let Some(ref remote) = report.remote {
        console.line(format!(
            "  Remote ({}):    {} [{:?}]",
            remote.name, remote.url, remote.protocol
        ));
        if let Some(ref slug) = remote.github_repo {
            console.line(format!("  GitHub repo:        {}", slug.full_name()));
        }
    } else {
        console.line("  Remote:             not configured");
    }
    console.line(format!(
        "  Automation:         enabled={}, auto_commit={}, auto_push={}, queue={} ({}s delay)",
        report.enabled,
        report.auto_commit,
        report.auto_push,
        report.queue_enabled,
        report.dispatch_delay_seconds
    ));
    console.line(format!(
        "  Push policy:        mode={}, conflict_strategy={}, auth={}",
        report.push_mode, report.conflict_strategy, report.auth_method
    ));
    console.line(format!(
        "  .env secrets:       github_app_key={}, token={}, ssh_key={}",
        if report.secrets.github_app_private_key_configured {
            "configured"
        } else {
            "missing"
        },
        if report.secrets.token_configured {
            "configured"
        } else {
            "missing"
        },
        if report.secrets.ssh_private_key_configured {
            "configured"
        } else {
            "missing"
        }
    ));
    console.line(format!(
        "  Pending mutations:  {}",
        report.pending_mutations
    ));
    if let Some(ref health) = report.worker_health
        && let Some(ref hint) = health.hint
    {
        console.warn(hint);
    }
}
