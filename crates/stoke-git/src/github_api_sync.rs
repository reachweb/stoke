//! Pure-HTTPS GitHub Git Data REST API sync backend (`T12.6`).
//!
//! Enables atomic multi-file commits, pull requests, and conflict recovery on ephemeral
//! serverless containers (e.g. Laravel Cloud) with **zero `.git` directory, zero `git` binary,
//! and zero shared disk** between web and worker pods.
//!
//! ## Security & Correctness Invariants
//! - Every path is re-validated against [`validate_allowlisted_path_with_media`] BEFORE any HTTP
//!   request is sent (never trusting SQL rows or callers blindly).
//! - Ref updates always call [`GitHubClient::update_ref_fast_forward`] (`"force": false` hardcoded).
//! - Unchanged blobs are skipped by comparing standard Git blob SHA-1 OIDs (`gix::objs::compute_hash`)
//!   against the remote tree; empty/no-op commits return [`PushOutcome::UpToDate`].
//! - Delete entries (`sha: null`) are emitted ONLY for paths verified present in `base_tree`
//!   (avoiding GitHub HTTP 422 on non-existent deletions).
//! - Non-fast-forward `422` conflicts honor `git.conflict_strategy` (`fail_fast`, `rebase_or_fail`,
//!   `rebase_then_pr`) using `GET /compare/{prev}...{new}` to guarantee disjoint-path replays and
//!   never silently overwrite concurrent remote edits.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use stoke_core::config::{
    GitAuthMethod, GitConfig, GitConflictStrategy, GitPushMode, GitTransport,
    is_valid_git_branch_name, is_valid_git_branch_prefix, is_valid_github_repository_slug,
};
use ulid::Ulid;

use crate::auth::sign_github_app_jwt;
use crate::github::{GitHubTreeEntryInput, MAX_API_BLOB_BYTES, PullRequestRequest};
use crate::remote::{
    GitRemoteError, GitRemoteOptions, PushOutcome, RemoteConnectionTestResult,
    invalidate_cached_iat, resolve_github_app_pem_async, resolve_https_api_token,
};
use crate::repo::{
    ALLOWED_PREFIXES, CommitRecord, GitAuthor, GitError, GitHubRepoSlug, GitRemoteProtocol,
    GitSummary, open_repo_exact, sanitize_commit_message,
    validate_allowlisted_path_lexical_with_media, validate_allowlisted_path_with_media,
};

/// Maximum disjoint-path replay retries on concurrent non-fast-forward ref updates.
const MAX_API_CONFLICT_RETRIES: usize = 2;

/// Resolved runtime Git transport selected for a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveGitTransport {
    /// Local `.git` working tree (`gix` reads + hardened `git` CLI writes).
    LocalCli,
    /// Stateless HTTPS GitHub Git Data REST API (zero `.git` / `git` CLI).
    GithubApi,
}

impl EffectiveGitTransport {
    /// Canonical lowercase string identifier (`"local_cli"` or `"github_api"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LocalCli => "local_cli",
            Self::GithubApi => "github_api",
        }
    }
}

/// Resolves the active runtime Git transport from workspace `.git` presence and [`GitConfig`].
#[must_use]
pub fn resolve_effective_transport(root: &Path, git_cfg: &GitConfig) -> EffectiveGitTransport {
    resolve_effective_transport_for_env(root, git_cfg, false)
}

/// Resolves the active runtime Git transport, preferring [`EffectiveGitTransport::GithubApi`] in
/// `auto` mode when running on ephemeral Laravel Cloud with `git.repository` configured (even if
/// the deploy image contains a baked `.git` directory).
#[must_use]
pub fn resolve_effective_transport_for_env(
    root: &Path,
    git_cfg: &GitConfig,
    is_laravel_cloud: bool,
) -> EffectiveGitTransport {
    let has_repo_slug = git_cfg
        .repository
        .as_deref()
        .is_some_and(|r| !r.trim().is_empty());
    match git_cfg.transport {
        GitTransport::LocalCli => EffectiveGitTransport::LocalCli,
        GitTransport::GithubApi => EffectiveGitTransport::GithubApi,
        GitTransport::Auto => {
            if is_laravel_cloud && has_repo_slug {
                EffectiveGitTransport::GithubApi
            } else if open_repo_exact(root).is_ok() {
                EffectiveGitTransport::LocalCli
            } else if has_repo_slug {
                EffectiveGitTransport::GithubApi
            } else {
                EffectiveGitTransport::LocalCli
            }
        }
    }
}

/// Parses and validates a `git.repository` `"owner/repo"` slug into [`GitHubRepoSlug`].
pub fn parse_github_repo_slug(raw: &str) -> Result<GitHubRepoSlug, GitRemoteError> {
    let trimmed = raw.trim();
    if !is_valid_github_repository_slug(trimmed) {
        return Err(GitRemoteError::AuthNotConfigured {
            method: "github_api".to_owned(),
            reason: format!(
                "invalid git.repository '{trimmed}' (expected 'owner/repo')"
            ),
        });
    }
    let (owner, repo) = trimmed
        .split_once('/')
        .expect("validated slug contains exactly one '/'");
    Ok(GitHubRepoSlug {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
    })
}

/// File-level operation applied inside an atomic GitHub Git Data API commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApiFileChange {
    /// Create or update the file with exact raw bytes.
    Upsert { bytes: Vec<u8> },
    /// Remove the file from the repository tree (skipped cleanly if already absent on remote).
    Delete,
}

/// Single allowlisted file mutation passed to [`sync_via_github_api`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiFileMutation {
    pub path: String,
    pub change: ApiFileChange,
}

/// Inputs for an atomic multi-file GitHub Git Data API commit/push/PR operation.
#[derive(Debug, Clone)]
pub struct ApiSyncRequest {
    pub mutations: Vec<ApiFileMutation>,
    pub message: String,
    pub author: GitAuthor,
    pub committer: Option<GitAuthor>,
    pub allowed_media_prefix: Option<String>,
    pub push_mode_override: Option<GitPushMode>,
}

/// Computes the standard Git blob SHA-1 OID hex string (`sha1("blob <len>\0<bytes>")`) using
/// `gix` so unchanged files skip redundant GitHub blob uploads cleanly.
#[must_use]
pub fn compute_git_blob_sha1_hex(bytes: &[u8]) -> String {
    gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)
        .expect("in-memory sha1 blob hashing cannot fail")
        .to_hex()
        .to_string()
}

fn require_api_repo_and_auth(opts: &GitRemoteOptions) -> Result<GitHubRepoSlug, GitRemoteError> {
    if opts.git_config.auth.method == GitAuthMethod::SshDeployKey {
        return Err(GitRemoteError::AuthNotConfigured {
            method: "ssh_deploy_key".to_owned(),
            reason: "SSH deploy keys cannot be used with `git.transport: github_api`; use `github_app` or `pat`"
                .to_owned(),
        });
    }
    if opts.git_config.auth.method == GitAuthMethod::None {
        return Err(GitRemoteError::AuthNotConfigured {
            method: "none".to_owned(),
            reason: "git.transport 'github_api' requires github_app or pat authentication"
                .to_owned(),
        });
    }
    let raw_repo = opts
        .git_config
        .repository
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GitRemoteError::AuthNotConfigured {
            method: "github_api".to_owned(),
            reason: "git.repository ('owner/repo') must be configured for github_api transport"
                .to_owned(),
        })?;
    parse_github_repo_slug(raw_repo)
}

/// Resolves the committer identity for API mode (`bot_name`/`bot_email` -> GitHub App `/app` bot
/// identity -> fallback `None` so GitHub uses the commit author/token identity).
pub async fn resolve_committer_identity_api(opts: &GitRemoteOptions) -> Option<GitAuthor> {
    let auth = &opts.git_config.auth;
    if let (Some(name), Some(email)) = (auth.bot_name.as_deref(), auth.bot_email.as_deref()) {
        return Some(GitAuthor::new(name, email).sanitized());
    }
    if auth.method == GitAuthMethod::GithubApp
        && let (Some(app_id), Some(_inst_id)) = (
            auth.github_app_id.as_deref(),
            auth.github_installation_id.as_deref(),
        )
        && let Ok(client) = opts.github_client()
        && let Ok(pem) = resolve_github_app_pem_async(&opts.secrets).await
        && let Ok(jwt) = sign_github_app_jwt(app_id, &pem, Utc::now().timestamp())
    {
        // Reuse the shared InstallationTokenCache instead of minting an uncached IAT every run.
        let iat = resolve_https_api_token(opts).await.ok().map(|(tok, _)| tok);
        if let Ok(bot) = client.resolve_app_bot_identity(&jwt, iat.as_deref()).await {
            return Some(bot.sanitized());
        }
    }
    None
}

/// Executes an atomic multi-file commit and fast-forward ref update (or Pull Request) purely over
/// GitHub's Git Data REST API.
pub async fn sync_via_github_api(
    opts: &GitRemoteOptions,
    req: &ApiSyncRequest,
) -> Result<PushOutcome, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;

    // Validate branch names & prefix before touching network.
    let base_branch = opts.git_config.branch.trim();
    if !is_valid_git_branch_name(base_branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: base_branch.to_owned(),
            reason: "invalid base branch name".to_owned(),
        });
    }
    let effective_push_mode = req.push_mode_override.unwrap_or(opts.git_config.push_mode);
    let target_branch = if effective_push_mode == GitPushMode::PullRequest {
        let pr_branch = opts.git_config.pr_branch.trim();
        if !is_valid_git_branch_name(pr_branch) || pr_branch == base_branch {
            return Err(GitRemoteError::InvalidBranch {
                branch: pr_branch.to_owned(),
                reason: "pull_request mode requires a valid git.pr_branch distinct from git.branch"
                    .to_owned(),
            });
        }
        pr_branch
    } else {
        base_branch
    };
    if !is_valid_git_branch_prefix(&opts.git_config.pr_branch_prefix) {
        return Err(GitRemoteError::InvalidBranch {
            branch: opts.git_config.pr_branch_prefix.clone(),
            reason: "invalid git.pr_branch_prefix".to_owned(),
        });
    }

    // Re-validate EVERY path fail-closed before any HTTP call and coalesce duplicates (last wins).
    let mut coalesced: BTreeMap<String, ApiFileChange> = BTreeMap::new();
    for mutation in &req.mutations {
        let normalized = validate_allowlisted_path_lexical_with_media(
            &mutation.path,
            req.allowed_media_prefix.as_deref(),
        )
        .map_err(GitRemoteError::Local)?;
        coalesced.insert(normalized, mutation.change.clone());
    }

    let clean_message = sanitize_commit_message(&req.message).map_err(GitRemoteError::Local)?;
    let clean_author = req.author.sanitized();
    let clean_committer = req.committer.as_ref().map(GitAuthor::sanitized);

    // Execute with one transparent cached-IAT retry if GitHub returns 401 on a revoked token.
    let (token, was_cached) = resolve_https_api_token(opts).await?;
    match sync_via_github_api_with_token(
        opts,
        &repo,
        &token,
        base_branch,
        target_branch,
        effective_push_mode,
        &coalesced,
        &clean_message,
        &clean_author,
        clean_committer.as_ref(),
    )
    .await
    {
        Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh_token, _) = resolve_https_api_token(opts).await?;
            sync_via_github_api_with_token(
                opts,
                &repo,
                &fresh_token,
                base_branch,
                target_branch,
                effective_push_mode,
                &coalesced,
                &clean_message,
                &clean_author,
                clean_committer.as_ref(),
            )
            .await
        }
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
async fn sync_via_github_api_with_token(
    opts: &GitRemoteOptions,
    repo: &GitHubRepoSlug,
    token: &str,
    base_branch: &str,
    target_branch: &str,
    push_mode: GitPushMode,
    coalesced: &BTreeMap<String, ApiFileChange>,
    message: &str,
    author: &GitAuthor,
    committer: Option<&GitAuthor>,
) -> Result<PushOutcome, GitRemoteError> {
    let client = opts.github_client()?;
    let remote_label = repo.full_name();

    if coalesced.is_empty() {
        let head_hash = client
            .get_ref(token, repo, target_branch)
            .await?
            .unwrap_or_default();
        return Ok(PushOutcome::UpToDate {
            remote: remote_label,
            branch: target_branch.to_owned(),
            head_hash,
        });
    }

    // Cache uploaded blob SHAs keyed by local Git blob SHA-1 OID so conflict retries never re-upload.
    let mut uploaded_blobs: HashMap<String, String> = HashMap::new();
    let mutated_paths: BTreeSet<String> = coalesced.keys().cloned().collect();
    // Carry the already-inspected `(tip_sha, branch_is_new, commit, tree)` across conflict retries
    // so a concurrent commit landing between conflict inspection and retry cannot slip past
    // conflict detection (eliminates the `T1 -> T2` TOCTOU overwrite window).
    let mut prefetched_base: Option<(
        String,
        bool,
        crate::github::GitHubCommitObject,
        crate::github::GitHubTreeResponse,
    )> = None;

    let mut attempt = 0usize;
    loop {
        let (tip_sha, branch_is_new, tip_commit, remote_tree) =
            if let Some(base) = prefetched_base.take() {
                base
            } else {
                let (tip_sha, branch_is_new) =
                    match client.get_ref(token, repo, target_branch).await? {
                        Some(sha) => (sha, false),
                        None if push_mode == GitPushMode::PullRequest => {
                            let base_tip = client
                                .get_ref(token, repo, base_branch)
                                .await?
                                .ok_or_else(|| GitRemoteError::GitHubApi {
                                    status: Some(404),
                                    message: format!(
                                        "base branch '{base_branch}' was not found on repository '{remote_label}'"
                                    ),
                                })?;
                            (base_tip, true)
                        }
                        None => {
                            return Err(GitRemoteError::GitHubApi {
                                status: Some(404),
                                message: format!(
                                    "target branch '{target_branch}' was not found on repository '{remote_label}'"
                                ),
                            });
                        }
                    };
                let tip_commit = client.get_commit(token, repo, &tip_sha).await?;
                let remote_tree = client
                    .get_tree_recursive(token, repo, &tip_commit.tree_sha)
                    .await?;
                (tip_sha, branch_is_new, tip_commit, remote_tree)
            };
        let base_tree_sha = tip_commit.tree_sha.clone();

        let mut remote_blobs: HashMap<String, String> =
            HashMap::with_capacity(remote_tree.tree.len());
        for entry in &remote_tree.tree {
            // Exclude Git symlinks (`mode == "120000"`) so symlink targets are never treated as
            // regular CMS file blobs.
            if entry.entry_type == "blob" && entry.mode != "120000" {
                remote_blobs.insert(entry.path.clone(), entry.sha.clone());
            }
        }

        let mut tree_entries: Vec<GitHubTreeEntryInput> = Vec::new();
        for (path, change) in coalesced {
            match change {
                ApiFileChange::Upsert { bytes } => {
                    let local_oid = compute_git_blob_sha1_hex(bytes);
                    if remote_blobs.get(path).map(String::as_str) == Some(local_oid.as_str()) {
                        // Content already identical on remote; skip blob upload & tree entry.
                        continue;
                    }
                    let blob_sha = if let Some(cached_sha) = uploaded_blobs.get(&local_oid) {
                        cached_sha.clone()
                    } else {
                        let created = client.create_blob_base64(token, repo, bytes).await?;
                        uploaded_blobs.insert(local_oid, created.clone());
                        created
                    };
                    tree_entries.push(GitHubTreeEntryInput {
                        path: path.clone(),
                        sha: Some(blob_sha),
                    });
                }
                ApiFileChange::Delete => {
                    // GitHub returns 422 if `sha: null` targets a path absent from `base_tree` or
                    // a directory. Verify regular-file existence before emitting delete entries.
                    let exists_on_remote = if remote_blobs.contains_key(path) {
                        true
                    } else if remote_tree.truncated {
                        client
                            .is_regular_file_at_ref(token, repo, path, &tip_sha)
                            .await?
                    } else {
                        false
                    };
                    if exists_on_remote {
                        tree_entries.push(GitHubTreeEntryInput {
                            path: path.clone(),
                            sha: None,
                        });
                    }
                }
            }
        }

        if tree_entries.is_empty() {
            return ensure_pull_request_or_up_to_date(
                &client,
                opts,
                repo,
                token,
                push_mode,
                branch_is_new,
                base_branch,
                target_branch,
                &tip_sha,
                message,
            )
            .await;
        }

        let new_tree_sha = client
            .create_tree(token, repo, &base_tree_sha, &tree_entries)
            .await?;
        if new_tree_sha == base_tree_sha {
            return ensure_pull_request_or_up_to_date(
                &client,
                opts,
                repo,
                token,
                push_mode,
                branch_is_new,
                base_branch,
                target_branch,
                &tip_sha,
                message,
            )
            .await;
        }

        let new_commit_sha = client
            .create_commit(
                token,
                repo,
                message,
                &new_tree_sha,
                std::slice::from_ref(&tip_sha),
                author,
                committer,
                Utc::now(),
            )
            .await?;

        let update_res = if branch_is_new {
            client
                .create_ref(token, repo, target_branch, &new_commit_sha)
                .await
        } else {
            client
                .update_ref_fast_forward(token, repo, target_branch, &new_commit_sha)
                .await
        };

        match update_res {
            Ok(()) => {
                if push_mode == GitPushMode::PullRequest {
                    let title = opts.pr_title.clone().unwrap_or_else(|| {
                        message
                            .lines()
                            .next()
                            .unwrap_or("Stoke CMS content update")
                            .to_owned()
                    });
                    let body = opts.pr_body.clone().unwrap_or_else(|| {
                        format!(
                            "Automated content sync from Stoke CMS ({} file(s)).\n\n{}",
                            tree_entries.len(),
                            message
                        )
                    });
                    let pr = client
                        .create_or_update_pull_request(
                            token,
                            &PullRequestRequest {
                                repo: repo.clone(),
                                head_branch: target_branch.to_owned(),
                                base_branch: base_branch.to_owned(),
                                title,
                                body,
                                draft: opts.git_config.pr_draft,
                            },
                        )
                        .await?;
                    return Ok(PushOutcome::PullRequestOpened {
                        remote: remote_label,
                        branch: target_branch.to_owned(),
                        target_branch: base_branch.to_owned(),
                        head_hash: new_commit_sha,
                        commits_pushed: 1,
                        pr_url: pr.html_url,
                        pr_number: pr.number,
                        created: pr.created,
                        is_conflict_fallback: false,
                        conflicted_files: Vec::new(),
                    });
                }

                return Ok(PushOutcome::Pushed {
                    remote: remote_label,
                    branch: target_branch.to_owned(),
                    head_hash: new_commit_sha,
                    commits_pushed: 1,
                });
            }
            Err(GitRemoteError::NonFastForward { message: nff_msg, .. }) => {
                match opts.git_config.conflict_strategy {
                    GitConflictStrategy::FailFast => {
                        return Err(GitRemoteError::NonFastForward {
                            branch: target_branch.to_owned(),
                            message: nff_msg,
                        });
                    }
                    GitConflictStrategy::RebaseOrFail | GitConflictStrategy::RebaseThenPr => {
                        let new_tip = client.get_ref(token, repo, target_branch).await?;
                        let mut overlapping_set: BTreeSet<String> = BTreeSet::new();
                        let mut verified_next_base: Option<(
                            String,
                            bool,
                            crate::github::GitHubCommitObject,
                            crate::github::GitHubTreeResponse,
                        )> = None;

                        if let Some(latest_tip) = new_tip {
                            // 1. Direct tree-OID diff catches >300-file pushes and force-push
                            //    reverts that GitHub's 300-file 3-dot Compare API can miss.
                            //    Never swallow commit/tree fetch errors into a fail-open path.
                            let latest_commit =
                                client.get_commit(token, repo, &latest_tip).await?;
                            let latest_tree = client
                                .get_tree_recursive(token, repo, &latest_commit.tree_sha)
                                .await?;
                            let tree_diff_truncated =
                                remote_tree.truncated || latest_tree.truncated;
                            let latest_blobs: HashMap<&str, &str> = latest_tree
                                .tree
                                .iter()
                                .filter(|e| e.entry_type == "blob" && e.mode != "120000")
                                .map(|e| (e.path.as_str(), e.sha.as_str()))
                                .collect();
                            for path in &mutated_paths {
                                let prev_oid = remote_blobs.get(path).map(String::as_str);
                                let curr_oid = latest_blobs.get(path.as_str()).copied();
                                if prev_oid != curr_oid {
                                    overlapping_set.insert(path.clone());
                                }
                            }

                            // 2. Union Compare API results and fail closed on truncated trees when
                            //    Compare hits its 300-file cap OR reports a backward/diverged
                            //    force-push (`behind_by > 0` / `"behind"` / `"diverged"`), where
                            //    3-dot Compare returns an empty `files` array for reverted edits.
                            let compare = client
                                .compare_commits(token, repo, &tip_sha, &latest_tip)
                                .await?;
                            let compare_reverted_or_diverged = compare.behind_by > 0
                                || matches!(compare.status.as_str(), "behind" | "diverged");
                            if tree_diff_truncated
                                && (compare.files.len() >= 300 || compare_reverted_or_diverged)
                            {
                                overlapping_set.extend(mutated_paths.iter().cloned());
                            } else {
                                for p in compare.files {
                                    if mutated_paths.contains(&p) {
                                        overlapping_set.insert(p);
                                    }
                                }
                            }
                            verified_next_base =
                                Some((latest_tip, false, latest_commit, latest_tree));
                        }
                        let overlapping: Vec<String> = overlapping_set.into_iter().collect();

                        if !overlapping.is_empty() {
                            if opts.git_config.conflict_strategy == GitConflictStrategy::RebaseThenPr
                            {
                                return open_api_conflict_pr(
                                    &client,
                                    opts,
                                    repo,
                                    token,
                                    base_branch,
                                    &new_commit_sha,
                                    &overlapping,
                                    message,
                                )
                                .await;
                            }
                            return Err(GitRemoteError::RebaseConflict {
                                branch: target_branch.to_owned(),
                                conflicted_files: overlapping,
                                message: "remote branch concurrently modified overlapping content file(s)"
                                    .to_owned(),
                            });
                        }

                        if attempt < MAX_API_CONFLICT_RETRIES {
                            prefetched_base = verified_next_base;
                            attempt += 1;
                            continue;
                        }

                        if opts.git_config.conflict_strategy == GitConflictStrategy::RebaseThenPr {
                            return open_api_conflict_pr(
                                &client,
                                opts,
                                repo,
                                token,
                                base_branch,
                                &new_commit_sha,
                                &[],
                                message,
                            )
                            .await;
                        }

                        return Err(GitRemoteError::NonFastForward {
                            branch: target_branch.to_owned(),
                            message: format!(
                                "remote branch '{target_branch}' continued advancing after {MAX_API_CONFLICT_RETRIES} retries: {nff_msg}"
                            ),
                        });
                    }
                }
            }
            Err(err) => return Err(err),
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn ensure_pull_request_or_up_to_date(
    client: &crate::github::GitHubClient,
    opts: &GitRemoteOptions,
    repo: &GitHubRepoSlug,
    token: &str,
    push_mode: GitPushMode,
    branch_is_new: bool,
    base_branch: &str,
    target_branch: &str,
    tip_sha: &str,
    message: &str,
) -> Result<PushOutcome, GitRemoteError> {
    let remote_label = repo.full_name();
    if push_mode == GitPushMode::PullRequest && !branch_is_new && target_branch != base_branch {
        let base_tip = client.get_ref(token, repo, base_branch).await?;
        if base_tip.as_deref() != Some(tip_sha) {
            let title = opts.pr_title.clone().unwrap_or_else(|| {
                message
                    .lines()
                    .next()
                    .unwrap_or("Stoke CMS content update")
                    .to_owned()
            });
            let body = opts
                .pr_body
                .clone()
                .unwrap_or_else(|| format!("Automated content sync from Stoke CMS.\n\n{message}"));
            match client
                .create_or_update_pull_request(
                    token,
                    &PullRequestRequest {
                        repo: repo.clone(),
                        head_branch: target_branch.to_owned(),
                        base_branch: base_branch.to_owned(),
                        title,
                        body,
                        draft: opts.git_config.pr_draft,
                    },
                )
                .await
            {
                Ok(pr) => {
                    return Ok(PushOutcome::PullRequestOpened {
                        remote: remote_label,
                        branch: target_branch.to_owned(),
                        target_branch: base_branch.to_owned(),
                        head_hash: tip_sha.to_owned(),
                        commits_pushed: 0,
                        pr_url: pr.html_url,
                        pr_number: pr.number,
                        created: pr.created,
                        is_conflict_fallback: false,
                        conflicted_files: Vec::new(),
                    });
                }
                Err(GitRemoteError::GitHubApi {
                    status: Some(422),
                    ref message,
                }) if message.to_ascii_lowercase().contains("no commits between") => {}
                Err(err) => return Err(err),
            }
        }
    }

    Ok(PushOutcome::UpToDate {
        remote: remote_label,
        branch: target_branch.to_owned(),
        head_hash: tip_sha.to_owned(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn open_api_conflict_pr(
    client: &crate::github::GitHubClient,
    opts: &GitRemoteOptions,
    repo: &GitHubRepoSlug,
    token: &str,
    base_branch: &str,
    commit_sha: &str,
    conflicted_files: &[String],
    commit_message: &str,
) -> Result<PushOutcome, GitRemoteError> {
    let prefix = opts.git_config.pr_branch_prefix.trim_end_matches('/');
    let conflict_branch = if prefix.is_empty() {
        format!("conflict-{}", Ulid::generate().to_string().to_lowercase())
    } else {
        format!(
            "{prefix}/conflict-{}",
            Ulid::generate().to_string().to_lowercase()
        )
    };
    client
        .create_ref(token, repo, &conflict_branch, commit_sha)
        .await?;

    let mut body = format!(
        "Stoke CMS opened this conflict-recovery Pull Request because `{base_branch}` advanced concurrently while syncing content.\n\n### Commit\n{commit_message}\n"
    );
    if !conflicted_files.is_empty() {
        body.push_str("\n### Conflicting file(s)\n");
        for f in conflicted_files {
            body.push_str(&format!("- `{f}`\n"));
        }
    }
    let title = opts
        .pr_title
        .clone()
        .unwrap_or_else(|| format!("Stoke CMS conflict recovery ({base_branch})"));
    let pr = client
        .create_or_update_pull_request(
            token,
            &PullRequestRequest {
                repo: repo.clone(),
                head_branch: conflict_branch.clone(),
                base_branch: base_branch.to_owned(),
                title,
                body,
                draft: opts.git_config.pr_draft,
            },
        )
        .await?;

    Ok(PushOutcome::PullRequestOpened {
        remote: repo.full_name(),
        branch: conflict_branch,
        target_branch: base_branch.to_owned(),
        head_hash: commit_sha.to_owned(),
        commits_pushed: 1,
        pr_url: pr.html_url,
        pr_number: pr.number,
        created: pr.created,
        is_conflict_fallback: true,
        conflicted_files: conflicted_files.to_vec(),
    })
}

/// Verifies GitHub API reachability, repository push permissions, and target branch existence
/// without requiring any local `.git` repository.
pub async fn test_remote_connection_api(
    opts: &GitRemoteOptions,
) -> Result<RemoteConnectionTestResult, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;
    let branch = opts.git_config.branch.trim();
    if !is_valid_git_branch_name(branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: branch.to_owned(),
            reason: "invalid git.branch name".to_owned(),
        });
    }

    let client = opts.github_client()?;
    let (token, was_cached) = resolve_https_api_token(opts).await?;
    let info_res = client.test_connection(&token, &repo).await;
    let (token, info) = match info_res {
        Ok(info) => (token, info),
        Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            let info = client.test_connection(&fresh, &repo).await?;
            (fresh, info)
        }
        Err(err) => return Err(err),
    };

    if !info.can_push {
        return Err(GitRemoteError::AuthFailed {
            message: format!(
                "authenticated credentials lack push (Contents: Read and write) access to '{}'",
                info.full_name
            ),
        });
    }

    let branch_exists = client.get_ref(&token, &repo, branch).await?.is_some();
    let msg = if branch_exists {
        format!(
            "Connected to {} via GitHub API (branch '{branch}' ready).",
            info.full_name
        )
    } else {
        format!(
            "Connected to {} via GitHub API, but branch '{branch}' does not exist yet.",
            info.full_name
        )
    };

    Ok(RemoteConnectionTestResult {
        ok: true,
        remote: info.full_name.clone(),
        remote_url: info.html_url.clone(),
        protocol: GitRemoteProtocol::Https,
        auth_method: opts.git_config.auth.method.as_str().to_owned(),
        branch_exists_on_remote: branch_exists,
        github: Some(info),
        message: msg,
    })
}

/// Fetches recent commit history from GitHub REST API for `/cp/git` when `.git` is absent.
pub async fn list_commits_api(
    opts: &GitRemoteOptions,
    limit: usize,
) -> Result<Vec<CommitRecord>, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;
    let branch = opts.git_config.branch.trim();
    let client = opts.github_client()?;
    let (token, was_cached) = resolve_https_api_token(opts).await?;
    match client.list_commits(&token, &repo, branch, limit).await {
        Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            client.list_commits(&fresh, &repo, branch, limit).await
        }
        other => other,
    }
}

/// Builds a [`GitSummary`] for API-only workspaces (`is_repo: false`) without touching `.git`.
pub async fn summary_api(opts: &GitRemoteOptions, pending_count: usize) -> GitSummary {
    let branch = if opts.git_config.branch.trim().is_empty() {
        "main".to_owned()
    } else {
        opts.git_config.branch.trim().to_owned()
    };
    let latest = list_commits_api(opts, 1)
        .await
        .ok()
        .and_then(|mut list| list.drain(..).next());
    GitSummary {
        is_repo: false,
        branch,
        detached: false,
        unborn: false,
        ahead: pending_count,
        behind: 0,
        has_upstream: true,
        changed_count: pending_count,
        last_commit_at: latest.as_ref().map(|c| c.committed_at),
        last_commit_author: latest.map(|c| c.author_name),
        synced_label: if pending_count > 0 {
            format!("{pending_count} pending (GitHub API)")
        } else {
            "GitHub API".to_owned()
        },
    }
}

/// Maximum allowlisted paths fetched/removed in a single inbound webhook push event.
pub const MAX_WEBHOOK_SYNC_PATHS: usize = 200;

/// Maximum allowlisted files fetched during a single boot refresh sync (`STOKE_GIT_SYNC_ON_BOOT`).
pub const MAX_BOOT_SYNC_FILES: usize = 1000;

/// Summary of allowlisted flat-file updates pulled from GitHub into the local workspace (`T12.13`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteFileSyncReport {
    pub ref_name: String,
    pub updated_files: Vec<String>,
    pub deleted_files: Vec<String>,
    pub skipped_files: Vec<String>,
}

/// Resolves the live commit SHA at `refs/heads/{branch}` on GitHub (with transparent cached-IAT
/// retry on `401`) so inbound webhooks can reject stale / out-of-order deliveries cleanly.
pub async fn resolve_remote_branch_tip(
    opts: &GitRemoteOptions,
) -> Result<Option<String>, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;
    let branch = opts.git_config.branch.trim();
    if !is_valid_git_branch_name(branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: branch.to_owned(),
            reason: "invalid target branch name".to_owned(),
        });
    }
    let client = opts.github_client()?;
    let (token, was_cached) = resolve_https_api_token(opts).await?;
    match client.get_ref(&token, &repo, branch).await {
        Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            client.get_ref(&fresh, &repo, branch).await
        }
        other => other,
    }
}

/// Compares two commit SHAs on GitHub (`GET /repos/{owner}/{repo}/compare/{base}...{head}`)
/// with transparent cached-IAT retry.
pub async fn compare_commits_api(
    opts: &GitRemoteOptions,
    base: &str,
    head: &str,
) -> Result<crate::github::GitHubCompareResult, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;
    let client = opts.github_client()?;
    let (token, was_cached) = resolve_https_api_token(opts).await?;
    match client.compare_commits(&token, &repo, base, head).await {
        Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            client.compare_commits(&fresh, &repo, base, head).await
        }
        other => other,
    }
}

async fn resolve_verified_regular_blobs_for_ref(
    opts: &GitRemoteOptions,
    client: &crate::github::GitHubClient,
    token: &mut String,
    was_cached: &mut bool,
    repo: &GitHubRepoSlug,
    git_ref: &str,
) -> Result<(BTreeSet<String>, bool), GitRemoteError> {
    let commit = match client.get_commit(token, repo, git_ref).await {
        Err(ref err) if *was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            *token = fresh;
            *was_cached = false;
            client.get_commit(token, repo, git_ref).await?
        }
        other => other?,
    };
    let tree = match client.get_tree_recursive(token, repo, &commit.tree_sha).await {
        Err(ref err) if *was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            *token = fresh;
            *was_cached = false;
            client
                .get_tree_recursive(token, repo, &commit.tree_sha)
                .await?
        }
        other => other?,
    };
    let blobs = tree
        .tree
        .into_iter()
        .filter(|e| e.entry_type == "blob" && e.mode != "120000")
        .map(|e| e.path)
        .collect::<BTreeSet<_>>();
    Ok((blobs, tree.truncated))
}

/// Filters `removed` paths to ONLY those verified absent (as regular file blobs) at `git_ref` on
/// GitHub, preventing stale/replayed webhooks from deleting re-added files while capping API work
/// at [`MAX_WEBHOOK_SYNC_PATHS`].
pub async fn filter_absent_remote_paths(
    opts: &GitRemoteOptions,
    allowed_media_prefix: Option<&str>,
    removed: &[String],
    git_ref: &str,
) -> Result<Vec<String>, GitRemoteError> {
    if removed.is_empty() {
        return Ok(Vec::new());
    }
    let mut unique_removed: BTreeSet<String> = BTreeSet::new();
    for raw in removed {
        if let Ok(clean) = validate_allowlisted_path_lexical_with_media(raw, allowed_media_prefix) {
            unique_removed.insert(clean);
        }
    }
    if unique_removed.is_empty() {
        return Ok(Vec::new());
    }
    if unique_removed.len() > MAX_WEBHOOK_SYNC_PATHS {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: format!(
                "push event removes {} allowlisted files, exceeding webhook sync cap ({MAX_WEBHOOK_SYNC_PATHS})",
                unique_removed.len()
            ),
        });
    }

    let repo = require_api_repo_and_auth(opts)?;
    let client = opts.github_client()?;
    let (mut token, mut was_cached) = resolve_https_api_token(opts).await?;

    // Resolve the target commit's Git tree once (O(1) API calls) so regular blobs vs directories /
    // symlinks are distinguished without burning O(N) sequential HEAD requests.
    let (verified_blobs, truncated) = resolve_verified_regular_blobs_for_ref(
        opts,
        &client,
        &mut token,
        &mut was_cached,
        &repo,
        git_ref,
    )
    .await?;

    if !truncated {
        return Ok(unique_removed
            .into_iter()
            .filter(|path| !verified_blobs.contains(path))
            .collect());
    }

    let to_probe: Vec<String> = unique_removed
        .into_iter()
        .filter(|path| !verified_blobs.contains(path))
        .collect();
    let mut confirmed_absent = Vec::new();
    const MAX_PROBE_CONCURRENCY: usize = 6;
    for chunk in to_probe.chunks(MAX_PROBE_CONCURRENCY) {
        let mut join_set = tokio::task::JoinSet::new();
        for (idx, clean) in chunk.iter().enumerate() {
            let client_c = client.clone();
            let token_c = token.clone();
            let repo_c = repo.clone();
            let path_c = clean.clone();
            let ref_c = git_ref.to_owned();
            join_set.spawn(async move {
                let res = client_c
                    .is_regular_file_at_ref(&token_c, &repo_c, &path_c, &ref_c)
                    .await;
                (idx, path_c, res)
            });
        }
        let mut indexed = Vec::with_capacity(chunk.len());
        while let Some(joined) = join_set.join_next().await {
            let item = joined.map_err(|err| GitRemoteError::Network {
                message: format!("GitHub path existence probe task failed: {err}"),
            })?;
            indexed.push(item);
        }
        indexed.sort_by_key(|(idx, _, _)| *idx);

        let mut chunk_refreshed = false;
        for (_, clean, res) in indexed {
            let exists = match res {
                Err(ref err)
                    if (was_cached || chunk_refreshed)
                        && err.is_retryable_cached_token_auth_error() =>
                {
                    if was_cached {
                        invalidate_cached_iat(opts).await;
                        let (fresh, _) = resolve_https_api_token(opts).await?;
                        token = fresh;
                        was_cached = false;
                        chunk_refreshed = true;
                    }
                    client
                        .is_regular_file_at_ref(&token, &repo, &clean, git_ref)
                        .await?
                }
                other => other?,
            };
            if !exists {
                confirmed_absent.push(clean);
            }
        }
    }
    Ok(confirmed_absent)
}

/// Verified remote file mutations downloaded into memory from GitHub, ready to be applied
/// atomically to disk under `ContentStore::lock_writes()` with pre-write/pre-delete self-echo
/// suppression (`T12.13`).
#[derive(Debug, Clone, Default)]
pub struct PreparedRemoteSyncBatch {
    pub ref_name: String,
    /// `(normalized_rel_path, bytes)` verified as regular blobs against the pinned Git tree.
    pub upserts: Vec<(String, Vec<u8>)>,
    /// Normalized relative paths to remove from local disk BEFORE writing `upserts`.
    pub deletes: Vec<String>,
    pub skipped_files: Vec<String>,
}

impl PreparedRemoteSyncBatch {
    /// Returns `true` when there are no files to write or delete.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.upserts.is_empty() && self.deletes.is_empty()
    }

    /// Removes any path in `excluded` from both `upserts` and `deletes` (recording them in
    /// `skipped_files`) so unpushed local edits are never overwritten or wiped on disk.
    pub fn exclude_paths(&mut self, excluded: &BTreeSet<String>) {
        if excluded.is_empty() {
            return;
        }
        let mut skipped = Vec::new();
        self.upserts.retain(|(path, _)| {
            if excluded.contains(path) {
                skipped.push(path.clone());
                false
            } else {
                true
            }
        });
        self.deletes.retain(|path| {
            if excluded.contains(path) {
                skipped.push(path.clone());
                false
            } else {
                true
            }
        });
        self.skipped_files.extend(skipped);
    }
}

/// Fetches ONLY allowlisted changed/deleted flat files from GitHub into memory (without mutating
/// local disk yet), verifying every upsert against the pinned remote commit's Git tree so
/// symlinks (`120000`), directories (`040000`), submodules (`160000`), and `exclude_paths` are
/// cleanly skipped.
pub async fn prepare_changed_allowlisted_files_from_github(
    opts: &GitRemoteOptions,
    allowed_media_prefix: Option<&str>,
    added_or_modified: &[String],
    removed: &[String],
    git_ref: Option<&str>,
    exclude_paths: &BTreeSet<String>,
) -> Result<PreparedRemoteSyncBatch, GitRemoteError> {
    prepare_changed_allowlisted_files_with_tree(
        opts,
        allowed_media_prefix,
        added_or_modified,
        removed,
        git_ref,
        None,
        exclude_paths,
        None,
    )
    .await
}

/// Pulls ONLY allowlisted changed/deleted flat files from GitHub into `root` using [`SafePath`]
/// and atomic writes (`T12.13` inbound push webhook).
///
/// Downloads all remote blobs into memory before touching disk, executes deletes (plus empty
/// parent directory pruning) BEFORE upserts so file↔directory replacements and case-only renames
/// on case-insensitive filesystems succeed cleanly, and skips non-allowlisted / symlink paths.
pub async fn fetch_changed_allowlisted_files_from_github(
    opts: &GitRemoteOptions,
    root: &Path,
    allowed_media_prefix: Option<&str>,
    added_or_modified: &[String],
    removed: &[String],
    git_ref: Option<&str>,
) -> Result<RemoteFileSyncReport, GitRemoteError> {
    let empty_excluded = BTreeSet::new();
    let batch = prepare_changed_allowlisted_files_from_github(
        opts,
        allowed_media_prefix,
        added_or_modified,
        removed,
        git_ref,
        &empty_excluded,
    )
    .await?;
    apply_prepared_remote_sync_batch(root, allowed_media_prefix, batch, |_, _| {}, |_| {}).await
}

#[allow(clippy::too_many_arguments)]
async fn prepare_changed_allowlisted_files_with_tree(
    opts: &GitRemoteOptions,
    allowed_media_prefix: Option<&str>,
    added_or_modified: &[String],
    removed: &[String],
    git_ref: Option<&str>,
    preverified_tree: Option<(&BTreeSet<String>, bool)>,
    exclude_paths: &BTreeSet<String>,
    existing_client: Option<&crate::github::GitHubClient>,
) -> Result<PreparedRemoteSyncBatch, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;
    let target_ref = git_ref
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| opts.git_config.branch.trim());
    if target_ref.is_empty() {
        return Err(GitRemoteError::InvalidBranch {
            branch: target_ref.to_owned(),
            reason: "target branch or commit ref cannot be empty".to_owned(),
        });
    }

    let mut batch = PreparedRemoteSyncBatch {
        ref_name: target_ref.to_owned(),
        ..PreparedRemoteSyncBatch::default()
    };

    // Coalesce path operations (upsert vs delete) while validating strictly against the allowlist.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Op {
        Upsert,
        Delete,
    }
    let mut ops: BTreeMap<String, Op> = BTreeMap::new();
    for raw in added_or_modified {
        match validate_allowlisted_path_lexical_with_media(raw, allowed_media_prefix) {
            Ok(clean) => {
                if exclude_paths.contains(&clean) {
                    batch.skipped_files.push(clean);
                } else {
                    ops.insert(clean, Op::Upsert);
                }
            }
            Err(_) => {
                batch.skipped_files.push(raw.clone());
            }
        }
    }
    for raw in removed {
        match validate_allowlisted_path_lexical_with_media(raw, allowed_media_prefix) {
            Ok(clean) => {
                if exclude_paths.contains(&clean) {
                    batch.skipped_files.push(clean);
                } else {
                    ops.insert(clean, Op::Delete);
                }
            }
            Err(_) => {
                batch.skipped_files.push(raw.clone());
            }
        }
    }

    if ops.is_empty() {
        return Ok(batch);
    }

    if ops.len() > MAX_WEBHOOK_SYNC_PATHS {
        return Err(GitRemoteError::GitHubApi {
            status: None,
            message: format!(
                "push event touches {} allowlisted files, exceeding webhook sync cap ({MAX_WEBHOOK_SYNC_PATHS})",
                ops.len()
            ),
        });
    }

    let client = match existing_client {
        Some(c) => c.clone(),
        None => opts.github_client()?,
    };
    let (mut token, mut was_cached) = resolve_https_api_token(opts).await?;

    // Separate upserts (verified against the remote Git tree so in-repo symlinks `120000`,
    // directories `040000`, and submodules `160000` can never be downloaded or written to disk).
    let mut candidate_upserts: Vec<String> = Vec::new();
    let mut delete_paths: Vec<String> = Vec::new();
    for (rel_path, op) in ops {
        match op {
            Op::Upsert => candidate_upserts.push(rel_path),
            Op::Delete => delete_paths.push(rel_path),
        }
    }

    let mut effective_ref = target_ref.to_owned();
    let mut upsert_paths: Vec<String> = Vec::with_capacity(candidate_upserts.len());
    if !candidate_upserts.is_empty() {
        let owned_tree: Option<(BTreeSet<String>, bool)> = if preverified_tree.is_some() {
            None
        } else {
            let resolved_commit_ref =
                if (target_ref.len() == 40 || target_ref.len() == 64)
                    && target_ref.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    target_ref.to_owned()
                } else {
                    let ref_opt = match client.get_ref(&token, &repo, target_ref).await {
                        Err(ref err)
                            if was_cached && err.is_retryable_cached_token_auth_error() =>
                        {
                            invalidate_cached_iat(opts).await;
                            let (fresh, _) = resolve_https_api_token(opts).await?;
                            token = fresh;
                            was_cached = false;
                            client.get_ref(&token, &repo, target_ref).await?
                        }
                        other => other?,
                    };
                    ref_opt.unwrap_or_else(|| target_ref.to_owned())
                };
            effective_ref = resolved_commit_ref.clone();
            batch.ref_name = effective_ref.clone();
            Some(
                resolve_verified_regular_blobs_for_ref(
                    opts,
                    &client,
                    &mut token,
                    &mut was_cached,
                    &repo,
                    &resolved_commit_ref,
                )
                .await?,
            )
        };
        let (verified_blobs, tree_truncated) = match (&preverified_tree, &owned_tree) {
            (Some((set, trunc)), _) => (*set, *trunc),
            (None, Some((set, trunc))) => (set, *trunc),
            (None, None) => unreachable!(),
        };

        for rel_path in candidate_upserts {
            if verified_blobs.contains(&rel_path) {
                upsert_paths.push(rel_path);
            } else if tree_truncated {
                let is_file = match client
                    .is_regular_file_at_ref(&token, &repo, &rel_path, &effective_ref)
                    .await
                {
                    Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
                        invalidate_cached_iat(opts).await;
                        let (fresh, _) = resolve_https_api_token(opts).await?;
                        token = fresh;
                        was_cached = false;
                        client
                            .is_regular_file_at_ref(&token, &repo, &rel_path, &effective_ref)
                            .await?
                    }
                    other => other?,
                };
                if is_file {
                    upsert_paths.push(rel_path);
                } else {
                    batch.skipped_files.push(rel_path);
                }
            } else {
                // Path is absent, a Git symlink (`120000`), a directory (`040000`), or a submodule.
                batch.skipped_files.push(rel_path);
            }
        }
    }

    // Fetch all upserted file contents in bounded concurrent chunks (max 6 in flight) BEFORE
    // mutating any local files so transient network errors leave disk untouched.
    const MAX_FETCH_CONCURRENCY: usize = 6;
    for chunk in upsert_paths.chunks(MAX_FETCH_CONCURRENCY) {
        let mut join_set = tokio::task::JoinSet::new();
        for (idx, rel_path) in chunk.iter().enumerate() {
            let client_c = client.clone();
            let token_c = token.clone();
            let repo_c = repo.clone();
            let rel_c = rel_path.clone();
            let ref_c = effective_ref.clone();
            join_set.spawn(async move {
                let res = client_c
                    .get_file_contents_at_ref(&token_c, &repo_c, &rel_c, &ref_c, MAX_API_BLOB_BYTES)
                    .await;
                (idx, rel_c, res)
            });
        }

        let mut indexed = Vec::with_capacity(chunk.len());
        while let Some(joined) = join_set.join_next().await {
            let item = joined.map_err(|err| GitRemoteError::Network {
                message: format!("GitHub content fetch task failed: {err}"),
            })?;
            indexed.push(item);
        }
        indexed.sort_by_key(|(idx, _, _)| *idx);

        let mut chunk_refreshed = false;
        for (_, rel_path, res) in indexed {
            let fetched = match res {
                Err(ref err)
                    if (was_cached || chunk_refreshed)
                        && err.is_retryable_cached_token_auth_error() =>
                {
                    if was_cached {
                        invalidate_cached_iat(opts).await;
                        let (fresh, _) = resolve_https_api_token(opts).await?;
                        token = fresh;
                        was_cached = false;
                        chunk_refreshed = true;
                    }
                    client
                        .get_file_contents_at_ref(
                            &token,
                            &repo,
                            &rel_path,
                            &effective_ref,
                            MAX_API_BLOB_BYTES,
                        )
                        .await?
                }
                other => other?,
            };
            match fetched {
                Some(bytes) => batch.upserts.push((rel_path, bytes)),
                None => batch.skipped_files.push(rel_path),
            }
        }
    }

    batch.deletes = delete_paths;
    Ok(batch)
}

/// Applies a [`PreparedRemoteSyncBatch`] to `root` inside one `spawn_blocking` unit:
/// 1. Deletes all `batch.deletes` FIRST (invoking `on_before_delete` prior to `remove_file` and
///    pruning empty parent directories strictly below the allowlisted prefix root).
/// 2. Atomically writes all `batch.upserts` SECOND (invoking `on_before_write` prior to
///    `atomic_write_bytes`).
///
/// Running deletes before upserts ensures file↔directory replacements and case-only renames on
/// case-insensitive filesystems (APFS/NTFS) succeed without collisions or data loss.
pub async fn apply_prepared_remote_sync_batch<FW, FD>(
    root: &Path,
    allowed_media_prefix: Option<&str>,
    batch: PreparedRemoteSyncBatch,
    on_before_write: FW,
    on_before_delete: FD,
) -> Result<RemoteFileSyncReport, GitRemoteError>
where
    FW: Fn(&str, &[u8]) + Send + Sync + 'static,
    FD: Fn(&str) + Send + Sync + 'static,
{
    let root_buf = root.to_path_buf();
    let media_prefix_owned = allowed_media_prefix.map(str::to_owned);
    tokio::task::spawn_blocking(move || -> Result<RemoteFileSyncReport, GitError> {
        let mut report = RemoteFileSyncReport {
            ref_name: batch.ref_name,
            skipped_files: batch.skipped_files,
            ..RemoteFileSyncReport::default()
        };

        // 1. Apply deletions first + prune newly emptied parent directories strictly below
        //    the allowlisted prefix root so directory->file replacements and APFS/NTFS
        //    case-only renames never collide or wipe newly written files.
        for rel_path in batch.deletes {
            let normalized = validate_allowlisted_path_with_media(
                &root_buf,
                &rel_path,
                media_prefix_owned.as_deref(),
            )?;
            let safe = stoke_core::fs::SafePath::resolve(&root_buf, &normalized).map_err(|err| {
                GitError::DisallowedPath {
                    path: rel_path.clone(),
                    reason: err.to_string(),
                }
            })?;
            let deleted = match std::fs::symlink_metadata(safe.as_path()) {
                Ok(meta) if meta.file_type().is_file() => {
                    on_before_delete(&normalized);
                    std::fs::remove_file(safe.as_path()).map_err(GitError::Io)?;
                    prune_empty_parent_dirs(
                        &root_buf,
                        safe.as_path(),
                        &normalized,
                        media_prefix_owned.as_deref(),
                    );
                    true
                }
                Ok(_) => false,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
                Err(err) => return Err(GitError::Io(err)),
            };
            if deleted {
                report.deleted_files.push(rel_path);
            }
        }

        // 2. Apply upserts second, invoking `on_before_write` before each atomic write so
        //    `ContentWatcher` echo suppression is armed prior to OS filesystem events.
        for (rel_path, bytes) in batch.upserts {
            let normalized = validate_allowlisted_path_with_media(
                &root_buf,
                &rel_path,
                media_prefix_owned.as_deref(),
            )?;
            let safe = stoke_core::fs::SafePath::resolve(&root_buf, &normalized).map_err(|err| {
                GitError::DisallowedPath {
                    path: rel_path.clone(),
                    reason: err.to_string(),
                }
            })?;
            on_before_write(&normalized, &bytes);
            stoke_core::fs::atomic_write_bytes(safe.as_path(), &bytes)
                .map(|_| ())
                .map_err(|err| GitError::Io(std::io::Error::other(err.to_string())))?;
            report.updated_files.push(rel_path);
        }

        Ok(report)
    })
    .await
    .map_err(|err| GitRemoteError::Network {
        message: format!("failed applying synced workspace files: {err}"),
    })?
    .map_err(GitRemoteError::Local)
}

fn allowlisted_prefix_root_for(
    normalized_rel: &str,
    allowed_media_prefix: Option<&str>,
) -> Option<String> {
    if let Some(mp) = allowed_media_prefix {
        let trimmed = mp.trim().trim_matches('/');
        if !trimmed.is_empty()
            && (normalized_rel == trimmed
                || normalized_rel
                    .strip_prefix(trimmed)
                    .is_some_and(|rest| rest.starts_with('/')))
        {
            return Some(trimmed.to_owned());
        }
    }
    for prefix in crate::repo::ALLOWED_PREFIXES {
        if normalized_rel.starts_with(prefix) {
            return Some(prefix.trim_end_matches('/').to_owned());
        }
    }
    None
}

fn prune_empty_parent_dirs(
    root: &Path,
    file_abs: &Path,
    normalized_rel: &str,
    allowed_media_prefix: Option<&str>,
) {
    let Some(protected_rel) = allowlisted_prefix_root_for(normalized_rel, allowed_media_prefix)
    else {
        return;
    };
    let Ok(protected_safe) = stoke_core::fs::SafePath::resolve(root, &protected_rel) else {
        return;
    };
    let stop_dir = protected_safe.as_path();
    let mut cursor = file_abs.parent();
    while let Some(dir) = cursor {
        if dir == stop_dir || !dir.starts_with(stop_dir) {
            break;
        }
        // `remove_dir` (`rmdir`) never follows symlinks and fails safely on non-empty dirs.
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        cursor = dir.parent();
    }
}

/// Computes the allowlisted file diff between `opts.git_config.branch` on GitHub and local disk
/// (`root`) and downloads all changed blobs into a [`PreparedRemoteSyncBatch`] without mutating
/// local disk yet. Any path in `exclude_paths` (such as unpushed local CP edits in
/// `git_pending_mutations`) is excluded from both upserts and deletes.
pub async fn prepare_allowlisted_tree_sync_from_github(
    opts: &GitRemoteOptions,
    root: &Path,
    allowed_media_prefix: Option<&str>,
    exclude_paths: &BTreeSet<String>,
) -> Result<PreparedRemoteSyncBatch, GitRemoteError> {
    let repo = require_api_repo_and_auth(opts)?;
    let branch = opts.git_config.branch.trim();
    if !is_valid_git_branch_name(branch) {
        return Err(GitRemoteError::InvalidBranch {
            branch: branch.to_owned(),
            reason: "invalid target branch name".to_owned(),
        });
    }

    let client = opts.github_client()?;
    let (mut token, was_cached) = resolve_https_api_token(opts).await?;
    let tip_opt = match client.get_ref(&token, &repo, branch).await {
        Err(ref err) if was_cached && err.is_retryable_cached_token_auth_error() => {
            invalidate_cached_iat(opts).await;
            let (fresh, _) = resolve_https_api_token(opts).await?;
            token = fresh;
            client.get_ref(&token, &repo, branch).await?
        }
        other => other?,
    };
    let Some(tip_sha) = tip_opt else {
        return Ok(PreparedRemoteSyncBatch {
            ref_name: branch.to_owned(),
            ..PreparedRemoteSyncBatch::default()
        });
    };

    let commit = client.get_commit(&token, &repo, &tip_sha).await?;
    let tree = client.get_tree_recursive(&token, &repo, &commit.tree_sha).await?;
    if tree.truncated {
        tracing::warn!(
            target: "stoke::git::boot_sync",
            tree_sha = %tree.sha,
            entries = tree.tree.len(),
            "GitHub recursive tree response was truncated during boot content sync; only returned allowlisted subset will be compared and deletions will be skipped"
        );
    }

    let media_prefix_owned = allowed_media_prefix.map(str::to_owned);
    let mut remote_allowlisted_paths: BTreeSet<String> = BTreeSet::new();
    let mut changed_paths = Vec::new();
    let mut skipped_excluded = Vec::new();
    for entry in tree.tree {
        // Skip non-blobs AND Git symlinks (`mode == "120000"`).
        if entry.entry_type != "blob" || entry.mode == "120000" {
            continue;
        }
        let Ok(clean) = validate_allowlisted_path_lexical_with_media(&entry.path, allowed_media_prefix)
        else {
            continue;
        };
        remote_allowlisted_paths.insert(clean.clone());
        if exclude_paths.contains(&clean) {
            skipped_excluded.push(clean);
            continue;
        }
        let local_matches = {
            let root_buf = root.to_path_buf();
            let path_clone = clean.clone();
            let remote_sha = entry.sha.clone();
            let mp_clone = media_prefix_owned.clone();
            tokio::task::spawn_blocking(move || {
                let Ok(normalized) =
                    validate_allowlisted_path_with_media(&root_buf, &path_clone, mp_clone.as_deref())
                else {
                    return false;
                };
                if !exact_disk_path_matches(&root_buf, &normalized) {
                    return false;
                }
                let Ok(safe) = stoke_core::fs::SafePath::resolve(&root_buf, &normalized) else {
                    return false;
                };
                let Ok(bytes) = std::fs::read(safe.as_path()) else {
                    return false;
                };
                compute_git_blob_sha1_hex(&bytes).eq_ignore_ascii_case(&remote_sha)
            })
            .await
            .unwrap_or(false)
        };
        if !local_matches && changed_paths.len() < MAX_BOOT_SYNC_FILES {
            changed_paths.push(clean);
        }
    }

    // When the remote recursive tree is complete (`!tree.truncated`) and contains at least one
    // allowlisted file (guarding against wiping baked content if pointed at an uninitialized
    // branch), also find local allowlisted files that were deleted remotely so newly booted
    // replicas do not serve stale baked content.
    let mut deleted_paths: Vec<String> = if !tree.truncated && !remote_allowlisted_paths.is_empty() {
        let root_buf = root.to_path_buf();
        let mp_clone = media_prefix_owned.clone();
        let remote_set = remote_allowlisted_paths.clone();
        tokio::task::spawn_blocking(move || {
            collect_local_deleted_allowlisted_paths(
                &root_buf,
                mp_clone.as_deref(),
                &remote_set,
                MAX_BOOT_SYNC_FILES,
            )
        })
        .await
        .unwrap_or_default()
    } else {
        Vec::new()
    };

    deleted_paths.retain(|path| {
        if exclude_paths.contains(path) {
            skipped_excluded.push(path.clone());
            false
        } else {
            true
        }
    });

    if changed_paths.is_empty() && deleted_paths.is_empty() {
        return Ok(PreparedRemoteSyncBatch {
            ref_name: tip_sha,
            skipped_files: skipped_excluded,
            ..PreparedRemoteSyncBatch::default()
        });
    }

    let mut combined = PreparedRemoteSyncBatch {
        ref_name: tip_sha.clone(),
        deletes: deleted_paths,
        skipped_files: skipped_excluded,
        ..PreparedRemoteSyncBatch::default()
    };
    for chunk in changed_paths.chunks(MAX_WEBHOOK_SYNC_PATHS) {
        let partial = prepare_changed_allowlisted_files_with_tree(
            opts,
            allowed_media_prefix,
            chunk,
            &[],
            Some(&tip_sha),
            Some((&remote_allowlisted_paths, tree.truncated)),
            exclude_paths,
            Some(&client),
        )
        .await?;
        combined.upserts.extend(partial.upserts);
        combined.skipped_files.extend(partial.skipped_files);
    }
    Ok(combined)
}

/// Refreshes any changed allowlisted flat files on `opts.git_config.branch` from GitHub into
/// `root` by comparing remote Git blob SHA-1 OIDs against local files (`STOKE_GIT_SYNC_ON_BOOT`),
/// and removes local allowlisted files that no longer exist in the remote tree (when not truncated).
pub async fn sync_allowlisted_tree_from_github(
    opts: &GitRemoteOptions,
    root: &Path,
    allowed_media_prefix: Option<&str>,
) -> Result<RemoteFileSyncReport, GitRemoteError> {
    let empty_excluded = BTreeSet::new();
    let batch =
        prepare_allowlisted_tree_sync_from_github(opts, root, allowed_media_prefix, &empty_excluded)
            .await?;
    apply_prepared_remote_sync_batch(root, allowed_media_prefix, batch, |_, _| {}, |_| {}).await
}

/// Verifies that every component of `normalized_rel` exists on disk under `root` with the EXACT
/// filename bytes (so case-only renames on APFS/NTFS or NFD/NFC mismatches are not misclassified
/// as unchanged).
fn exact_disk_path_matches(root: &Path, normalized_rel: &str) -> bool {
    let mut current = root.to_path_buf();
    for segment in normalized_rel.split('/') {
        if segment.is_empty() {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(&current) else {
            return false;
        };
        let mut found_exact = false;
        for entry in entries.flatten() {
            if entry.file_name().to_str() == Some(segment) {
                found_exact = true;
                break;
            }
        }
        if !found_exact {
            return false;
        }
        current.push(segment);
    }
    true
}

fn collect_local_deleted_allowlisted_paths(
    root: &Path,
    allowed_media_prefix: Option<&str>,
    remote_paths: &BTreeSet<String>,
    limit: usize,
) -> Vec<String> {
    let mut roots: Vec<String> = ALLOWED_PREFIXES.iter().map(|p| (*p).to_owned()).collect();
    if let Some(mp) = allowed_media_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        roots.push(mp.to_owned());
    }

    // Track underlying file identities (`(dev, ino)` on Unix) and case-folded names for all
    // remote paths so case-only renames on APFS/NTFS or NFC/NFD Unicode filenames on macOS never
    // delete the sole local copy of a synced file.
    #[cfg(unix)]
    let remote_inodes: std::collections::HashSet<(u64, u64)> = {
        use std::os::unix::fs::MetadataExt as _;
        remote_paths
            .iter()
            .filter_map(|p| {
                let meta = std::fs::symlink_metadata(root.join(p)).ok()?;
                meta.file_type().is_file().then_some((meta.dev(), meta.ino()))
            })
            .collect()
    };
    #[cfg(not(unix))]
    let remote_lower: std::collections::HashSet<String> = remote_paths
        .iter()
        .map(|p| p.to_ascii_lowercase())
        .collect();

    let mut deleted = Vec::new();
    let mut stack: Vec<(std::path::PathBuf, String)> = Vec::new();
    for prefix in roots {
        let clean_prefix = prefix.trim_end_matches('/');
        if clean_prefix.is_empty() {
            continue;
        }
        let full = root.join(clean_prefix);
        match std::fs::symlink_metadata(&full) {
            Ok(meta) if meta.file_type().is_dir() => {
                stack.push((full, clean_prefix.to_owned()));
            }
            _ => {}
        }
    }

    while let Some((dir_path, rel_dir)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let rel_path = format!("{rel_dir}/{name}");
            if ft.is_dir() {
                stack.push((entry.path(), rel_path));
            } else if ft.is_file()
                && let Ok(normalized) =
                    validate_allowlisted_path_with_media(root, &rel_path, allowed_media_prefix)
                && !remote_paths.contains(&normalized)
            {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt as _;
                    if let Ok(meta) = std::fs::symlink_metadata(entry.path())
                        && remote_inodes.contains(&(meta.dev(), meta.ino()))
                    {
                        continue;
                    }
                }
                #[cfg(not(unix))]
                {
                    if remote_lower.contains(&normalized.to_ascii_lowercase()) {
                        continue;
                    }
                }
                deleted.push(normalized);
            }
        }
    }
    deleted.sort();
    deleted.truncate(limit);
    deleted
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{GitAuthSecrets, InstallationTokenCache};
    use crate::github::GitHubClient;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[derive(Debug, Clone)]
    struct RecordedReq {
        method: String,
        path: String,
        body: String,
    }

    type MockHandler =
        Arc<dyn Fn(&RecordedReq) -> (&'static str, String) + Send + Sync + 'static>;

    async fn spawn_mock_github_api(
        handler: MockHandler,
    ) -> (String, Arc<Mutex<Vec<RecordedReq>>>, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let recorded = Arc::new(Mutex::new(Vec::<RecordedReq>::new()));
        let recorded_clone = Arc::clone(&recorded);

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                let recorded = Arc::clone(&recorded_clone);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut chunk = [0u8; 4096];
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
                    let req = RecordedReq { method, path, body };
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

    fn base_api_opts(base_url: &str, token: &str) -> GitRemoteOptions {
        let mut cfg = GitConfig {
            enabled: true,
            transport: GitTransport::GithubApi,
            repository: Some("acme/fieldnotes".to_owned()),
            branch: "main".to_owned(),
            ..GitConfig::default()
        };
        cfg.auth.method = GitAuthMethod::Pat;
        let token_owned = token.to_owned();
        let secrets = GitAuthSecrets::from_env_lookup(|k| {
            (k == crate::auth::ENV_GIT_TOKEN).then(|| token_owned.clone())
        });
        let mut opts = GitRemoteOptions::new(cfg, secrets, InstallationTokenCache::new());
        opts.github_client_override = Some(GitHubClient::for_loopback_test(base_url).unwrap());
        opts
    }

    #[tokio::test]
    async fn atomic_upsert_delete_skips_absent_and_unchanged_and_enforces_force_false() {
        let unchanged_bytes = b"---\ntitle: Unchanged\n---\nSame\n";
        let unchanged_oid = compute_git_blob_sha1_hex(unchanged_bytes);
        let unchanged_oid_for_srv = unchanged_oid.clone();

        let (base_url, recorded, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"ref":"refs/heads/main","object":{"sha":"tip_sha_1"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_sha_1") => (
                    "200 OK",
                    r#"{"sha":"tip_sha_1","tree":{"sha":"tree_sha_1"},"parents":[],"message":"init"}"#
                        .to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_sha_1?recursive=1") => (
                    "200 OK",
                    format!(
                        r#"{{"sha":"tree_sha_1","truncated":false,"tree":[
                          {{"path":"content/collections/pages/keep.md","mode":"100644","type":"blob","sha":"{unchanged_oid_for_srv}"}},
                          {{"path":"content/collections/pages/old.md","mode":"100644","type":"blob","sha":"old_blob_sha"}}
                        ]}}"#
                    ),
                ),
                ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                    ("201 Created", r#"{"sha":"new_blob_sha_1"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/trees") => {
                    ("201 Created", r#"{"sha":"tree_sha_2"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/commits") => {
                    ("201 Created", r#"{"sha":"commit_sha_2"}"#.to_owned())
                }
                ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => {
                    ("200 OK", r#"{"ref":"refs/heads/main","object":{"sha":"commit_sha_2"}}"#.to_owned())
                }
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let opts = base_api_opts(&base_url, "ghp_super_secret_token_12345");
        let req = ApiSyncRequest {
            mutations: vec![
                // Unchanged file -> skipped (no blob upload!)
                ApiFileMutation {
                    path: "content/collections/pages/keep.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: unchanged_bytes.to_vec(),
                    },
                },
                // New file -> uploaded + added to tree
                ApiFileMutation {
                    path: "content/collections/pages/new.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: b"---\ntitle: New\n---\nHello\n".to_vec(),
                    },
                },
                // Existing remote file -> deleted (`sha: null`)
                ApiFileMutation {
                    path: "content/collections/pages/old.md".to_owned(),
                    change: ApiFileChange::Delete,
                },
                // Absent remote file -> skipped cleanly (zero 422!)
                ApiFileMutation {
                    path: "content/collections/pages/never-existed.md".to_owned(),
                    change: ApiFileChange::Delete,
                },
            ],
            message: "content(pages): update 2 files\n\nCo-authored-by: Maya Lin <maya@fieldnotes.dev>"
                .to_owned(),
            author: GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev"),
            committer: Some(GitAuthor::new("stoke-cms[bot]", "42+stoke-cms[bot]@users.noreply.github.com")),
            allowed_media_prefix: None,
            push_mode_override: None,
        };

        let outcome = sync_via_github_api(&opts, &req).await.expect("atomic API commit succeeds");
        assert_eq!(
            outcome,
            PushOutcome::Pushed {
                remote: "acme/fieldnotes".to_owned(),
                branch: "main".to_owned(),
                head_hash: "commit_sha_2".to_owned(),
                commits_pushed: 1,
            }
        );

        let reqs = recorded.lock().unwrap().clone();
        // Exactly ONE blob upload (for new.md; keep.md skipped by OID match).
        let blob_posts: Vec<_> = reqs
            .iter()
            .filter(|r| r.method == "POST" && r.path.ends_with("/git/blobs"))
            .collect();
        assert_eq!(blob_posts.len(), 1);

        // Tree payload has new.md (upsert) and old.md (sha: null), NEVER never-existed.md or keep.md.
        let tree_post = reqs
            .iter()
            .find(|r| r.method == "POST" && r.path.ends_with("/git/trees"))
            .unwrap();
        let tree_json: serde_json::Value = serde_json::from_str(&tree_post.body).unwrap();
        let entries = tree_json["tree"].as_array().unwrap();
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().any(|e| e["path"] == "content/collections/pages/new.md" && e["sha"] == "new_blob_sha_1"));
        assert!(entries.iter().any(|e| e["path"] == "content/collections/pages/old.md" && e["sha"].is_null()));

        // Commit preserves author, committer, and Co-authored-by trailer.
        let commit_post = reqs
            .iter()
            .find(|r| r.method == "POST" && r.path.ends_with("/git/commits"))
            .unwrap();
        let commit_json: serde_json::Value = serde_json::from_str(&commit_post.body).unwrap();
        assert_eq!(commit_json["author"]["name"], "Theo Brennan");
        assert_eq!(commit_json["committer"]["name"], "stoke-cms[bot]");
        assert!(commit_json["message"].as_str().unwrap().contains("Co-authored-by: Maya Lin"));

        // Ref update MUST hardcode `"force": false`.
        let patch_ref = reqs
            .iter()
            .find(|r| r.method == "PATCH" && r.path.ends_with("/git/refs/heads/main"))
            .unwrap();
        let patch_json: serde_json::Value = serde_json::from_str(&patch_ref.body).unwrap();
        assert_eq!(patch_json["force"], serde_json::json!(false));
        assert_eq!(patch_json["sha"], "commit_sha_2");

        // All-unchanged request returns UpToDate with ZERO commits created.
        let noop_req = ApiSyncRequest {
            mutations: vec![
                ApiFileMutation {
                    path: "content/collections/pages/keep.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: unchanged_bytes.to_vec(),
                    },
                },
                ApiFileMutation {
                    path: "content/collections/pages/never-existed.md".to_owned(),
                    change: ApiFileChange::Delete,
                },
            ],
            message: "noop".to_owned(),
            author: GitAuthor::stoke_default(),
            committer: None,
            allowed_media_prefix: None,
            push_mode_override: None,
        };
        let noop_outcome = sync_via_github_api(&opts, &noop_req).await.unwrap();
        assert!(matches!(noop_outcome, PushOutcome::UpToDate { .. }));

        server.abort();
    }

    #[tokio::test]
    async fn pull_request_mode_creates_missing_pr_branch_and_opens_pr() {
        let (base_url, recorded, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/stoke/content") => {
                    ("404 Not Found", r#"{"message":"Not Found"}"#.to_owned())
                }
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"ref":"refs/heads/main","object":{"sha":"main_tip"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/main_tip") => (
                    "200 OK",
                    r#"{"sha":"main_tip","tree":{"sha":"main_tree"},"parents":[],"message":"init"}"#
                        .to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/main_tree?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"main_tree","truncated":false,"tree":[]}"#.to_owned(),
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
                ("POST", "/repos/acme/fieldnotes/git/refs") => {
                    ("201 Created", r#"{"ref":"refs/heads/stoke/content","object":{"sha":"pr_commit_1"}}"#.to_owned())
                }
                ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                    ("200 OK", "[]".to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/pulls") => (
                    "201 Created",
                    r#"{"number":42,"html_url":"https://github.com/acme/fieldnotes/pull/42"}"#
                        .to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let mut opts = base_api_opts(&base_url, "ghp_secret_pr_token");
        opts.git_config.push_mode = GitPushMode::PullRequest;
        opts.git_config.pr_branch = "stoke/content".to_owned();

        let outcome = sync_via_github_api(
            &opts,
            &ApiSyncRequest {
                mutations: vec![ApiFileMutation {
                    path: "content/collections/pages/hello.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: b"hello".to_vec(),
                    },
                }],
                message: "content(pages): create hello".to_owned(),
                author: GitAuthor::stoke_default(),
                committer: None,
                allowed_media_prefix: None,
                push_mode_override: None,
            },
        )
        .await
        .expect("PR branch creation + PR open should succeed");

        match outcome {
            PushOutcome::PullRequestOpened {
                branch,
                target_branch,
                pr_number,
                is_conflict_fallback,
                ..
            } => {
                assert_eq!(branch, "stoke/content");
                assert_eq!(target_branch, "main");
                assert_eq!(pr_number, 42);
                assert!(!is_conflict_fallback);
            }
            other => panic!("expected PullRequestOpened, got {other:?}"),
        }

        let reqs = recorded.lock().unwrap();
        assert!(reqs.iter().any(|r| r.method == "POST" && r.path == "/repos/acme/fieldnotes/git/refs"));
        server.abort();
    }

    #[tokio::test]
    async fn concurrent_push_disjoint_replays_cleanly_and_overlapping_triggers_conflict_or_pr() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Disjoint concurrent remote edit auto-replays onto tip_2 cleanly.
        let patch_calls = Arc::new(AtomicUsize::new(0));
        let patch_calls_srv = Arc::clone(&patch_calls);
        let (base_url, _, server) = spawn_mock_github_api(Arc::new(move |req| {
            let calls = patch_calls_srv.load(Ordering::SeqCst);
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => {
                    let sha = if calls == 0 { "tip_1" } else { "tip_2" };
                    ("200 OK", format!(r#"{{"object":{{"sha":"{sha}"}}}}"#))
                }
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_1") => (
                    "200 OK",
                    r#"{"sha":"tip_1","tree":{"sha":"tree_1"},"parents":[],"message":"t1"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_2") => (
                    "200 OK",
                    r#"{"sha":"tip_2","tree":{"sha":"tree_2"},"parents":[{"sha":"tip_1"}],"message":"t2"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_1?recursive=1")
                | ("GET", "/repos/acme/fieldnotes/git/trees/tree_2?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_1","truncated":false,"tree":[]}"#.to_owned(),
                ),
                ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                    ("201 Created", r#"{"sha":"blob_a"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/trees") => {
                    ("201 Created", r#"{"sha":"tree_new"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/commits") => {
                    ("201 Created", r#"{"sha":"commit_replayed"}"#.to_owned())
                }
                ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => {
                    let prev = patch_calls_srv.fetch_add(1, Ordering::SeqCst);
                    if prev == 0 {
                        (
                            "422 Unprocessable Entity",
                            r#"{"message":"Update is not a fast forward"}"#.to_owned(),
                        )
                    } else {
                        ("200 OK", r#"{"object":{"sha":"commit_replayed"}}"#.to_owned())
                    }
                }
                ("GET", "/repos/acme/fieldnotes/compare/tip_1...tip_2") => (
                    "200 OK",
                    r#"{"files":[{"filename":"content/collections/pages/other.md"}]}"#.to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let mut opts = base_api_opts(&base_url, "ghp_secret_replay");
        opts.git_config.conflict_strategy = GitConflictStrategy::RebaseOrFail;
        let outcome = sync_via_github_api(
            &opts,
            &ApiSyncRequest {
                mutations: vec![ApiFileMutation {
                    path: "content/collections/pages/mine.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: b"mine".to_vec(),
                    },
                }],
                message: "update mine".to_owned(),
                author: GitAuthor::stoke_default(),
                committer: None,
                allowed_media_prefix: None,
                push_mode_override: None,
            },
        )
        .await
        .expect("disjoint concurrent remote edit must auto-replay cleanly");
        assert!(matches!(outcome, PushOutcome::Pushed { .. }));
        assert_eq!(patch_calls.load(Ordering::SeqCst), 2);
        server.abort();

        // 2. Overlapping concurrent edit triggers RebaseConflict (rebase_or_fail) or conflict PR (rebase_then_pr).
        let (conflict_url, _, conflict_srv) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"object":{"sha":"tip_conflict"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_conflict") => (
                    "200 OK",
                    r#"{"sha":"tip_conflict","tree":{"sha":"tree_c"},"parents":[],"message":"c"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_c?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_c","truncated":false,"tree":[]}"#.to_owned(),
                ),
                ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                    ("201 Created", r#"{"sha":"blob_c"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/trees") => {
                    ("201 Created", r#"{"sha":"tree_c_new"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/commits") => {
                    ("201 Created", r#"{"sha":"commit_c_new"}"#.to_owned())
                }
                ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                    "422 Unprocessable Entity",
                    r#"{"message":"Update is not a fast forward"}"#.to_owned(),
                ),
                ("GET", p) if p.starts_with("/repos/acme/fieldnotes/compare/") => (
                    "200 OK",
                    r#"{"files":[{"filename":"content/collections/pages/mine.md"}]}"#.to_owned(),
                ),
                ("POST", "/repos/acme/fieldnotes/git/refs") => {
                    ("201 Created", r#"{"object":{"sha":"commit_c_new"}}"#.to_owned())
                }
                ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                    ("200 OK", "[]".to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/pulls") => (
                    "201 Created",
                    r#"{"number":99,"html_url":"https://github.com/acme/fieldnotes/pull/99"}"#
                        .to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let req = ApiSyncRequest {
            mutations: vec![ApiFileMutation {
                path: "content/collections/pages/mine.md".to_owned(),
                change: ApiFileChange::Upsert {
                    bytes: b"mine".to_vec(),
                },
            }],
            message: "update mine".to_owned(),
            author: GitAuthor::stoke_default(),
            committer: None,
            allowed_media_prefix: None,
            push_mode_override: None,
        };

        let mut fail_opts = base_api_opts(&conflict_url, "ghp_secret_conflict");
        fail_opts.git_config.conflict_strategy = GitConflictStrategy::RebaseOrFail;
        let err = sync_via_github_api(&fail_opts, &req)
            .await
            .expect_err("overlapping concurrent edit must fail under rebase_or_fail");
        match err {
            GitRemoteError::RebaseConflict {
                conflicted_files, ..
            } => assert_eq!(conflicted_files, vec!["content/collections/pages/mine.md"]),
            other => panic!("expected RebaseConflict, got {other:?}"),
        }

        let mut pr_opts = base_api_opts(&conflict_url, "ghp_secret_conflict");
        pr_opts.git_config.conflict_strategy = GitConflictStrategy::RebaseThenPr;
        let pr_outcome = sync_via_github_api(&pr_opts, &req)
            .await
            .expect("overlapping concurrent edit must open conflict PR under rebase_then_pr");
        match pr_outcome {
            PushOutcome::PullRequestOpened {
                branch,
                pr_number,
                is_conflict_fallback,
                conflicted_files,
                ..
            } => {
                assert!(branch.starts_with("stoke/conflict-"));
                assert_eq!(pr_number, 99);
                assert!(is_conflict_fallback);
                assert_eq!(conflicted_files, vec!["content/collections/pages/mine.md"]);
            }
            other => panic!("expected conflict PullRequestOpened, got {other:?}"),
        }
        conflict_srv.abort();
    }

    #[tokio::test]
    async fn rejects_disallowed_paths_before_http_and_redacts_secrets_from_errors() {
        let secret = "ghp_NEVER_LEAK_THIS_TOKEN_99999";
        let (base_url, recorded, server) = spawn_mock_github_api(Arc::new(move |_| {
            (
                "401 Unauthorized",
                format!(r#"{{"message":"Bad credentials for {secret}"}}"#),
            )
        }))
        .await;

        let opts = base_api_opts(&base_url, secret);

        // 1. Disallowed paths (.env, storage/stoke.sqlite, traversal) fail closed BEFORE any HTTP call.
        for forbidden in [".env", "storage/stoke.sqlite", "../outside.md", "storage/app/private/form-uploads/x.pdf"] {
            let err = sync_via_github_api(
                &opts,
                &ApiSyncRequest {
                    mutations: vec![ApiFileMutation {
                        path: forbidden.to_owned(),
                        change: ApiFileChange::Upsert {
                            bytes: b"nope".to_vec(),
                        },
                    }],
                    message: "bad".to_owned(),
                    author: GitAuthor::stoke_default(),
                    committer: None,
                    allowed_media_prefix: None,
                    push_mode_override: None,
                },
            )
            .await
            .expect_err("forbidden path must be rejected fail-closed");
            assert!(
                matches!(err, GitRemoteError::Local(GitError::DisallowedPath { .. })),
                "expected DisallowedPath for {forbidden}, got {err:?}"
            );
        }
        assert_eq!(
            recorded.lock().unwrap().len(),
            0,
            "zero HTTP requests may be sent when path allowlist fails"
        );

        // 2. HTTP error paths redact the bearer token completely.
        let auth_err = test_remote_connection_api(&opts)
            .await
            .expect_err("401 must return AuthFailed");
        assert!(!auth_err.to_string().contains(secret));
        server.abort();
    }

    #[tokio::test]
    async fn sync_allowlisted_tree_from_github_deletes_removed_allowlisted_files_only() {
        let dir = tempfile::TempDir::new().expect("temp ws");
        std::fs::create_dir_all(dir.path().join("content/collections/articles")).unwrap();
        std::fs::write(
            dir.path().join("content/collections/articles/stale.md"),
            "---\ntitle: Stale\n---\nGone remotely.\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".env"), "APP_KEY=keep-me\n").unwrap();

        let (base_url, _, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"ref":"refs/heads/main","object":{"sha":"tip_boot_1"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_boot_1") => (
                    "200 OK",
                    r#"{"sha":"tip_boot_1","tree":{"sha":"tree_boot_1"},"parents":[],"message":"sync"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_boot_1?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_boot_1","truncated":false,"tree":[{"path":"content/collections/articles/fresh.md","mode":"100644","type":"blob","sha":"blob_fresh","size":30}]}"#.to_owned(),
                ),
                (
                    "GET",
                    "/repos/acme/fieldnotes/contents/content/collections/articles/fresh.md?ref=tip_boot_1",
                ) => ("200 OK", "---\ntitle: Fresh\n---\nHello.\n".to_owned()),
                other => (
                    "404 Not Found",
                    format!(r#"{{"message":"unexpected {other:?}"}}"#),
                ),
            }
        }))
        .await;

        let opts = base_api_opts(&base_url, "ghp_boot_sync_secret");
        let report = sync_allowlisted_tree_from_github(&opts, dir.path(), None)
            .await
            .expect("boot tree sync");
        assert_eq!(
            report.updated_files,
            vec!["content/collections/articles/fresh.md"]
        );
        assert_eq!(
            report.deleted_files,
            vec!["content/collections/articles/stale.md"]
        );
        assert!(dir.path().join("content/collections/articles/fresh.md").is_file());
        assert!(!dir.path().join("content/collections/articles/stale.md").exists());
        assert!(
            dir.path().join(".env").is_file(),
            "non-allowlisted .env must never be deleted by boot sync"
        );
        server.abort();
    }

    #[tokio::test]
    async fn nff_retry_reuses_verified_tip_preventing_toctou_overwrite_and_fails_closed_on_truncated_revert() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. TOCTOU regression: T0 -> T1 is disjoint, then T2 modifies our same file right before
        //    Attempt 1. Because Attempt 1 reuses T1 as parent instead of re-reading T2 blindly,
        //    PATCH fails again against T2, triggering a real conflict check that detects T2!
        let ref_reads = Arc::new(AtomicUsize::new(0));
        let ref_reads_srv = Arc::clone(&ref_reads);
        let (base_url, _, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => {
                    let n = ref_reads_srv.fetch_add(1, Ordering::SeqCst);
                    let sha = match n {
                        0 => "tip_0",
                        1 => "tip_1",
                        _ => "tip_2",
                    };
                    ("200 OK", format!(r#"{{"object":{{"sha":"{sha}"}}}}"#))
                }
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_0") => (
                    "200 OK",
                    r#"{"sha":"tip_0","tree":{"sha":"tree_0"},"parents":[],"message":"t0"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_1") => (
                    "200 OK",
                    r#"{"sha":"tip_1","tree":{"sha":"tree_1"},"parents":[{"sha":"tip_0"}],"message":"t1"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_2") => (
                    "200 OK",
                    r#"{"sha":"tip_2","tree":{"sha":"tree_2"},"parents":[{"sha":"tip_1"}],"message":"t2"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_0?recursive=1")
                | ("GET", "/repos/acme/fieldnotes/git/trees/tree_1?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_0","truncated":false,"tree":[{"path":"content/collections/pages/mine.md","mode":"100644","type":"blob","sha":"blob_orig"}]}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_2?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_2","truncated":false,"tree":[{"path":"content/collections/pages/mine.md","mode":"100644","type":"blob","sha":"blob_from_t2"}]}"#.to_owned(),
                ),
                ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                    ("201 Created", r#"{"sha":"blob_local"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/trees") => {
                    ("201 Created", r#"{"sha":"tree_new"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/commits") => {
                    ("201 Created", r#"{"sha":"commit_new"}"#.to_owned())
                }
                ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                    "422 Unprocessable Entity",
                    r#"{"message":"Update is not a fast forward"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/compare/tip_0...tip_1") => (
                    "200 OK",
                    r#"{"status":"ahead","behind_by":0,"ahead_by":1,"files":[{"filename":"content/collections/pages/other.md"}]}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/compare/tip_1...tip_2") => (
                    "200 OK",
                    r#"{"status":"ahead","behind_by":0,"ahead_by":1,"files":[{"filename":"content/collections/pages/mine.md"}]}"#.to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let mut opts = base_api_opts(&base_url, "ghp_toctou_secret");
        opts.git_config.conflict_strategy = GitConflictStrategy::RebaseOrFail;
        let err = sync_via_github_api(
            &opts,
            &ApiSyncRequest {
                mutations: vec![ApiFileMutation {
                    path: "content/collections/pages/mine.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: b"local edit".to_vec(),
                    },
                }],
                message: "update mine".to_owned(),
                author: GitAuthor::stoke_default(),
                committer: None,
                allowed_media_prefix: None,
                push_mode_override: None,
            },
        )
        .await
        .expect_err("T2 overlapping edit must be caught as RebaseConflict");
        assert!(
            matches!(err, GitRemoteError::RebaseConflict { .. }),
            "expected RebaseConflict, got {err:?}"
        );
        server.abort();

        // 2. Truncated tree + backward force-push revert (`status: "behind"`, `files: []`) MUST fail closed!
        let (rev_url, _, rev_srv) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"object":{"sha":"tip_rev"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_rev") => (
                    "200 OK",
                    r#"{"sha":"tip_rev","tree":{"sha":"tree_rev"},"parents":[],"message":"r"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_rev?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_rev","truncated":true,"tree":[]}"#.to_owned(),
                ),
                ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                    ("201 Created", r#"{"sha":"blob_rev"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/trees") => {
                    ("201 Created", r#"{"sha":"tree_rev_new"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/commits") => {
                    ("201 Created", r#"{"sha":"commit_rev_new"}"#.to_owned())
                }
                ("PATCH", "/repos/acme/fieldnotes/git/refs/heads/main") => (
                    "422 Unprocessable Entity",
                    r#"{"message":"Update is not a fast forward"}"#.to_owned(),
                ),
                ("GET", p) if p.starts_with("/repos/acme/fieldnotes/compare/") => (
                    "200 OK",
                    r#"{"status":"behind","behind_by":2,"ahead_by":0,"files":[]}"#.to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;
        let mut rev_opts = base_api_opts(&rev_url, "ghp_rev_secret");
        rev_opts.git_config.conflict_strategy = GitConflictStrategy::RebaseOrFail;
        let rev_err = sync_via_github_api(
            &rev_opts,
            &ApiSyncRequest {
                mutations: vec![ApiFileMutation {
                    path: "content/collections/pages/mine.md".to_owned(),
                    change: ApiFileChange::Upsert {
                        bytes: b"local".to_vec(),
                    },
                }],
                message: "update mine".to_owned(),
                author: GitAuthor::stoke_default(),
                committer: None,
                allowed_media_prefix: None,
                push_mode_override: None,
            },
        )
        .await
        .expect_err("truncated tree + backward force-push revert must fail closed as RebaseConflict");
        assert!(
            matches!(rev_err, GitRemoteError::RebaseConflict { .. }),
            "expected RebaseConflict on force-push revert, got {rev_err:?}"
        );
        rev_srv.abort();
    }

    #[tokio::test]
    async fn filter_absent_remote_paths_enforces_cap_before_network_and_case_rename_preserves_file() {
        let opts = base_api_opts("http://127.0.0.1:1", "ghp_unused");
        let too_many: Vec<String> = (0..=MAX_WEBHOOK_SYNC_PATHS)
            .map(|i| format!("content/collections/articles/p-{i}.md"))
            .collect();
        let err = filter_absent_remote_paths(&opts, None, &too_many, "abc1234")
            .await
            .expect_err("filter_absent_remote_paths must reject > MAX_WEBHOOK_SYNC_PATHS before network");
        assert!(
            err.to_string().contains("exceeding webhook sync cap"),
            "unexpected error: {err}"
        );

        // Case-only difference (`About.md` on disk vs `about.md` remotely): must NEVER delete the
        // sole local copy on case-insensitive filesystems (macOS APFS / Windows NTFS).
        let dir = tempfile::TempDir::new().expect("temp ws");
        std::fs::create_dir_all(dir.path().join("content/collections/pages")).unwrap();
        let body = "---\ntitle: About\n---\nHello.\n";
        std::fs::write(dir.path().join("content/collections/pages/About.md"), body).unwrap();
        let oid = compute_git_blob_sha1_hex(body.as_bytes());
        let oid_srv = oid.clone();
        let body_srv = body.to_owned();
        let (base_url, _, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"ref":"refs/heads/main","object":{"sha":"tip_case_1"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/tip_case_1") => (
                    "200 OK",
                    r#"{"sha":"tip_case_1","tree":{"sha":"tree_case_1"},"parents":[],"message":"case"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_case_1?recursive=1") => (
                    "200 OK",
                    format!(
                        r#"{{"sha":"tree_case_1","truncated":false,"tree":[{{"path":"content/collections/pages/about.md","mode":"100644","type":"blob","sha":"{oid_srv}"}}]}}"#
                    ),
                ),
                (
                    "GET",
                    "/repos/acme/fieldnotes/contents/content/collections/pages/about.md?ref=tip_case_1",
                ) => ("200 OK", body_srv.clone()),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;
        let case_opts = base_api_opts(&base_url, "ghp_case_secret");
        let _report = sync_allowlisted_tree_from_github(&case_opts, dir.path(), None)
            .await
            .expect("boot sync with case difference succeeds");
        assert!(
            dir.path().join("content/collections/pages/about.md").is_file()
                || dir.path().join("content/collections/pages/About.md").is_file(),
            "case-only rename must never delete the sole local copy of the file"
        );
        server.abort();
    }

    #[tokio::test]
    async fn p1_pull_request_403_not_masked_as_up_to_date_and_retry_still_opens_pr() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let deny_pr = Arc::new(AtomicBool::new(true));
        let branch_pushed = Arc::new(AtomicBool::new(false));
        let pr_attempts = Arc::new(AtomicUsize::new(0));
        let new_bytes = b"---\ntitle: PR Test\n---\nHello PR\n";
        let new_oid = compute_git_blob_sha1_hex(new_bytes);

        let deny_pr_s = Arc::clone(&deny_pr);
        let branch_pushed_s = Arc::clone(&branch_pushed);
        let pr_attempts_s = Arc::clone(&pr_attempts);
        let new_oid_s = new_oid.clone();

        let (base_url, _, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/main") => (
                    "200 OK",
                    r#"{"ref":"refs/heads/main","object":{"sha":"base_tip_1"}}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/ref/heads/stoke/content") => {
                    if branch_pushed_s.load(Ordering::SeqCst) {
                        (
                            "200 OK",
                            r#"{"ref":"refs/heads/stoke/content","object":{"sha":"pr_tip_2"}}"#
                                .to_owned(),
                        )
                    } else {
                        ("404 Not Found", r#"{"message":"Not Found"}"#.to_owned())
                    }
                }
                ("GET", "/repos/acme/fieldnotes/git/commits/base_tip_1") => (
                    "200 OK",
                    r#"{"sha":"base_tip_1","tree":{"sha":"tree_base"},"parents":[],"message":"base"}"#
                        .to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/commits/pr_tip_2") => (
                    "200 OK",
                    r#"{"sha":"pr_tip_2","tree":{"sha":"tree_pr"},"parents":[{"sha":"base_tip_1"}],"message":"pr"}"#
                        .to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_base?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_base","truncated":false,"tree":[]}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_pr?recursive=1") => (
                    "200 OK",
                    format!(
                        r#"{{"sha":"tree_pr","truncated":false,"tree":[{{"path":"content/collections/pages/pr.md","mode":"100644","type":"blob","sha":"{new_oid_s}"}}]}}"#
                    ),
                ),
                ("POST", "/repos/acme/fieldnotes/git/blobs") => {
                    ("201 Created", format!(r#"{{"sha":"{new_oid_s}"}}"#))
                }
                ("POST", "/repos/acme/fieldnotes/git/trees") => {
                    ("201 Created", r#"{"sha":"tree_pr"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/commits") => {
                    ("201 Created", r#"{"sha":"pr_tip_2"}"#.to_owned())
                }
                ("POST", "/repos/acme/fieldnotes/git/refs") => {
                    branch_pushed_s.store(true, Ordering::SeqCst);
                    ("201 Created", r#"{"ref":"refs/heads/stoke/content"}"#.to_owned())
                }
                ("GET", p) if p.starts_with("/repos/acme/fieldnotes/pulls?") => {
                    pr_attempts_s.fetch_add(1, Ordering::SeqCst);
                    if deny_pr_s.load(Ordering::SeqCst) {
                        (
                            "403 Forbidden",
                            r#"{"message":"Resource not accessible by integration"}"#.to_owned(),
                        )
                    } else {
                        ("200 OK", "[]".to_owned())
                    }
                }
                ("POST", "/repos/acme/fieldnotes/pulls") => (
                    "201 Created",
                    r#"{"number":77,"html_url":"https://github.com/acme/fieldnotes/pull/77"}"#
                        .to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let mut opts = base_api_opts(&base_url, "ghp_pr_test");
        opts.git_config.push_mode = GitPushMode::PullRequest;
        opts.git_config.pr_branch = "stoke/content".to_owned();

        let req = ApiSyncRequest {
            mutations: vec![ApiFileMutation {
                path: "content/collections/pages/pr.md".to_owned(),
                change: ApiFileChange::Upsert {
                    bytes: new_bytes.to_vec(),
                },
            }],
            message: "PR content update".to_owned(),
            author: GitAuthor::stoke_default(),
            committer: None,
            allowed_media_prefix: None,
            push_mode_override: None,
        };

        // 1. 403 on PR permission must return AuthFailed (never UpToDate) and is NOT retryable as cached IAT.
        let err = sync_via_github_api(&opts, &req)
            .await
            .expect_err("403 PR permission error must propagate instead of UpToDate");
        assert!(matches!(err, GitRemoteError::AuthFailed { .. }), "{err:?}");
        assert!(!err.is_retryable_cached_token_auth_error());
        assert_eq!(pr_attempts.load(Ordering::SeqCst), 1);

        // 2. Once permissions/transient outage clears, retrying with the exact same mutation
        //    (where `stoke/content` already holds the blob -> `tree_entries.is_empty()`) MUST
        //    still open the Pull Request instead of returning `PushOutcome::UpToDate`!
        deny_pr.store(false, Ordering::SeqCst);
        let outcome = sync_via_github_api(&opts, &req)
            .await
            .expect("retry must open the missing Pull Request");
        match outcome {
            PushOutcome::PullRequestOpened {
                pr_number,
                branch,
                target_branch,
                ..
            } => {
                assert_eq!(pr_number, 77);
                assert_eq!(branch, "stoke/content");
                assert_eq!(target_branch, "main");
            }
            other => panic!("expected PullRequestOpened, got {other:?}"),
        }
        server.abort();
    }

    #[tokio::test]
    async fn p1_inbound_sync_handles_file_dir_replacements_and_case_only_renames() {
        let dir = tempfile::TempDir::new().expect("temp ws");
        std::fs::create_dir_all(dir.path().join("content/collections/pages")).unwrap();
        // Scenario A: regular file `content/about` will be replaced by `content/about/index.md`.
        std::fs::write(dir.path().join("content/about"), "old file").unwrap();
        // Scenario B: directory `content/legacy/sub/old.md` will be replaced by file `content/legacy`.
        std::fs::create_dir_all(dir.path().join("content/legacy/sub")).unwrap();
        std::fs::write(dir.path().join("content/legacy/sub/old.md"), "old nested").unwrap();
        // Scenario C: case-only rename `About.md` -> `about.md` on APFS/NTFS.
        std::fs::write(dir.path().join("content/collections/pages/About.md"), "old case").unwrap();

        let (base_url, _, server) = spawn_mock_github_api(Arc::new(move |req| {
            match (req.method.as_str(), req.path.as_str()) {
                ("GET", "/repos/acme/fieldnotes/git/commits/0123456789abcdef0123456789abcdef01234567") => (
                    "200 OK",
                    r#"{"sha":"0123456789abcdef0123456789abcdef01234567","tree":{"sha":"tree_swap"},"parents":[],"message":"swap"}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/git/trees/tree_swap?recursive=1") => (
                    "200 OK",
                    r#"{"sha":"tree_swap","truncated":false,"tree":[
                        {"path":"content/about/index.md","mode":"100644","type":"blob","sha":"b1"},
                        {"path":"content/legacy","mode":"100644","type":"blob","sha":"b2"},
                        {"path":"content/collections/pages/about.md","mode":"100644","type":"blob","sha":"b3"}
                    ]}"#.to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/contents/content/about/index.md?ref=0123456789abcdef0123456789abcdef01234567") => (
                    "200 OK",
                    "new nested index".to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/contents/content/legacy?ref=0123456789abcdef0123456789abcdef01234567") => (
                    "200 OK",
                    "new file replacing dir".to_owned(),
                ),
                ("GET", "/repos/acme/fieldnotes/contents/content/collections/pages/about.md?ref=0123456789abcdef0123456789abcdef01234567") => (
                    "200 OK",
                    "new lowercase about".to_owned(),
                ),
                other => ("404 Not Found", format!(r#"{{"message":"unexpected {other:?}"}}"#)),
            }
        }))
        .await;

        let opts = base_api_opts(&base_url, "ghp_swap");
        let report = fetch_changed_allowlisted_files_from_github(
            &opts,
            dir.path(),
            None,
            &[
                "content/about/index.md".to_owned(),
                "content/legacy".to_owned(),
                "content/collections/pages/about.md".to_owned(),
            ],
            &[
                "content/about".to_owned(),
                "content/legacy/sub/old.md".to_owned(),
                "content/collections/pages/About.md".to_owned(),
            ],
            Some("0123456789abcdef0123456789abcdef01234567"),
        )
        .await
        .expect("file<->dir replacement and case-only rename must succeed cleanly");

        assert_eq!(report.deleted_files.len(), 3);
        assert_eq!(report.updated_files.len(), 3);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("content/about/index.md")).unwrap(),
            "new nested index"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("content/legacy")).unwrap(),
            "new file replacing dir"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("content/collections/pages/about.md")).unwrap(),
            "new lowercase about"
        );
        assert!(dir.path().join("content").is_dir(), "allowlisted root dir must never be pruned");
        server.abort();
    }
}
