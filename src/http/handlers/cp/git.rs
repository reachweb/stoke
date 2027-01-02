//! Control Panel Git Status, Diff, Safe Commit, Remote Push & Recovery Handlers (`T5.6`, `T9.5`).
//!
//! Paraframe frames:
//! - `frame:up1fxjped7` — `Git: changes` (base status, diff, commit)
//! - `frame:90bfqweucb` — `Git: push & sync activity`
//! - `frame:sd4lldpdzn` — `Git: conflict & protected branch`
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + RBAC `RequirePermission`):
//! - `GET  /cp/git` — Workspace summary, allowlisted changes, remote/push config, conflict state,
//!   worker health, and live/deferred `initialDiff`, `commits`, and `syncRuns` (`private-cp.git`)
//! - `GET  /cp/git/diff` — On-demand structured hunk & unified diff for one file
//! - `POST /cp/git/commit` — Hardened commit of selected allowlisted files (with optional
//!   `push: true` gated on `GIT_PUSH_PERMISSIONS`)
//! - `POST /cp/git/push` — Enqueue immediate manual push (or run sync when `QUEUE_CONNECTION=sync`)
//! - `POST /cp/git/fetch` — Non-interactive `git fetch` refreshing ahead/behind
//! - `POST /cp/git/conflict/push-branch` — Push `HEAD` to `<prefix>conflict-<ulid>` & open PR
//! - `POST /cp/git/sync/{run_id}/retry` — Re-dispatch a failed or conflicted sync run
//! - `POST /cp/git/test-connection` — Secret-free remote reachability & GitHub push check

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::header::{CACHE_CONTROL, HeaderValue, PRAGMA, RETRY_AFTER};
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{self, Inertia, props};
use laravel::rate_limit::{self, Limit};
use laravel::routing::Params;
use laravel::time::ToSpan;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::config::{GitAuthMethod, GitConfig, GitPushMode};
use stoke_git::{
    ChangedFile, CommitRecord, DEFAULT_LOG_LIMIT, EffectiveGitTransport, FileDiff, GitAuthor,
    GitError, GitRemoteError, GitRemoteInfo, GitSecretPresence, GitSummary,
    sanitize_git_error_message,
};

use crate::compat::inertia::{FieldError, live_on_private, render_cp, to_invalid_input};
use crate::compat::workflow::jiff_to_chrono;
use crate::events::GitSyncUpdated;
use crate::http::errors::report_and_public_message;
use crate::http::handlers::cp::entries::{
    forbidden_response, format_relative_time, json_no_store, load_user_roles, not_found_response,
    parse_query_map, read_json_payload, record_cp_audit, roles_allow_any, wants_json_api,
};
use crate::http::handlers::cp::shared::initials_for_name;
use crate::models::{AuditLog, GitSyncRun, McpToken, User};
use crate::services::git_automation::{
    GitAutomationService, GitSyncMode, GitWorkerHealth, PendingMutationSummary,
    check_git_worker_health, count_pending_mutations, list_pending_mutations,
    load_active_quarantined_conflict_info, resolve_effective_transport_for_state,
};
use crate::state::AppState;

/// Permissions authorizing read access to `/cp/git`, `/cp/git/diff`, and `private-cp.git`.
pub const GIT_VIEW_PERMISSIONS: &[&str] = &[
    "git.view",
    "git.commit",
    "git.push",
    "git.manage",
    "settings.manage",
];

/// Permissions authorizing commits via `POST /cp/git/commit`.
pub const GIT_COMMIT_PERMISSIONS: &[&str] = &["git.commit", "git.manage", "settings.manage"];

/// Permissions authorizing remote push, fetch, conflict branch push, and sync retries.
pub const GIT_PUSH_PERMISSIONS: &[&str] = &["git.push", "git.manage", "settings.manage"];

/// Permissions authorizing Git remote/automation settings mutations and connection tests.
pub const GIT_MANAGE_PERMISSIONS: &[&str] = &["git.manage", "settings.manage"];

/// Maximum recent sync activity rows returned on `/cp/git`.
const MAX_SYNC_RUN_ROWS: u64 = 25;

/// Maximum sanitized error length returned in CP Git JSON/flash responses.
const MAX_CP_GIT_ERROR_CHARS: usize = 512;

/// Maximum rate-limited push / recovery / retry requests per `(user, ip_network)` per minute.
const GIT_PUSH_RATE_LIMIT_RPM: u32 = 10;

/// Maximum rate-limited `git fetch` requests per `(user, ip_network)` per minute.
const GIT_FETCH_RATE_LIMIT_RPM: u32 = 20;

/// Maximum rate-limited remote connection tests per `(user, ip_network)` per minute.
const GIT_TEST_CONNECTION_RATE_LIMIT_RPM: u32 = 10;

// =============================================================================
// Wire DTOs
// =============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSummaryDto {
    pub is_repo: bool,
    pub enabled: bool,
    pub auto_commit: bool,
    pub transport: String,
    pub resolved_transport: String,
    pub repository: Option<String>,
    pub branch: String,
    pub detached: bool,
    pub unborn: bool,
    pub ahead: usize,
    pub behind: usize,
    pub has_upstream: bool,
    pub changed_count: usize,
    pub last_commit_at: Option<String>,
    pub last_commit_relative: Option<String>,
    pub last_commit_author: Option<String>,
    pub synced_label: String,
}

/// Strictly non-secret Git automation & remote configuration projected to `/cp/git` and
/// `/cp/settings/git`. Actual credentials are never serialized; only boolean presence indicators
/// from `.env` are exposed via `secrets`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPushConfigDto {
    pub enabled: bool,
    pub transport: String,
    pub resolved_transport: String,
    pub repository: Option<String>,
    pub branch: String,
    pub remote: String,
    pub auto_commit: bool,
    pub auto_push: bool,
    pub track_media: bool,
    pub commit_template: String,
    pub batch_commit_template: String,
    pub queue_enabled: bool,
    pub dispatch_delay_seconds: u64,
    pub in_process_fallback: bool,
    pub push_mode: String,
    pub pr_branch: String,
    pub pr_branch_prefix: String,
    pub pr_draft: bool,
    pub conflict_strategy: String,
    pub commit_ci_skip: bool,
    pub auth_method: String,
    pub github_app_id: Option<String>,
    pub github_installation_id: Option<String>,
    pub github_api_base_url: Option<String>,
    pub username: String,
    pub bot_name: Option<String>,
    pub bot_email: Option<String>,
    pub ssh_known_hosts_path: Option<String>,
    pub secrets: GitSecretPresence,
    pub auth_ready: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitChangedFileDto {
    pub path: String,
    pub dir_path: String,
    pub file_name: String,
    pub status: String,
    pub status_code: String,
    pub category: String,
    pub category_label: String,
    pub staged: bool,
    pub unstaged: bool,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
    pub by_mcp: bool,
    pub mcp_actor: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitRowDto {
    pub hash: String,
    pub short_hash: String,
    pub summary: String,
    pub body: Option<String>,
    pub author_name: String,
    pub author_email: String,
    pub author_initials: String,
    pub committed_at: String,
    pub committed_relative: String,
    pub is_unpushed: bool,
    pub is_mcp: bool,
    pub changed_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSyncRunRowDto {
    pub id: i64,
    pub run_id: String,
    pub trigger: String,
    pub mode: String,
    pub status: String,
    pub remote: String,
    pub branch: String,
    pub target_branch: Option<String>,
    pub commit_hash: Option<String>,
    pub short_hash: Option<String>,
    pub commits_pushed: i32,
    pub pr_url: Option<String>,
    pub pr_number: Option<i64>,
    pub conflicted_files: Vec<String>,
    pub triggered_by_user_id: Option<i64>,
    pub triggered_by_name: Option<String>,
    pub attempts: i32,
    pub duration_ms: Option<i64>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub dispatched_at: String,
    pub dispatched_relative: String,
    pub completed_at: Option<String>,
    pub completed_relative: Option<String>,
    pub can_retry: bool,
    pub retry_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitActiveConflictDto {
    pub run_id: String,
    pub kind: String,
    pub branch: String,
    pub remote: String,
    pub error_code: String,
    pub message: String,
    pub conflicted_files: Vec<String>,
    pub can_open_pr: bool,
    pub occurred_at: String,
    pub occurred_relative: String,
    pub push_branch_url: String,
    pub retry_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitCommitterDto {
    pub name: String,
    pub email: String,
    pub initials: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommitPayload {
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    message: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    push: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct PushPayload {
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ConflictPushBranchPayload {
    #[serde(default, alias = "run_id")]
    run_id: Option<String>,
    #[serde(default)]
    reason: Option<String>,
}

// =============================================================================
// Projection & Helper Functions
// =============================================================================

fn category_label(cat: &str) -> &'static str {
    match cat {
        "content" => "Content",
        "media" => "Media",
        "blueprints" => "Blueprints",
        "fieldsets" => "Fieldsets",
        "blocks" => "Blocks",
        "templates" => "Templates",
        "config" => "Config",
        _ => "Other",
    }
}

fn split_dir_and_filename(path: &str) -> (String, String) {
    match path.rsplit_once('/') {
        Some((dir, file)) => (format!("{dir}/"), file.to_owned()),
        None => (String::new(), path.to_owned()),
    }
}

pub(crate) fn project_summary(
    summary: &GitSummary,
    git_cfg: &GitConfig,
    resolved_transport: EffectiveGitTransport,
) -> GitSummaryDto {
    let now = Utc::now();
    GitSummaryDto {
        is_repo: summary.is_repo,
        enabled: git_cfg.enabled
            || summary.is_repo
            || resolved_transport == EffectiveGitTransport::GithubApi,
        auto_commit: git_cfg.auto_commit,
        transport: git_cfg.transport.as_str().to_owned(),
        resolved_transport: resolved_transport.as_str().to_owned(),
        repository: git_cfg.repository.clone(),
        branch: summary.branch.clone(),
        detached: summary.detached,
        unborn: summary.unborn,
        ahead: summary.ahead,
        behind: summary.behind,
        has_upstream: summary.has_upstream,
        changed_count: summary.changed_count,
        last_commit_at: summary.last_commit_at.map(|dt| dt.to_rfc3339()),
        last_commit_relative: summary
            .last_commit_at
            .map(|dt| format_relative_time(dt, now)),
        last_commit_author: summary.last_commit_author.clone(),
        synced_label: summary.synced_label.clone(),
    }
}

pub(crate) fn project_push_config(
    git_cfg: &GitConfig,
    resolved_transport: EffectiveGitTransport,
    secrets: GitSecretPresence,
) -> GitPushConfigDto {
    let auth_ready = match git_cfg.auth.method {
        GitAuthMethod::None => false,
        GitAuthMethod::GithubApp => {
            secrets.github_app_private_key_configured
                && git_cfg
                    .auth
                    .github_app_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                && git_cfg
                    .auth
                    .github_installation_id
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
        }
        GitAuthMethod::Pat => secrets.token_configured,
        GitAuthMethod::SshDeployKey => {
            resolved_transport != EffectiveGitTransport::GithubApi
                && secrets.ssh_private_key_configured
        }
    } && (resolved_transport != EffectiveGitTransport::GithubApi
        || git_cfg
            .repository
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty()));

    GitPushConfigDto {
        enabled: git_cfg.enabled,
        transport: git_cfg.transport.as_str().to_owned(),
        resolved_transport: resolved_transport.as_str().to_owned(),
        repository: git_cfg.repository.clone(),
        branch: git_cfg.branch.clone(),
        remote: git_cfg.remote.clone(),
        auto_commit: git_cfg.auto_commit,
        auto_push: git_cfg.auto_push,
        track_media: git_cfg.track_media,
        commit_template: git_cfg.commit_template.clone(),
        batch_commit_template: git_cfg.batch_commit_template.clone(),
        queue_enabled: git_cfg.queue.enabled,
        dispatch_delay_seconds: git_cfg.queue.dispatch_delay_seconds,
        in_process_fallback: git_cfg.queue.in_process_fallback,
        push_mode: git_cfg.push_mode.as_str().to_owned(),
        pr_branch: git_cfg.pr_branch.clone(),
        pr_branch_prefix: git_cfg.pr_branch_prefix.clone(),
        pr_draft: git_cfg.pr_draft,
        conflict_strategy: git_cfg.conflict_strategy.as_str().to_owned(),
        commit_ci_skip: git_cfg.commit_ci_skip,
        auth_method: git_cfg.auth.method.as_str().to_owned(),
        github_app_id: git_cfg.auth.github_app_id.clone(),
        github_installation_id: git_cfg.auth.github_installation_id.clone(),
        github_api_base_url: git_cfg.auth.github_api_base_url.clone(),
        username: git_cfg.auth.username.clone(),
        bot_name: git_cfg.auth.bot_name.clone(),
        bot_email: git_cfg.auth.bot_email.clone(),
        ssh_known_hosts_path: git_cfg.auth.ssh_known_hosts_path.clone(),
        secrets,
        auth_ready,
    }
}

fn parse_conflicted_files(raw: Option<&str>) -> Vec<String> {
    raw.and_then(|json_str| serde_json::from_str::<Vec<String>>(json_str).ok())
        .unwrap_or_default()
}

async fn load_recent_sync_runs(cp_prefix: &str, can_push: bool) -> Vec<GitSyncRunRowDto> {
    let Ok(rows) = GitSyncRun::query()
        .order_by(GitSyncRun::id.desc())
        .limit(MAX_SYNC_RUN_ROWS)
        .get()
        .await
    else {
        return Vec::new();
    };

    if rows.is_empty() {
        return Vec::new();
    }

    let user_ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.triggered_by_user_id)
        .collect::<HashSet<i64>>()
        .into_iter()
        .collect();

    let user_names: HashMap<i64, String> = if user_ids.is_empty() {
        HashMap::new()
    } else {
        User::query()
            .filter(User::id.is_in(user_ids))
            .get()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|u| (u.id, u.name))
            .collect()
    };

    let now = Utc::now();
    rows.into_iter()
        .map(|row| {
            let dispatched_dt =
                jiff_to_chrono(row.dispatched_at).unwrap_or_else(|_| Utc::now());
            let completed_dt = row.completed_at.and_then(|ts| jiff_to_chrono(ts).ok());
            let short_hash = row
                .commit_hash
                .as_deref()
                .map(|h| h.chars().take(7).collect::<String>());
            let can_retry = can_push && matches!(row.status.as_str(), "failed" | "conflict");
            let retry_url = format!("{cp_prefix}/git/sync/{}/retry", row.run_id);
            let triggered_by_name = row
                .triggered_by_user_id
                .and_then(|uid| user_names.get(&uid).cloned());

            GitSyncRunRowDto {
                id: row.id,
                run_id: row.run_id,
                trigger: row.trigger,
                mode: row.mode,
                status: row.status,
                remote: row.remote,
                branch: row.branch,
                target_branch: row.target_branch,
                commit_hash: row.commit_hash,
                short_hash,
                commits_pushed: row.commits_pushed,
                pr_url: row.pr_url,
                pr_number: row.pr_number,
                conflicted_files: parse_conflicted_files(row.conflicted_files.as_deref()),
                triggered_by_user_id: row.triggered_by_user_id,
                triggered_by_name,
                attempts: row.attempts,
                duration_ms: row.duration_ms,
                error_code: row.error_code,
                error_message: row.error_message,
                dispatched_at: dispatched_dt.to_rfc3339(),
                dispatched_relative: format_relative_time(dispatched_dt, now),
                completed_at: completed_dt.map(|dt| dt.to_rfc3339()),
                completed_relative: completed_dt.map(|dt| format_relative_time(dt, now)),
                can_retry,
                retry_url,
            }
        })
        .collect()
}

async fn load_active_conflict(
    cp_prefix: &str,
    remote: Option<&GitRemoteInfo>,
    git_cfg: &GitConfig,
) -> Option<GitActiveConflictDto> {
    let can_open_pr = (remote.is_some_and(|r| r.github_repo.is_some())
        || git_cfg.repository.is_some())
        && matches!(
            git_cfg.auth.method,
            GitAuthMethod::GithubApp | GitAuthMethod::Pat
        );

    // Filter `mode != 'commit_only'` directly in SQL so >10 local `commit_only` runs never hide
    // an unresolved remote conflict or protected-branch rejection.
    let latest_push = GitSyncRun::query()
        .filter(GitSyncRun::mode.ne("commit_only"))
        .order_by(GitSyncRun::id.desc())
        .first()
        .await
        .ok()
        .flatten();

    let quarantined = load_active_quarantined_conflict_info().await;

    let active_run = if let Some(ref latest) = latest_push
        && latest.status == "conflict"
    {
        Some(latest.clone())
    } else if let Some((ref conflict_run_id, _)) = quarantined {
        // Unrelated syncs, retries, or transient 5xx failures may have recorded a newer run while
        // quarantined `conflict:<run_id>` rows remain in SQL; preserve the conflict banner so the
        // editor always retains the "Push conflict branch & open PR" recovery path.
        GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(conflict_run_id.as_str()))
            .first()
            .await
            .ok()
            .flatten()
    } else {
        None
    };

    if let Some(conflict_run) = active_run {
        let error_code = conflict_run
            .error_code
            .clone()
            .unwrap_or_else(|| "non_fast_forward".to_owned());
        let kind = match error_code.as_str() {
            "protected_branch" => "protected_branch",
            "rebase_conflict" => "rebase_conflict",
            _ => "non_fast_forward",
        }
        .to_owned();
        let message = conflict_run.error_message.clone().unwrap_or_else(|| {
            if kind == "protected_branch" {
                format!(
                    "Branch '{}' is protected and rejected direct pushes.",
                    conflict_run.branch
                )
            } else {
                format!(
                    "Push to '{}' could not fast-forward because the remote branch has newer commits.",
                    conflict_run.branch
                )
            }
        });
        let mut conflicted_files = parse_conflicted_files(conflict_run.conflicted_files.as_deref());
        if conflicted_files.is_empty()
            && let Some((_, q_paths)) = quarantined
        {
            conflicted_files = q_paths;
        }
        let now = Utc::now();
        let occurred_dt =
            jiff_to_chrono(conflict_run.completed_at.unwrap_or(conflict_run.dispatched_at))
                .unwrap_or_else(|_| Utc::now());

        return Some(GitActiveConflictDto {
            push_branch_url: format!("{cp_prefix}/git/conflict/push-branch"),
            retry_url: format!("{cp_prefix}/git/sync/{}/retry", conflict_run.run_id),
            run_id: conflict_run.run_id,
            kind,
            branch: conflict_run.branch,
            remote: conflict_run.remote,
            error_code,
            message,
            conflicted_files,
            can_open_pr,
            occurred_at: occurred_dt.to_rfc3339(),
            occurred_relative: format_relative_time(occurred_dt, now),
        });
    }

    let (conflict_run_id, q_paths) = quarantined?;
    let now = Utc::now();
    Some(GitActiveConflictDto {
        push_branch_url: format!("{cp_prefix}/git/conflict/push-branch"),
        retry_url: format!("{cp_prefix}/git/sync/{conflict_run_id}/retry"),
        run_id: conflict_run_id,
        kind: "rebase_conflict".to_owned(),
        branch: git_cfg.branch.clone(),
        remote: git_cfg
            .repository
            .clone()
            .unwrap_or_else(|| git_cfg.remote.clone()),
        error_code: "rebase_conflict".to_owned(),
        message: format!(
            "Quarantined content changes conflict with newer remote commits on '{}'. Push them to a recovery branch and open a Pull Request.",
            git_cfg.branch
        ),
        conflicted_files: q_paths,
        can_open_pr,
        occurred_at: now.to_rfc3339(),
        occurred_relative: format_relative_time(now, now),
    })
}

fn project_commits(records: Vec<CommitRecord>) -> Vec<GitCommitRowDto> {
    let now = Utc::now();
    records
        .into_iter()
        .map(|rec| {
            let is_mcp = rec.author_email.eq_ignore_ascii_case("mcp@stoke.local")
                || rec
                    .author_name
                    .to_ascii_lowercase()
                    .contains("via mcp")
                || rec.author_name.to_ascii_lowercase().contains("mcp agent");
            GitCommitRowDto {
                author_initials: initials_for_name(&rec.author_name),
                committed_at: rec.committed_at.to_rfc3339(),
                committed_relative: format_relative_time(rec.committed_at, now),
                hash: rec.hash,
                short_hash: rec.short_hash,
                summary: rec.summary,
                body: rec.body,
                author_name: rec.author_name,
                author_email: rec.author_email,
                is_unpushed: rec.is_unpushed,
                is_mcp,
                changed_files: rec.changed_files,
            }
        })
        .collect()
}

/// Maximum recent MCP audit rows inspected when attributing changed Git files.
const MAX_MCP_ACTOR_AUDIT_ROWS: u64 = 250;

/// Builds a map of relative file path -> MCP actor label for recently MCP-modified files
/// so `Git/Index.tsx` can display the signature AI Violet `MCP` badge (`frame:up1fxjped7`).
async fn load_recent_mcp_file_actors() -> HashMap<String, String> {
    let Ok(logs) = AuditLog::query()
        .filter(AuditLog::actor_type.eq("mcp_agent"))
        .filter(AuditLog::outcome.eq("ok"))
        .filter(AuditLog::target_path.is_not_null())
        .order_by(AuditLog::id.desc())
        .limit(MAX_MCP_ACTOR_AUDIT_ROWS)
        .get()
        .await
    else {
        return HashMap::new();
    };

    // Resolve ONLY the `mcp_tokens` rows actually referenced by these bounded audit rows.
    let referenced_token_ids: Vec<i64> = logs
        .iter()
        .filter_map(|log| {
            log.actor_id
                .as_deref()
                .and_then(|raw| raw.trim().strip_prefix("mcp_token:"))
                .and_then(|id| id.trim().parse::<i64>().ok())
        })
        .collect::<HashSet<i64>>()
        .into_iter()
        .collect();

    let token_names: HashMap<String, String> = if referenced_token_ids.is_empty() {
        HashMap::new()
    } else {
        McpToken::query()
            .filter(McpToken::id.is_in(referenced_token_ids))
            .get()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|t| (format!("mcp_token:{}", t.id), t.name))
            .collect()
    };

    let mut latest_by_path: HashMap<String, (chrono::DateTime<Utc>, String)> = HashMap::new();
    for log in logs {
        let Some(ref target) = log.target_path else {
            continue;
        };
        let norm = target.trim().trim_start_matches('/').replace('\\', "/");
        if norm.is_empty() {
            continue;
        }
        let ts = jiff_to_chrono(log.created_at).unwrap_or_else(|_| Utc::now());
        let actor_label = match log.actor_id.as_deref() {
            Some("local_stdio") => "stdio".to_owned(),
            Some(raw) => token_names
                .get(raw)
                .cloned()
                .unwrap_or_else(|| raw.to_owned()),
            None => "MCP".to_owned(),
        };
        match latest_by_path.get(&norm) {
            Some((prev_ts, _)) if *prev_ts >= ts => {}
            _ => {
                latest_by_path.insert(norm, (ts, actor_label));
            }
        }
    }

    latest_by_path
        .into_iter()
        .map(|(path, (_, actor))| (path, actor))
        .collect()
}

fn infer_category_for_path(path: &str) -> &'static str {
    if path.starts_with("content/") {
        "content"
    } else if path.starts_with("blueprints/") {
        "blueprints"
    } else if path.starts_with("fieldsets/") {
        "fieldsets"
    } else if path.starts_with("blocks/") {
        "blocks"
    } else if path.starts_with("templates/") {
        "templates"
    } else if path.starts_with("config/") {
        "config"
    } else {
        "media"
    }
}

fn project_pending_mutations_as_changes(rows: Vec<PendingMutationSummary>) -> Vec<GitChangedFileDto> {
    let mut latest_by_path: BTreeMap<String, PendingMutationSummary> = BTreeMap::new();
    for row in rows {
        let norm = row.path.trim().trim_start_matches('/').to_owned();
        if !norm.is_empty() {
            latest_by_path.insert(norm, row);
        }
    }

    latest_by_path
        .into_iter()
        .map(|(path, row)| {
            let (dir_path, file_name) = split_dir_and_filename(&path);
            let category = infer_category_for_path(&path);
            let (status, status_code) = match row.operation.as_deref() {
                Some("delete") => ("deleted", "D"),
                _ if row.action.eq_ignore_ascii_case("delete") => ("deleted", "D"),
                _ if row.action.eq_ignore_ascii_case("create") => ("added", "A"),
                _ => ("modified", "M"),
            };
            let by_mcp = row.actor_type == "mcp_agent";
            let mcp_actor = by_mcp.then_some(row.author_name);
            GitChangedFileDto {
                path,
                dir_path,
                file_name,
                status: status.to_owned(),
                status_code: status_code.to_owned(),
                category: category.to_owned(),
                category_label: category_label(category).to_owned(),
                staged: false,
                unstaged: true,
                additions: 0,
                deletions: 0,
                is_binary: false,
                by_mcp,
                mcp_actor,
            }
        })
        .collect()
}

fn project_changes(
    files: Vec<ChangedFile>,
    mcp_actors: &HashMap<String, String>,
) -> Vec<GitChangedFileDto> {
    files
        .into_iter()
        .map(|f| {
            let (dir_path, file_name) = split_dir_and_filename(&f.path);
            let mcp_actor = mcp_actors.get(&f.path).cloned();
            let by_mcp = mcp_actor.is_some();
            GitChangedFileDto {
                category_label: category_label(&f.category).to_owned(),
                status: match f.status {
                    stoke_git::FileChangeStatus::Added => "added",
                    stoke_git::FileChangeStatus::Modified => "modified",
                    stoke_git::FileChangeStatus::Deleted => "deleted",
                    stoke_git::FileChangeStatus::Renamed => "renamed",
                }
                .to_owned(),
                status_code: f.status_code,
                category: f.category,
                path: f.path,
                dir_path,
                file_name,
                staged: f.staged,
                unstaged: f.unstaged,
                additions: f.additions,
                deletions: f.deletions,
                is_binary: f.is_binary,
                by_mcp,
                mcp_actor,
            }
        })
        .collect()
}

fn suggest_commit_message(changes: &[GitChangedFileDto]) -> String {
    if changes.is_empty() {
        return String::new();
    }
    if changes.len() == 1 {
        let f = &changes[0];
        let verb = match f.status.as_str() {
            "added" => "add",
            "deleted" => "remove",
            _ => "update",
        };
        let stem = f
            .file_name
            .rsplit_once('.')
            .map_or(f.file_name.as_str(), |(s, _)| s);
        return format!("{}: {verb} {stem}", f.category);
    }

    let mut cats: Vec<&str> = changes.iter().map(|c| c.category.as_str()).collect();
    cats.sort_unstable();
    cats.dedup();
    let scope = if cats.len() == 1 {
        cats[0]
    } else {
        "content"
    };
    format!("{scope}: update {} files", changes.len())
}

async fn read_optional_json_payload<T: DeserializeOwned + Default>(
    request: &mut Request,
) -> laravel::Result<T> {
    request.load_input().await?;
    let Some(bytes) = request.content() else {
        return Ok(T::default());
    };
    if bytes.is_empty() || bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new(
                "payload",
                format!("Invalid JSON payload: {err}"),
            )],
            None,
        )
        .into()
    })
}

async fn enforce_git_rate_limit(
    user_id: i64,
    request: &Request,
    action: &str,
    max_per_minute: u32,
    cp_prefix: &str,
    inertia: Option<&Inertia>,
) -> Result<(), Response> {
    let network = request.ip_network();
    let key = format!("cp:git:{action}:{user_id}|{network}");
    let limit = Limit::per(max_per_minute, 1.minutes());

    match rate_limit::attempt(&key, limit).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(too_many)) => {
            let retry_after = too_many.retry_after().as_secs().max(1);
            let msg = format!("Too many Git {action} requests. Try again in {retry_after}s.");
            if wants_json_api(request) || inertia.is_none() {
                let mut resp = json_no_store(
                    StatusCode::TOO_MANY_REQUESTS,
                    json!({
                        "ok": false,
                        "error": "too_many_requests",
                        "message": msg,
                        "retryAfterSeconds": retry_after,
                    }),
                );
                if let Ok(val) = HeaderValue::from_str(&retry_after.to_string()) {
                    resp.headers_mut().insert(RETRY_AFTER, val);
                }
                return Err(resp);
            }
            if let Some(inertia) = inertia {
                inertia.flash("error", msg);
            }
            Err(Redirect::to(format!("{cp_prefix}/git"))
                .status(StatusCode::SEE_OTHER)
                .into_response())
        }
        Err(err) => {
            tracing::error!(
                target: "stoke::git::rate_limit",
                user_id,
                action,
                error = %err,
                "Git rate-limit store error"
            );
            Err(json_no_store(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "ok": false,
                    "error": "rate_limit_error",
                    "message": "Unable to verify Git rate limits.",
                }),
            ))
        }
    }
}

fn git_remote_error_status(err: &GitRemoteError) -> StatusCode {
    match err {
        GitRemoteError::ProtectedBranch { .. }
        | GitRemoteError::NonFastForward { .. }
        | GitRemoteError::RebaseConflict { .. }
        | GitRemoteError::IndexLocked { .. } => StatusCode::CONFLICT,
        GitRemoteError::NotARepository { .. }
        | GitRemoteError::InvalidRemote { .. }
        | GitRemoteError::RemoteNotConfigured { .. }
        | GitRemoteError::UnsafeRemoteUrl { .. }
        | GitRemoteError::InvalidBranch { .. }
        | GitRemoteError::AuthNotConfigured { .. }
        | GitRemoteError::AuthFailed { .. }
        | GitRemoteError::DirtyWorktree { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        GitRemoteError::Network { .. }
        | GitRemoteError::GitHubApi { .. }
        | GitRemoteError::CommandTimeout { .. }
        | GitRemoteError::CommandFailed { .. }
        | GitRemoteError::Local(_) => StatusCode::BAD_GATEWAY,
    }
}

fn sanitize_remote_error(
    automation: &GitAutomationService,
    state: &AppState,
    err: &GitRemoteError,
) -> String {
    match err {
        GitRemoteError::NotARepository { .. } => {
            return "Workspace is not a Git repository.".to_owned();
        }
        GitRemoteError::IndexLocked { attempts, .. } => {
            return format!(
                "Another Git sync or index lock is currently active (after {attempts} attempts); wait a moment and retry."
            );
        }
        GitRemoteError::Local(GitError::Io(_)) => {
            return "A local Git I/O error occurred.".to_owned();
        }
        _ => {}
    }

    let secrets = automation.resolve_secrets(&state.root_dir);
    let secret_refs = secrets.active_redaction_values();
    let mut sanitized =
        sanitize_git_error_message(&err.to_string(), &secret_refs, MAX_CP_GIT_ERROR_CHARS);

    // Strip absolute workspace paths to prevent server filesystem disclosure.
    let raw_root = state.root_dir.to_string_lossy();
    if !raw_root.is_empty() {
        sanitized = sanitized.replace(raw_root.as_ref(), "<workspace>");
    }
    if let Ok(canon) = std::fs::canonicalize(state.root_dir.as_path()) {
        let canon_str = canon.to_string_lossy();
        if !canon_str.is_empty() {
            sanitized = sanitized.replace(canon_str.as_ref(), "<workspace>");
        }
    }
    sanitized
}

fn remote_error_response(
    request: &Request,
    inertia: Option<&Inertia>,
    cp_prefix: &str,
    err: &GitRemoteError,
    safe_message: String,
) -> Response {
    let status = git_remote_error_status(err);
    let code = err.error_code();
    let conflicted_files: Vec<String> = match err {
        GitRemoteError::RebaseConflict {
            conflicted_files, ..
        } => conflicted_files.clone(),
        _ => Vec::new(),
    };

    if wants_json_api(request) || inertia.is_none() {
        return json_no_store(
            status,
            json!({
                "ok": false,
                "error": code,
                "message": safe_message,
                "conflictedFiles": conflicted_files,
            }),
        );
    }

    if let Some(inertia) = inertia {
        inertia.flash("error", safe_message);
    }
    Redirect::to(format!("{cp_prefix}/git"))
        .status(StatusCode::SEE_OTHER)
        .into_response()
}

// =============================================================================
// HTTP Handlers
// =============================================================================

/// `GET /cp/git` — Control Panel Git Status, Diff, Commit & Remote Sync Viewer
/// (`frame:up1fxjped7`, `frame:90bfqweucb`, `frame:sd4lldpdzn`).
///
/// Heavy diff (`initialDiff`), commit history (`commits`), and sync activity (`syncRuns`) use
/// `inertia::defer`, with live Reverb updates bound to `GitSyncUpdated` on `private-cp.git`.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();
    let git_cfg = config.git.clone();

    let roles = load_user_roles(&user).await;
    let can_commit = roles_allow_any(&user, &roles, GIT_COMMIT_PERMISSIONS, None);
    let can_push = roles_allow_any(&user, &roles, GIT_PUSH_PERMISSIONS, None);
    let can_manage_git = roles_allow_any(&user, &roles, GIT_MANAGE_PERMISSIONS, None);

    let resolved_transport = resolve_effective_transport_for_state(&state, &git_cfg).await;
    let is_github_api = resolved_transport == EffectiveGitTransport::GithubApi;

    let raw_summary = if is_github_api {
        // Construct summary locally from SQL pending count so GET /cp/git renders immediately
        // without a blocking uncached GitHub API round-trip (recent commits load via inertia::defer).
        let pending = count_pending_mutations().await;
        let branch = if git_cfg.branch.trim().is_empty() {
            "main".to_owned()
        } else {
            git_cfg.branch.trim().to_owned()
        };
        GitSummary {
            is_repo: false,
            branch,
            detached: false,
            unborn: false,
            ahead: pending,
            behind: 0,
            has_upstream: true,
            changed_count: pending,
            last_commit_at: None,
            last_commit_author: None,
            synced_label: if pending > 0 {
                format!("{pending} pending (GitHub API)")
            } else {
                "GitHub API".to_owned()
            },
        }
    } else {
        state.git_service.summary(&git_cfg.branch).await
    };
    let summary = project_summary(&raw_summary, &git_cfg, resolved_transport);

    let remote: Option<GitRemoteInfo> = if raw_summary.is_repo && !is_github_api {
        state
            .git_service
            .inspect_remote(&git_cfg.remote)
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    let remotes: Vec<GitRemoteInfo> = if raw_summary.is_repo && !is_github_api {
        state.git_service.list_remotes().await.unwrap_or_default()
    } else {
        Vec::new()
    };

    let secret_presence = automation.resolve_secrets(&state.root_dir).presence();
    let push_config = project_push_config(&git_cfg, resolved_transport, secret_presence);

    let (changes, first_path) = if is_github_api {
        let pending_rows = list_pending_mutations(500).await;
        let projected = project_pending_mutations_as_changes(pending_rows);
        (projected, None)
    } else if raw_summary.is_repo {
        let raw_files = state.git_service.status().await.unwrap_or_default();
        let mcp_actors = load_recent_mcp_file_actors().await;
        let projected = project_changes(raw_files, &mcp_actors);
        let first = projected.first().map(|f| f.path.clone());
        (projected, first)
    } else {
        (Vec::new(), None)
    };

    let suggested_message = suggest_commit_message(&changes);
    let committer = GitCommitterDto {
        initials: initials_for_name(&user.name),
        name: user.name.clone(),
        email: user.email.clone(),
    };
    let commit_url = format!("{cp_prefix}/git/commit");
    let diff_url = format!("{cp_prefix}/git/diff");
    let push_url = format!("{cp_prefix}/git/push");
    let fetch_url = format!("{cp_prefix}/git/fetch");
    let conflict_push_branch_url = format!("{cp_prefix}/git/conflict/push-branch");
    let test_connection_url = format!("{cp_prefix}/git/test-connection");
    let git_settings_url = format!("{cp_prefix}/settings/git");

    if wants_json_api(&request) {
        let initial_diff: Option<FileDiff> = match first_path.as_deref() {
            Some(path) => state.git_service.diff_file(path).await.ok(),
            None => None,
        };
        let commits = if raw_summary.is_repo || is_github_api {
            automation
                .list_commits_for_transport(&state, DEFAULT_LOG_LIMIT)
                .await
                .map(project_commits)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let sync_runs = load_recent_sync_runs(&cp_prefix, can_push).await;
        let worker_health = check_git_worker_health().await;
        let pending_mutations_count = count_pending_mutations().await;
        let active_conflict =
            load_active_conflict(&cp_prefix, remote.as_ref(), &git_cfg).await;

        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "summary": summary,
                "changes": changes,
                "initialDiff": initial_diff,
                "commits": commits,
                "suggestedCommitMessage": suggested_message,
                "committer": committer,
                "canCommit": can_commit,
                "canPush": can_push,
                "canManageGit": can_manage_git,
                "remote": remote,
                "remotes": remotes,
                "pushConfig": push_config,
                "workerHealth": worker_health,
                "pendingMutationsCount": pending_mutations_count,
                "activeConflict": active_conflict,
                "syncRuns": sync_runs,
                "commitUrl": commit_url,
                "diffUrl": diff_url,
                "pushUrl": push_url,
                "fetchUrl": fetch_url,
                "conflictPushBranchUrl": conflict_push_branch_url,
                "testConnectionUrl": test_connection_url,
                "gitSettingsUrl": git_settings_url,
            }),
        ));
    }

    let summary_live = live_on_private::<GitSyncUpdated>(
        inertia::lazy(async move || summary),
        "cp.git",
    )?;

    let changes_live = live_on_private::<GitSyncUpdated>(
        inertia::lazy(async move || changes),
        "cp.git",
    )?;

    let worker_health_live = live_on_private::<GitSyncUpdated>(
        inertia::lazy(async move || -> GitWorkerHealth { check_git_worker_health().await }),
        "cp.git",
    )?;

    let pending_mutations_live = live_on_private::<GitSyncUpdated>(
        inertia::lazy(async move || -> usize { count_pending_mutations().await }),
        "cp.git",
    )?;

    let cp_prefix_conflict = cp_prefix.clone();
    let remote_for_conflict = remote.clone();
    let git_cfg_for_conflict = git_cfg.clone();
    let active_conflict_live = live_on_private::<GitSyncUpdated>(
        inertia::lazy(async move || -> Option<GitActiveConflictDto> {
            load_active_conflict(
                &cp_prefix_conflict,
                remote_for_conflict.as_ref(),
                &git_cfg_for_conflict,
            )
            .await
        }),
        "cp.git",
    )?;

    let git_for_diff = Arc::clone(&state.git_service);
    let initial_diff_path = first_path;
    let initial_diff_prop = inertia::defer(async move || -> Option<FileDiff> {
        let path = initial_diff_path?;
        git_for_diff.diff_file(&path).await.ok()
    });

    let state_for_log = (*state).clone();
    let automation_for_log = (*automation).clone();
    let is_repo_or_api = raw_summary.is_repo || is_github_api;
    let commits_prop = live_on_private::<GitSyncUpdated>(
        inertia::defer(async move || -> Vec<GitCommitRowDto> {
            if !is_repo_or_api {
                return Vec::new();
            }
            automation_for_log
                .list_commits_for_transport(&state_for_log, DEFAULT_LOG_LIMIT)
                .await
                .map(project_commits)
                .unwrap_or_default()
        }),
        "cp.git",
    )?;

    let cp_prefix_runs = cp_prefix.clone();
    let sync_runs_prop = live_on_private::<GitSyncUpdated>(
        inertia::defer(async move || -> Vec<GitSyncRunRowDto> {
            load_recent_sync_runs(&cp_prefix_runs, can_push).await
        }),
        "cp.git",
    )?;

    let mut resp = render_cp(
        "Git/Index",
        props! {
            summary => summary_live,
            changes => changes_live,
            initialDiff => initial_diff_prop,
            commits => commits_prop,
            suggestedCommitMessage => suggested_message,
            committer,
            canCommit => can_commit,
            canPush => can_push,
            canManageGit => can_manage_git,
            remote,
            remotes,
            pushConfig => push_config,
            workerHealth => worker_health_live,
            pendingMutationsCount => pending_mutations_live,
            activeConflict => active_conflict_live,
            syncRuns => sync_runs_prop,
            commitUrl => commit_url,
            diffUrl => diff_url,
            pushUrl => push_url,
            fetchUrl => fetch_url,
            conflictPushBranchUrl => conflict_push_branch_url,
            testConnectionUrl => test_connection_url,
            gitSettingsUrl => git_settings_url,
        },
    )
    .into_response();
    resp.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("private, no-store, max-age=0"),
    );
    resp.headers_mut()
        .insert(PRAGMA, HeaderValue::from_static("no-cache"));
    Ok(resp)
}

/// `GET /cp/git/diff?path=<rel_path>` — Returns the structured hunk & unified diff for a single
/// strictly allowlisted workspace file path.
pub async fn diff(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let params = parse_query_map(&request);
    let raw_path = params.get("path").map(String::as_str).unwrap_or("").trim();

    if raw_path.is_empty() {
        return Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "missing_path",
                "message": "Query parameter 'path' is required.",
            }),
        ));
    }

    match state.git_service.diff_file(raw_path).await {
        Ok(file_diff) => Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "diff": file_diff,
            }),
        )),
        Err(GitError::DisallowedPath { reason, .. }) => Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "disallowed_path",
                "message": reason,
            }),
        )),
        Err(GitError::NotARepository { .. }) => Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "not_a_repository",
                "message": "Workspace is not a Git repository.",
            }),
        )),
        Err(err) => Err(err.into()),
    }
}

/// `POST /cp/git/commit` — Stages and commits selected allowlisted flat files with authenticated
/// author attribution (`Name <email>`). When `push: true` is supplied, additionally requires
/// `GIT_PUSH_PERMISSIONS` (`git.push`) and triggers an immediate manual push after committing.
pub async fn commit(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.content_store.config().brand.cp_prefix.clone();
    let cp_prefix_clean = cp_prefix.trim_end_matches('/');

    let payload: CommitPayload = read_json_payload(&mut request).await?;

    let git_cfg = state.content_store.config().git.clone();
    let resolved_transport = resolve_effective_transport_for_state(&state, &git_cfg).await;

    // Fail closed BEFORE staging/committing if caller requested `push: true` (or is in `github_api`
    // mode, which pushes directly to GitHub) without `git.push`.
    if payload.push || resolved_transport == EffectiveGitTransport::GithubApi {
        let roles = load_user_roles(&user).await;
        if !roles_allow_any(&user, &roles, GIT_PUSH_PERMISSIONS, None) {
            return Ok(forbidden_response(
                &user,
                &request,
                cp_prefix_clean,
                "git.push",
                None,
                "Git",
                "push commits to remote",
                Some("git"),
            )
            .await);
        }
        if let Err(resp) = enforce_git_rate_limit(
            user.id,
            &request,
            "push",
            GIT_PUSH_RATE_LIMIT_RPM,
            cp_prefix_clean,
            Some(&inertia),
        )
        .await
        {
            return Ok(resp);
        }
    }

    if resolved_transport == EffectiveGitTransport::GithubApi {
        let sync_mode = if git_cfg.push_mode == GitPushMode::PullRequest {
            GitSyncMode::PullRequest
        } else {
            GitSyncMode::CommitAndPush
        };
        return match automation
            .dispatch_manual_push(&state, sync_mode, Some(user.id))
            .await
        {
            Ok(res) => {
                record_cp_audit(
                    &user,
                    "cp.git.commit",
                    None,
                    Some(format!(
                        "Dispatched GitHub API sync (run_id: {}, status: {})",
                        res.run_id, res.status
                    )),
                    None,
                    None,
                )
                .await;
                let msg = if res.queued {
                    "GitHub API sync queued in background worker.".to_owned()
                } else if res.status == "pr_opened" {
                    "Synced pending changes via GitHub API and opened Pull Request.".to_owned()
                } else if res.status == "up_to_date" {
                    "No pending changes to sync via GitHub API.".to_owned()
                } else {
                    "Synced pending changes via GitHub API.".to_owned()
                };
                if wants_json_api(&request) {
                    let status = if res.queued {
                        StatusCode::ACCEPTED
                    } else {
                        StatusCode::OK
                    };
                    return Ok(json_no_store(
                        status,
                        json!({
                            "ok": true,
                            "push": res,
                            "pushed": !res.queued && res.status != "up_to_date",
                            "message": msg,
                        }),
                    ));
                }
                inertia.flash("success", msg);
                Ok(Redirect::to(format!("{cp_prefix_clean}/git")).into_response())
            }
            Err(err) => {
                let safe_msg = sanitize_remote_error(&automation, &state, &err);
                Ok(remote_error_response(
                    &request,
                    Some(&inertia),
                    cp_prefix_clean,
                    &err,
                    safe_msg,
                ))
            }
        };
    }

    let summary_trimmed = payload.message.trim();
    let full_message = match payload
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(desc) if !summary_trimmed.is_empty() => format!("{summary_trimmed}\n\n{desc}"),
        _ => summary_trimmed.to_owned(),
    };

    if payload.paths.is_empty() {
        return handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_paths",
            vec![FieldError::new(
                "paths",
                "Select at least one changed file to commit.",
            )],
        );
    }

    if full_message.is_empty() {
        return handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_commit_message",
            vec![FieldError::new("message", "Commit message is required.")],
        );
    }

    let author = GitAuthor::new(&user.name, &user.email);
    match state
        .git_service
        .stage_and_commit(&payload.paths, &full_message, &author)
        .await
    {
        Ok(result) => {
            state.invalidate_git_summary_cache();
            record_cp_audit(
                &user,
                "cp.git.commit",
                result.committed_files.first().cloned(),
                Some(format!(
                    "Committed {} file(s) ({}): {}",
                    result.committed_files.len(),
                    result.short_hash,
                    result.summary
                )),
                None,
                Some(result.hash.clone()),
            )
            .await;

            let commit_msg = format!(
                "Committed {} {} on {} ({}).",
                result.committed_files.len(),
                if result.committed_files.len() == 1 {
                    "change"
                } else {
                    "changes"
                },
                result.branch,
                result.short_hash
            );

            if !payload.push {
                if wants_json_api(&request) {
                    return Ok(json_no_store(
                        StatusCode::OK,
                        json!({
                            "ok": true,
                            "commit": result,
                            "message": commit_msg,
                        }),
                    ));
                }

                inertia.flash("success", commit_msg);
                return Ok(Redirect::to(format!("{cp_prefix_clean}/git")).into_response());
            }

            match automation
                .dispatch_manual_push(&state, GitSyncMode::PushOnly, Some(user.id))
                .await
            {
                Ok(push_res) => {
                    record_cp_audit(
                        &user,
                        "cp.git.push",
                        None,
                        Some(format!(
                            "Triggered push after commit {} (run_id: {}, status: {})",
                            result.short_hash, push_res.run_id, push_res.status
                        )),
                        None,
                        Some(result.hash.clone()),
                    )
                    .await;

                    let combined_msg = if push_res.queued {
                        format!("{commit_msg} Push queued.")
                    } else if push_res.status == "pr_opened" {
                        format!("{commit_msg} Pull request opened.")
                    } else {
                        format!("{commit_msg} Pushed to remote.")
                    };

                    if wants_json_api(&request) {
                        return Ok(json_no_store(
                            StatusCode::OK,
                            json!({
                                "ok": true,
                                "commit": result,
                                "push": push_res,
                                "pushed": true,
                                "message": combined_msg,
                            }),
                        ));
                    }

                    inertia.flash("success", combined_msg);
                    Ok(Redirect::to(format!("{cp_prefix_clean}/git")).into_response())
                }
                Err(push_err) => {
                    let safe_err = sanitize_remote_error(&automation, &state, &push_err);
                    record_cp_audit(
                        &user,
                        "cp.git.push",
                        None,
                        Some(format!(
                            "Push after commit {} failed ({}): {}",
                            result.short_hash,
                            push_err.error_code(),
                            safe_err
                        )),
                        None,
                        Some(result.hash.clone()),
                    )
                    .await;

                    let combined_msg = format!("{commit_msg} Push failed: {safe_err}");
                    if wants_json_api(&request) {
                        return Ok(json_no_store(
                            StatusCode::OK,
                            json!({
                                "ok": true,
                                "commit": result,
                                "pushed": false,
                                "pushError": {
                                    "code": push_err.error_code(),
                                    "message": safe_err,
                                },
                                "message": combined_msg,
                            }),
                        ));
                    }

                    inertia.flash("warning", combined_msg);
                    Ok(Redirect::to(format!("{cp_prefix_clean}/git")).into_response())
                }
            }
        }
        Err(GitError::EmptyPathSelection) => handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "empty_paths",
            vec![FieldError::new(
                "paths",
                "Select at least one allowlisted file to commit.",
            )],
        ),
        Err(GitError::InvalidCommitMessage { reason }) => handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_commit_message",
            vec![FieldError::new("message", reason)],
        ),
        Err(GitError::DisallowedPath { reason, .. }) => handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "disallowed_path",
            vec![FieldError::new("paths", reason)],
        ),
        Err(GitError::NothingToCommit) => handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "nothing_to_commit",
            vec![FieldError::new(
                "commit",
                "Nothing to commit for the selected files.",
            )],
        ),
        Err(GitError::IndexLocked { attempts, .. }) => handle_git_error(
            &request,
            StatusCode::CONFLICT,
            "index_locked",
            vec![FieldError::new(
                "commit",
                format!(
                    "Git index remained locked after {attempts} attempts; wait for any external Git command to finish and retry."
                ),
            )],
        ),
        Err(GitError::NotARepository { .. }) => handle_git_error(
            &request,
            StatusCode::UNPROCESSABLE_ENTITY,
            "not_a_repository",
            vec![FieldError::new(
                "commit",
                "Workspace is not a Git repository.",
            )],
        ),
        Err(err) => {
            if wants_json_api(&request) {
                return Err(err.into());
            }
            let safe_message = report_and_public_message(err);
            inertia.flash("error", safe_message);
            Ok(Redirect::to(format!("{cp_prefix_clean}/git"))
                .status(StatusCode::SEE_OTHER)
                .into_response())
        }
    }
}

/// `POST /cp/git/push` — Enqueues an immediate manual push (or executes synchronously when
/// `QUEUE_CONNECTION=sync`). Gated on `GIT_PUSH_PERMISSIONS`.
pub async fn push(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();

    if let Err(resp) = enforce_git_rate_limit(
        user.id,
        &request,
        "push",
        GIT_PUSH_RATE_LIMIT_RPM,
        &cp_prefix,
        Some(&inertia),
    )
    .await
    {
        return Ok(resp);
    }

    let payload: PushPayload = read_optional_json_payload(&mut request).await?;
    let resolved_transport = resolve_effective_transport_for_state(&state, &config.git).await;
    let mode = match payload
        .mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None | Some("push_only") => GitSyncMode::PushOnly,
        Some("pull_request") => GitSyncMode::PullRequest,
        Some("commit_and_push") => GitSyncMode::CommitAndPush,
        Some(other) => {
            return handle_git_error(
                &request,
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_push_mode",
                vec![FieldError::new(
                    "mode",
                    format!(
                        "Unsupported push mode '{other}'. Expected 'push_only', 'commit_and_push', or 'pull_request'."
                    ),
                )],
            );
        }
    };

    // In stateless `github_api` mode, pushing creates a new remote commit directly from
    // uncommitted SQL mutations, so require `git.commit` alongside `git.push` for every mode.
    let requires_commit_perm = mode != GitSyncMode::PushOnly
        || resolved_transport == EffectiveGitTransport::GithubApi;
    if requires_commit_perm {
        let roles = load_user_roles(&user).await;
        if !roles_allow_any(&user, &roles, GIT_COMMIT_PERMISSIONS, None) {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "git.commit",
                None,
                "Git",
                "commit flat-file changes",
                Some("git"),
            )
            .await);
        }
    }

    if resolved_transport == EffectiveGitTransport::LocalCli {
        let summary = state.git_service.summary(&config.git.branch).await;
        if !summary.is_repo {
            return handle_git_error(
                &request,
                StatusCode::UNPROCESSABLE_ENTITY,
                "not_a_repository",
                vec![FieldError::new("git", "Workspace is not a Git repository.")],
            );
        }
    }

    match Box::pin(automation.dispatch_manual_push(&state, mode, Some(user.id))).await {
        Ok(res) => {
            record_cp_audit(
                &user,
                "cp.git.push",
                None,
                Some(format!(
                    "Manual Git push ({}, mode: {}, run_id: {})",
                    res.status, res.mode, res.run_id
                )),
                None,
                None,
            )
            .await;

            let message = if res.absorbed_by_unique_lock {
                "A Git push is already queued or in progress.".to_owned()
            } else if res.queued {
                "Git push queued in background worker.".to_owned()
            } else if res.status == "pr_opened" {
                "Pushed branch and opened/updated Pull Request.".to_owned()
            } else if res.status == "up_to_date" {
                "Remote branch is already up to date.".to_owned()
            } else {
                "Pushed commits to remote.".to_owned()
            };

            if wants_json_api(&request) {
                let status = if res.queued {
                    StatusCode::ACCEPTED
                } else {
                    StatusCode::OK
                };
                return Ok(json_no_store(
                    status,
                    json!({
                        "ok": true,
                        "runId": res.run_id,
                        "jobId": res.job_id,
                        "status": res.status,
                        "mode": res.mode,
                        "trigger": res.trigger,
                        "queued": res.queued,
                        "absorbedByUniqueLock": res.absorbed_by_unique_lock,
                        "message": message,
                    }),
                ));
            }

            inertia.flash("success", message);
            Ok(Redirect::to(format!("{cp_prefix}/git")).into_response())
        }
        Err(err) => {
            let safe_msg = sanitize_remote_error(&automation, &state, &err);
            record_cp_audit(
                &user,
                "cp.git.push",
                None,
                Some(format!("Manual Git push failed ({}): {}", err.error_code(), safe_msg)),
                None,
                None,
            )
            .await;
            Ok(remote_error_response(
                &request,
                Some(&inertia),
                &cp_prefix,
                &err,
                safe_msg,
            ))
        }
    }
}

/// `POST /cp/git/fetch` — Runs non-interactive `git fetch`, invalidates the cached Git summary,
/// and returns fresh `ahead`/`behind` counts. Gated on `GIT_PUSH_PERMISSIONS`.
pub async fn fetch(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    inertia: Inertia,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();

    if let Err(resp) = enforce_git_rate_limit(
        user.id,
        &request,
        "fetch",
        GIT_FETCH_RATE_LIMIT_RPM,
        &cp_prefix,
        Some(&inertia),
    )
    .await
    {
        return Ok(resp);
    }

    match automation.fetch_remote(&state).await {
        Ok(fetch_result) => {
            let resolved_transport =
                resolve_effective_transport_for_state(&state, &config.git).await;
            let raw_summary = state.git_service.summary(&config.git.branch).await;
            let summary = project_summary(&raw_summary, &config.git, resolved_transport);

            record_cp_audit(
                &user,
                "cp.git.fetch",
                None,
                Some(format!(
                    "Fetched {}/{} (ahead {}, behind {})",
                    fetch_result.remote, fetch_result.branch, fetch_result.ahead, fetch_result.behind
                )),
                None,
                None,
            )
            .await;

            let message = format!(
                "Fetched {}/{} ({} ahead, {} behind).",
                fetch_result.remote, fetch_result.branch, fetch_result.ahead, fetch_result.behind
            );

            if wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "fetch": fetch_result,
                        "summary": summary,
                        "message": message,
                    }),
                ));
            }

            inertia.flash("success", message);
            Ok(Redirect::to(format!("{cp_prefix}/git")).into_response())
        }
        Err(err) => {
            let safe_msg = sanitize_remote_error(&automation, &state, &err);
            record_cp_audit(
                &user,
                "cp.git.fetch",
                None,
                Some(format!("Git fetch failed ({}): {}", err.error_code(), safe_msg)),
                None,
                None,
            )
            .await;
            Ok(remote_error_response(
                &request,
                Some(&inertia),
                &cp_prefix,
                &err,
                safe_msg,
            ))
        }
    }
}

/// `POST /cp/git/conflict/push-branch` — Pushes local `HEAD` to a new `<prefix>conflict-<ulid>`
/// branch and opens a GitHub Pull Request against `git.branch`. Gated on `GIT_PUSH_PERMISSIONS`.
pub async fn conflict_push_branch(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();
    let resolved_transport = resolve_effective_transport_for_state(&state, &config.git).await;

    // In `github_api` mode, conflict branch recovery creates a brand-new remote commit from
    // quarantined SQL mutations, so enforce `git.commit` alongside route-level `git.push`.
    if resolved_transport == EffectiveGitTransport::GithubApi {
        let roles = load_user_roles(&user).await;
        if !roles_allow_any(&user, &roles, GIT_COMMIT_PERMISSIONS, None) {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "git.commit",
                None,
                "Git",
                "commit flat-file changes",
                Some("git"),
            )
            .await);
        }
    }

    if let Err(resp) = enforce_git_rate_limit(
        user.id,
        &request,
        "push",
        GIT_PUSH_RATE_LIMIT_RPM,
        &cp_prefix,
        Some(&inertia),
    )
    .await
    {
        return Ok(resp);
    }

    let payload: ConflictPushBranchPayload = read_optional_json_payload(&mut request).await?;

    let mut conflicted_files: Vec<String> = Vec::new();
    let mut matched_run = false;
    if let Some(raw_id) = payload
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64)
        && let Ok(Some(run)) = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(raw_id))
            .first()
            .await
    {
        matched_run = true;
        conflicted_files = parse_conflicted_files(run.conflicted_files.as_deref());
    }

    // Only fall back when no explicit `run_id` was matched, and only if the latest push-capable
    // run is currently in `"conflict"` (never pull unrelated files from an older resolved conflict).
    if !matched_run
        && let Ok(Some(latest_push)) = GitSyncRun::query()
            .filter(GitSyncRun::mode.ne("commit_only"))
            .order_by(GitSyncRun::id.desc())
            .first()
            .await
        && latest_push.status == "conflict"
    {
        conflicted_files = parse_conflicted_files(latest_push.conflicted_files.as_deref());
    }

    let clean_reason: Option<String> = payload
        .reason
        .as_deref()
        .map(|raw| {
            raw.chars()
                .filter(|&c| !c.is_control())
                .collect::<String>()
                .trim()
                .chars()
                .take(500)
                .collect::<String>()
        })
        .filter(|s| !s.is_empty());

    match automation
        .push_conflict_branch_and_open_pr(
            &state,
            &conflicted_files,
            clean_reason.as_deref(),
            Some(user.id),
        )
        .await
    {
        Ok(report) => {
            record_cp_audit(
                &user,
                "cp.git.conflict.push_branch",
                None,
                Some(format!(
                    "Pushed conflict recovery branch '{}' (run_id: {}, pr: {})",
                    report.branch,
                    report.run_id,
                    report.pr_url.as_deref().unwrap_or("none")
                )),
                None,
                report.commit_hash.clone(),
            )
            .await;

            let message = if report.status == "up_to_date" {
                "No pending changes to push to a recovery branch.".to_owned()
            } else {
                match report.pr_number {
                    Some(num) => format!(
                        "Pushed branch '{}' and opened Pull Request #{num}.",
                        report.branch
                    ),
                    None => format!("Pushed conflict recovery branch '{}'.", report.branch),
                }
            };

            if wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "report": report,
                        "runId": report.run_id,
                        "branch": report.branch,
                        "targetBranch": report.target_branch,
                        "prUrl": report.pr_url,
                        "prNumber": report.pr_number,
                        "message": message,
                    }),
                ));
            }

            inertia.flash("success", message);
            Ok(Redirect::to(format!("{cp_prefix}/git")).into_response())
        }
        Err(err) => {
            let safe_msg = sanitize_remote_error(&automation, &state, &err);
            record_cp_audit(
                &user,
                "cp.git.conflict.push_branch",
                None,
                Some(format!(
                    "Conflict recovery branch push failed ({}): {}",
                    err.error_code(),
                    safe_msg
                )),
                None,
                None,
            )
            .await;
            Ok(remote_error_response(
                &request,
                Some(&inertia),
                &cp_prefix,
                &err,
                safe_msg,
            ))
        }
    }
}

/// `POST /cp/git/sync/{run_id}/retry` — Retries a failed or conflicted Git sync run.
/// Gated on `GIT_PUSH_PERMISSIONS`.
pub async fn retry_sync(
    Authenticated(user): Authenticated<User>,
    Params(run_id): Params<String>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    inertia: Inertia,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();

    if let Err(resp) = enforce_git_rate_limit(
        user.id,
        &request,
        "push",
        GIT_PUSH_RATE_LIMIT_RPM,
        &cp_prefix,
        Some(&inertia),
    )
    .await
    {
        return Ok(resp);
    }

    let clean_run_id = run_id.trim();
    if clean_run_id.is_empty()
        || clean_run_id.len() > 64
        || !clean_run_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Ok(not_found_response(&request, "Git sync run not found."));
    }

    let Some(existing) = GitSyncRun::query()
        .filter(GitSyncRun::run_id.eq(clean_run_id))
        .first()
        .await?
    else {
        return Ok(not_found_response(&request, "Git sync run not found."));
    };

    if !matches!(existing.status.as_str(), "failed" | "conflict") {
        let msg = format!(
            "Sync run '{}' has status '{}' and cannot be retried.",
            existing.run_id, existing.status
        );
        if wants_json_api(&request) {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "ok": false,
                    "error": "run_not_retryable",
                    "message": msg,
                }),
            ));
        }
        inertia.flash("error", msg);
        return Ok(Redirect::to(format!("{cp_prefix}/git"))
            .status(StatusCode::SEE_OTHER)
            .into_response());
    }

    let orig_mode = GitSyncMode::from_str_lossy(&existing.mode);
    let roles = load_user_roles(&user).await;
    let can_commit = roles_allow_any(&user, &roles, GIT_COMMIT_PERMISSIONS, None);
    let git_cfg = state.content_store.config().git.clone();
    let configured_push_mode = git_cfg.push_mode;
    let resolved_transport = resolve_effective_transport_for_state(&state, &git_cfg).await;

    // In stateless `github_api` mode, retrying a push commits pending SQL mutations directly to
    // GitHub; fail closed unless the caller holds `git.commit` as well as `git.push`.
    if resolved_transport == EffectiveGitTransport::GithubApi && !can_commit {
        return Ok(forbidden_response(
            &user,
            &request,
            &cp_prefix,
            "git.commit",
            None,
            "Git",
            "commit flat-file changes",
            Some("git"),
        )
        .await);
    }

    // In `github_api` mode, quarantined `RebaseConflict` mutations are skipped by normal pushes;
    // fail closed directing the operator to conflict-branch PR recovery instead of running a no-op
    // `up_to_date` push that would mask the unresolved conflict.
    if resolved_transport == EffectiveGitTransport::GithubApi
        && existing.status == "conflict"
        && existing.error_code.as_deref() == Some("rebase_conflict")
        && load_active_quarantined_conflict_info().await.is_some()
    {
        let msg = "Conflicting GitHub API edits are quarantined; use 'Push to branch & open PR' to resolve the conflict without overwriting remote commits.";
        if wants_json_api(&request) {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "ok": false,
                    "error": "rebase_conflict_requires_pr",
                    "message": msg,
                }),
            ));
        }
        inertia.flash("error", msg);
        return Ok(Redirect::to(format!("{cp_prefix}/git"))
            .status(StatusCode::SEE_OTHER)
            .into_response());
    }

    let retry_mode = match orig_mode {
        GitSyncMode::CommitOnly if !can_commit => {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "git.commit",
                None,
                "Git",
                "commit flat-file changes",
                Some("git"),
            )
            .await);
        }
        // Never silently downgrade a failed `pull_request` run to a direct push to `main` when
        // `git.push_mode` is `Direct`; fail closed requiring `git.commit` (consistent with `push`).
        GitSyncMode::PullRequest
            if !can_commit && configured_push_mode != stoke_core::config::GitPushMode::PullRequest =>
        {
            return Ok(forbidden_response(
                &user,
                &request,
                &cp_prefix,
                "git.commit",
                None,
                "Git",
                "retry pull-request sync",
                Some("git"),
            )
            .await);
        }
        GitSyncMode::CommitAndPush | GitSyncMode::PullRequest if !can_commit => {
            GitSyncMode::PushOnly
        }
        other => other,
    };

    match automation
        .dispatch_manual_push(&state, retry_mode, Some(user.id))
        .await
    {
        Ok(res) => {
            record_cp_audit(
                &user,
                "cp.git.sync.retry",
                None,
                Some(format!(
                    "Retried Git sync run {} -> {} (status: {})",
                    existing.run_id, res.run_id, res.status
                )),
                None,
                None,
            )
            .await;

            let message = if res.queued {
                "Retry queued in background worker.".to_owned()
            } else {
                format!("Retry finished with status '{}'.", res.status)
            };

            if wants_json_api(&request) {
                let status = if res.queued {
                    StatusCode::ACCEPTED
                } else {
                    StatusCode::OK
                };
                return Ok(json_no_store(
                    status,
                    json!({
                        "ok": true,
                        "retriedRunId": existing.run_id,
                        "runId": res.run_id,
                        "jobId": res.job_id,
                        "status": res.status,
                        "mode": res.mode,
                        "queued": res.queued,
                        "absorbedByUniqueLock": res.absorbed_by_unique_lock,
                        "message": message,
                    }),
                ));
            }

            inertia.flash("success", message);
            Ok(Redirect::to(format!("{cp_prefix}/git")).into_response())
        }
        Err(err) => {
            let safe_msg = sanitize_remote_error(&automation, &state, &err);
            record_cp_audit(
                &user,
                "cp.git.sync.retry",
                None,
                Some(format!(
                    "Retry for sync run {} failed ({}): {}",
                    existing.run_id,
                    err.error_code(),
                    safe_msg
                )),
                None,
                None,
            )
            .await;
            Ok(remote_error_response(
                &request,
                Some(&inertia),
                &cp_prefix,
                &err,
                safe_msg,
            ))
        }
    }
}

/// `POST /cp/git/test-connection` — Secret-free diagnostic testing Git remote reachability and
/// GitHub repository push permissions. Gated on `GIT_MANAGE_PERMISSIONS`.
pub async fn test_connection(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    automation: Inject<GitAutomationService>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    if let Err(resp) = enforce_git_rate_limit(
        user.id,
        &request,
        "test-connection",
        GIT_TEST_CONNECTION_RATE_LIMIT_RPM,
        &cp_prefix,
        None,
    )
    .await
    {
        return Ok(resp);
    }

    match automation.test_remote_connection(&state).await {
        Ok(result) => {
            record_cp_audit(
                &user,
                "cp.git.test_connection",
                None,
                Some(format!(
                    "Tested Git remote '{}' (ok={}, auth={})",
                    result.remote, result.ok, result.auth_method
                )),
                None,
                None,
            )
            .await;

            Ok(json_no_store(
                StatusCode::OK,
                json!({
                    "ok": result.ok,
                    "result": result,
                    "message": result.message,
                }),
            ))
        }
        Err(err) => {
            let safe_msg = sanitize_remote_error(&automation, &state, &err);
            record_cp_audit(
                &user,
                "cp.git.test_connection",
                None,
                Some(format!(
                    "Git remote connection test failed ({}): {}",
                    err.error_code(),
                    safe_msg
                )),
                None,
                None,
            )
            .await;

            Ok(remote_error_response(
                &request,
                None,
                &cp_prefix,
                &err,
                safe_msg,
            ))
        }
    }
}

fn handle_git_error(
    request: &Request,
    status: StatusCode,
    code: &str,
    errors: Vec<FieldError>,
) -> laravel::Result<Response> {
    if wants_json_api(request) {
        let mut map: HashMap<String, Value> = HashMap::new();
        for e in &errors {
            map.insert(e.field_path.clone(), Value::String(e.message.clone()));
        }
        let message = errors
            .first()
            .map_or_else(|| "Git operation failed.".to_owned(), |e| e.message.clone());
        return Ok(json_no_store(
            status,
            json!({
                "ok": false,
                "error": code,
                "message": message,
                "errors": map,
            }),
        ));
    }

    Err(to_invalid_input(&errors, None).into())
}
