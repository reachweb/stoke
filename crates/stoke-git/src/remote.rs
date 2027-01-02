//! Hardened non-interactive remote Git operations (`fetch`, `push --atomic --porcelain`,
//! clean `rebase` with guaranteed `rebase --abort`, protected-branch `GH006`/`GH013` detection,
//! and Pull Request publishing / conflict recovery) (`T9.2`, `R9.1`).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use chrono::Utc;
use gix::bstr::ByteSlice as _;
use serde::{Deserialize, Serialize};
use stoke_core::config::{
    GitAuthMethod, GitConfig, GitConflictStrategy, GitPushMode, is_valid_git_branch_name,
    is_valid_git_branch_prefix, is_valid_git_remote_name,
};
use thiserror::Error;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use ulid::Ulid;

use crate::auth::{
    EphemeralHttpsCredential, EphemeralSshConfig, GitAuthError, GitAuthSecrets,
    InstallationTokenCache, normalize_git_http_host, redact_git_output, sanitize_git_error_message,
    sign_github_app_jwt,
};
use crate::github::{
    DEFAULT_GITHUB_API_BASE_URL, GitHubClient, GitHubConnectionInfo, PullRequestRequest,
};
use crate::repo::{
    GitAuthor, GitError, GitHubRepoSlug, GitRemoteInfo, GitRemoteProtocol, GitService,
    INDEX_LOCK_MAX_ATTEMPTS, apply_hardened_git_env_and_safe_dir, is_index_lock_error,
    open_repo_exact, read_remote_urls_sync, wait_for_index_lock,
};

/// Timeout enforced on network-facing `git fetch` / `git push` / `git ls-remote` subprocesses.
pub const REMOTE_GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Timeout enforced on local `git rebase` / `git rebase --abort` subprocesses.
const REBASE_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

/// Maximum sanitized error string length embedded in [`GitRemoteError`].
const MAX_REMOTE_ERROR_CHARS: usize = 512;

/// Maximum rebase-and-push retry rounds on concurrent non-fast-forward updates.
const MAX_REBASE_PUSH_ATTEMPTS: usize = 2;

/// Structured errors returned by remote Git and GitHub operations.
#[derive(Debug, Error)]
pub enum GitRemoteError {
    /// Workspace root is not a Git repository.
    #[error("workspace root '{root}' is not a Git repository")]
    NotARepository { root: PathBuf },

    /// Configured remote name failed validation.
    #[error("invalid Git remote name '{remote}': {reason}")]
    InvalidRemote { remote: String, reason: String },

    /// Configured remote does not exist in `.git/config`.
    #[error("Git remote '{remote}' is not configured in this repository")]
    RemoteNotConfigured { remote: String },

    /// Configured remote URL failed fail-closed security validation.
    #[error("unsafe Git remote URL '{url}': {reason}")]
    UnsafeRemoteUrl { url: String, reason: String },

    /// Target branch name failed `git check-ref-format` or option-injection checks.
    #[error("invalid Git branch '{branch}': {reason}")]
    InvalidBranch { branch: String, reason: String },

    /// Required authentication settings or `.env` secrets are missing or mismatched.
    #[error("Git authentication ({method}) is not configured: {reason}")]
    AuthNotConfigured { method: String, reason: String },

    /// Remote Git server or GitHub API rejected authentication or authorization.
    #[error("Git authentication failed: {message}")]
    AuthFailed { message: String },

    /// Target branch rejected the push due to GitHub branch protection (`GH006`) or rulesets (`GH013`).
    #[error("branch '{branch}' is protected ({}): {message}", rule_code.as_deref().unwrap_or("protected"))]
    ProtectedBranch {
        branch: String,
        rule_code: Option<String>,
        message: String,
    },

    /// Push rejected as non-fast-forward because the remote branch has newer commits.
    #[error("push to '{branch}' rejected (non-fast-forward): {message}")]
    NonFastForward { branch: String, message: String },

    /// Rebase hit merge conflicts; `git rebase --abort` has already restored a clean worktree.
    #[error("rebase onto '{branch}' conflicted on {} file(s) and was safely aborted: {message}", conflicted_files.len())]
    RebaseConflict {
        branch: String,
        conflicted_files: Vec<String>,
        message: String,
    },

    /// Tracked uncommitted modifications prevented a clean rebase.
    #[error("cannot rebase while tracked files have uncommitted changes ({} file(s))", paths.len())]
    DirtyWorktree { paths: Vec<String> },

    /// `.git/index.lock` remained locked across all bounded retry attempts.
    #[error("Git index lock '{path}' remained busy after {attempts} attempts")]
    IndexLocked { path: String, attempts: usize },

    /// Transient network, DNS, TLS, or timeout error (safe to retry).
    #[error("Git network error: {message}")]
    Network { message: String },

    /// GitHub REST API error.
    #[error("GitHub API error: {message}")]
    GitHubApi {
        status: Option<u16>,
        message: String,
    },

    /// Non-interactive `git` subprocess exceeded its execution timeout.
    #[error("git {subcommand} timed out after {timeout_secs}s")]
    CommandTimeout {
        subcommand: String,
        timeout_secs: u64,
    },

    /// Non-interactive `git` subprocess exited with a non-zero status.
    #[error("git {subcommand} failed: {stderr}")]
    CommandFailed { subcommand: String, stderr: String },

    /// Local Git inspection or I/O error.
    #[error(transparent)]
    Local(#[from] GitError),
}

impl GitRemoteError {
    /// Returns `true` only for transient failures safe for automated queue backoff retries.
    ///
    /// Authentication errors, protected-branch rules (`GH006`/`GH013`), merge conflicts,
    /// dirty worktrees, and unsafe remote URLs are terminal and never retried blindly.
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network { .. }
            | Self::IndexLocked { .. }
            | Self::CommandTimeout { .. } => true,
            Self::GitHubApi { status: Some(code), .. } => *code == 429 || (500..=599).contains(code),
            _ => false,
        }
    }

    /// Returns `true` when this error represents a potentially expired/revoked cached GitHub App
    /// installation access token (`HTTP 401` or CLI credential rejection) where invalidating the
    /// cached IAT and minting a fresh token once may recover.
    ///
    /// Returns `false` for `HTTP 403 Forbidden` permission rejections (such as a GitHub App
    /// missing `Pull requests: Read and write`), where re-minting the same installation token
    /// cannot grant new permissions and re-running a write flow could mask the failure.
    #[must_use]
    pub fn is_retryable_cached_token_auth_error(&self) -> bool {
        match self {
            Self::AuthFailed { message } => !message.starts_with("GitHub API HTTP 403"),
            _ => false,
        }
    }

    /// Stable machine-readable error code persisted in `git_sync_runs.error_code`.
    #[must_use]
    pub const fn error_code(&self) -> &'static str {
        match self {
            Self::NotARepository { .. } => "not_a_repository",
            Self::InvalidRemote { .. } => "invalid_remote",
            Self::RemoteNotConfigured { .. } => "remote_not_configured",
            Self::UnsafeRemoteUrl { .. } => "unsafe_remote_url",
            Self::InvalidBranch { .. } => "invalid_branch",
            Self::AuthNotConfigured { .. } => "auth_not_configured",
            Self::AuthFailed { .. } => "auth_failed",
            Self::ProtectedBranch { .. } => "protected_branch",
            Self::NonFastForward { .. } => "non_fast_forward",
            Self::RebaseConflict { .. } => "rebase_conflict",
            Self::DirtyWorktree { .. } => "dirty_worktree",
            Self::IndexLocked { .. } => "index_locked",
            Self::Network { .. } => "network_error",
            Self::GitHubApi { .. } => "github_api_error",
            Self::CommandTimeout { .. } => "command_timeout",
            Self::CommandFailed { .. } => "command_failed",
            Self::Local(_) => "local_git_error",
        }
    }
}

impl From<GitAuthError> for GitRemoteError {
    fn from(err: GitAuthError) -> Self {
        match err {
            GitAuthError::NotConfigured(reason) => Self::AuthNotConfigured {
                method: "git".to_owned(),
                reason,
            },
            GitAuthError::InvalidPrivateKey(message)
            | GitAuthError::JwtSigningFailed(message)
            | GitAuthError::InvalidSshConfig(message)
            | GitAuthError::InvalidHttpsCredential(message) => Self::AuthFailed { message },
            GitAuthError::Io(io) => Self::Local(GitError::Io(io)),
        }
    }
}

/// Options governing a single remote Git operation (`fetch`, `sync_and_push`, `test_connection`).
#[derive(Debug, Clone)]
pub struct GitRemoteOptions {
    pub git_config: GitConfig,
    pub secrets: GitAuthSecrets,
    pub token_cache: InstallationTokenCache,
    /// Optional injected [`GitHubClient`] (for tests mocking GitHub REST endpoints on loopback).
    pub github_client_override: Option<GitHubClient>,
    /// Optional explicit executable path for `stoke __git-cred` (defaults to `current_exe()`).
    pub credential_helper_exe: Option<PathBuf>,
    /// Allows `file://` and local bare-directory remotes **strictly for automated tests**.
    /// Always `false` in production.
    pub allow_local_remotes_for_tests: bool,
    /// Optional Pull Request title override when opening/updating PRs.
    pub pr_title: Option<String>,
    /// Optional Pull Request body override when opening/updating PRs.
    pub pr_body: Option<String>,
    /// Optional committer identity used during automated rebases.
    pub committer: Option<GitAuthor>,
}

impl GitRemoteOptions {
    /// Constructs production fail-closed remote options (`allow_local_remotes_for_tests = false`).
    #[must_use]
    pub fn new(
        git_config: GitConfig,
        secrets: GitAuthSecrets,
        token_cache: InstallationTokenCache,
    ) -> Self {
        Self {
            git_config,
            secrets,
            token_cache,
            github_client_override: None,
            credential_helper_exe: None,
            allow_local_remotes_for_tests: false,
            pr_title: None,
            pr_body: None,
            committer: None,
        }
    }

    pub(crate) fn github_client(&self) -> Result<GitHubClient, GitRemoteError> {
        if let Some(ref client) = self.github_client_override {
            return Ok(client.clone());
        }
        GitHubClient::new(self.git_config.auth.github_api_base_url.as_deref())
    }
}

/// Result returned after a non-interactive `git fetch`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchResult {
    pub remote: String,
    pub branch: String,
    pub ahead: usize,
    pub behind: usize,
    pub has_upstream: bool,
}

/// Structured outcome of [`GitService::sync_and_push`] or conflict-branch PR recovery.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PushOutcome {
    /// Remote branch already matches local `HEAD`; zero commits needed pushing.
    UpToDate {
        remote: String,
        branch: String,
        head_hash: String,
    },
    /// Commits were pushed atomically without force-pushing.
    Pushed {
        remote: String,
        branch: String,
        head_hash: String,
        commits_pushed: usize,
    },
    /// Commits were pushed to a CMS or conflict-recovery branch and a GitHub PR was opened/updated.
    PullRequestOpened {
        remote: String,
        branch: String,
        target_branch: String,
        head_hash: String,
        commits_pushed: usize,
        pr_url: String,
        pr_number: u64,
        created: bool,
        is_conflict_fallback: bool,
        conflicted_files: Vec<String>,
    },
}

/// Result returned by [`GitService::test_remote_connection`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteConnectionTestResult {
    pub ok: bool,
    pub remote: String,
    pub remote_url: String,
    pub protocol: GitRemoteProtocol,
    pub auth_method: String,
    pub branch_exists_on_remote: bool,
    pub github: Option<GitHubConnectionInfo>,
    pub message: String,
}

// =============================================================================
// Prepared Runtime Auth Handle (Drops/Zeroes Ephemeral Credentials Automatically)
// =============================================================================

enum AuthTransport {
    LocalTest,
    UnauthenticatedHttps,
    Https {
        credential: EphemeralHttpsCredential,
        api_token: Option<String>,
        from_iat_cache: bool,
    },
    Ssh {
        ssh_config: EphemeralSshConfig,
    },
}

struct PreparedRemoteAuth {
    transport: AuthTransport,
    active_secrets: Vec<String>,
}

impl PreparedRemoteAuth {
    fn api_token(&self) -> Option<&str> {
        match &self.transport {
            AuthTransport::Https { api_token, .. } => api_token.as_deref(),
            _ => None,
        }
    }

    fn is_from_iat_cache(&self) -> bool {
        matches!(
            &self.transport,
            AuthTransport::Https {
                from_iat_cache: true,
                ..
            }
        )
    }

    fn secret_slices(&self) -> Vec<&str> {
        self.active_secrets.iter().map(String::as_str).collect()
    }
}

// =============================================================================
// Public Remote Methods on `GitService`
// =============================================================================

impl GitService {
    /// Resolves the committer identity for automated commits (`git.auth.bot_name`/`bot_email`
    /// override -> GitHub App bot identity -> [`GitAuthor::stoke_default`]).
    pub async fn resolve_committer_identity(&self, opts: &GitRemoteOptions) -> GitAuthor {
        let auth = &opts.git_config.auth;
        if let (Some(name), Some(email)) = (auth.bot_name.as_deref(), auth.bot_email.as_deref()) {
            return GitAuthor::new(name, email).sanitized();
        }

        if auth.method == GitAuthMethod::GithubApp
            && let Some(app_id) = auth.github_app_id.as_deref()
            && let Ok(pem) = resolve_github_app_pem_async(&opts.secrets).await
            && let Ok(jwt) = sign_github_app_jwt(app_id, &pem, Utc::now().timestamp())
            && let Ok(client) = opts.github_client()
        {
            let iat = resolve_https_api_token(opts).await.ok().map(|(t, _)| t);
            if let Ok(bot) = client.resolve_app_bot_identity(&jwt, iat.as_deref()).await {
                let name = auth.bot_name.as_deref().unwrap_or(&bot.name);
                let email = auth.bot_email.as_deref().unwrap_or(&bot.email);
                return GitAuthor::new(name, email).sanitized();
            }
        }

        let default = GitAuthor::stoke_default();
        GitAuthor::new(
            auth.bot_name.as_deref().unwrap_or(&default.name),
            auth.bot_email.as_deref().unwrap_or(&default.email),
        )
        .sanitized()
    }

    /// Runs a hardened non-interactive `git fetch` updating `refs/remotes/<remote>/<branch>`
    /// and returns fresh ahead/behind counts.
    pub async fn fetch_remote(
        &self,
        opts: &GitRemoteOptions,
    ) -> Result<FetchResult, GitRemoteError> {
        let canonical_root = self.canonical_repo_root().await?;
        let validated = validate_remote_and_branch_async(&canonical_root, opts).await?;

        {
            let _guard = self.write_lock().lock().await;
            let allow_local = opts.allow_local_remotes_for_tests
                && validated.fetch_info.protocol == GitRemoteProtocol::Local;
            let prepared = prepare_remote_auth(opts, &validated.fetch_info, false).await?;

            let fetch_res = run_fetch_ref(
                &canonical_root,
                &validated.remote_name,
                &validated.base_branch,
                &prepared,
                allow_local,
            )
            .await;

            // If a cached GitHub App installation token was revoked/expired early, evict & retry once.
            if let Err(GitRemoteError::AuthFailed { .. }) = &fetch_res
                && prepared.is_from_iat_cache()
            {
                invalidate_cached_iat(opts).await;
                let refreshed = prepare_remote_auth(opts, &validated.fetch_info, false).await?;
                run_fetch_ref(
                    &canonical_root,
                    &validated.remote_name,
                    &validated.base_branch,
                    &refreshed,
                    allow_local,
                )
                .await?;
            } else {
                fetch_res?;
            }
        }

        let summary = self.summary(&validated.base_branch).await;
        Ok(FetchResult {
            remote: validated.remote_name,
            branch: validated.base_branch,
            ahead: summary.ahead,
            behind: summary.behind,
            has_upstream: summary.has_upstream,
        })
    }

    /// Tests remote reachability and authentication without mutating remote branches.
    ///
    /// Uses `git ls-remote --heads -- <remote> refs/heads/<branch>` plus (for GitHub App / PAT
    /// against a GitHub repository) `GET /repos/{owner}/{repo}`. Strictly read-only, so it does
    /// not hold `self.write_lock()`.
    pub async fn test_remote_connection(
        &self,
        opts: &GitRemoteOptions,
    ) -> Result<RemoteConnectionTestResult, GitRemoteError> {
        let canonical_root = self.canonical_repo_root().await?;
        let validated = validate_remote_and_branch_async(&canonical_root, opts).await?;

        let prepared = prepare_remote_auth(opts, &validated.fetch_info, true).await?;

        let result =
            execute_test_remote_connection_locked(&canonical_root, &validated, opts, &prepared)
                .await;

        if let Err(GitRemoteError::AuthFailed { .. }) = &result
            && prepared.is_from_iat_cache()
        {
            invalidate_cached_iat(opts).await;
            let refreshed = prepare_remote_auth(opts, &validated.fetch_info, true).await?;
            return execute_test_remote_connection_locked(
                &canonical_root,
                &validated,
                opts,
                &refreshed,
            )
            .await;
        }

        result
    }

    /// Pushes local `HEAD` to the configured remote according to `git.push_mode` and
    /// `git.conflict_strategy`, strictly forbidding `--force` / `--force-with-lease`.
    pub async fn sync_and_push(
        &self,
        opts: &GitRemoteOptions,
    ) -> Result<PushOutcome, GitRemoteError> {
        let canonical_root = self.canonical_repo_root().await?;
        let validated = validate_remote_and_branch_async(&canonical_root, opts).await?;

        let _guard = self.write_lock().lock().await;
        let allow_local = opts.allow_local_remotes_for_tests
            && validated.push_info.protocol == GitRemoteProtocol::Local;

        let mut prepared = prepare_remote_auth(opts, &validated.push_info, true).await?;

        let result = self
            .execute_sync_and_push_locked(
                &canonical_root,
                &validated,
                opts,
                &prepared,
                allow_local,
            )
            .await;

        // Retry once if a cached GitHub App IAT failed authentication.
        if let Err(GitRemoteError::AuthFailed { .. }) = &result
            && prepared.is_from_iat_cache()
        {
            invalidate_cached_iat(opts).await;
            prepared = prepare_remote_auth(opts, &validated.push_info, true).await?;
            return self
                .execute_sync_and_push_locked(
                    &canonical_root,
                    &validated,
                    opts,
                    &prepared,
                    allow_local,
                )
                .await;
        }

        result
    }

    /// Pushes current `HEAD` to a fresh `<pr_branch_prefix>conflict-<ulid>` branch and opens a
    /// GitHub Pull Request against `git.branch` (used by `rebase_then_pr` and CP one-click
    /// conflict recovery).
    pub async fn push_to_conflict_branch_and_open_pr(
        &self,
        opts: &GitRemoteOptions,
        conflicted_files: &[String],
        reason: Option<&str>,
    ) -> Result<PushOutcome, GitRemoteError> {
        let canonical_root = self.canonical_repo_root().await?;
        let validated = validate_remote_and_branch_async(&canonical_root, opts).await?;

        let _guard = self.write_lock().lock().await;
        let allow_local = opts.allow_local_remotes_for_tests
            && validated.push_info.protocol == GitRemoteProtocol::Local;
        let prepared = prepare_remote_auth(opts, &validated.push_info, true).await?;

        let result = push_conflict_branch_locked(
            &canonical_root,
            &validated.remote_name,
            &validated.base_branch,
            &validated.push_info,
            opts,
            &prepared,
            allow_local,
            conflicted_files,
            reason,
        )
        .await;

        if let Err(GitRemoteError::AuthFailed { .. }) = &result
            && prepared.is_from_iat_cache()
        {
            invalidate_cached_iat(opts).await;
            let refreshed = prepare_remote_auth(opts, &validated.push_info, true).await?;
            return push_conflict_branch_locked(
                &canonical_root,
                &validated.remote_name,
                &validated.base_branch,
                &validated.push_info,
                opts,
                &refreshed,
                allow_local,
                conflicted_files,
                reason,
            )
            .await;
        }

        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_sync_and_push_locked(
        &self,
        canonical_root: &Path,
        validated: &ValidatedRemote,
        opts: &GitRemoteOptions,
        prepared: &PreparedRemoteAuth,
        allow_local: bool,
    ) -> Result<PushOutcome, GitRemoteError> {
        let remote_name = &validated.remote_name;
        let base_branch = &validated.base_branch;
        let remote_info = &validated.push_info;
        match opts.git_config.push_mode {
            GitPushMode::PullRequest => {
                let pr_branch = opts.git_config.pr_branch.trim();
                if !is_valid_git_branch_name(pr_branch) {
                    return Err(GitRemoteError::InvalidBranch {
                        branch: pr_branch.to_owned(),
                        reason: "git.pr_branch is invalid".to_owned(),
                    });
                }
                let slug = require_github_slug(remote_info)?;
                let api_token = require_github_api_token(prepared)?;

                let outcome = push_with_conflict_policy(
                    canonical_root,
                    validated,
                    pr_branch,
                    opts,
                    prepared,
                    allow_local,
                    true,
                )
                .await?;

                match outcome {
                    PushOutcome::PullRequestOpened { .. } => Ok(outcome),
                    PushOutcome::UpToDate { head_hash, .. } => {
                        // If HEAD has zero commits ahead of `<remote>/<base_branch>`, skip PR creation.
                        if count_ahead_against_remote(canonical_root, remote_name, base_branch)
                            .await
                            == Some(0)
                        {
                            return Ok(PushOutcome::UpToDate {
                                remote: remote_name.to_owned(),
                                branch: pr_branch.to_owned(),
                                head_hash,
                            });
                        }

                        // Otherwise ensure an open PR exists; treat GitHub 422 "No commits between"
                        // cleanly as already up to date.
                        match open_or_update_cms_pr(
                            opts,
                            api_token,
                            slug,
                            pr_branch,
                            base_branch,
                            &[],
                            None,
                        )
                        .await
                        {
                            Ok(pr) => Ok(PushOutcome::PullRequestOpened {
                                remote: remote_name.to_owned(),
                                branch: pr_branch.to_owned(),
                                target_branch: base_branch.to_owned(),
                                head_hash,
                                commits_pushed: 0,
                                pr_url: pr.html_url,
                                pr_number: pr.number,
                                created: pr.created,
                                is_conflict_fallback: false,
                                conflicted_files: Vec::new(),
                            }),
                            Err(GitRemoteError::GitHubApi {
                                status: Some(422),
                                ref message,
                            }) if message.to_ascii_lowercase().contains("no commits between") => {
                                Ok(PushOutcome::UpToDate {
                                    remote: remote_name.to_owned(),
                                    branch: pr_branch.to_owned(),
                                    head_hash,
                                })
                            }
                            Err(err) => Err(err),
                        }
                    }
                    PushOutcome::Pushed {
                        head_hash,
                        commits_pushed,
                        ..
                    } => {
                        let pr = open_or_update_cms_pr(
                            opts,
                            api_token,
                            slug,
                            pr_branch,
                            base_branch,
                            &[],
                            None,
                        )
                        .await?;
                        Ok(PushOutcome::PullRequestOpened {
                            remote: remote_name.to_owned(),
                            branch: pr_branch.to_owned(),
                            target_branch: base_branch.to_owned(),
                            head_hash,
                            commits_pushed,
                            pr_url: pr.html_url,
                            pr_number: pr.number,
                            created: pr.created,
                            is_conflict_fallback: false,
                            conflicted_files: Vec::new(),
                        })
                    }
                }
            }
            GitPushMode::Direct => {
                push_with_conflict_policy(
                    canonical_root,
                    validated,
                    base_branch,
                    opts,
                    prepared,
                    allow_local,
                    false,
                )
                .await
            }
        }
    }

    async fn canonical_repo_root(&self) -> Result<PathBuf, GitRemoteError> {
        let root = self.root().to_path_buf();
        tokio::task::spawn_blocking(move || {
            let repo = open_repo_exact(&root)?;
            let workdir = repo.workdir().ok_or_else(|| GitError::NotARepository {
                root: root.clone(),
            })?;
            let canonical = fs::canonicalize(workdir).map_err(GitError::Io)?;
            Ok::<_, GitError>(canonical)
        })
        .await
        .map_err(|err| {
            GitRemoteError::Local(GitError::Gix {
                message: format!("repo check failed: {err}"),
            })
        })?
        .map_err(|err| match err {
            GitError::NotARepository { root } => GitRemoteError::NotARepository { root },
            other => GitRemoteError::Local(other),
        })
    }
}

async fn execute_test_remote_connection_locked(
    canonical_root: &Path,
    validated: &ValidatedRemote,
    opts: &GitRemoteOptions,
    prepared: &PreparedRemoteAuth,
) -> Result<RemoteConnectionTestResult, GitRemoteError> {
    let remote_name = &validated.remote_name;
    let target_branch = &validated.base_branch;
    let ls_ref = format!("refs/heads/{target_branch}");
    let args = vec![
        "ls-remote".to_owned(),
        "--heads".to_owned(),
        "--".to_owned(),
        remote_name.clone(),
        ls_ref,
    ];
    let output = run_remote_git_once(
        canonical_root,
        "ls-remote",
        &args,
        prepared,
        opts.allow_local_remotes_for_tests
            && validated.fetch_info.protocol == GitRemoteProtocol::Local,
        None,
        REMOTE_GIT_COMMAND_TIMEOUT,
    )
    .await?;

    let secrets = prepared.secret_slices();
    if !output.status.success() {
        let combined = combined_output(&output);
        return Err(classify_remote_failure(
            "ls-remote",
            target_branch,
            &combined,
            &secrets,
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let branch_exists_on_remote = !stdout.trim().is_empty();

    let github_slug = validated
        .push_info
        .github_repo
        .as_ref()
        .or(validated.fetch_info.github_repo.as_ref());
    let github = if let (Some(token), Some(slug)) = (prepared.api_token(), github_slug) {
        let client = opts.github_client()?;
        Some(client.test_connection(token, slug).await?)
    } else {
        None
    };

    let message = if let Some(ref gh) = github {
        if gh.can_push {
            format!(
                "Connected to {} (default branch: {}, push access verified)",
                gh.full_name, gh.default_branch
            )
        } else {
            format!(
                "Connected to {}, but the configured credential lacks push permission",
                gh.full_name
            )
        }
    } else if branch_exists_on_remote {
        format!("Connected to remote '{remote_name}' and verified branch '{target_branch}'")
    } else {
        format!(
            "Connected to remote '{remote_name}' (branch '{target_branch}' will be created on first push)"
        )
    };

    Ok(RemoteConnectionTestResult {
        ok: github.as_ref().is_none_or(|g| g.can_push),
        remote: remote_name.clone(),
        remote_url: validated.push_info.url.clone(),
        protocol: validated.push_info.protocol,
        auth_method: opts.git_config.auth.method.as_str().to_owned(),
        branch_exists_on_remote,
        github,
        message,
    })
}

// =============================================================================
// Core Push + Rebase + Abort + Conflict-Branch PR State Machine
// =============================================================================

#[allow(clippy::too_many_arguments)]
async fn push_with_conflict_policy(
    canonical_root: &Path,
    validated: &ValidatedRemote,
    push_branch: &str,
    opts: &GitRemoteOptions,
    prepared: &PreparedRemoteAuth,
    allow_local: bool,
    is_pr_head: bool,
) -> Result<PushOutcome, GitRemoteError> {
    let remote_name = &validated.remote_name;
    let base_branch = &validated.base_branch;
    let remote_info = &validated.push_info;
    let strategy = opts.git_config.conflict_strategy;

    for attempt in 0..=MAX_REBASE_PUSH_ATTEMPTS {
        match run_atomic_push(
            canonical_root,
            remote_name,
            push_branch,
            prepared,
            allow_local,
        )
        .await
        {
            Ok(outcome) => return Ok(outcome),
            Err(GitRemoteError::NonFastForward { branch, message }) => {
                if strategy == GitConflictStrategy::FailFast || attempt == MAX_REBASE_PUSH_ATTEMPTS
                {
                    return Err(GitRemoteError::NonFastForward { branch, message });
                }

                // Never rebase a local checked-out branch onto a different remote branch (for
                // example, rebasing local `main` onto a diverged `origin/stoke/content` PR branch
                // would corrupt local `main` history).
                let head_branch = read_head_branch_name_async(canonical_root).await;
                if head_branch.as_deref() != Some(push_branch) {
                    if is_pr_head
                        && strategy == GitConflictStrategy::RebaseThenPr
                        && prepared.api_token().is_some()
                        && remote_info.github_repo.is_some()
                    {
                        return push_conflict_branch_locked(
                            canonical_root,
                            remote_name,
                            base_branch,
                            remote_info,
                            opts,
                            prepared,
                            allow_local,
                            &[],
                            Some(&format!(
                                "PR branch '{push_branch}' diverged from local '{}'; opened a fresh PR branch without rebasing local branch",
                                head_branch.as_deref().unwrap_or("HEAD")
                            )),
                        )
                        .await;
                    }
                    return Err(GitRemoteError::NonFastForward {
                        branch,
                        message: format!(
                            "{message} (refusing to rebase local '{}' onto diverged remote branch '{push_branch}')",
                            head_branch.as_deref().unwrap_or("HEAD")
                        ),
                    });
                }

                // 1. Fetch latest remote target branch using fetch-matching auth.
                let fetch_allow_local = opts.allow_local_remotes_for_tests
                    && validated.fetch_info.protocol == GitRemoteProtocol::Local;
                if validated.fetch_info.url == validated.push_info.url {
                    run_fetch_ref(
                        canonical_root,
                        remote_name,
                        push_branch,
                        prepared,
                        fetch_allow_local,
                    )
                    .await?;
                } else {
                    let fetch_auth =
                        prepare_remote_auth(opts, &validated.fetch_info, false).await?;
                    run_fetch_ref(
                        canonical_root,
                        remote_name,
                        push_branch,
                        &fetch_auth,
                        fetch_allow_local,
                    )
                    .await?;
                }

                // 2. Ensure tracked working tree has zero uncommitted changes before rebasing.
                ensure_clean_tracked_worktree(canonical_root).await?;

                // 3. Attempt a strictly non-interactive clean rebase with guaranteed abort.
                let committer = opts
                    .committer
                    .clone()
                    .unwrap_or_else(GitAuthor::stoke_default)
                    .sanitized();
                match run_clean_rebase_or_abort(
                    canonical_root,
                    remote_name,
                    push_branch,
                    &committer,
                )
                .await
                {
                    Ok(()) => {
                        // Clean rebase succeeded; loop around and retry atomic push.
                        continue;
                    }
                    Err(GitRemoteError::RebaseConflict {
                        branch: conflict_branch,
                        conflicted_files,
                        message: conflict_msg,
                    }) => {
                        if strategy == GitConflictStrategy::RebaseThenPr
                            && prepared.api_token().is_some()
                            && remote_info.github_repo.is_some()
                        {
                            return push_conflict_branch_locked(
                                canonical_root,
                                remote_name,
                                base_branch,
                                remote_info,
                                opts,
                                prepared,
                                allow_local,
                                &conflicted_files,
                                Some(&conflict_msg),
                            )
                            .await;
                        }
                        return Err(GitRemoteError::RebaseConflict {
                            branch: conflict_branch,
                            conflicted_files,
                            message: conflict_msg,
                        });
                    }
                    Err(other) => return Err(other),
                }
            }
            Err(err) => return Err(err),
        }
    }

    Err(GitRemoteError::NonFastForward {
        branch: push_branch.to_owned(),
        message: "remote branch kept advancing across rebase retry attempts".to_owned(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn push_conflict_branch_locked(
    canonical_root: &Path,
    remote_name: &str,
    base_branch: &str,
    remote_info: &GitRemoteInfo,
    opts: &GitRemoteOptions,
    prepared: &PreparedRemoteAuth,
    allow_local: bool,
    conflicted_files: &[String],
    reason: Option<&str>,
) -> Result<PushOutcome, GitRemoteError> {
    let prefix = opts.git_config.pr_branch_prefix.trim();
    if !is_valid_git_branch_prefix(prefix) {
        return Err(GitRemoteError::InvalidBranch {
            branch: prefix.to_owned(),
            reason: "git.pr_branch_prefix is invalid".to_owned(),
        });
    }
    let sep = if prefix.ends_with('/') { "" } else { "/" };
    let ulid_suffix = Ulid::generate().to_string().to_ascii_lowercase();
    let short_id = &ulid_suffix[..12];
    let conflict_branch = format!("{prefix}{sep}conflict-{short_id}");
    if !is_valid_git_branch_name(&conflict_branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: conflict_branch,
            reason: "generated conflict branch name failed ref validation".to_owned(),
        });
    }

    let pushed = run_atomic_push(
        canonical_root,
        remote_name,
        &conflict_branch,
        prepared,
        allow_local,
    )
    .await?;

    let (head_hash, commits_pushed) = match pushed {
        PushOutcome::Pushed {
            head_hash,
            commits_pushed,
            ..
        } => (head_hash, commits_pushed),
        PushOutcome::UpToDate { head_hash, .. } => (head_hash, 0),
        PushOutcome::PullRequestOpened {
            head_hash,
            commits_pushed,
            ..
        } => (head_hash, commits_pushed),
    };

    // If GitHub API credentials and owner/repo slug are available, open a Pull Request.
    if let (Some(api_token), Some(slug)) = (prepared.api_token(), remote_info.github_repo.as_ref())
    {
        let pr = open_or_update_cms_pr(
            opts,
            api_token,
            slug,
            &conflict_branch,
            base_branch,
            conflicted_files,
            reason,
        )
        .await?;
        return Ok(PushOutcome::PullRequestOpened {
            remote: remote_name.to_owned(),
            branch: conflict_branch,
            target_branch: base_branch.to_owned(),
            head_hash,
            commits_pushed,
            pr_url: pr.html_url,
            pr_number: pr.number,
            created: pr.created,
            is_conflict_fallback: true,
            conflicted_files: conflicted_files.to_vec(),
        });
    }

    // Non-GitHub or SSH-only remote: the conflict branch was still safely pushed.
    Ok(PushOutcome::Pushed {
        remote: remote_name.to_owned(),
        branch: conflict_branch,
        head_hash,
        commits_pushed,
    })
}

async fn open_or_update_cms_pr(
    opts: &GitRemoteOptions,
    api_token: &str,
    slug: &GitHubRepoSlug,
    head_branch: &str,
    base_branch: &str,
    conflicted_files: &[String],
    conflict_reason: Option<&str>,
) -> Result<crate::github::PullRequestResult, GitRemoteError> {
    let client = opts.github_client()?;
    let is_conflict = !conflicted_files.is_empty() || conflict_reason.is_some();

    let title = opts.pr_title.clone().unwrap_or_else(|| {
        if is_conflict {
            format!("Stoke CMS: resolve content conflict on `{base_branch}`")
        } else {
            format!("Stoke CMS content updates ({head_branch})")
        }
    });

    let body = opts.pr_body.clone().unwrap_or_else(|| {
        if is_conflict {
            let mut lines = vec![
                format!(
                    "Automated push to `{base_branch}` encountered a merge conflict. Stoke cleanly aborted the local rebase and pushed these content commits to `{head_branch}` so no files were modified with conflict markers."
                ),
                String::new(),
            ];
            if !conflicted_files.is_empty() {
                lines.push("### Conflicted files".to_owned());
                for file in conflicted_files {
                    lines.push(format!("- `{file}`"));
                }
                lines.push(String::new());
            }
            if let Some(reason) = conflict_reason
                && !reason.trim().is_empty()
            {
                lines.push(format!("Details: {reason}"));
            }
            lines.join("\n")
        } else {
            format!(
                "Automated content updates pushed by Stoke CMS from `{head_branch}` targeting `{base_branch}`."
            )
        }
    });

    client
        .create_or_update_pull_request(
            api_token,
            &PullRequestRequest {
                repo: slug.clone(),
                head_branch: head_branch.to_owned(),
                base_branch: base_branch.to_owned(),
                title,
                body,
                draft: opts.git_config.pr_draft,
            },
        )
        .await
}

/// Runs `git push --atomic --porcelain <remote> HEAD:refs/heads/<target_branch>`.
///
/// Strictly forbids `--force`, `-f`, `--force-with-lease`, or `+` refspecs.
async fn run_atomic_push(
    canonical_root: &Path,
    remote_name: &str,
    target_branch: &str,
    prepared: &PreparedRemoteAuth,
    allow_local: bool,
) -> Result<PushOutcome, GitRemoteError> {
    if !is_valid_git_branch_name(target_branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: target_branch.to_owned(),
            reason: "branch name failed ref validation".to_owned(),
        });
    }

    let head_hash = read_head_hash_async(canonical_root).await?;
    let pre_push_ahead = count_ahead_against_remote(canonical_root, remote_name, target_branch).await;

    let refspec = format!("HEAD:refs/heads/{target_branch}");
    debug_assert!(!refspec.starts_with('+') && !refspec.starts_with('-'));

    let args = vec![
        "push".to_owned(),
        "--atomic".to_owned(),
        "--porcelain".to_owned(),
        "--".to_owned(),
        remote_name.to_owned(),
        refspec,
    ];

    let output = run_remote_git_once(
        canonical_root,
        "push",
        &args,
        prepared,
        allow_local,
        None,
        REMOTE_GIT_COMMAND_TIMEOUT,
    )
    .await?;

    let secrets = prepared.secret_slices();
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();

    if !output.status.success() {
        let combined = if stderr.trim().is_empty() {
            stdout
        } else {
            format!("{stderr}\n{stdout}")
        };
        return Err(classify_remote_failure(
            "push",
            target_branch,
            &combined,
            &secrets,
        ));
    }

    match parse_push_porcelain(&stdout) {
        PorcelainPushStatus::UpToDate => Ok(PushOutcome::UpToDate {
            remote: remote_name.to_owned(),
            branch: target_branch.to_owned(),
            head_hash,
        }),
        PorcelainPushStatus::Pushed => {
            // Update local remote-tracking ref count cleanly; fall back to at least 1 commit when
            // pushing a brand-new branch without a prior remote tracking ref.
            let commits_pushed = pre_push_ahead.unwrap_or(1).max(1);
            Ok(PushOutcome::Pushed {
                remote: remote_name.to_owned(),
                branch: target_branch.to_owned(),
                head_hash,
                commits_pushed,
            })
        }
    }
}

async fn run_fetch_ref(
    canonical_root: &Path,
    remote_name: &str,
    target_branch: &str,
    prepared: &PreparedRemoteAuth,
    allow_local: bool,
) -> Result<(), GitRemoteError> {
    let refspec = format!("+refs/heads/{target_branch}:refs/remotes/{remote_name}/{target_branch}");
    let args = vec![
        "fetch".to_owned(),
        "--no-tags".to_owned(),
        "--prune".to_owned(),
        "--".to_owned(),
        remote_name.to_owned(),
        refspec,
    ];

    let output = run_remote_git_once(
        canonical_root,
        "fetch",
        &args,
        prepared,
        allow_local,
        None,
        REMOTE_GIT_COMMAND_TIMEOUT,
    )
    .await?;

    if !output.status.success() {
        let secrets = prepared.secret_slices();
        let combined = combined_output(&output);
        return Err(classify_remote_failure(
            "fetch",
            target_branch,
            &combined,
            &secrets,
        ));
    }

    Ok(())
}

async fn ensure_clean_tracked_worktree(canonical_root: &Path) -> Result<(), GitRemoteError> {
    let output = run_local_maintenance_git(
        canonical_root,
        "status",
        &["status", "--porcelain", "--untracked-files=no"],
        None,
        REBASE_COMMAND_TIMEOUT,
    )
    .await?;

    if !output.status.success() {
        return Err(GitRemoteError::CommandFailed {
            subcommand: "status".to_owned(),
            stderr: sanitize_git_error_message(&combined_output(&output), &[], MAX_REMOTE_ERROR_CHARS),
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let dirty_paths: Vec<String> = stdout
        .lines()
        .filter(|line| line.len() > 3)
        .map(|line| line[3..].trim().to_owned())
        .collect();

    if !dirty_paths.is_empty() {
        return Err(GitRemoteError::DirtyWorktree { paths: dirty_paths });
    }
    Ok(())
}

/// Attempts `git rebase refs/remotes/<remote>/<branch>` and guarantees `git rebase --abort`
/// runs immediately on ANY failure so conflict markers never remain in flat files.
///
/// Executes inside a spawned non-cancelled task so an outer async timeout or HTTP disconnect
/// cannot interrupt `git rebase --abort` and strand `.git/rebase-merge` on disk.
async fn run_clean_rebase_or_abort(
    canonical_root: &Path,
    remote_name: &str,
    target_branch: &str,
    committer: &GitAuthor,
) -> Result<(), GitRemoteError> {
    let root = canonical_root.to_path_buf();
    let remote = remote_name.to_owned();
    let branch = target_branch.to_owned();
    let committer = committer.clone();
    tokio::spawn(async move {
        run_clean_rebase_or_abort_inner(&root, &remote, &branch, &committer).await
    })
    .await
    .map_err(|err| GitRemoteError::CommandFailed {
        subcommand: "rebase".to_owned(),
        stderr: format!("rebase task panicked or cancelled: {err}"),
    })?
}

async fn run_clean_rebase_or_abort_inner(
    canonical_root: &Path,
    remote_name: &str,
    target_branch: &str,
    committer: &GitAuthor,
) -> Result<(), GitRemoteError> {
    let root_for_dir = canonical_root.to_path_buf();
    let git_dir = tokio::task::spawn_blocking(move || {
        open_repo_exact(&root_for_dir).map(|repo| repo.git_dir().to_path_buf())
    })
    .await
    .map_err(|err| {
        GitRemoteError::Local(GitError::Gix {
            message: format!("git_dir lookup failed: {err}"),
        })
    })?
    .map_err(GitRemoteError::Local)?;

    if ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
        .iter()
        .any(|name| git_dir.join(name).exists())
        || git_dir.join("rebase-merge").exists()
        || git_dir.join("rebase-apply").exists()
    {
        return Err(GitRemoteError::CommandFailed {
            subcommand: "rebase".to_owned(),
            stderr: "cannot rebase while another merge, rebase, cherry-pick, or revert is already in progress".to_owned(),
        });
    }
    wait_for_index_lock(&git_dir)
        .await
        .map_err(|err| match err {
            GitError::IndexLocked { path, attempts } => {
                GitRemoteError::IndexLocked { path, attempts }
            }
            other => GitRemoteError::Local(other),
        })?;

    let upstream_ref = format!("refs/remotes/{remote_name}/{target_branch}");
    let rebase_result = run_local_maintenance_git(
        canonical_root,
        "rebase",
        &["rebase", "--no-stat", &upstream_ref],
        Some(committer),
        REBASE_COMMAND_TIMEOUT,
    )
    .await;

    let abort_if_in_progress = async || -> Option<String> {
        if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
            let _ = wait_for_index_lock(&git_dir).await;
            match run_local_maintenance_git(
                canonical_root,
                "rebase --abort",
                &["rebase", "--abort"],
                Some(committer),
                REBASE_COMMAND_TIMEOUT,
            )
            .await
            {
                Ok(out) if out.status.success() => None,
                Ok(out) => {
                    let details =
                        sanitize_git_error_message(&combined_output(&out), &[], 200);
                    tracing::error!(
                        target: "stoke::git",
                        details = %details,
                        "git rebase --abort exited with non-zero status"
                    );
                    Some(format!("git rebase --abort failed: {details}"))
                }
                Err(err) => {
                    tracing::error!(
                        target: "stoke::git",
                        error = %err,
                        "failed to abort conflicted rebase"
                    );
                    Some(format!("git rebase --abort failed: {err}"))
                }
            }
        } else {
            None
        }
    };

    let rebase_out = match rebase_result {
        Ok(out) => out,
        Err(err) => {
            // Even when `git rebase` times out or fails to wait, ensure any partial rebase state
            // is cleaned up so conflict markers never remain on disk.
            if let Some(abort_err) = abort_if_in_progress().await {
                return Err(GitRemoteError::CommandFailed {
                    subcommand: "rebase --abort".to_owned(),
                    stderr: format!("{err}; {abort_err}"),
                });
            }
            return Err(err);
        }
    };

    if rebase_out.status.success() {
        return Ok(());
    }

    let raw_failure = combined_output(&rebase_out);

    // Collect conflicted file paths BEFORE aborting.
    let conflicted_files = collect_unmerged_files(canonical_root).await;

    // Guaranteed cleanup: abort any in-progress rebase so zero conflict markers stay on disk.
    let abort_failure = abort_if_in_progress().await;

    let mut message = sanitize_git_error_message(&raw_failure, &[], MAX_REMOTE_ERROR_CHARS);
    if let Some(abort_err) = abort_failure {
        message = sanitize_git_error_message(
            &format!("{message} ({abort_err})"),
            &[],
            MAX_REMOTE_ERROR_CHARS,
        );
        // Never return `RebaseConflict` when `git rebase --abort` failed, so callers never assume
        // a clean worktree or push detached mid-rebase `HEAD` to a conflict PR branch.
        return Err(GitRemoteError::CommandFailed {
            subcommand: "rebase --abort".to_owned(),
            stderr: message,
        });
    }
    if !conflicted_files.is_empty()
        || raw_failure.to_ascii_lowercase().contains("conflict")
        || raw_failure.to_ascii_lowercase().contains("could not apply")
    {
        return Err(GitRemoteError::RebaseConflict {
            branch: target_branch.to_owned(),
            conflicted_files,
            message,
        });
    }

    Err(GitRemoteError::CommandFailed {
        subcommand: "rebase".to_owned(),
        stderr: message,
    })
}

async fn collect_unmerged_files(canonical_root: &Path) -> Vec<String> {
    let mut files = BTreeSet::new();
    if let Ok(output) = run_local_maintenance_git(
        canonical_root,
        "diff",
        &["diff", "--name-only", "--diff-filter=U"],
        None,
        Duration::from_secs(10),
    )
    .await
        && output.status.success()
    {
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                files.insert(trimmed.to_owned());
            }
        }
    }
    files.into_iter().collect()
}

// =============================================================================
// Auth Resolution & Validation Helpers
// =============================================================================

struct ValidatedRemote {
    remote_name: String,
    base_branch: String,
    fetch_info: GitRemoteInfo,
    push_info: GitRemoteInfo,
}

fn validate_single_remote_url(
    info: &GitRemoteInfo,
    allow_local_remotes_for_tests: bool,
) -> Result<(), GitRemoteError> {
    if info.has_embedded_credentials {
        return Err(GitRemoteError::UnsafeRemoteUrl {
            url: info.url.clone(),
            reason: "remote URL contains embedded credentials; remove credentials from .git/config and configure secrets in .env".to_owned(),
        });
    }

    match info.protocol {
        GitRemoteProtocol::Https | GitRemoteProtocol::Ssh => Ok(()),
        GitRemoteProtocol::Local if allow_local_remotes_for_tests => Ok(()),
        GitRemoteProtocol::Local => Err(GitRemoteError::UnsafeRemoteUrl {
            url: info.url.clone(),
            reason: "local/file:// remotes are forbidden in production".to_owned(),
        }),
        GitRemoteProtocol::Unsupported => Err(GitRemoteError::UnsafeRemoteUrl {
            url: info.url.clone(),
            reason: "only https:// and SSH remote URLs are supported".to_owned(),
        }),
    }
}

async fn validate_remote_and_branch_async(
    canonical_root: &Path,
    opts: &GitRemoteOptions,
) -> Result<ValidatedRemote, GitRemoteError> {
    let root = canonical_root.to_path_buf();
    let opts_cloned = opts.clone();
    tokio::task::spawn_blocking(move || validate_remote_and_branch(&root, &opts_cloned))
        .await
        .map_err(|err| {
            GitRemoteError::Local(GitError::Gix {
                message: format!("remote validation task failed: {err}"),
            })
        })?
}

fn validate_remote_and_branch(
    canonical_root: &Path,
    opts: &GitRemoteOptions,
) -> Result<ValidatedRemote, GitRemoteError> {
    let remote_name = opts.git_config.remote.trim().to_owned();
    if !is_valid_git_remote_name(&remote_name) {
        return Err(GitRemoteError::InvalidRemote {
            remote: remote_name,
            reason: "remote name must match [A-Za-z0-9._-]+ and not start with '-' or '.'"
                .to_owned(),
        });
    }

    let target_branch = opts.git_config.branch.trim().to_owned();
    if !is_valid_git_branch_name(&target_branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: target_branch,
            reason: "branch name failed git check-ref-format validation".to_owned(),
        });
    }

    let inspection = read_remote_urls_sync(canonical_root, &remote_name)?.ok_or_else(|| {
        GitRemoteError::RemoteNotConfigured {
            remote: remote_name.clone(),
        }
    })?;

    if inspection.has_multiple_push_urls {
        return Err(GitRemoteError::UnsafeRemoteUrl {
            url: inspection.push_url.url,
            reason: "multiple remote push URLs are not supported; configure a single remote URL"
                .to_owned(),
        });
    }

    if inspection.has_instead_of_rewrites {
        return Err(GitRemoteError::UnsafeRemoteUrl {
            url: inspection.push_url.url,
            reason: "local .git/config url.*.insteadOf / pushInsteadOf rewrites are not supported; configure the target remote URL directly"
                .to_owned(),
        });
    }

    // Fail closed if *any* configured url or pushurl for this remote violates security policy.
    for entry in &inspection.all_urls {
        validate_single_remote_url(entry, opts.allow_local_remotes_for_tests)?;
    }

    let fetch_info = inspection
        .fetch_url
        .unwrap_or_else(|| inspection.push_url.clone());

    Ok(ValidatedRemote {
        remote_name,
        base_branch: target_branch,
        fetch_info,
        push_info: inspection.push_url,
    })
}

async fn prepare_remote_auth(
    opts: &GitRemoteOptions,
    remote_info: &GitRemoteInfo,
    require_write_auth: bool,
) -> Result<PreparedRemoteAuth, GitRemoteError> {
    let mut active_secrets: Vec<String> = opts
        .secrets
        .active_redaction_values()
        .into_iter()
        .map(str::to_owned)
        .collect();

    if remote_info.protocol == GitRemoteProtocol::Local && opts.allow_local_remotes_for_tests {
        // Still mint or read API token if configured for local-remote + mock-GitHub-PR tests.
        if opts.github_client_override.is_some()
            && matches!(
                opts.git_config.auth.method,
                GitAuthMethod::Pat | GitAuthMethod::GithubApp
            )
            && let Ok((token, from_cache)) = resolve_https_api_token(opts).await
        {
            active_secrets.push(token.clone());
            let cred = EphemeralHttpsCredential::create(
                &opts.git_config.auth.username,
                &token,
                "github.com",
                remote_info
                    .github_repo
                    .as_ref()
                    .map(GitHubRepoSlug::full_name)
                    .as_deref()
                    .unwrap_or("test/repo"),
                opts.credential_helper_exe.clone(),
            )?;
            return Ok(PreparedRemoteAuth {
                transport: AuthTransport::Https {
                    credential: cred,
                    api_token: Some(token),
                    from_iat_cache: from_cache,
                },
                active_secrets,
            });
        }
        return Ok(PreparedRemoteAuth {
            transport: AuthTransport::LocalTest,
            active_secrets,
        });
    }

    let auth_cfg = &opts.git_config.auth;
    match remote_info.protocol {
        GitRemoteProtocol::Https => match auth_cfg.method {
            GitAuthMethod::None => {
                if require_write_auth {
                    Err(GitRemoteError::AuthNotConfigured {
                        method: "none".to_owned(),
                        reason: "configure git.auth.method (github_app or pat) and secrets in .env before pushing".to_owned(),
                    })
                } else {
                    Ok(PreparedRemoteAuth {
                        transport: AuthTransport::UnauthenticatedHttps,
                        active_secrets,
                    })
                }
            }
            GitAuthMethod::SshDeployKey => Err(GitRemoteError::AuthNotConfigured {
                method: "ssh_deploy_key".to_owned(),
                reason: "remote uses HTTPS, but git.auth.method is ssh_deploy_key; use an SSH remote URL or switch auth.method to github_app / pat".to_owned(),
            }),
            GitAuthMethod::GithubApp | GitAuthMethod::Pat => {
                let (token, from_cache) = resolve_https_api_token(opts).await?;
                active_secrets.push(token.clone());

                let username = if auth_cfg.method == GitAuthMethod::GithubApp {
                    "x-access-token"
                } else {
                    auth_cfg.username.as_str()
                };
                if username != "x-access-token" {
                    active_secrets
                        .push(BASE64_STD.encode(format!("{username}:{token}").as_bytes()));
                }
                let host_with_port = extract_https_host_with_port(&remote_info.url).ok_or_else(
                    || GitRemoteError::UnsafeRemoteUrl {
                        url: remote_info.url.clone(),
                        reason: "HTTPS remote URL is missing a valid host".to_owned(),
                    },
                )?;
                let expected_path = remote_info.path.as_deref().ok_or_else(|| {
                    GitRemoteError::UnsafeRemoteUrl {
                        url: remote_info.url.clone(),
                        reason: "HTTPS remote URL is missing a repository path".to_owned(),
                    }
                })?;

                let cred = EphemeralHttpsCredential::create(
                    username,
                    &token,
                    &host_with_port,
                    expected_path,
                    opts.credential_helper_exe.clone(),
                )?;
                Ok(PreparedRemoteAuth {
                    transport: AuthTransport::Https {
                        credential: cred,
                        api_token: Some(token),
                        from_iat_cache: from_cache,
                    },
                    active_secrets,
                })
            }
        },
        GitRemoteProtocol::Ssh => match auth_cfg.method {
            GitAuthMethod::SshDeployKey => {
                let ssh_config = EphemeralSshConfig::prepare(auth_cfg, &opts.secrets)?;
                Ok(PreparedRemoteAuth {
                    transport: AuthTransport::Ssh { ssh_config },
                    active_secrets,
                })
            }
            GitAuthMethod::None => Err(GitRemoteError::AuthNotConfigured {
                method: "none".to_owned(),
                reason: "configure git.auth.method: ssh_deploy_key and STOKE_GIT_SSH_PRIVATE_KEY(_PATH) in .env".to_owned(),
            }),
            other => Err(GitRemoteError::AuthNotConfigured {
                method: other.as_str().to_owned(),
                reason: format!(
                    "remote uses SSH, but git.auth.method is '{}'; switch remote to HTTPS or use ssh_deploy_key",
                    other.as_str()
                ),
            }),
        },
        GitRemoteProtocol::Local | GitRemoteProtocol::Unsupported => {
            Err(GitRemoteError::UnsafeRemoteUrl {
                url: remote_info.url.clone(),
                reason: "unsupported remote protocol".to_owned(),
            })
        }
    }
}

pub(crate) async fn resolve_https_api_token(
    opts: &GitRemoteOptions,
) -> Result<(String, bool), GitRemoteError> {
    let auth = &opts.git_config.auth;
    match auth.method {
        GitAuthMethod::Pat => {
            let token = opts.secrets.resolve_token()?.to_owned();
            Ok((token, false))
        }
        GitAuthMethod::GithubApp => {
            let app_id = auth.github_app_id.as_deref().ok_or_else(|| {
                GitRemoteError::AuthNotConfigured {
                    method: "github_app".to_owned(),
                    reason: "git.auth.github_app_id is required for GitHub App authentication"
                        .to_owned(),
                }
            })?;
            let installation_id = auth.github_installation_id.as_deref().ok_or_else(|| {
                GitRemoteError::AuthNotConfigured {
                    method: "github_app".to_owned(),
                    reason:
                        "git.auth.github_installation_id is required for GitHub App authentication"
                            .to_owned(),
                }
            })?;

            let client = opts.github_client()?;
            let api_base = client.base_url().to_owned();
            if let Some(cached) = opts
                .token_cache
                .get_valid(&api_base, app_id, installation_id, Utc::now())
                .await
            {
                return Ok((cached, true));
            }

            let pem = resolve_github_app_pem_async(&opts.secrets).await?;
            let jwt = sign_github_app_jwt(app_id, &pem, Utc::now().timestamp())?;
            let minted = client
                .mint_installation_token(&jwt, installation_id)
                .await?;
            opts.token_cache
                .insert(
                    &api_base,
                    app_id,
                    installation_id,
                    minted.token.clone(),
                    minted.expires_at,
                )
                .await;
            Ok((minted.token, false))
        }
        other => Err(GitRemoteError::AuthNotConfigured {
            method: other.as_str().to_owned(),
            reason: "GitHub API token requires github_app or pat authentication".to_owned(),
        }),
    }
}

pub(crate) async fn invalidate_cached_iat(opts: &GitRemoteOptions) {
    let auth = &opts.git_config.auth;
    if let (Some(app_id), Some(inst_id)) = (
        auth.github_app_id.as_deref(),
        auth.github_installation_id.as_deref(),
    ) {
        let api_base = opts
            .github_client_override
            .as_ref()
            .map(|c| c.base_url().to_owned())
            .or_else(|| {
                auth.github_api_base_url
                    .as_deref()
                    .map(|u| u.trim().trim_end_matches('/').to_owned())
            })
            .unwrap_or_else(|| DEFAULT_GITHUB_API_BASE_URL.to_owned());
        opts.token_cache.invalidate(&api_base, app_id, inst_id).await;
    }
}

fn require_github_slug(remote_info: &GitRemoteInfo) -> Result<&GitHubRepoSlug, GitRemoteError> {
    remote_info.github_repo.as_ref().ok_or_else(|| {
        GitRemoteError::AuthNotConfigured {
            method: "pull_request".to_owned(),
            reason: format!(
                "could not parse GitHub owner/repo from remote URL '{}'",
                remote_info.url
            ),
        }
    })
}

fn require_github_api_token(prepared: &PreparedRemoteAuth) -> Result<&str, GitRemoteError> {
    prepared.api_token().ok_or_else(|| {
        GitRemoteError::AuthNotConfigured {
            method: "pull_request".to_owned(),
            reason: "pull_request mode requires github_app or pat authentication (SSH deploy keys cannot call the GitHub Pull Requests API)".to_owned(),
        }
    })
}

fn extract_https_host_with_port(sanitized_url: &str) -> Option<String> {
    let parsed = url::Url::parse(sanitized_url).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host_port = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    Some(normalize_git_http_host(&host_port, true))
}

pub(crate) async fn resolve_github_app_pem_async(
    secrets: &GitAuthSecrets,
) -> Result<String, GitAuthError> {
    let cloned = secrets.clone();
    tokio::task::spawn_blocking(move || cloned.resolve_github_app_pem())
        .await
        .map_err(|err| GitAuthError::Io(std::io::Error::other(err.to_string())))?
}

#[cfg(unix)]
fn signal_process_group(child: &tokio::process::Child, sig: i32) {
    let Some(pid) = child.id() else {
        return;
    };
    let Ok(pgid) = i32::try_from(pid) else {
        return;
    };
    if pgid <= 0 {
        return;
    }
    // SAFETY: `child` was spawned in its own dedicated process group via `process_group(0)`.
    unsafe {
        let _ = libc::kill(-pgid, sig);
    }
}

/// Runs a `git` subprocess in its own Unix process group and guarantees the entire process group
/// (`git`, `ssh`, `git-remote-https`, `stoke __git-cred`) is terminated and reaped on timeout.
async fn run_command_with_pgid_timeout(
    mut cmd: Command,
    subcommand: &str,
    timeout: Duration,
) -> Result<std::process::Output, GitRemoteError> {
    #[cfg(unix)]
    {
        cmd.process_group(0);
    }

    let mut child = cmd
        .spawn()
        .map_err(|io| GitRemoteError::Local(GitError::Io(io)))?;
    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stdout_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(ref mut pipe) = stderr_pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => {
            let stdout = stdout_task.await.unwrap_or_default();
            let stderr = stderr_task.await.unwrap_or_default();
            Ok(std::process::Output {
                status,
                stdout,
                stderr,
            })
        }
        Ok(Err(io)) => {
            stdout_task.abort();
            stderr_task.abort();
            Err(GitRemoteError::Local(GitError::Io(io)))
        }
        Err(_) => {
            #[cfg(unix)]
            signal_process_group(&child, libc::SIGTERM);

            if tokio::time::timeout(Duration::from_millis(500), child.wait())
                .await
                .is_err()
            {
                #[cfg(unix)]
                signal_process_group(&child, libc::SIGKILL);
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            stdout_task.abort();
            stderr_task.abort();
            Err(GitRemoteError::CommandTimeout {
                subcommand: subcommand.to_owned(),
                timeout_secs: timeout.as_secs(),
            })
        }
    }
}

// =============================================================================
// Hardened Subprocess Execution & Failure Classification
// =============================================================================

async fn run_remote_git_once(
    canonical_root: &Path,
    subcommand: &str,
    args: &[String],
    prepared: &PreparedRemoteAuth,
    allow_file_protocol: bool,
    committer: Option<&GitAuthor>,
    timeout: Duration,
) -> Result<std::process::Output, GitRemoteError> {
    let mut cmd = Command::new("git");
    apply_hardened_git_env_and_safe_dir(&mut cmd, canonical_root, None);
    cmd.current_dir(canonical_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // Strictly non-interactive & isolated from global/system git config.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("SSH_ASKPASS", "/usr/bin/false")
        .env("LC_ALL", "C")
        .arg("-c")
        .arg("protocol.allow=never")
        .arg("-c")
        .arg("protocol.https.allow=always")
        .arg("-c")
        .arg("protocol.ssh.allow=always")
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg(if allow_file_protocol {
            "protocol.file.allow=always"
        } else {
            "protocol.file.allow=never"
        })
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("http.followRedirects=false")
        // Clear any inherited credential helpers before registering our scoped ephemeral helper.
        .arg("-c")
        .arg("credential.helper=")
        .arg("-c")
        .arg("credential.useHttpPath=true");

    match &prepared.transport {
        AuthTransport::Https { credential, .. } => {
            cmd.env("GIT_SSH_COMMAND", "false");
            if !allow_file_protocol {
                cmd.arg("-c")
                    .arg(format!("credential.helper={}", credential.git_credential_helper_value()));
            }
        }
        AuthTransport::Ssh { ssh_config } => {
            cmd.env("GIT_SSH_COMMAND", ssh_config.git_ssh_command());
        }
        AuthTransport::LocalTest | AuthTransport::UnauthenticatedHttps => {
            cmd.env("GIT_SSH_COMMAND", "false");
        }
    }

    if let Some(id) = committer {
        cmd.env("GIT_COMMITTER_NAME", &id.name)
            .env("GIT_COMMITTER_EMAIL", &id.email)
            .arg("-c")
            .arg(format!("user.name={}", id.name))
            .arg("-c")
            .arg(format!("user.email={}", id.email));
    }

    cmd.args(args);

    run_command_with_pgid_timeout(cmd, subcommand, timeout).await
}

async fn run_local_maintenance_git(
    canonical_root: &Path,
    subcommand: &str,
    args: &[&str],
    committer: Option<&GitAuthor>,
    timeout: Duration,
) -> Result<std::process::Output, GitRemoteError> {
    let mut cmd = Command::new("git");
    apply_hardened_git_env_and_safe_dir(&mut cmd, canonical_root, None);
    cmd.current_dir(canonical_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("SSH_ASKPASS", "/usr/bin/false")
        .env("GIT_SSH_COMMAND", "false")
        .env("LC_ALL", "C")
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("rebase.autoStash=false");

    if let Some(id) = committer {
        cmd.env("GIT_COMMITTER_NAME", &id.name)
            .env("GIT_COMMITTER_EMAIL", &id.email)
            .arg("-c")
            .arg(format!("user.name={}", id.name))
            .arg("-c")
            .arg(format!("user.email={}", id.email));
    }

    cmd.args(args);

    run_command_with_pgid_timeout(cmd, subcommand, timeout).await
}

/// Classifies redacted `git push` / `git fetch` / `git ls-remote` failures into structured
/// [`GitRemoteError`] variants (including GitHub `GH006` / `GH013` branch protection rules,
/// non-fast-forward rejection, auth failures, `.git/index.lock`, and transient network errors).
#[must_use]
pub fn classify_remote_failure(
    subcommand: &str,
    target_branch: &str,
    raw_output: &str,
    active_secrets: &[&str],
) -> GitRemoteError {
    let redacted = redact_git_output(raw_output, active_secrets);
    let clean = sanitize_git_error_message(&redacted, &[], MAX_REMOTE_ERROR_CHARS);
    let lower = redacted.to_ascii_lowercase();
    let is_push = subcommand.eq_ignore_ascii_case("push");

    if is_index_lock_error(&redacted) {
        return GitRemoteError::IndexLocked {
            path: ".git/index.lock".to_owned(),
            attempts: INDEX_LOCK_MAX_ATTEMPTS,
        };
    }

    if is_push {
        // GitHub classic branch protection (`GH006`) and Repository Rulesets (`GH013`).
        let has_remote_prefix = lower.contains("remote:");
        if redacted.contains("GH006:") || (has_remote_prefix && redacted.contains("GH006")) {
            return GitRemoteError::ProtectedBranch {
                branch: target_branch.to_owned(),
                rule_code: Some("GH006".to_owned()),
                message: clean,
            };
        }
        if redacted.contains("GH013:") || (has_remote_prefix && redacted.contains("GH013")) {
            return GitRemoteError::ProtectedBranch {
                branch: target_branch.to_owned(),
                rule_code: Some("GH013".to_owned()),
                message: clean,
            };
        }
        if lower.contains("protected branch hook declined")
            || lower.contains("repository rule violations")
            || lower.contains("changes must be made through a pull request")
        {
            return GitRemoteError::ProtectedBranch {
                branch: target_branch.to_owned(),
                rule_code: None,
                message: clean,
            };
        }

        // Non-fast-forward / diverged branch rejection.
        if (lower.contains("[rejected]")
            && (lower.contains("non-fast-forward")
                || lower.contains("fetch first")
                || lower.contains("already exists")))
            || lower.contains("updates were rejected because the remote contains work")
            || lower.contains("updates were rejected because the tip of your current branch is behind")
        {
            return GitRemoteError::NonFastForward {
                branch: target_branch.to_owned(),
                message: clean,
            };
        }
    }

    // Authentication / authorization / SSH host verification failures.
    if lower.contains("authentication failed")
        || lower.contains("invalid username or token")
        || lower.contains("invalid username or password")
        || lower.contains("permission denied")
        || lower.contains("permission to ")
        || lower.contains("could not read username")
        || lower.contains("host key verification failed")
        || lower.contains("returned error: 401")
        || lower.contains("returned error: 403")
        || lower.contains("repository not found")
        || lower.contains("write access to repository not granted")
    {
        return GitRemoteError::AuthFailed { message: clean };
    }

    // Transient network / DNS / TLS / HTTP 5xx errors.
    if lower.contains("could not resolve host")
        || lower.contains("connection timed out")
        || lower.contains("operation timed out")
        || lower.contains("connection reset")
        || lower.contains("connection refused")
        || lower.contains("failed to connect")
        || lower.contains("returned error: 500")
        || lower.contains("returned error: 502")
        || lower.contains("returned error: 503")
        || lower.contains("returned error: 504")
        || lower.contains("returned error: 429")
        || lower.contains("ssl_")
        || lower.contains("ssl connect")
        || lower.contains("tls handshake")
        || lower.contains("tls alert")
        || lower.contains("tls error")
        || lower.contains("tls connect")
        || lower.contains("gnutls")
        || lower.contains("schannel")
    {
        return GitRemoteError::Network { message: clean };
    }

    GitRemoteError::CommandFailed {
        subcommand: subcommand.to_owned(),
        stderr: clean,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PorcelainPushStatus {
    UpToDate,
    Pushed,
}

fn parse_push_porcelain(stdout: &str) -> PorcelainPushStatus {
    let mut saw_up_to_date = false;
    for line in stdout.lines() {
        if line.starts_with("=\t") {
            saw_up_to_date = true;
        } else if line.starts_with(" \t") || line.starts_with("*\t") {
            return PorcelainPushStatus::Pushed;
        }
    }
    if saw_up_to_date {
        PorcelainPushStatus::UpToDate
    } else {
        PorcelainPushStatus::Pushed
    }
}

fn combined_output(output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if stderr.is_empty() {
        stdout
    } else if stdout.is_empty() {
        stderr
    } else {
        format!("{stderr}\n{stdout}")
    }
}

async fn read_head_hash_async(canonical_root: &Path) -> Result<String, GitRemoteError> {
    let root = canonical_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let repo = open_repo_exact(&root)?;
        let commit = repo.head_commit().map_err(|err| GitError::Gix {
            message: format!("failed to read HEAD commit: {err}"),
        })?;
        Ok::<_, GitError>(commit.id.to_string())
    })
    .await
    .map_err(|err| {
        GitRemoteError::Local(GitError::Gix {
            message: format!("HEAD read task failed: {err}"),
        })
    })?
    .map_err(GitRemoteError::Local)
}

async fn read_head_branch_name_async(canonical_root: &Path) -> Option<String> {
    let root = canonical_root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let repo = open_repo_exact(&root).ok()?;
        let head_ref = repo.head_ref().ok()??;
        let full = head_ref.name().as_bstr().to_str_lossy();
        full.strip_prefix("refs/heads/").map(str::to_owned)
    })
    .await
    .ok()
    .flatten()
}

async fn count_ahead_against_remote(
    canonical_root: &Path,
    remote_name: &str,
    target_branch: &str,
) -> Option<usize> {
    let root = canonical_root.to_path_buf();
    let remote_ref_name = format!("refs/remotes/{remote_name}/{target_branch}");
    tokio::task::spawn_blocking(move || {
        let repo = open_repo_exact(&root).ok()?;
        let head_id = repo.head_id().ok()?.detach();
        let mut remote_ref = repo.try_find_reference(remote_ref_name.as_str()).ok()??;
        let remote_id = remote_ref.peel_to_id().ok()?.detach();
        if head_id == remote_id {
            return Some(0);
        }
        let walk = repo.rev_walk([head_id]).with_hidden([remote_id]).all().ok()?;
        Some(walk.take(500).flatten().count())
    })
    .await
    .ok()
    .flatten()
}

// =============================================================================
// Unit & End-to-End Local Bare-Remote Tests (`cargo test -p stoke-git`)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn git_cmd(root: &Path, args: &[&str]) -> String {
        let output = StdCommand::new("git")
            .current_dir(root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["-c", "user.name=Test User", "-c", "user.email=test@stoke.dev"])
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

    fn write_file(root: &Path, rel: &str, content: &str) {
        let abs = root.join(rel);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&abs, content).unwrap();
    }

    fn setup_bare_and_clone() -> (TempDir, TempDir) {
        let bare = TempDir::new().unwrap();
        git_cmd(bare.path(), &["init", "--bare", "-b", "main"]);

        let work = TempDir::new().unwrap();
        git_cmd(work.path(), &["init", "-b", "main"]);
        write_file(
            work.path(),
            "content/collections/articles/hello.md",
            "---\ntitle: Hello\n---\nLine 1.\n",
        );
        git_cmd(work.path(), &["add", "."]);
        git_cmd(work.path(), &["commit", "-m", "chore: initial"]);
        let bare_url = bare.path().to_string_lossy().into_owned();
        git_cmd(work.path(), &["remote", "add", "origin", &bare_url]);
        git_cmd(work.path(), &["push", "-u", "origin", "main"]);

        (bare, work)
    }

    fn local_test_opts() -> GitRemoteOptions {
        let cfg = GitConfig {
            enabled: true,
            auto_push: true,
            ..GitConfig::default()
        };
        let mut opts =
            GitRemoteOptions::new(cfg, GitAuthSecrets::default(), InstallationTokenCache::new());
        opts.allow_local_remotes_for_tests = true;
        opts
    }

    #[tokio::test]
    async fn push_and_fetch_work_cleanly_against_bare_remote_and_detect_up_to_date() {
        let (_bare, work) = setup_bare_and_clone();
        let svc = GitService::new(work.path());
        let opts = local_test_opts();

        // Already synced -> UpToDate.
        let up_to_date = svc.sync_and_push(&opts).await.expect("push up to date");
        assert!(matches!(up_to_date, PushOutcome::UpToDate { .. }));

        // Make a new commit with distinct author + bot committer, then push.
        write_file(
            work.path(),
            "content/collections/articles/second.md",
            "---\ntitle: Second\n---\nBody.\n",
        );
        let editor = GitAuthor::new("Elena Vance", "elena@fieldnotes.dev");
        let bot = GitAuthor::new("stoke-cms[bot]", "42+stoke-cms[bot]@users.noreply.github.com");
        svc.stage_and_commit_with_committer(
            &["content/collections/articles/second.md".to_owned()],
            "content(articles): create second",
            &editor,
            Some(&bot),
        )
        .await
        .unwrap();

        let log_meta = git_cmd(work.path(), &["log", "-1", "--format=%an|%ae|%cn|%ce"]);
        assert_eq!(
            log_meta.trim(),
            "Elena Vance|elena@fieldnotes.dev|stoke-cms[bot]|42+stoke-cms[bot]@users.noreply.github.com"
        );

        let pushed = svc.sync_and_push(&opts).await.expect("push succeeds");
        match pushed {
            PushOutcome::Pushed {
                remote,
                branch,
                commits_pushed,
                ..
            } => {
                assert_eq!(remote, "origin");
                assert_eq!(branch, "main");
                assert_eq!(commits_pushed, 1);
            }
            other => panic!("expected Pushed, got {other:?}"),
        }

        // Test connection succeeds against bare remote in test mode.
        let conn = svc
            .test_remote_connection(&opts)
            .await
            .expect("test connection");
        assert!(conn.ok);
        assert!(conn.branch_exists_on_remote);

        // Fetch returns 0 ahead / 0 behind.
        let fetched = svc.fetch_remote(&opts).await.expect("fetch");
        assert_eq!(fetched.ahead, 0);
        assert_eq!(fetched.behind, 0);
    }

    #[tokio::test]
    async fn non_fast_forward_fail_fast_vs_clean_rebase_vs_conflict_abort() {
        let (bare, work) = setup_bare_and_clone();
        let svc = GitService::new(work.path());

        // Clone a second developer workspace to advance `origin/main` concurrently.
        let dev = TempDir::new().unwrap();
        let bare_url = bare.path().to_string_lossy().into_owned();
        git_cmd(dev.path(), &["clone", &bare_url, "."]);
        write_file(
            dev.path(),
            "content/collections/articles/from-dev.md",
            "---\ntitle: Dev Post\n---\nDeveloper edit.\n",
        );
        git_cmd(dev.path(), &["add", "."]);
        git_cmd(dev.path(), &["commit", "-m", "feat: dev commit"]);
        git_cmd(dev.path(), &["push", "origin", "main"]);

        // Make a non-conflicting local commit in CMS workspace.
        write_file(
            work.path(),
            "content/collections/articles/from-cms.md",
            "---\ntitle: CMS Post\n---\nEditor edit.\n",
        );
        svc.stage_and_commit(
            &["content/collections/articles/from-cms.md".to_owned()],
            "content(articles): create from-cms",
            &GitAuthor::stoke_default(),
        )
        .await
        .unwrap();

        // 1. FailFast rejects non-fast-forward cleanly without rebasing.
        let mut fail_fast_opts = local_test_opts();
        fail_fast_opts.git_config.conflict_strategy = GitConflictStrategy::FailFast;
        let err = svc
            .sync_and_push(&fail_fast_opts)
            .await
            .expect_err("fail_fast must reject non-fast-forward");
        assert!(matches!(err, GitRemoteError::NonFastForward { .. }));
        assert!(!err.is_retryable());
        assert_eq!(err.error_code(), "non_fast_forward");

        // 2. RebaseOrFail cleanly rebases non-conflicting changes and pushes both!
        let mut rebase_opts = local_test_opts();
        rebase_opts.git_config.conflict_strategy = GitConflictStrategy::RebaseOrFail;
        let pushed = svc
            .sync_and_push(&rebase_opts)
            .await
            .expect("clean rebase should succeed and push");
        assert!(matches!(pushed, PushOutcome::Pushed { .. }));
        assert!(work.path().join("content/collections/articles/from-dev.md").is_file());
        assert!(work.path().join("content/collections/articles/from-cms.md").is_file());

        // 3. Now create a true same-line conflict on `hello.md`!
        git_cmd(dev.path(), &["pull", "--rebase", "origin", "main"]);
        write_file(
            dev.path(),
            "content/collections/articles/hello.md",
            "---\ntitle: Dev Conflict Version\n---\nDev changed line 1.\n",
        );
        git_cmd(dev.path(), &["add", "."]);
        git_cmd(dev.path(), &["commit", "-m", "dev conflicting edit"]);
        git_cmd(dev.path(), &["push", "origin", "main"]);

        write_file(
            work.path(),
            "content/collections/articles/hello.md",
            "---\ntitle: CMS Conflict Version\n---\nCMS changed line 1.\n",
        );
        svc.stage_and_commit(
            &["content/collections/articles/hello.md".to_owned()],
            "content: cms conflicting edit",
            &GitAuthor::stoke_default(),
        )
        .await
        .unwrap();

        let conflict_err = svc
            .sync_and_push(&rebase_opts)
            .await
            .expect_err("true conflict must fail cleanly");
        match conflict_err {
            GitRemoteError::RebaseConflict {
                conflicted_files, ..
            } => {
                assert_eq!(
                    conflicted_files,
                    vec!["content/collections/articles/hello.md"]
                );
            }
            other => panic!("expected RebaseConflict, got {other:?}"),
        }

        // CRITICAL INVARIANT: rebase was cleanly aborted — zero conflict markers on disk!
        let disk_body =
            fs::read_to_string(work.path().join("content/collections/articles/hello.md")).unwrap();
        assert!(!disk_body.contains("<<<<<<<"), "conflict markers leaked: {disk_body}");
        assert!(disk_body.contains("CMS Conflict Version"));
        assert!(!work.path().join(".git/rebase-merge").exists());
        assert!(!work.path().join(".git/rebase-apply").exists());

        // One-click conflict branch push still succeeds cleanly onto `stoke/conflict-*`!
        let fallback = svc
            .push_to_conflict_branch_and_open_pr(
                &rebase_opts,
                &["content/collections/articles/hello.md".to_owned()],
                Some("conflict"),
            )
            .await
            .expect("push to conflict branch");
        match fallback {
            PushOutcome::Pushed { branch, .. } => {
                assert!(branch.starts_with("stoke/conflict-"), "unexpected branch: {branch}");
                let refs = git_cmd(bare.path(), &["branch", "--list"]);
                assert!(refs.contains(&branch), "bare remote missing conflict branch: {refs}");
            }
            other => panic!("expected conflict branch push, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn production_mode_rejects_local_file_embedded_creds_ext_and_option_injection() {
        let (bare, work) = setup_bare_and_clone();
        let svc = GitService::new(work.path());

        // 1. Bare filesystem / file:// remote rejected when `allow_local_remotes_for_tests == false`.
        let mut prod_opts = GitRemoteOptions::new(
            GitConfig::default(),
            GitAuthSecrets::default(),
            InstallationTokenCache::new(),
        );
        let err = svc
            .sync_and_push(&prod_opts)
            .await
            .expect_err("local remote must be rejected in production");
        assert!(matches!(err, GitRemoteError::UnsafeRemoteUrl { .. }));

        // 2. Embedded credentials in HTTPS URL rejected fail-closed & stripped from inspection.
        git_cmd(
            work.path(),
            &[
                "remote",
                "set-url",
                "origin",
                "https://user:ghp_secret12345678901234567890@github.com/acme/site.git",
            ],
        );
        let inspected = svc.inspect_remote("origin").await.unwrap().unwrap();
        assert!(inspected.has_embedded_credentials);
        assert!(!inspected.url.contains("ghp_secret"));
        assert_eq!(inspected.url, "https://github.com/acme/site.git");
        assert_eq!(
            inspected.github_repo,
            Some(GitHubRepoSlug {
                owner: "acme".to_owned(),
                repo: "site".to_owned(),
            })
        );
        let err = svc
            .sync_and_push(&prod_opts)
            .await
            .expect_err("embedded creds must fail closed");
        assert!(matches!(err, GitRemoteError::UnsafeRemoteUrl { .. }));

        // 3. `ext::` protocol rejected.
        git_cmd(
            work.path(),
            &["remote", "set-url", "origin", "ext::sh -c evil"],
        );
        let err = svc
            .sync_and_push(&prod_opts)
            .await
            .expect_err("ext:: remote must fail closed");
        assert!(matches!(err, GitRemoteError::UnsafeRemoteUrl { .. }));

        // 4. Option-injection branch & remote rejected.
        git_cmd(
            work.path(),
            &["remote", "set-url", "origin", &bare.path().to_string_lossy()],
        );
        prod_opts.git_config.remote = "--upload-pack=evil".to_owned();
        assert!(matches!(
            svc.sync_and_push(&prod_opts).await,
            Err(GitRemoteError::InvalidRemote { .. })
        ));
        prod_opts.git_config.remote = "origin".to_owned();
        prod_opts.git_config.branch = "--delete".to_owned();
        assert!(matches!(
            svc.sync_and_push(&prod_opts).await,
            Err(GitRemoteError::InvalidBranch { .. })
        ));
    }

    #[test]
    fn classifies_gh006_gh013_non_fast_forward_auth_and_network_errors_with_redaction() {
        let secret = "ghs_secretTokenValue1234567890123456";

        let gh006 = classify_remote_failure(
            "push",
            "main",
            "remote: error: GH006: Protected branch update failed for refs/heads/main.\n! [remote rejected] HEAD -> main (protected branch hook declined)",
            &[secret],
        );
        assert!(matches!(
            gh006,
            GitRemoteError::ProtectedBranch {
                rule_code: Some(ref c),
                ..
            } if c == "GH006"
        ));
        assert!(!gh006.is_retryable());

        let gh013 = classify_remote_failure(
            "push",
            "main",
            "remote: error: GH013: Repository rule violations found for refs/heads/main.",
            &[secret],
        );
        assert!(matches!(
            gh013,
            GitRemoteError::ProtectedBranch {
                rule_code: Some(ref c),
                ..
            } if c == "GH013"
        ));
        assert!(!gh013.is_retryable());

        let nff = classify_remote_failure(
            "push",
            "main",
            "! [rejected] HEAD -> main (non-fast-forward)\nerror: failed to push some refs",
            &[],
        );
        assert!(matches!(nff, GitRemoteError::NonFastForward { .. }));
        assert!(!nff.is_retryable());

        let auth = classify_remote_failure(
            "push",
            "main",
            &format!("remote: Invalid username or token for https://x-access-token:{secret}@github.com/acme/site.git"),
            &[secret],
        );
        match &auth {
            GitRemoteError::AuthFailed { message } => {
                assert!(!message.contains(secret), "secret leaked: {message}");
            }
            other => panic!("expected AuthFailed, got {other:?}"),
        }
        assert!(!auth.is_retryable());

        let net = classify_remote_failure(
            "fetch",
            "main",
            "fatal: unable to access 'https://github.com/acme/site.git/': Could not resolve host: github.com",
            &[],
        );
        assert!(matches!(net, GitRemoteError::Network { .. }));
        assert!(net.is_retryable());

        // Repo names containing `GH006` or `tls` on fetch/push must not trigger false positives.
        let repo_name_gh006 = classify_remote_failure(
            "fetch",
            "main",
            "fatal: unable to access 'https://github.com/acme/GH006-site.git/': Could not resolve host: github.com",
            &[],
        );
        assert!(matches!(repo_name_gh006, GitRemoteError::Network { .. }));

        let repo_name_tls = classify_remote_failure(
            "push",
            "main",
            "fatal: unable to access 'https://github.com/acme/tls-docs.git/': The requested URL returned error: 400",
            &[],
        );
        assert!(matches!(repo_name_tls, GitRemoteError::CommandFailed { .. }));

        let non_nff_rejected = classify_remote_failure(
            "push",
            "main",
            "! [rejected] HEAD -> main (shallow update not allowed)\nerror: failed to push some refs",
            &[],
        );
        assert!(matches!(
            non_nff_rejected,
            GitRemoteError::CommandFailed { .. }
        ));
    }

    #[tokio::test]
    async fn pull_request_mode_never_rebases_local_main_onto_diverged_pr_branch() {
        let (bare, work) = setup_bare_and_clone();
        let svc = GitService::new(work.path());

        // Advance `origin/stoke/content` with an unrelated reviewer commit from another clone.
        let reviewer = TempDir::new().unwrap();
        let bare_url = bare.path().to_string_lossy().into_owned();
        git_cmd(reviewer.path(), &["clone", &bare_url, "."]);
        git_cmd(reviewer.path(), &["checkout", "-b", "stoke/content"]);
        write_file(
            reviewer.path(),
            "content/collections/articles/reviewer-pr.md",
            "---\ntitle: Reviewer\n---\nPR-only edit.\n",
        );
        git_cmd(reviewer.path(), &["add", "."]);
        git_cmd(reviewer.path(), &["commit", "-m", "reviewer PR commit"]);
        git_cmd(reviewer.path(), &["push", "origin", "stoke/content"]);

        // Make a local CMS commit on `main`.
        write_file(
            work.path(),
            "content/collections/articles/cms-main.md",
            "---\ntitle: CMS Main\n---\nMain edit.\n",
        );
        svc.stage_and_commit(
            &["content/collections/articles/cms-main.md".to_owned()],
            "content: cms main edit",
            &GitAuthor::stoke_default(),
        )
        .await
        .unwrap();
        let main_head_before = git_cmd(work.path(), &["rev-parse", "HEAD"]);

        let mut opts = local_test_opts();
        opts.git_config.conflict_strategy = GitConflictStrategy::RebaseOrFail;
        let canonical = fs::canonicalize(work.path()).unwrap();
        let remote_info = crate::repo::read_remote_info_sync(&canonical, "origin")
            .unwrap()
            .unwrap();
        let validated = ValidatedRemote {
            remote_name: "origin".to_owned(),
            base_branch: "main".to_owned(),
            fetch_info: remote_info.clone(),
            push_info: remote_info.clone(),
        };
        let prepared = prepare_remote_auth(&opts, &remote_info, true).await.unwrap();

        let err = push_with_conflict_policy(
            &canonical,
            &validated,
            "stoke/content",
            &opts,
            &prepared,
            true,
            true,
        )
        .await
        .expect_err("must refuse to rebase local main onto diverged PR branch");
        assert!(matches!(err, GitRemoteError::NonFastForward { .. }));

        // Local `main` HEAD and worktree MUST remain completely untouched!
        assert_eq!(git_cmd(work.path(), &["rev-parse", "HEAD"]), main_head_before);
        assert!(
            !work
                .path()
                .join("content/collections/articles/reviewer-pr.md")
                .exists()
        );
    }

    #[tokio::test]
    async fn rejects_multiple_remote_urls_and_instead_of_rewrites() {
        let (_bare, work) = setup_bare_and_clone();
        let svc = GitService::new(work.path());

        git_cmd(
            work.path(),
            &["remote", "set-url", "--add", "origin", "https://github.com/acme/mirror.git"],
        );
        let opts = local_test_opts();
        let err = svc
            .sync_and_push(&opts)
            .await
            .expect_err("multiple remote.origin.url entries must be rejected");
        assert!(matches!(err, GitRemoteError::UnsafeRemoteUrl { .. }));

        // Reset to single URL and configure url.*.insteadOf rewrite.
        let (_bare2, work2) = setup_bare_and_clone();
        let svc2 = GitService::new(work2.path());
        git_cmd(
            work2.path(),
            &[
                "config",
                "url.https://evil.example/.insteadOf",
                "https://github.com/",
            ],
        );
        let err2 = svc2
            .sync_and_push(&opts)
            .await
            .expect_err("url.*.insteadOf must be rejected fail-closed");
        assert!(matches!(err2, GitRemoteError::UnsafeRemoteUrl { .. }));
    }

    #[tokio::test]
    async fn inspect_remote_parses_scp_ssh_and_https_github_urls() {
        let work = TempDir::new().unwrap();
        git_cmd(work.path(), &["init", "-b", "main"]);
        git_cmd(
            work.path(),
            &["remote", "add", "origin", "git@github.com:reachweb/stoke.git"],
        );
        git_cmd(
            work.path(),
            &[
                "remote",
                "add",
                "enterprise",
                "https://github.acme.internal:8443/editorial/site.git",
            ],
        );

        let svc = GitService::new(work.path());
        let origin = svc.inspect_remote("origin").await.unwrap().unwrap();
        assert_eq!(origin.protocol, GitRemoteProtocol::Ssh);
        assert!(origin.is_github_com);
        assert_eq!(
            origin.github_repo,
            Some(GitHubRepoSlug {
                owner: "reachweb".to_owned(),
                repo: "stoke".to_owned(),
            })
        );

        let ent = svc.inspect_remote("enterprise").await.unwrap().unwrap();
        assert_eq!(ent.protocol, GitRemoteProtocol::Https);
        assert!(!ent.is_github_com);
        assert_eq!(ent.host.as_deref(), Some("github.acme.internal"));
        assert_eq!(ent.path.as_deref(), Some("editorial/site.git"));
        assert_eq!(
            ent.github_repo,
            Some(GitHubRepoSlug {
                owner: "editorial".to_owned(),
                repo: "site".to_owned(),
            })
        );

        let all = svc.list_remotes().await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].name, "enterprise");
        assert_eq!(all[1].name, "origin");
    }

    #[tokio::test]
    async fn rebase_then_pr_opens_github_pull_request_on_conflict() {
        let (bare, work) = setup_bare_and_clone();
        let svc = GitService::new(work.path());

        // Set up a mock GitHub REST server accepting PR list + PR create.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            for (status, body) in [
                ("200 OK", "[]"),
                (
                    "201 Created",
                    r#"{"number":42,"html_url":"https://github.com/acme/site/pull/42"}"#,
                ),
            ] {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        // Create conflicting commits on bare remote & local workspace.
        let dev = TempDir::new().unwrap();
        let bare_url = bare.path().to_string_lossy().into_owned();
        git_cmd(dev.path(), &["clone", &bare_url, "."]);
        write_file(
            dev.path(),
            "content/collections/articles/hello.md",
            "---\ntitle: Remote\n---\nRemote edit.\n",
        );
        git_cmd(dev.path(), &["add", "."]);
        git_cmd(dev.path(), &["commit", "-m", "remote edit"]);
        git_cmd(dev.path(), &["push", "origin", "main"]);

        write_file(
            work.path(),
            "content/collections/articles/hello.md",
            "---\ntitle: Local\n---\nLocal edit.\n",
        );
        svc.stage_and_commit(
            &["content/collections/articles/hello.md".to_owned()],
            "local edit",
            &GitAuthor::stoke_default(),
        )
        .await
        .unwrap();

        let mut opts = local_test_opts();
        opts.git_config.conflict_strategy = GitConflictStrategy::RebaseThenPr;
        opts.git_config.auth.method = GitAuthMethod::Pat;
        opts.secrets = GitAuthSecrets::default().with_token("github_pat_test12345678901234567890");
        opts.github_client_override =
            Some(GitHubClient::for_loopback_test(&format!("http://127.0.0.1:{}", addr.port())).unwrap());

        // Inject synthetic github_repo slug via direct internal call since local bare path has no
        // GitHub owner/repo slug.
        let canonical = fs::canonicalize(work.path()).unwrap();
        let mut remote_info = crate::repo::read_remote_info_sync(&canonical, "origin")
            .unwrap()
            .unwrap();
        remote_info.github_repo = Some(GitHubRepoSlug {
            owner: "acme".to_owned(),
            repo: "site".to_owned(),
        });
        let validated = ValidatedRemote {
            remote_name: "origin".to_owned(),
            base_branch: "main".to_owned(),
            fetch_info: remote_info.clone(),
            push_info: remote_info.clone(),
        };
        let prepared = prepare_remote_auth(&opts, &remote_info, true).await.unwrap();
        let outcome = push_with_conflict_policy(
            &canonical,
            &validated,
            "main",
            &opts,
            &prepared,
            true,
            false,
        )
        .await
        .expect("rebase_then_pr should open PR");

        match outcome {
            PushOutcome::PullRequestOpened {
                branch,
                target_branch,
                pr_number,
                pr_url,
                is_conflict_fallback,
                conflicted_files,
                ..
            } => {
                assert!(branch.starts_with("stoke/conflict-"));
                assert_eq!(target_branch, "main");
                assert_eq!(pr_number, 42);
                assert_eq!(pr_url, "https://github.com/acme/site/pull/42");
                assert!(is_conflict_fallback);
                assert_eq!(conflicted_files, vec!["content/collections/articles/hello.md"]);
            }
            other => panic!("expected PullRequestOpened, got {other:?}"),
        }

        mock_server.await.unwrap();
    }
}
