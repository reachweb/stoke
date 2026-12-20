//! Control Panel Git Status, Diff & Safe Commit Handlers (`T5.6`, Paraframe `frame:up1fxjped7`).
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + RBAC `RequirePermission`):
//! - `GET  /cp/git` — Git workspace summary + allowlisted changed files, with `initialDiff`
//!   and recent `commits` loaded via `inertia::defer` for instant navigation
//! - `GET  /cp/git/diff` — On-demand structured hunk & unified diff for a single allowlisted file
//! - `POST /cp/git/commit` — Hardened non-interactive commit of selected allowlisted flat files
//!   attributed to the authenticated editor (`Name <email>`)

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::header::{CACHE_CONTROL, PRAGMA, HeaderValue};
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{self, Inertia, props};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_git::{
    ChangedFile, CommitRecord, DEFAULT_LOG_LIMIT, FileDiff, GitAuthor, GitError, GitSummary,
    validate_allowlisted_path,
};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::compat::workflow::jiff_to_chrono;
use crate::http::errors::report_and_public_message;
use crate::http::handlers::cp::entries::{
    format_relative_time, json_no_store, load_user_roles, parse_query_map, read_json_payload,
    record_cp_audit, roles_allow_any, wants_json_api,
};
use crate::http::handlers::cp::shared::initials_for_name;
use crate::models::{AuditLog, McpToken, User};
use crate::state::AppState;

/// Permissions authorizing read access to `/cp/git` and `/cp/git/diff`.
pub const GIT_VIEW_PERMISSIONS: &[&str] = &["git.view", "git.commit", "git.manage", "settings.manage"];

/// Permissions authorizing commits via `POST /cp/git/commit`.
pub const GIT_COMMIT_PERMISSIONS: &[&str] = &["git.commit", "git.manage", "settings.manage"];

// =============================================================================
// Wire DTOs
// =============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSummaryDto {
    pub is_repo: bool,
    pub enabled: bool,
    pub auto_commit: bool,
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
}

// =============================================================================
// Projection & Helper Functions
// =============================================================================

fn category_label(cat: &str) -> &'static str {
    match cat {
        "content" => "Content",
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

fn project_summary(summary: &GitSummary, enabled: bool, auto_commit: bool) -> GitSummaryDto {
    let now = Utc::now();
    GitSummaryDto {
        is_repo: summary.is_repo,
        enabled: enabled || summary.is_repo,
        auto_commit,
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

// =============================================================================
// HTTP Handlers
// =============================================================================

/// `GET /cp/git` — Control Panel Git Status, Diff & Commit Viewer (`frame:up1fxjped7`).
///
/// Heavy diff (`initialDiff`) and commit history (`commits`) payloads use `inertia::defer`
/// so initial page navigation stays instantaneous even on large repositories.
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let git_cfg = config.git.clone();

    let roles = load_user_roles(&user).await;
    let can_commit = roles_allow_any(&user, &roles, GIT_COMMIT_PERMISSIONS, None);

    let raw_summary = state.git_service.summary(&git_cfg.branch).await;
    let summary = project_summary(&raw_summary, git_cfg.enabled, git_cfg.auto_commit);

    let (changes, first_path) = if raw_summary.is_repo {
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

    if wants_json_api(&request) {
        let initial_diff: Option<FileDiff> = match first_path.as_deref() {
            Some(path) => state.git_service.diff_file(path).await.ok(),
            None => None,
        };
        let commits = if raw_summary.is_repo {
            state
                .git_service
                .log(DEFAULT_LOG_LIMIT)
                .await
                .map(project_commits)
                .unwrap_or_default()
        } else {
            Vec::new()
        };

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
                "commitUrl": commit_url,
                "diffUrl": diff_url,
            }),
        ));
    }

    let git_for_diff = Arc::clone(&state.git_service);
    let initial_diff_path = first_path;
    let initial_diff_prop = inertia::defer(async move || -> Option<FileDiff> {
        let path = initial_diff_path?;
        git_for_diff.diff_file(&path).await.ok()
    });

    let git_for_log = Arc::clone(&state.git_service);
    let is_repo = raw_summary.is_repo;
    let commits_prop = inertia::defer(async move || -> Vec<GitCommitRowDto> {
        if !is_repo {
            return Vec::new();
        }
        git_for_log
            .log(DEFAULT_LOG_LIMIT)
            .await
            .map(project_commits)
            .unwrap_or_default()
    });

    let mut resp = render_cp(
        "Git/Index",
        props! {
            summary,
            changes,
            initialDiff => initial_diff_prop,
            commits => commits_prop,
            suggestedCommitMessage => suggested_message,
            committer,
            canCommit => can_commit,
            commitUrl => commit_url,
            diffUrl => diff_url,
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

    if let Err(err) = validate_allowlisted_path(state.root(), raw_path) {
        return match err {
            GitError::DisallowedPath { reason, .. } => Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "disallowed_path",
                    "message": reason,
                }),
            )),
            GitError::NotARepository { .. } => Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "not_a_repository",
                    "message": "Workspace is not a Git repository.",
                }),
            )),
            other => Err(other.into()),
        };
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
/// author attribution (`Name <email>`).
pub async fn commit(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.content_store.config().brand.cp_prefix.clone();
    let cp_prefix_clean = cp_prefix.trim_end_matches('/');

    let payload: CommitPayload = read_json_payload(&mut request).await?;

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

            let flash_msg = format!(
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

            if wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "commit": result,
                        "message": flash_msg,
                    }),
                ));
            }

            inertia.flash("success", flash_msg);
            Ok(Redirect::to(format!("{cp_prefix_clean}/git")).into_response())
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
            handle_git_error(
                &request,
                StatusCode::INTERNAL_SERVER_ERROR,
                "git_commit_failed",
                vec![FieldError::new("commit", safe_message)],
            )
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
            .map_or_else(|| "Git commit failed.".to_owned(), |e| e.message.clone());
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
