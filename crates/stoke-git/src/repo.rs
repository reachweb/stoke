//! Core Git repository inspection (`gix 0.91`) and hardened non-interactive `git` CLI
//! commit execution (`T5.6`, `R5.1 §3`).

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use gix::bstr::ByteSlice as _;
use gix::diff::blob::{Algorithm, InternedInput, diff_with_slider_heuristics};
use gix::revision::walk::{CommitTimeOrder, Sorting};
use gix::status::{Item as StatusItem, UntrackedFiles};
use serde::{Deserialize, Serialize};
use stoke_core::config::{GitConfig, StokeConfig};
use stoke_core::fs::SafePath;
use thiserror::Error;
use tokio::process::Command;
use tokio::sync::Mutex;

/// Maximum per-file input size (1 MiB) inspected when generating text diffs.
pub const MAX_DIFF_BYTES: usize = 1_048_576;

/// Prefix length inspected for NUL bytes to detect binary files.
const BINARY_PROBE_BYTES: usize = 8 * 1024;

/// Maximum sanitized commit message length in bytes.
pub const MAX_COMMIT_MESSAGE_BYTES: usize = 4_096;

/// Maximum sanitized author name or email length in characters.
const MAX_AUTHOR_FIELD_CHARS: usize = 128;

/// Default maximum commit history entries returned by [`GitService::log`].
pub const DEFAULT_LOG_LIMIT: usize = 25;

/// Hard upper bound on commit history entries returned by [`GitService::log`].
pub const MAX_LOG_LIMIT: usize = 100;

/// Maximum commits walked when computing ahead/behind counts against upstream.
const MAX_AHEAD_BEHIND_WALK: usize = 500;

/// Hard timeout enforced on each non-interactive `git` CLI subprocess invocation.
const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum retry attempts when `.git/index.lock` is transiently held by another process.
pub const INDEX_LOCK_MAX_ATTEMPTS: usize = 5;

/// Exponential backoff delays (in milliseconds) between `.git/index.lock` retries.
const INDEX_LOCK_BACKOFF_MS: [u64; INDEX_LOCK_MAX_ATTEMPTS] = [50, 100, 200, 400, 800];

/// Number of context lines included around diff hunks.
const DIFF_CONTEXT_LINES: usize = 3;

/// Maximum number of paths accepted in a single `stage_and_commit` call.
pub const MAX_STAGE_PATHS: usize = 500;

/// Relative directory prefixes permitted for CP Git status, diffing, staging, and commits.
pub const ALLOWED_PREFIXES: &[&str] = &[
    "content/",
    "blueprints/",
    "fieldsets/",
    "blocks/",
    "templates/",
    "config/",
];

/// Sensitive filename extensions blocked unconditionally across all paths.
const BLOCKED_EXTENSIONS: &[&str] = &[
    ".sqlite",
    ".sqlite3",
    ".sqlite-wal",
    ".sqlite-shm",
    ".db",
    ".pem",
    ".key",
];

/// Sensitive top-level directory prefixes blocked unconditionally.
const BLOCKED_PREFIXES: &[&str] = &[
    ".git/",
    "storage/",
    "node_modules/",
    "target/",
    "public/build/",
    "public/vendor/stoke-cp/",
];

// =============================================================================
// Error Types
// =============================================================================

/// Errors returned by [`GitService`] read or write operations.
#[derive(Debug, Error)]
pub enum GitError {
    /// Target workspace root is not a Git repository (no parent climb performed).
    #[error("workspace root '{root}' is not a Git repository")]
    NotARepository { root: PathBuf },

    /// Requested path violated allowlist, blocklist, symlink, traversal, or argument guards.
    #[error("path '{path}' is not permitted for Git operations: {reason}")]
    DisallowedPath { path: String, reason: String },

    /// No allowlisted paths were selected for commit.
    #[error("at least one allowlisted file path must be selected to commit")]
    EmptyPathSelection,

    /// Commit message was empty or invalid.
    #[error("commit message is invalid: {reason}")]
    InvalidCommitMessage { reason: String },

    /// Nothing changed in the selected paths relative to HEAD.
    #[error("nothing to commit for the selected paths")]
    NothingToCommit,

    /// `.git/index.lock` remained locked across all bounded retry attempts.
    #[error(
        "Git index lock '{path}' remained busy after {attempts} attempts; wait for any external Git command to finish and retry"
    )]
    IndexLocked { path: String, attempts: usize },

    /// Non-interactive `git` subprocess exceeded its execution timeout.
    #[error("git {subcommand} timed out after {timeout_secs}s")]
    CommandTimeout {
        subcommand: String,
        timeout_secs: u64,
    },

    /// Non-interactive `git` subprocess exited with a non-zero status.
    #[error("git {subcommand} failed: {stderr}")]
    CommandFailed { subcommand: String, stderr: String },

    /// Pure-Rust `gix` read operation failed.
    #[error("Git repository read error: {message}")]
    Gix { message: String },

    /// Underlying filesystem or process spawn I/O error.
    #[error("Git I/O error: {0}")]
    Io(#[from] std::io::Error),
}

// =============================================================================
// Public Domain DTOs
// =============================================================================

/// Author identity attributed to a Stoke Git commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitAuthor {
    pub name: String,
    pub email: String,
}

impl GitAuthor {
    /// Creates a new [`GitAuthor`].
    #[must_use]
    pub fn new(name: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            email: email.into(),
        }
    }

    /// Canonical default attribution for Control Panel / system commits.
    #[must_use]
    pub fn stoke_default() -> Self {
        Self::new("Stoke CMS", "cms@stoke.local")
    }

    /// Canonical attribution for MCP agent auto-commits.
    #[must_use]
    pub fn mcp_agent(actor_label: Option<&str>) -> Self {
        let name = actor_label
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Stoke MCP Agent");
        Self::new(name, "mcp@stoke.local")
    }

    /// Sanitizes author name and email, stripping control chars, newlines, and angle brackets.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let clean_name = sanitize_author_field(&self.name);
        let clean_email = sanitize_author_field(&self.email);
        Self {
            name: if clean_name.is_empty() {
                "Stoke CMS".to_owned()
            } else {
                clean_name
            },
            email: if clean_email.is_empty() || !clean_email.contains('@') {
                "cms@stoke.local".to_owned()
            } else {
                clean_email
            },
        }
    }
}

/// Fast repository status summary for the CP Studio Rail & Git header.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSummary {
    pub is_repo: bool,
    pub branch: String,
    pub detached: bool,
    pub unborn: bool,
    pub ahead: usize,
    pub behind: usize,
    pub has_upstream: bool,
    pub changed_count: usize,
    pub last_commit_at: Option<DateTime<Utc>>,
    pub last_commit_author: Option<String>,
    pub synced_label: String,
}

impl GitSummary {
    /// Fallback summary when the workspace is not a Git repository.
    #[must_use]
    pub fn not_a_repo(default_branch: &str) -> Self {
        Self {
            is_repo: false,
            branch: if default_branch.trim().is_empty() {
                "main".to_owned()
            } else {
                default_branch.trim().to_owned()
            },
            detached: false,
            unborn: false,
            ahead: 0,
            behind: 0,
            has_upstream: false,
            changed_count: 0,
            last_commit_at: None,
            last_commit_author: None,
            synced_label: "local files".to_owned(),
        }
    }
}

/// Whole-repository working-tree cleanliness snapshot used by CLI pre-flight checks (`stoke upgrade`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingTreeStatus {
    /// `true` when the workspace root itself is a Git repository.
    pub is_repo: bool,
    /// Current branch name (or detached/unborn label) when `is_repo` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// `true` when any tracked or non-ignored untracked file has uncommitted changes.
    pub dirty: bool,
    /// Total number of uncommitted working-tree or index paths across the repository.
    pub changed_count: usize,
    /// Up to 10 sample uncommitted relative paths in deterministic order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sample_paths: Vec<String>,
}

/// Kind of working-tree / index change detected on an allowlisted file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

impl FileChangeStatus {
    /// Short single-letter badge matching Git porcelain & Paraframe `frame:up1fxjped7`.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
            Self::Renamed => "R",
        }
    }
}

/// Single allowlisted modified/added/deleted file in the workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    pub status: FileChangeStatus,
    pub status_code: String,
    pub category: String,
    pub staged: bool,
    pub unstaged: bool,
    pub additions: usize,
    pub deletions: usize,
    pub is_binary: bool,
}

/// Classification of a single line inside a [`DiffHunk`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

/// Single diff line with 1-based old/new line numbers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub content: String,
}

/// Contiguous unified diff hunk with `@@ -a,b +c,d @@` header and lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffHunk {
    pub header: String,
    pub old_start: usize,
    pub old_lines: usize,
    pub new_start: usize,
    pub new_lines: usize,
    pub lines: Vec<DiffLine>,
}

/// Structured and unified diff of a single allowlisted file against `HEAD`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub status: FileChangeStatus,
    pub status_code: String,
    pub is_binary: bool,
    pub truncated: bool,
    pub additions: usize,
    pub deletions: usize,
    pub hunks: Vec<DiffHunk>,
    pub unified: String,
}

/// Single commit entry in repository history (`git log`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitRecord {
    pub hash: String,
    pub short_hash: String,
    pub summary: String,
    pub body: Option<String>,
    pub author_name: String,
    pub author_email: String,
    pub committed_at: DateTime<Utc>,
    pub is_unpushed: bool,
    pub changed_files: Vec<String>,
}

/// Receipt returned after a successful hardened `stage_and_commit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitResult {
    pub hash: String,
    pub short_hash: String,
    pub summary: String,
    pub branch: String,
    pub author_name: String,
    pub author_email: String,
    pub committed_files: Vec<String>,
}

/// Transport protocol classified from a configured Git remote URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitRemoteProtocol {
    Https,
    Ssh,
    /// Local filesystem or `file://` remote (rejected in production; test-only).
    Local,
    /// Any other scheme (`http://`, `git://`, `ext::`, etc.) — always rejected.
    Unsupported,
}

/// Parsed GitHub `owner/repo` pair extracted from a remote URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRepoSlug {
    pub owner: String,
    pub repo: String,
}

impl GitHubRepoSlug {
    /// Returns `"owner/repo"`.
    #[must_use]
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }
}

/// Pure-Rust `gix` inspection snapshot of a configured Git remote.
///
/// Any embedded credentials (`https://user:pass@host/...`) are stripped from `url` and flagged
/// via `has_embedded_credentials: true` so callers fail closed without ever leaking secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemoteInfo {
    pub name: String,
    pub url: String,
    pub protocol: GitRemoteProtocol,
    pub host: Option<String>,
    pub path: Option<String>,
    pub has_embedded_credentials: bool,
    pub upstream_ref: Option<String>,
    pub github_repo: Option<GitHubRepoSlug>,
    pub is_github_com: bool,
}

// =============================================================================
// Path Validation (Strict Allowlist + Hard Blocklist + Symlink Rejection)
// =============================================================================

/// Returns the display category (`media`, `content`, `blueprints`, `fieldsets`, `blocks`,
/// `templates`, `config`) for an allowlisted relative POSIX path.
#[must_use]
pub fn category_for_path(rel_path: &str) -> &'static str {
    category_for_path_with_media(rel_path, None)
}

/// Returns the display category for an allowlisted relative POSIX path, classifying files under
/// an active configured `media_prefix` as `"media"`.
#[must_use]
pub fn category_for_path_with_media(rel_path: &str, media_prefix: Option<&str>) -> &'static str {
    if media_prefix.is_some_and(|prefix| !prefix.is_empty() && rel_path.starts_with(prefix)) {
        "media"
    } else if rel_path.starts_with("content/") {
        "content"
    } else if rel_path.starts_with("blueprints/") {
        "blueprints"
    } else if rel_path.starts_with("fieldsets/") {
        "fieldsets"
    } else if rel_path.starts_with("blocks/") {
        "blocks"
    } else if rel_path.starts_with("templates/") {
        "templates"
    } else if rel_path.starts_with("config/") {
        "config"
    } else {
        "other"
    }
}

/// Directories that a configured local media folder may never equal, reside inside, or contain
/// as an ancestor (prevents exposing Git internals, SQLite databases, caches, logs, private
/// storage, or compiled frontend artifacts).
const SENSITIVE_MEDIA_OVERLAP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "public/build",
    "public/vendor/stoke-cp",
    "storage/backups",
    "storage/cache",
    "storage/logs",
    "storage/framework",
    "storage/app/private",
];

fn dir_paths_overlap(a_lower: &str, b_lower: &str) -> bool {
    a_lower == b_lower
        || a_lower
            .strip_prefix(b_lower)
            .is_some_and(|rest| rest.starts_with('/'))
        || b_lower
            .strip_prefix(a_lower)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn normalize_repo_relative_dir(
    repo_root: &Path,
    canonical_repo: &Path,
    raw: &str,
) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }

    let rel_candidate = if Path::new(trimmed).is_absolute() {
        let mut clean_abs = PathBuf::new();
        for comp in Path::new(trimmed).components() {
            match comp {
                Component::RootDir | Component::Normal(_) => clean_abs.push(comp.as_os_str()),
                Component::CurDir => {}
                Component::ParentDir | Component::Prefix(_) => return None,
            }
        }
        let stripped = clean_abs
            .strip_prefix(canonical_repo)
            .or_else(|_| clean_abs.strip_prefix(repo_root))
            .ok()?;
        stripped.to_string_lossy().replace('\\', "/")
    } else {
        trimmed.to_owned()
    };

    let mut segments: Vec<&str> = Vec::new();
    for comp in Path::new(&rel_candidate).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty()
                    || s.contains(':')
                    || s.contains('*')
                    || s.contains('?')
                    || s.contains('[')
                    || s.contains(']')
                {
                    return None;
                }
                segments.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    if segments.is_empty() || segments[0].starts_with('-') {
        return None;
    }

    Some(segments.join("/"))
}

/// Resolves a safe, repo-relative POSIX media directory prefix (with trailing `/`, e.g.
/// `"storage/app/public/assets/"`) from `config`, or returns `None` when:
///
/// - `config.git.track_media` is `false`,
/// - the active default disk is non-local (e.g. `driver: s3`),
/// - the configured local media folder is outside `repo_root`, contains traversal, wildcards,
///   or symlinks, or is set so broadly that it would expose the database, cache, logs, private
///   storage, or other blocked directories.
#[must_use]
pub fn resolve_allowed_media_prefix(repo_root: &Path, config: &StokeConfig) -> Option<String> {
    if !config.git.track_media {
        return None;
    }

    let raw_root = config.storage.active_local_asset_root()?;
    let canonical_repo = fs::canonicalize(repo_root).ok()?;
    if !canonical_repo.is_dir() {
        return None;
    }

    let normalized = normalize_repo_relative_dir(repo_root, &canonical_repo, raw_root)?;
    let lower = normalized.to_ascii_lowercase();

    for seg in normalized.split('/') {
        if seg.starts_with('.') {
            return None;
        }
    }

    if BLOCKED_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        return None;
    }

    // Never allow `storage/` as a whole (exposes `storage/stoke.sqlite`, caches, and logs) or any
    // folder equal to, inside, or broader than sensitive operational directories.
    if lower == "storage"
        || SENSITIVE_MEDIA_OVERLAP_DIRS
            .iter()
            .any(|sensitive| dir_paths_overlap(&lower, sensitive))
    {
        return None;
    }

    // Reject overlap with the configured image or HTML cache directories as well.
    for cache_dir in [
        config.storage.image_cache_dir.as_str(),
        config.storage.html_cache_dir.as_str(),
    ] {
        if let Some(norm_cache) =
            normalize_repo_relative_dir(repo_root, &canonical_repo, cache_dir)
            && dir_paths_overlap(&lower, &norm_cache.to_ascii_lowercase())
        {
            return None;
        }
    }

    // Reject symlinks or regular files anywhere along the media directory component chain.
    let mut current = canonical_repo.clone();
    for segment in normalized.split('/') {
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return None;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(_) => return None,
        }
    }

    // Defense-in-depth through SafePath containment, returning the canonical on-disk casing
    // (`safe_rel`) so case-insensitive filesystems match paths reported by `gix` and `git`.
    let safe = SafePath::resolve(&canonical_repo, &normalized).ok()?;
    let safe_rel = safe.relative().to_string_lossy().replace('\\', "/");
    if safe_rel.to_lowercase() != lower {
        return None;
    }

    Some(format!("{safe_rel}/"))
}

/// Checks purely lexical allowlist/blocklist rules for a repository-relative POSIX path.
///
/// Used when filtering `gix` status/log entries before exposing them in the Control Panel.
#[must_use]
pub fn is_allowlisted_display_path(raw_path: &str) -> bool {
    normalize_and_check_lexical_with_media(raw_path, None).is_ok()
}

/// Checks purely lexical allowlist/blocklist rules for a repository-relative POSIX path,
/// optionally permitting files under a validated `media_prefix` (e.g. `"storage/app/public/assets/"`).
#[must_use]
pub fn is_allowlisted_display_path_with_media(raw_path: &str, media_prefix: Option<&str>) -> bool {
    normalize_and_check_lexical_with_media(raw_path, media_prefix).is_ok()
}

/// Lexically validates a relative path against all Stoke Git allowlist and blocklist rules,
/// optionally allowing files under a pre-validated local `media_prefix` while preserving every
/// sensitive-file, `.env*`, `.git`, and non-media `storage/` block.
fn normalize_and_check_lexical_with_media(
    raw_path: &str,
    media_prefix: Option<&str>,
) -> Result<String, GitError> {
    if raw_path.is_empty() {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "path must not be empty".to_owned(),
        });
    }
    if raw_path.contains('\0') {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "path must not contain NUL bytes".to_owned(),
        });
    }
    if raw_path.chars().any(char::is_control) {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "path must not contain control characters".to_owned(),
        });
    }
    if raw_path.contains('\\') {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "backslashes are not permitted in Git paths".to_owned(),
        });
    }
    if raw_path.starts_with('/') || Path::new(raw_path).is_absolute() {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "absolute paths are forbidden".to_owned(),
        });
    }
    if raw_path.starts_with('-') {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "dash-prefixed paths are forbidden".to_owned(),
        });
    }

    let mut segments: Vec<&str> = Vec::new();
    for component in Path::new(raw_path).components() {
        match component {
            Component::Normal(seg) => {
                let Some(s) = seg.to_str() else {
                    return Err(GitError::DisallowedPath {
                        path: raw_path.to_owned(),
                        reason: "path must be valid UTF-8".to_owned(),
                    });
                };
                if s.is_empty()
                    || s.contains(':')
                    || s.contains('*')
                    || s.contains('?')
                    || s.contains('[')
                    || s.contains(']')
                {
                    return Err(GitError::DisallowedPath {
                        path: raw_path.to_owned(),
                        reason: "path contains invalid segment, drive prefix, or Git pathspec wildcard".to_owned(),
                    });
                }
                segments.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(GitError::DisallowedPath {
                    path: raw_path.to_owned(),
                    reason: "parent directory traversal ('..') is forbidden".to_owned(),
                });
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(GitError::DisallowedPath {
                    path: raw_path.to_owned(),
                    reason: "absolute or prefixed paths are forbidden".to_owned(),
                });
            }
        }
    }

    if segments.is_empty() {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "path normalized to empty".to_owned(),
        });
    }

    if segments[0].starts_with('-') {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "dash-prefixed path components are forbidden".to_owned(),
        });
    }

    let normalized = segments.join("/");
    let lower = normalized.to_ascii_lowercase();
    let in_allowed_media = media_prefix
        .filter(|prefix| !prefix.is_empty() && prefix.ends_with('/'))
        .is_some_and(|prefix| normalized.starts_with(prefix));

    // 1. Hard blocklist: forbidden directories, `.git`, `.env*`, and sensitive extensions.
    //    `storage/` remains blocked for every path outside the validated local media folder.
    for blocked_prefix in BLOCKED_PREFIXES {
        if *blocked_prefix == "storage/" && in_allowed_media {
            continue;
        }
        if lower == blocked_prefix.trim_end_matches('/') || lower.starts_with(blocked_prefix) {
            return Err(GitError::DisallowedPath {
                path: raw_path.to_owned(),
                reason: format!("path falls under blocked directory '{blocked_prefix}'"),
            });
        }
    }

    for seg in &segments {
        let seg_lower = seg.to_ascii_lowercase();
        if seg_lower == ".git" {
            return Err(GitError::DisallowedPath {
                path: raw_path.to_owned(),
                reason: "'.git' internals cannot be staged or inspected".to_owned(),
            });
        }
        if seg_lower == ".env" || seg_lower.starts_with(".env.") {
            return Err(GitError::DisallowedPath {
                path: raw_path.to_owned(),
                reason: "environment secret files ('.env*') are strictly blocked".to_owned(),
            });
        }
    }

    for ext in BLOCKED_EXTENSIONS {
        if lower.ends_with(ext) {
            return Err(GitError::DisallowedPath {
                path: raw_path.to_owned(),
                reason: format!("sensitive file extension '{ext}' is strictly blocked"),
            });
        }
    }

    // 2. Explicit allowlist: only flat-file CMS directories (and the validated local media folder)
    //    may be staged/diffed.
    if !in_allowed_media
        && !ALLOWED_PREFIXES
            .iter()
            .any(|prefix| normalized.starts_with(prefix))
    {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: format!(
                "path must reside under one of: {}",
                ALLOWED_PREFIXES.join(", ")
            ),
        });
    }

    Ok(normalized)
}

/// Lexically validates and normalizes `raw_path` against Stoke's Git allowlist and blocklist
/// without touching the host filesystem (used by pure-HTTPS GitHub API sync and inbound sync
/// webhooks where worker pods may not hold the edited file locally).
pub fn validate_allowlisted_path_lexical_with_media(
    raw_path: &str,
    media_prefix: Option<&str>,
) -> Result<String, GitError> {
    normalize_and_check_lexical_with_media(raw_path, media_prefix)
}

/// Strictly validates `raw_path` against the Stoke Git allowlist, blocklist, `SafePath` sandbox,
/// and per-component symlink rejection (`R5.1 §3.2`).
///
/// Works for existing files, untracked new files, and deleted tracked files whose parent
/// directory may or may not still exist on disk.
pub fn validate_allowlisted_path(repo_root: &Path, raw_path: &str) -> Result<String, GitError> {
    validate_allowlisted_path_with_media(repo_root, raw_path, None)
}

/// Strictly validates `raw_path` against the Stoke Git allowlist (including an optional
/// pre-validated local `media_prefix`), blocklist, `SafePath` sandbox, and per-component symlink
/// rejection.
pub fn validate_allowlisted_path_with_media(
    repo_root: &Path,
    raw_path: &str,
    media_prefix: Option<&str>,
) -> Result<String, GitError> {
    let canonical_root = fs::canonicalize(repo_root)?;
    if !canonical_root.is_dir() {
        return Err(GitError::NotARepository {
            root: repo_root.to_path_buf(),
        });
    }
    validate_allowlisted_path_canonical(&canonical_root, raw_path, media_prefix)
}

fn validate_allowlisted_path_canonical(
    canonical_root: &Path,
    raw_path: &str,
    media_prefix: Option<&str>,
) -> Result<String, GitError> {
    let normalized = normalize_and_check_lexical_with_media(raw_path, media_prefix)?;

    // Reject symlinks anywhere along the component chain (including in-repo symlinks!).
    let mut current = canonical_root.to_path_buf();
    let mut rel_chain = String::new();
    for segment in normalized.split('/') {
        if !rel_chain.is_empty() {
            rel_chain.push('/');
        }
        rel_chain.push_str(segment);
        current.push(segment);
        match fs::symlink_metadata(&current) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(GitError::DisallowedPath {
                        path: raw_path.to_owned(),
                        reason: format!(
                            "symlinks are forbidden in Git staging/diffing ('{rel_chain}')"
                        ),
                    });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                // Remaining components do not exist on disk (e.g. deleted tracked file);
                // ancestor chain up to here has already been verified symlink-free.
                break;
            }
            Err(err) => return Err(GitError::Io(err)),
        }
    }

    // Defense-in-depth: also validate through `stoke_core::fs::SafePath` without echoing raw
    // server-side canonical filesystem paths in client-facing error reasons.
    let safe = SafePath::resolve(canonical_root, &normalized).map_err(|_| {
        GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "path failed workspace sandbox validation".to_owned(),
        }
    })?;

    let safe_rel = safe.relative().to_string_lossy().replace('\\', "/");
    // On a case-insensitive disk the old name of a case-only rename still finds the renamed file.
    if safe_rel.to_lowercase() != normalized.to_lowercase() {
        return Err(GitError::DisallowedPath {
            path: raw_path.to_owned(),
            reason: "resolved path diverged from normalized allowlisted path".to_owned(),
        });
    }

    Ok(normalized)
}

/// Filters commit history paths to avoid exposing `.env*`, `.git`, or key/database filenames.
fn is_safe_history_path(raw: &str) -> bool {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with(".git/") || lower == ".git" {
        return false;
    }
    if BLOCKED_EXTENSIONS.iter().any(|ext| lower.ends_with(ext)) {
        return false;
    }
    for seg in raw.split('/') {
        let s = seg.to_ascii_lowercase();
        if s == ".env" || s.starts_with(".env.") {
            return false;
        }
    }
    true
}

// =============================================================================
// Input Sanitization Helpers
// =============================================================================

fn sanitize_author_field(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && !matches!(c, '<' | '>' | '\0'))
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_AUTHOR_FIELD_CHARS)
        .collect()
}

/// Validates and sanitizes a user- or system-supplied commit message.
pub fn sanitize_commit_message(raw: &str) -> Result<String, GitError> {
    if raw.contains('\0') {
        return Err(GitError::InvalidCommitMessage {
            reason: "commit message must not contain NUL bytes".to_owned(),
        });
    }
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    if normalized
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(GitError::InvalidCommitMessage {
            reason: "commit message contains disallowed control characters".to_owned(),
        });
    }
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return Err(GitError::InvalidCommitMessage {
            reason: "commit message must not be empty".to_owned(),
        });
    }
    if trimmed.len() > MAX_COMMIT_MESSAGE_BYTES {
        return Err(GitError::InvalidCommitMessage {
            reason: format!("commit message exceeds {MAX_COMMIT_MESSAGE_BYTES} bytes"),
        });
    }
    Ok(trimmed.to_owned())
}

fn sanitize_template_token(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '\0')
        .collect::<String>()
        .trim()
        .chars()
        .take(120)
        .collect()
}

// =============================================================================
// GitService — Pure-Rust `gix` Reads + Hardened `git` CLI Writes
// =============================================================================

/// Thread-safe Git repository service for a single Stoke workspace.
///
/// - **Reads (`summary`, `status`, `diff_file`, `log`)**: 100% pure Rust via `gix 0.91`,
///   offloaded to `tokio::task::spawn_blocking`, strictly read-only (never touches `.git/index.lock`),
///   and never climbs into parent repositories.
/// - **Writes (`stage_and_commit`, `auto_commit_paths`)**: serialized behind an in-process
///   `tokio::sync::Mutex`, invoking non-interactive `git` CLI (`GIT_TERMINAL_PROMPT=0`,
///   `-c core.hooksPath=/dev/null`, `-c commit.gpgsign=false`, `--only -- <paths>`) with
///   strict allowlist/blocklist validation and bounded `.git/index.lock` retries.
type MediaPrefixResolver = Arc<dyn Fn() -> Option<String> + Send + Sync>;

#[derive(Clone)]
pub struct GitService {
    root: Arc<PathBuf>,
    write_lock: Arc<Mutex<()>>,
    media_prefix_resolver: Option<MediaPrefixResolver>,
}

impl fmt::Debug for GitService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitService")
            .field("root", &self.root)
            .field("has_media_resolver", &self.media_prefix_resolver.is_some())
            .finish()
    }
}

impl GitService {
    /// Creates a [`GitService`] anchored at `root` with the default flat-file allowlist only.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Arc::new(root.into()),
            write_lock: Arc::new(Mutex::new(())),
            media_prefix_resolver: None,
        }
    }

    /// Creates a [`GitService`] anchored at `root` configured from a [`StokeConfig`] snapshot
    /// (allowing the validated local media folder when `git.track_media` is enabled).
    #[must_use]
    pub fn with_config(root: impl Into<PathBuf>, config: &StokeConfig) -> Self {
        let root_path: PathBuf = root.into();
        let config_owned = config.clone();
        let root_for_closure = root_path.clone();
        Self::with_media_prefix_resolver(
            root_path,
            Arc::new(move || resolve_allowed_media_prefix(&root_for_closure, &config_owned)),
        )
    }

    /// Creates a [`GitService`] anchored at `root` with a dynamic media-prefix resolver
    /// (used by the host app so live `config/stoke.yaml` reloads of `git.track_media` take
    /// effect immediately).
    #[must_use]
    pub fn with_media_prefix_resolver(
        root: impl Into<PathBuf>,
        resolver: MediaPrefixResolver,
    ) -> Self {
        Self {
            root: Arc::new(root.into()),
            write_lock: Arc::new(Mutex::new(())),
            media_prefix_resolver: Some(resolver),
        }
    }

    /// Returns the configured workspace root path.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.root.as_path()
    }

    /// Exposes the internal in-process write mutex to sibling `remote` operations so commits,
    /// fetches, rebases, and pushes never contend within a single process.
    pub(crate) fn write_lock(&self) -> &Arc<Mutex<()>> {
        &self.write_lock
    }

    /// Inspects a named Git remote purely via `gix` (zero subprocesses), returning sanitized
    /// metadata (`url` stripped of userinfo, protocol classification, upstream ref, and parsed
    /// `owner/repo` slug). Returns `Ok(None)` when the remote is not configured.
    pub async fn inspect_remote(&self, remote_name: &str) -> Result<Option<GitRemoteInfo>, GitError> {
        let root = Arc::clone(&self.root);
        let name = remote_name.to_owned();
        tokio::task::spawn_blocking(move || read_remote_info_sync(&root, &name))
            .await
            .map_err(|err| GitError::Gix {
                message: format!("remote inspection task failed: {err}"),
            })?
    }

    /// Synchronous variant of [`Self::inspect_remote`].
    pub fn inspect_remote_sync(&self, remote_name: &str) -> Result<Option<GitRemoteInfo>, GitError> {
        read_remote_info_sync(&self.root, remote_name)
    }

    /// Lists all configured Git remotes purely via `gix`, sorted deterministically by name.
    pub async fn list_remotes(&self) -> Result<Vec<GitRemoteInfo>, GitError> {
        let root = Arc::clone(&self.root);
        tokio::task::spawn_blocking(move || read_all_remotes_sync(&root))
            .await
            .map_err(|err| GitError::Gix {
                message: format!("list remotes task failed: {err}"),
            })?
    }

    /// Returns the currently active, safety-validated repo-relative media prefix (trailing `/`)
    /// if local media tracking is enabled and safe for this repository.
    #[must_use]
    pub fn allowed_media_prefix(&self) -> Option<String> {
        self.media_prefix_resolver
            .as_ref()
            .and_then(|resolver| resolver())
    }

    /// Async variant of [`Self::allowed_media_prefix`] offloading filesystem metadata checks to
    /// `tokio::task::spawn_blocking`.
    pub async fn allowed_media_prefix_async(&self) -> Option<String> {
        let resolver = self.media_prefix_resolver.clone()?;
        tokio::task::spawn_blocking(move || resolver())
            .await
            .ok()
            .flatten()
    }

    /// Lexically checks whether `raw_path` falls inside the allowlist (including any active
    /// local media folder) without violating any blocklist rule.
    #[must_use]
    pub fn is_allowlisted_path(&self, raw_path: &str) -> bool {
        let media_prefix = self.allowed_media_prefix();
        is_allowlisted_display_path_with_media(raw_path, media_prefix.as_deref())
    }

    /// Validates `raw_path` against this service's allowlist (including any active local media
    /// folder), blocklist, `SafePath` sandbox, and symlink rules.
    pub fn validate_path(&self, raw_path: &str) -> Result<String, GitError> {
        let media_prefix = self.allowed_media_prefix();
        validate_allowlisted_path_with_media(&self.root, raw_path, media_prefix.as_deref())
    }

    /// Returns `true` if `self.root` is itself the working tree root of a Git repository
    /// (never climbing into parent directories).
    #[must_use]
    pub fn is_repo_sync(&self) -> bool {
        open_repo_exact(&self.root).is_ok()
    }

    /// Fast repository summary (branch, ahead/behind, changed allowlisted file count, last commit).
    ///
    /// Returns [`GitSummary::not_a_repo`] cleanly if the workspace is not a Git repository.
    pub async fn summary(&self, default_branch: &str) -> GitSummary {
        let root = Arc::clone(&self.root);
        let fallback_branch = default_branch.to_owned();
        let resolver = self.media_prefix_resolver.clone();
        tokio::task::spawn_blocking(move || {
            let media_prefix = resolver.as_ref().and_then(|f| f());
            read_summary_sync(&root, &fallback_branch, media_prefix.as_deref())
        })
        .await
        .unwrap_or_else(|_| GitSummary::not_a_repo(default_branch))
    }

    /// Synchronous summary helper for unit tests and CLI tools.
    #[must_use]
    pub fn summary_sync(&self, default_branch: &str) -> GitSummary {
        let media_prefix = self.allowed_media_prefix();
        read_summary_sync(&self.root, default_branch, media_prefix.as_deref())
    }

    /// Lists all modified, added, and deleted files strictly within Stoke's flat-file allowlist,
    /// deterministically sorted by path.
    pub async fn status(&self) -> Result<Vec<ChangedFile>, GitError> {
        let root = Arc::clone(&self.root);
        let resolver = self.media_prefix_resolver.clone();
        tokio::task::spawn_blocking(move || {
            let media_prefix = resolver.as_ref().and_then(|f| f());
            read_status_sync(&root, media_prefix.as_deref())
        })
        .await
        .map_err(|err| GitError::Gix {
            message: format!("status task failed: {err}"),
        })?
    }

    /// Synchronous working-tree + index status helper.
    pub fn status_sync(&self) -> Result<Vec<ChangedFile>, GitError> {
        let media_prefix = self.allowed_media_prefix();
        read_status_sync(&self.root, media_prefix.as_deref())
    }

    /// Computes a structured hunk + unified diff between `HEAD` and the working tree for a single
    /// allowlisted file path.
    pub async fn diff_file(&self, rel_path: &str) -> Result<FileDiff, GitError> {
        let root = Arc::clone(&self.root);
        let path = rel_path.to_owned();
        let resolver = self.media_prefix_resolver.clone();
        tokio::task::spawn_blocking(move || {
            let media_prefix = resolver.as_ref().and_then(|f| f());
            read_file_diff_sync(&root, &path, media_prefix.as_deref())
        })
        .await
        .map_err(|err| GitError::Gix {
            message: format!("diff task failed: {err}"),
        })?
    }

    /// Synchronous file diff helper.
    pub fn diff_file_sync(&self, rel_path: &str) -> Result<FileDiff, GitError> {
        let media_prefix = self.allowed_media_prefix();
        read_file_diff_sync(&self.root, rel_path, media_prefix.as_deref())
    }

    /// Reads recent commit history from `HEAD`, newest-first, capped at `limit` (1..=100).
    pub async fn log(&self, limit: usize) -> Result<Vec<CommitRecord>, GitError> {
        let root = Arc::clone(&self.root);
        tokio::task::spawn_blocking(move || read_log_sync(&root, limit))
            .await
            .map_err(|err| GitError::Gix {
                message: format!("log task failed: {err}"),
            })?
    }

    /// Synchronous commit log helper.
    pub fn log_sync(&self, limit: usize) -> Result<Vec<CommitRecord>, GitError> {
        read_log_sync(&self.root, limit)
    }

    /// Inspects whole-repository working-tree cleanliness (all non-ignored tracked & untracked
    /// paths, not restricted to `ALLOWED_PREFIXES`) via pure-Rust `gix` without spawning `git`.
    ///
    /// Returns [`WorkingTreeStatus`] with `is_repo: false` when `self.root` is not a Git repo.
    pub async fn working_tree_status(&self) -> Result<WorkingTreeStatus, GitError> {
        let root = Arc::clone(&self.root);
        tokio::task::spawn_blocking(move || read_working_tree_status_sync(&root))
            .await
            .map_err(|err| GitError::Gix {
                message: format!("working-tree status task failed: {err}"),
            })?
    }

    /// Synchronous whole-repository working-tree cleanliness helper.
    pub fn working_tree_status_sync(&self) -> Result<WorkingTreeStatus, GitError> {
        read_working_tree_status_sync(&self.root)
    }

    /// Stages and commits strictly the given allowlisted paths using hardened non-interactive `git`.
    ///
    /// - Rejects any non-allowlisted, blocklisted, symlinked, or traversal path before executing `git`.
    /// - Builds the commit in a private index, so unrelated developer-staged changes are neither swept
    ///   in nor touched, and a failed commit leaves nothing staged. Ignored files are skipped.
    /// - Serializes writes behind an in-process mutex and retries `.git/index.lock` up to 5 times
    ///   with exponential backoff (never deleting `.git/index.lock`).
    pub async fn stage_and_commit(
        &self,
        paths: &[String],
        message: &str,
        author: &GitAuthor,
    ) -> Result<CommitResult, GitError> {
        self.stage_and_commit_with_committer(paths, message, author, None)
            .await
    }

    /// Variant of [`Self::stage_and_commit`] allowing an explicit `GIT_COMMITTER_*` identity
    /// distinct from `GIT_AUTHOR_*` (used by automated GitHub App bot commits so content editors
    /// retain Git authorship while CI workflows can filter on the bot committer).
    pub async fn stage_and_commit_with_committer(
        &self,
        paths: &[String],
        message: &str,
        author: &GitAuthor,
        committer: Option<&GitAuthor>,
    ) -> Result<CommitResult, GitError> {
        if paths.is_empty() {
            return Err(GitError::EmptyPathSelection);
        }
        if paths.len() > MAX_STAGE_PATHS {
            return Err(GitError::DisallowedPath {
                path: format!("<{} paths>", paths.len()),
                reason: format!(
                    "cannot stage more than {MAX_STAGE_PATHS} paths in a single commit"
                ),
            });
        }

        let sanitized_message = sanitize_commit_message(message)?;
        let clean_author = author.sanitized();
        let clean_committer = committer
            .map(GitAuthor::sanitized)
            .unwrap_or_else(|| clean_author.clone());

        // Validate repo & every single path off the async runtime before acquiring lock or spawning git.
        let (canonical_root, validated_paths) = {
            let root = Arc::clone(&self.root);
            let resolver = self.media_prefix_resolver.clone();
            let raw_paths = paths.to_vec();
            tokio::task::spawn_blocking(move || {
                let repo = open_repo_exact(&root)?;
                let workdir = repo.workdir().ok_or_else(|| GitError::NotARepository {
                    root: root.as_ref().clone(),
                })?;
                let canonical_root = fs::canonicalize(workdir).map_err(GitError::Io)?;
                let media_prefix = resolver.as_ref().and_then(|f| f());
                let mut validated_set = BTreeSet::new();
                for raw in &raw_paths {
                    let clean = validate_allowlisted_path_with_media(
                        &canonical_root,
                        raw,
                        media_prefix.as_deref(),
                    )?;
                    validated_set.insert(clean);
                }
                Ok::<_, GitError>((canonical_root, validated_set.into_iter().collect::<Vec<_>>()))
            })
            .await
            .map_err(|err| GitError::Gix {
                message: format!("repo check task failed: {err}"),
            })??
        };

        // Serialize in-process Git writes so concurrent CP/MCP mutations never contend.
        let _guard = self.write_lock.lock().await;

        // Build the commit in an index of its own, starting from HEAD. The user's index keeps whatever
        // they staged, and a failure at any step leaves nothing behind in it.
        let git_dir = open_repo_exact(&canonical_root)?.git_dir().to_path_buf();
        if ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
            .iter()
            .any(|name| git_dir.join(name).exists())
            || git_dir.join("rebase-merge").exists()
            || git_dir.join("rebase-apply").exists()
        {
            return Err(GitError::CommandFailed {
                subcommand: "commit".to_owned(),
                stderr: "cannot commit content while a merge, rebase, cherry-pick, or revert is in progress"
                    .to_owned(),
            });
        }
        wait_for_index_lock(&git_dir).await?;
        let index = PrivateIndex::new(&git_dir);
        let git = async |subcommand: &str, options: &[&str], paths: &[String], private: bool| {
            let args: Vec<String> = std::iter::once(subcommand)
                .chain(options.iter().copied())
                .chain((!paths.is_empty()).then_some("--"))
                .map(str::to_owned)
                .chain(paths.iter().cloned())
                .collect();
            let index = private.then_some(index.0.as_path());
            run_git_with_lock_retry(
                &canonical_root,
                subcommand,
                &args,
                &clean_author,
                &clean_committer,
                index,
            )
            .await
        };

        // Names that only find a file because the disk ignores case are the old side of a rename.
        let (stale, current): (Vec<String>, Vec<String>) =
            validated_paths.iter().cloned().partition(|path| {
                SafePath::resolve(&canonical_root, path)
                    .is_ok_and(|safe| safe.relative().to_string_lossy().replace('\\', "/") != *path)
            });
        // The user's index decides what is ignored: a file they added with `git add -f` is tracked.
        let list = ["--others", "--ignored", "--exclude-standard", "-z"];
        let ignored = git("ls-files", &list, &validated_paths, false).await?;
        let dropped: Vec<String> = ignored
            .split_terminator('\0')
            .map(str::to_owned)
            .chain(stale)
            .collect();

        let head = git("rev-parse", &["--verify", "--quiet", "HEAD"], &[], false).await;
        let base = if head.is_ok() { "HEAD" } else { "--empty" };
        git("read-tree", &[base], &[], true).await?;
        if !current.is_empty() {
            // Unlike `git add`, this accepts a path that is neither on disk nor known to Git.
            git("update-index", &["--add", "--remove"], &current, true).await?;
        }
        if !dropped.is_empty() {
            git("update-index", &["--force-remove"], &dropped, true).await?;
        }
        let diff = ["--cached", "--name-only", "--no-renames", "-z"];
        let committed_files: Vec<String> = git("diff", &diff, &[], true)
            .await?
            .split_terminator('\0')
            .map(str::to_owned)
            .collect();
        if committed_files.is_empty() {
            return Err(GitError::NothingToCommit);
        }
        git("commit", &["-m", &sanitized_message], &[], true).await?;
        if let Err(err) = git("reset", &["--quiet"], &validated_paths, false).await {
            tracing::warn!(
                target: "stoke::git",
                error = %err,
                "committed, but the index still shows the old version of the files"
            );
        }

        // 3. Read back the newly created HEAD commit via pure-Rust `gix`.
        let root_for_read = canonical_root.clone();
        let summary_line = sanitized_message
            .lines()
            .next()
            .unwrap_or(&sanitized_message)
            .to_owned();
        let (hash, short_hash, branch) = tokio::task::spawn_blocking(move || {
            let repo = open_repo_exact(&root_for_read)?;
            let branch = read_branch_info(&repo).0;
            let commit = repo.head_commit().map_err(|err| GitError::Gix {
                message: format!("failed to read HEAD commit after commit: {err}"),
            })?;
            let hash = commit.id.to_string();
            let short_hash = commit
                .short_id()
                .map(|p| p.to_string())
                .unwrap_or_else(|_| hash.chars().take(7).collect());
            Ok::<_, GitError>((hash, short_hash, branch))
        })
        .await
        .map_err(|err| GitError::Gix {
            message: format!("post-commit inspect task failed: {err}"),
        })??;

        Ok(CommitResult {
            hash,
            short_hash,
            summary: summary_line,
            branch,
            author_name: clean_author.name,
            author_email: clean_author.email,
            committed_files,
        })
    }

    /// Best-effort auto-commit helper triggered after CP/MCP flat-file saves when
    /// `git.enabled && git.auto_commit` is active in `config/stoke.yaml`.
    ///
    /// Never propagates errors to callers so flat-file persistence always succeeds even if the
    /// workspace is not a Git repository or an external Git command holds `.git/index.lock`.
    pub async fn auto_commit_paths(
        &self,
        git_config: &GitConfig,
        paths: &[String],
        collection: &str,
        action: &str,
        slug: &str,
        author: &GitAuthor,
    ) -> Option<CommitResult> {
        if !git_config.enabled || !git_config.auto_commit || paths.is_empty() {
            return None;
        }
        if !self.is_repo_sync() {
            return None;
        }

        let template = if git_config.commit_template.trim().is_empty() {
            "content({collection}): {action} {slug}"
        } else {
            git_config.commit_template.as_str()
        };
        let message = template
            .replace("{collection}", &sanitize_template_token(collection))
            .replace("{action}", &sanitize_template_token(action))
            .replace("{slug}", &sanitize_template_token(slug));

        // One save can touch more files than a single commit accepts, so split it.
        let mut last = None;
        for batch in paths.chunks(MAX_STAGE_PATHS) {
            match self.stage_and_commit(batch, &message, author).await {
                Ok(result) => last = Some(result),
                Err(GitError::NothingToCommit | GitError::NotARepository { .. }) => {}
                Err(err) => {
                    tracing::warn!(
                        target: "stoke::git",
                        error = %err,
                        paths = ?batch,
                        "best-effort git.auto_commit skipped"
                    );
                }
            }
        }
        last
    }
}

// =============================================================================
// Pure-Rust `gix 0.91` Read Implementations
// =============================================================================

/// Opens the Git repository rooted strictly at `root` without climbing into parent directories.
pub(crate) fn open_repo_exact(root: &Path) -> Result<gix::Repository, GitError> {
    let canonical_root = fs::canonicalize(root).map_err(|_| GitError::NotARepository {
        root: root.to_path_buf(),
    })?;

    if !canonical_root.join(".git").exists() {
        return Err(GitError::NotARepository {
            root: root.to_path_buf(),
        });
    }

    let repo = gix::open_opts(&canonical_root, gix::open::Options::isolated()).map_err(|_| {
        GitError::NotARepository {
            root: root.to_path_buf(),
        }
    })?;

    let Some(workdir) = repo.workdir() else {
        return Err(GitError::NotARepository {
            root: root.to_path_buf(),
        });
    };
    let canonical_workdir = fs::canonicalize(workdir).map_err(|_| GitError::NotARepository {
        root: root.to_path_buf(),
    })?;
    if canonical_workdir != canonical_root {
        return Err(GitError::NotARepository {
            root: root.to_path_buf(),
        });
    }

    Ok(repo)
}

/// Returns `(branch_name, detached, unborn)`.
pub(crate) fn read_branch_info(repo: &gix::Repository) -> (String, bool, bool) {
    let Ok(head) = repo.head() else {
        return ("main".to_owned(), false, true);
    };

    let unborn = head.is_unborn();
    let detached = head.is_detached();

    if let Some(name) = head.referent_name() {
        let short = name.shorten().to_str_lossy().into_owned();
        (short, false, unborn)
    } else if let Some(id) = head.id() {
        let short = id.shorten_or_id().to_string();
        (format!("HEAD ({short})"), true, false)
    } else {
        ("HEAD".to_owned(), detached, unborn)
    }
}

/// Crate-internal full inspection of all `url` and `pushurl` entries configured for a Git remote.
///
/// Used by remote operations (`fetch`, `ls-remote`, `push`) to validate *every* configured URL
/// fail-closed and select the exact URL matching the operation direction.
#[derive(Debug, Clone)]
pub(crate) struct RemoteUrlsInspection {
    /// Effective fetch URL (`remote.<name>.url`), if present.
    pub fetch_url: Option<GitRemoteInfo>,
    /// Effective push URL (`remote.<name>.pushurl`, falling back to `remote.<name>.url`).
    pub push_url: GitRemoteInfo,
    /// All parsed `url` and `pushurl` entries configured for this remote.
    pub all_urls: Vec<GitRemoteInfo>,
    /// `true` when more than one push URL target is configured (`> 1` `pushurl` entries, or
    /// `pushurl` unset with `> 1` `url` entries).
    pub has_multiple_push_urls: bool,
    /// `true` when local `.git/config` defines any `url.<base>.insteadOf` or `pushInsteadOf`
    /// rewrite that could divert validated remote URLs.
    pub has_instead_of_rewrites: bool,
}

/// Inspects every configured `url` and `pushurl` entry for a remote using isolated `gix` reads.
pub(crate) fn read_remote_urls_sync(
    root: &Path,
    remote_name: &str,
) -> Result<Option<RemoteUrlsInspection>, GitError> {
    let repo = open_repo_exact(root)?;
    if !stoke_core::config::is_valid_git_remote_name(remote_name) {
        return Ok(None);
    }

    let config = repo.config_snapshot();
    let upstream_ref = repo
        .head_ref()
        .ok()
        .flatten()
        .and_then(|r| {
            r.remote_tracking_ref_name(gix::remote::Direction::Fetch)
                .and_then(Result::ok)
                .map(|n| {
                    let s = n.as_bstr().to_str_lossy().into_owned();
                    s.strip_prefix("refs/remotes/")
                        .unwrap_or(&s)
                        .to_owned()
                })
        });

    let raw_fetch_urls: Vec<String> = config
        .strings_by("remote", Some(remote_name.into()), "url")
        .unwrap_or_default()
        .into_iter()
        .map(|v| v.to_str_lossy().trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect();

    let raw_push_urls: Vec<String> = config
        .strings_by("remote", Some(remote_name.into()), "pushurl")
        .unwrap_or_default()
        .into_iter()
        .map(|v| v.to_str_lossy().trim().to_owned())
        .filter(|v| !v.is_empty())
        .collect();

    if raw_fetch_urls.is_empty() && raw_push_urls.is_empty() {
        return Ok(None);
    }

    let parsed_fetch: Vec<GitRemoteInfo> = raw_fetch_urls
        .iter()
        .map(|u| parse_remote_url_info(remote_name, u, upstream_ref.clone()))
        .collect();
    let parsed_push: Vec<GitRemoteInfo> = raw_push_urls
        .iter()
        .map(|u| parse_remote_url_info(remote_name, u, upstream_ref.clone()))
        .collect();

    let fetch_url = parsed_fetch.first().cloned();
    let push_url = parsed_push
        .last()
        .cloned()
        .or_else(|| parsed_fetch.first().cloned())
        .expect("non-empty fetch or push url");

    let mut all_urls = Vec::with_capacity(parsed_fetch.len() + parsed_push.len());
    all_urls.extend(parsed_fetch);
    all_urls.extend(parsed_push);

    let has_instead_of_rewrites = config
        .sections_by_name("url")
        .into_iter()
        .flatten()
        .any(|section| {
            section.value("insteadOf").is_some() || section.value("pushInsteadOf").is_some()
        });

    Ok(Some(RemoteUrlsInspection {
        fetch_url,
        push_url,
        all_urls,
        has_multiple_push_urls: raw_push_urls.len() > 1
            || (raw_push_urls.is_empty() && raw_fetch_urls.len() > 1),
        has_instead_of_rewrites,
    }))
}

/// Inspects a single configured remote from `.git/config` using isolated `gix` config reads.
pub(crate) fn read_remote_info_sync(
    root: &Path,
    remote_name: &str,
) -> Result<Option<GitRemoteInfo>, GitError> {
    let Some(inspection) = read_remote_urls_sync(root, remote_name)? else {
        return Ok(None);
    };
    let mut info = inspection.push_url;
    if inspection
        .all_urls
        .iter()
        .any(|u| u.has_embedded_credentials)
    {
        info.has_embedded_credentials = true;
    }
    Ok(Some(info))
}

fn read_all_remotes_sync(root: &Path) -> Result<Vec<GitRemoteInfo>, GitError> {
    let repo = open_repo_exact(root)?;
    let mut names: BTreeSet<String> = BTreeSet::new();
    for name in repo.remote_names() {
        let s = name.to_str_lossy().into_owned();
        if stoke_core::config::is_valid_git_remote_name(&s) {
            names.insert(s);
        }
    }

    let mut remotes = Vec::with_capacity(names.len());
    for name in names {
        if let Some(info) = read_remote_info_sync(root, &name)? {
            remotes.push(info);
        }
    }
    Ok(remotes)
}

/// Parses and sanitizes a Git remote URL into [`GitRemoteInfo`].
///
/// Recognizes:
/// - `https://[user[:pass]@]host[:port]/owner/repo[.git]`
/// - `ssh://[user@]host[:port]/owner/repo[.git]`
/// - SCP-style `git@host:owner/repo[.git]`
/// - Local paths & `file://...` (classified as [`GitRemoteProtocol::Local`], blocked in prod)
/// - Everything else (`http://`, `git://`, `ext::`, etc.) as [`GitRemoteProtocol::Unsupported`]
#[must_use]
pub fn parse_remote_url_info(
    remote_name: &str,
    raw_url: &str,
    upstream_ref: Option<String>,
) -> GitRemoteInfo {
    let trimmed = raw_url.trim();

    if trimmed
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("ext::"))
    {
        return GitRemoteInfo {
            name: remote_name.to_owned(),
            url: "ext::[BLOCKED]".to_owned(),
            protocol: GitRemoteProtocol::Unsupported,
            host: None,
            path: None,
            has_embedded_credentials: false,
            upstream_ref,
            github_repo: None,
            is_github_com: false,
        };
    }

    let looks_like_scheme_url = trimmed.contains("://")
        || trimmed
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"));
    if looks_like_scheme_url && let Ok(mut parsed) = url::Url::parse(trimmed) {
        let scheme = parsed.scheme().to_ascii_lowercase();
        let has_embedded_credentials = !parsed.username().is_empty() || parsed.password().is_some();

        match scheme.as_str() {
            "https" => {
                let host = parsed.host_str().map(str::to_ascii_lowercase);
                let clean_path = parsed.path().trim_start_matches('/').to_owned();
                let github_repo = extract_github_slug_from_path(&clean_path);
                let is_github_com = host.as_deref() == Some("github.com");

                let _ = parsed.set_username("");
                let _ = parsed.set_password(None);
                parsed.set_query(None);
                parsed.set_fragment(None);

                return GitRemoteInfo {
                    name: remote_name.to_owned(),
                    url: parsed.to_string(),
                    protocol: GitRemoteProtocol::Https,
                    host,
                    path: (!clean_path.is_empty()).then_some(clean_path),
                    has_embedded_credentials,
                    upstream_ref,
                    github_repo,
                    is_github_com,
                };
            }
            "ssh" => {
                let raw_host = parsed.host_str().map(str::to_ascii_lowercase);
                let username = parsed.username();
                let invalid_ssh_target = raw_host
                    .as_deref()
                    .is_none_or(|h| !is_safe_ssh_host(h))
                    || (!username.is_empty() && !is_safe_ssh_username(username));
                let has_secret = parsed.password().is_some();
                let _ = parsed.set_password(None);
                parsed.set_query(None);
                parsed.set_fragment(None);

                if invalid_ssh_target {
                    return GitRemoteInfo {
                        name: remote_name.to_owned(),
                        url: parsed.to_string(),
                        protocol: GitRemoteProtocol::Unsupported,
                        host: None,
                        path: None,
                        has_embedded_credentials: has_secret,
                        upstream_ref,
                        github_repo: None,
                        is_github_com: false,
                    };
                }

                let host = raw_host;
                let clean_path = parsed.path().trim_start_matches('/').to_owned();
                let github_repo = extract_github_slug_from_path(&clean_path);
                let is_github_com = host.as_deref() == Some("github.com");

                return GitRemoteInfo {
                    name: remote_name.to_owned(),
                    url: parsed.to_string(),
                    protocol: GitRemoteProtocol::Ssh,
                    host,
                    path: (!clean_path.is_empty()).then_some(clean_path),
                    has_embedded_credentials: has_secret,
                    upstream_ref,
                    github_repo,
                    is_github_com,
                };
            }
            "file" => {
                return GitRemoteInfo {
                    name: remote_name.to_owned(),
                    url: trimmed.to_owned(),
                    protocol: GitRemoteProtocol::Local,
                    host: None,
                    path: Some(parsed.path().to_owned()),
                    has_embedded_credentials: false,
                    upstream_ref,
                    github_repo: None,
                    is_github_com: false,
                };
            }
            _ => {
                let _ = parsed.set_username("");
                let _ = parsed.set_password(None);
                return GitRemoteInfo {
                    name: remote_name.to_owned(),
                    url: parsed.to_string(),
                    protocol: GitRemoteProtocol::Unsupported,
                    host: parsed.host_str().map(str::to_ascii_lowercase),
                    path: None,
                    has_embedded_credentials,
                    upstream_ref,
                    github_repo: None,
                    is_github_com: false,
                };
            }
        }
    }

    // SCP-style SSH URL: `[user@]host:path` (must contain `:` and must NOT look like a local path
    // starting with `/` or `.`, and no `/` before `:`).
    if !trimmed.starts_with('/')
        && !trimmed.starts_with('.')
        && let Some((lhs, rhs)) = trimmed.split_once(':')
        && !lhs.is_empty()
        && !lhs.contains('/')
        && !rhs.is_empty()
        && !trimmed.chars().any(char::is_whitespace)
    {
        let (user_part, host_part) = match lhs.split_once('@') {
            Some((u, h)) => (Some(u), h),
            None => (None, lhs),
        };
        let user_valid = user_part.is_none_or(is_safe_ssh_username);
        let host_valid = is_safe_ssh_host(host_part);
        if !host_valid || !user_valid || rhs.chars().any(char::is_control) {
            return GitRemoteInfo {
                name: remote_name.to_owned(),
                url: trimmed.to_owned(),
                protocol: GitRemoteProtocol::Unsupported,
                host: None,
                path: None,
                has_embedded_credentials: false,
                upstream_ref,
                github_repo: None,
                is_github_com: false,
            };
        }
        let host = host_part.to_ascii_lowercase();
        let clean_path = rhs.trim_start_matches('/').to_owned();
        let github_repo = extract_github_slug_from_path(&clean_path);
        let is_github_com = host == "github.com";
        let sanitized_url = match user_part {
            Some(u) => format!("{u}@{host}:{clean_path}"),
            None => format!("{host}:{clean_path}"),
        };
        return GitRemoteInfo {
            name: remote_name.to_owned(),
            url: sanitized_url,
            protocol: GitRemoteProtocol::Ssh,
            host: Some(host),
            path: Some(clean_path),
            has_embedded_credentials: false,
            upstream_ref,
            github_repo,
            is_github_com,
        };
    }

    // Bare filesystem path (e.g. `/tmp/bare.git` in unit tests).
    GitRemoteInfo {
        name: remote_name.to_owned(),
        url: trimmed.to_owned(),
        protocol: GitRemoteProtocol::Local,
        host: None,
        path: Some(trimmed.to_owned()),
        has_embedded_credentials: false,
        upstream_ref,
        github_repo: None,
        is_github_com: false,
    }
}

fn is_safe_ssh_host(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '@' | '/' | '\\' | '\'' | '"' | '%')
        })
}

fn is_safe_ssh_username(user: &str) -> bool {
    !user.is_empty()
        && !user.starts_with('-')
        && !user.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '@' | ':' | '/' | '\\' | '\'' | '"' | '%')
        })
}

fn extract_github_slug_from_path(raw_path: &str) -> Option<GitHubRepoSlug> {
    let trimmed = raw_path.trim_matches('/');
    let stripped = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let mut parts = stripped.split('/');
    let owner = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let valid_seg = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && !s.contains("..")
            && s.len() <= 100
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if valid_seg(owner) && valid_seg(repo) {
        Some(GitHubRepoSlug {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
        })
    } else {
        None
    }
}

/// Computes `(has_upstream, ahead, behind, unpushed_commit_ids)` via bounded `gix` rev-walks.
fn compute_upstream_divergence(
    repo: &gix::Repository,
) -> (bool, usize, usize, HashSet<gix::ObjectId>) {
    let Ok(Some(mut branch_ref)) = repo.head_ref() else {
        return (false, 0, 0, HashSet::new());
    };
    let Ok(head_id) = branch_ref.peel_to_id() else {
        return (false, 0, 0, HashSet::new());
    };
    let head_id = head_id.detach();

    let upstream_ref = branch_ref
        .remote_tracking_ref_name(gix::remote::Direction::Fetch)
        .and_then(Result::ok)
        .and_then(|name| repo.try_find_reference(name.as_ref()).ok().flatten());

    let Some(mut upstream) = upstream_ref else {
        return (false, 0, 0, HashSet::new());
    };
    let Ok(upstream_id) = upstream.peel_to_id() else {
        return (false, 0, 0, HashSet::new());
    };
    let upstream_id = upstream_id.detach();

    if head_id == upstream_id {
        return (true, 0, 0, HashSet::new());
    }

    let mut unpushed = HashSet::new();
    if let Ok(walk) = repo.rev_walk([head_id]).with_hidden([upstream_id]).all() {
        for item in walk.take(MAX_AHEAD_BEHIND_WALK).flatten() {
            unpushed.insert(item.id);
        }
    }

    let mut behind = 0usize;
    if let Ok(walk) = repo.rev_walk([upstream_id]).with_hidden([head_id]).all() {
        for _ in walk.take(MAX_AHEAD_BEHIND_WALK).flatten() {
            behind += 1;
        }
    }

    let ahead = unpushed.len();
    (true, ahead, behind, unpushed)
}

fn read_summary_sync(
    root: &Path,
    default_branch: &str,
    media_prefix: Option<&str>,
) -> GitSummary {
    let Ok(repo) = open_repo_exact(root) else {
        return GitSummary::not_a_repo(default_branch);
    };

    let (branch, detached, unborn) = read_branch_info(&repo);
    let (has_upstream, ahead, behind, _) = if unborn {
        (false, 0, 0, HashSet::new())
    } else {
        compute_upstream_divergence(&repo)
    };

    let (last_commit_at, last_commit_author) = if unborn {
        (None, None)
    } else if let Ok(commit) = repo.head_commit() {
        let committed_at = commit
            .time()
            .ok()
            .and_then(|t| Utc.timestamp_opt(t.seconds, 0).single());
        let author = commit
            .author()
            .ok()
            .map(|sig| sig.name.to_str_lossy().into_owned());
        (committed_at, author)
    } else {
        (None, None)
    };

    let changed_count = collect_status_entries(&repo, root, media_prefix, false)
        .map(|items| items.len())
        .unwrap_or(0);

    let synced_label = if unborn {
        if changed_count > 0 {
            format!("{changed_count} uncommitted")
        } else {
            "unborn branch".to_owned()
        }
    } else if changed_count > 0 {
        format!(
            "{changed_count} {}",
            if changed_count == 1 {
                "change"
            } else {
                "changes"
            }
        )
    } else if has_upstream && ahead > 0 {
        format!("{ahead} ahead")
    } else if has_upstream && behind > 0 {
        format!("{behind} behind")
    } else if let Some(ts) = last_commit_at {
        format!("synced {}", format_short_age(ts, Utc::now()))
    } else {
        "clean".to_owned()
    };

    GitSummary {
        is_repo: true,
        branch,
        detached,
        unborn,
        ahead,
        behind,
        has_upstream,
        changed_count,
        last_commit_at,
        last_commit_author,
        synced_label,
    }
}

fn format_short_age(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = now.signed_duration_since(ts).num_seconds().max(0);
    if secs < 60 {
        "just now".to_owned()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86_400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86_400)
    }
}

#[derive(Debug, Clone)]
struct RawStatusEntry {
    staged: bool,
    unstaged: bool,
    staged_status: Option<FileChangeStatus>,
    unstaged_status: Option<FileChangeStatus>,
}

fn read_status_sync(root: &Path, media_prefix: Option<&str>) -> Result<Vec<ChangedFile>, GitError> {
    let repo = open_repo_exact(root)?;
    collect_status_entries(&repo, root, media_prefix, true)
}

fn read_working_tree_status_sync(root: &Path) -> Result<WorkingTreeStatus, GitError> {
    const SAMPLE_LIMIT: usize = 10;

    let repo = match open_repo_exact(root) {
        Ok(repo) => repo,
        Err(GitError::NotARepository { .. }) => {
            return Ok(WorkingTreeStatus::default());
        }
        Err(err) => return Err(err),
    };

    let (branch, _, _) = read_branch_info(&repo);
    let status_platform = repo
        .status(gix::progress::Discard)
        .map_err(|err| GitError::Gix {
            message: format!("failed to initialize gix status: {err}"),
        })?
        .untracked_files(UntrackedFiles::Files);

    let iter = status_platform
        .into_iter(Vec::new())
        .map_err(|err| GitError::Gix {
            message: format!("failed to iterate gix status: {err}"),
        })?;

    let mut dirty_paths: BTreeSet<String> = BTreeSet::new();
    for item_res in iter {
        let item = item_res.map_err(|err| GitError::Gix {
            message: format!("gix status item error: {err}"),
        })?;
        let raw_path = item.location().to_str_lossy().replace('\\', "/");
        if raw_path.is_empty() || raw_path == ".git" || raw_path.starts_with(".git/") {
            continue;
        }
        let is_dirty = match item {
            StatusItem::TreeIndex(_) => true,
            StatusItem::IndexWorktree(iw_item) => iw_item.summary().is_some(),
        };
        if is_dirty {
            dirty_paths.insert(raw_path);
        }
    }

    let changed_count = dirty_paths.len();
    let sample_paths = dirty_paths.into_iter().take(SAMPLE_LIMIT).collect();
    Ok(WorkingTreeStatus {
        is_repo: true,
        branch: Some(branch),
        dirty: changed_count > 0,
        changed_count,
        sample_paths,
    })
}

fn collect_status_entries(
    repo: &gix::Repository,
    root: &Path,
    media_prefix: Option<&str>,
    compute_diff_stats: bool,
) -> Result<Vec<ChangedFile>, GitError> {
    let canonical_root = fs::canonicalize(root)?;
    let status_platform = repo
        .status(gix::progress::Discard)
        .map_err(|err| GitError::Gix {
            message: format!("failed to initialize gix status: {err}"),
        })?
        .untracked_files(UntrackedFiles::Files);

    let iter = status_platform
        .into_iter(Vec::new())
        .map_err(|err| GitError::Gix {
            message: format!("failed to iterate gix status: {err}"),
        })?;

    let mut merged: BTreeMap<String, RawStatusEntry> = BTreeMap::new();

    for item_res in iter {
        let item = item_res.map_err(|err| GitError::Gix {
            message: format!("gix status item error: {err}"),
        })?;

        let raw_path = item.location().to_str_lossy().replace('\\', "/");
        let Ok(clean_path) =
            validate_allowlisted_path_canonical(&canonical_root, &raw_path, media_prefix)
        else {
            continue;
        };

        match item {
            StatusItem::TreeIndex(change) => {
                use gix::diff::index::Change;
                let st = match change {
                    Change::Addition { .. } => FileChangeStatus::Added,
                    Change::Deletion { .. } => FileChangeStatus::Deleted,
                    Change::Modification { .. } => FileChangeStatus::Modified,
                    Change::Rewrite { .. } => FileChangeStatus::Renamed,
                };
                let entry = merged.entry(clean_path).or_insert(RawStatusEntry {
                    staged: false,
                    unstaged: false,
                    staged_status: None,
                    unstaged_status: None,
                });
                entry.staged = true;
                entry.staged_status = Some(st);
            }
            StatusItem::IndexWorktree(iw_item) => {
                let Some(summary) = iw_item.summary() else {
                    continue;
                };
                use gix::status::index_worktree::iter::Summary;
                let st = match summary {
                    Summary::Added | Summary::IntentToAdd | Summary::Copied => {
                        FileChangeStatus::Added
                    }
                    Summary::Removed => FileChangeStatus::Deleted,
                    Summary::Modified | Summary::TypeChange | Summary::Conflict => {
                        FileChangeStatus::Modified
                    }
                    Summary::Renamed => FileChangeStatus::Renamed,
                };
                let entry = merged.entry(clean_path).or_insert(RawStatusEntry {
                    staged: false,
                    unstaged: false,
                    staged_status: None,
                    unstaged_status: None,
                });
                entry.unstaged = true;
                entry.unstaged_status = Some(st);
            }
        }
    }

    let head_tree = repo.head_tree().ok();
    let mut results = Vec::with_capacity(merged.len());

    for (path, info) in merged {
        let in_head = head_tree
            .as_ref()
            .and_then(|tree| tree.lookup_entry_by_path(&path).ok().flatten())
            .is_some();
        let on_disk = canonical_root.join(&path).is_file();

        // If a newly staged file was subsequently deleted from the worktree and never in HEAD,
        // skip it (net zero change vs HEAD).
        if !in_head && !on_disk {
            continue;
        }

        let effective_status = if !in_head && on_disk {
            FileChangeStatus::Added
        } else if in_head && !on_disk {
            FileChangeStatus::Deleted
        } else {
            info.staged_status
                .or(info.unstaged_status)
                .unwrap_or(FileChangeStatus::Modified)
        };

        let (additions, deletions, is_binary, unchanged) = if compute_diff_stats {
            compute_file_line_stats_with_tree(
                &canonical_root,
                head_tree.as_ref(),
                &path,
                effective_status,
                in_head,
                on_disk,
            )
        } else {
            (0, 0, false, false)
        };

        // If the file exists in both HEAD and worktree with zero net byte diff, skip it.
        if unchanged {
            continue;
        }

        results.push(ChangedFile {
            category: category_for_path_with_media(&path, media_prefix).to_owned(),
            status: effective_status,
            status_code: effective_status.code().to_owned(),
            path,
            staged: info.staged,
            unstaged: info.unstaged,
            additions,
            deletions,
            is_binary,
        });
    }

    Ok(results)
}

/// Fast line-stat counter for `GitService::status()` avoiding full hunk/unified-diff allocations
/// and reading HEAD/worktree bytes at most once per changed file.
///
/// Returns `(additions, deletions, is_binary, unchanged_vs_head)`.
fn compute_file_line_stats_with_tree(
    canonical_root: &Path,
    head_tree: Option<&gix::Tree<'_>>,
    rel_path: &str,
    status: FileChangeStatus,
    in_head: bool,
    on_disk: bool,
) -> (usize, usize, bool, bool) {
    let mut old_bytes = match status {
        FileChangeStatus::Added => Some(Vec::new()),
        _ => read_head_blob_bytes(head_tree, rel_path),
    };
    let mut old_truncated = false;
    if let Some(ref mut bytes) = old_bytes
        && bytes.len() > MAX_DIFF_BYTES
    {
        bytes.truncate(MAX_DIFF_BYTES);
        old_truncated = true;
    }

    let (new_bytes, new_truncated) = match status {
        FileChangeStatus::Deleted => (Vec::new(), false),
        _ => match read_worktree_bytes_capped(&canonical_root.join(rel_path)) {
            Ok(pair) => pair,
            Err(_) => return (0, 0, false, false),
        },
    };
    let truncated = old_truncated || new_truncated;

    if in_head && on_disk && !truncated && old_bytes.as_deref() == Some(new_bytes.as_slice()) {
        return (0, 0, false, true);
    }

    let old_slice = old_bytes.as_deref().unwrap_or(&[]);
    let is_binary = is_binary_bytes(old_slice) || is_binary_bytes(&new_bytes);
    if is_binary {
        return (0, 0, true, false);
    }

    let (Ok(old_text), Ok(new_text)) = (
        std::str::from_utf8(old_slice),
        std::str::from_utf8(&new_bytes),
    ) else {
        return (0, 0, true, false);
    };
    let input = InternedInput::new(old_text, new_text);
    let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);
    let additions = diff.count_additions() as usize;
    let deletions = diff.count_removals() as usize;

    (additions, deletions, false, false)
}

fn read_head_blob_bytes(head_tree: Option<&gix::Tree<'_>>, rel_path: &str) -> Option<Vec<u8>> {
    let entry = head_tree?.lookup_entry_by_path(rel_path).ok().flatten()?;
    let obj = entry.object().ok()?;
    if obj.kind != gix::object::Kind::Blob {
        return None;
    }
    Some(obj.into_blob().take_data())
}

fn read_worktree_bytes_capped(abs_path: &Path) -> Result<(Vec<u8>, bool), std::io::Error> {
    let file = File::open(abs_path)?;
    let mut buf = Vec::new();
    file.take((MAX_DIFF_BYTES + 1) as u64)
        .read_to_end(&mut buf)?;
    let truncated = buf.len() > MAX_DIFF_BYTES;
    if truncated {
        buf.truncate(MAX_DIFF_BYTES);
    }
    Ok((buf, truncated))
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    let sample_len = bytes.len().min(BINARY_PROBE_BYTES);
    bytes[..sample_len].contains(&0)
}

fn read_file_diff_sync(
    root: &Path,
    raw_path: &str,
    media_prefix: Option<&str>,
) -> Result<FileDiff, GitError> {
    let repo = open_repo_exact(root)?;
    let canonical_root = fs::canonicalize(root)?;
    let clean_path = validate_allowlisted_path_with_media(&canonical_root, raw_path, media_prefix)?;
    let head_tree = repo.head_tree().ok();

    let in_head = head_tree
        .as_ref()
        .and_then(|t| t.lookup_entry_by_path(&clean_path).ok().flatten())
        .is_some();
    let on_disk = canonical_root.join(&clean_path).is_file();
    let status = match (in_head, on_disk) {
        (false, true) => FileChangeStatus::Added,
        (true, false) => FileChangeStatus::Deleted,
        _ => FileChangeStatus::Modified,
    };

    compute_file_diff_with_tree(&canonical_root, head_tree.as_ref(), &clean_path, status)
}

fn compute_file_diff_with_tree(
    canonical_root: &Path,
    head_tree: Option<&gix::Tree<'_>>,
    clean_path: &str,
    status: FileChangeStatus,
) -> Result<FileDiff, GitError> {
    let mut truncated = false;

    let old_bytes = read_head_blob_bytes(head_tree, clean_path).map(|mut b| {
        if b.len() > MAX_DIFF_BYTES {
            truncated = true;
            b.truncate(MAX_DIFF_BYTES);
        }
        b
    });

    let abs_path = canonical_root.join(clean_path);
    let new_bytes = match read_worktree_bytes_capped(&abs_path) {
        Ok((bytes, was_trunc)) => {
            if was_trunc {
                truncated = true;
            }
            Some(bytes)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => return Err(GitError::Io(err)),
    };

    let old_slice = old_bytes.as_deref().unwrap_or(&[]);
    let new_slice = new_bytes.as_deref().unwrap_or(&[]);

    if is_binary_bytes(old_slice) || is_binary_bytes(new_slice) {
        return Ok(FileDiff {
            path: clean_path.to_owned(),
            status,
            status_code: status.code().to_owned(),
            is_binary: true,
            truncated,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
            unified: format!("Binary file {clean_path} differs"),
        });
    }

    let Ok(old_str) = std::str::from_utf8(old_slice) else {
        return Ok(FileDiff {
            path: clean_path.to_owned(),
            status,
            status_code: status.code().to_owned(),
            is_binary: true,
            truncated,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
            unified: format!("Binary file {clean_path} differs"),
        });
    };
    let Ok(new_str) = std::str::from_utf8(new_slice) else {
        return Ok(FileDiff {
            path: clean_path.to_owned(),
            status,
            status_code: status.code().to_owned(),
            is_binary: true,
            truncated,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
            unified: format!("Binary file {clean_path} differs"),
        });
    };

    let input = InternedInput::new(old_str, new_str);
    let diff = diff_with_slider_heuristics(Algorithm::Histogram, &input);
    let additions = diff.count_additions() as usize;
    let deletions = diff.count_removals() as usize;

    let raw_hunks: Vec<(std::ops::Range<usize>, std::ops::Range<usize>)> = diff
        .hunks()
        .map(|h| {
            (
                h.before.start as usize..h.before.end as usize,
                h.after.start as usize..h.after.end as usize,
            )
        })
        .collect();

    let before_len = input.before.len();
    let after_len = input.after.len();

    // Group adjacent raw hunks whose context windows overlap or touch.
    let mut grouped: Vec<Vec<(std::ops::Range<usize>, std::ops::Range<usize>)>> = Vec::new();
    for (b_rng, a_rng) in raw_hunks {
        if let Some(last_group) = grouped.last_mut()
            && let Some((prev_b, _)) = last_group.last()
            && b_rng.start <= prev_b.end.saturating_add(DIFF_CONTEXT_LINES * 2)
        {
            last_group.push((b_rng, a_rng));
            continue;
        }
        grouped.push(vec![(b_rng, a_rng)]);
    }

    let mut hunks = Vec::with_capacity(grouped.len());
    let mut unified = String::new();

    for group in grouped {
        let first_b = group[0].0.start;
        let first_a = group[0].1.start;
        let last_b = group[group.len() - 1].0.end;
        let last_a = group[group.len() - 1].1.end;

        let ctx_b_start = first_b.saturating_sub(DIFF_CONTEXT_LINES);
        let ctx_a_start = first_a.saturating_sub(DIFF_CONTEXT_LINES);
        let ctx_b_end = (last_b + DIFF_CONTEXT_LINES).min(before_len);
        let ctx_a_end = (last_a + DIFF_CONTEXT_LINES).min(after_len);

        let old_lines_count = ctx_b_end.saturating_sub(ctx_b_start);
        let new_lines_count = ctx_a_end.saturating_sub(ctx_a_start);
        let old_start_1 = if old_lines_count == 0 {
            ctx_b_start
        } else {
            ctx_b_start + 1
        };
        let new_start_1 = if new_lines_count == 0 {
            ctx_a_start
        } else {
            ctx_a_start + 1
        };

        let header = format!(
            "@@ -{old_start_1},{old_lines_count} +{new_start_1},{new_lines_count} @@"
        );
        unified.push_str(&header);
        unified.push('\n');

        let mut lines = Vec::new();
        let mut cur_b = ctx_b_start;
        let mut cur_a = ctx_a_start;

        for (b_rng, a_rng) in group {
            // Leading / interstitial context lines.
            while cur_b < b_rng.start && cur_a < a_rng.start {
                let text = strip_line_ending(input.interner[input.before[cur_b]]);
                unified.push(' ');
                unified.push_str(&text);
                unified.push('\n');
                lines.push(DiffLine {
                    kind: DiffLineKind::Context,
                    old_line: Some(cur_b + 1),
                    new_line: Some(cur_a + 1),
                    content: text,
                });
                cur_b += 1;
                cur_a += 1;
            }
            // Removed lines.
            while cur_b < b_rng.end {
                let text = strip_line_ending(input.interner[input.before[cur_b]]);
                unified.push('-');
                unified.push_str(&text);
                unified.push('\n');
                lines.push(DiffLine {
                    kind: DiffLineKind::Removed,
                    old_line: Some(cur_b + 1),
                    new_line: None,
                    content: text,
                });
                cur_b += 1;
            }
            // Added lines.
            while cur_a < a_rng.end {
                let text = strip_line_ending(input.interner[input.after[cur_a]]);
                unified.push('+');
                unified.push_str(&text);
                unified.push('\n');
                lines.push(DiffLine {
                    kind: DiffLineKind::Added,
                    old_line: None,
                    new_line: Some(cur_a + 1),
                    content: text,
                });
                cur_a += 1;
            }
        }

        // Trailing context lines.
        while cur_b < ctx_b_end && cur_a < ctx_a_end {
            let text = strip_line_ending(input.interner[input.before[cur_b]]);
            unified.push(' ');
            unified.push_str(&text);
            unified.push('\n');
            lines.push(DiffLine {
                kind: DiffLineKind::Context,
                old_line: Some(cur_b + 1),
                new_line: Some(cur_a + 1),
                content: text,
            });
            cur_b += 1;
            cur_a += 1;
        }

        hunks.push(DiffHunk {
            header,
            old_start: old_start_1,
            old_lines: old_lines_count,
            new_start: new_start_1,
            new_lines: new_lines_count,
            lines,
        });
    }

    Ok(FileDiff {
        path: clean_path.to_owned(),
        status,
        status_code: status.code().to_owned(),
        is_binary: false,
        truncated,
        additions,
        deletions,
        hunks,
        unified,
    })
}

fn strip_line_ending(line: &str) -> String {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .or_else(|| line.strip_suffix('\r'))
        .unwrap_or(line)
        .to_owned()
}

fn read_log_sync(root: &Path, limit: usize) -> Result<Vec<CommitRecord>, GitError> {
    let repo = open_repo_exact(root)?;
    let head = repo.head().map_err(|err| GitError::Gix {
        message: format!("failed to inspect HEAD: {err}"),
    })?;
    if head.is_unborn() {
        return Ok(Vec::new());
    }
    let Some(head_id) = head.id().map(|id| id.detach()) else {
        return Ok(Vec::new());
    };

    let (_, _, _, unpushed_ids) = compute_upstream_divergence(&repo);
    let capped_limit = limit.clamp(1, MAX_LOG_LIMIT);

    let walk = repo
        .rev_walk([head_id])
        .sorting(Sorting::ByCommitTime(CommitTimeOrder::NewestFirst))
        .all()
        .map_err(|err| GitError::Gix {
            message: format!("failed to start rev_walk: {err}"),
        })?;

    let mut records = Vec::new();
    for info_res in walk.take(capped_limit) {
        let info = info_res.map_err(|err| GitError::Gix {
            message: format!("rev_walk iteration error: {err}"),
        })?;
        let commit = info.object().map_err(|err| GitError::Gix {
            message: format!("failed to decode commit object: {err}"),
        })?;

        let hash = commit.id.to_string();
        let short_hash = commit
            .short_id()
            .map(|p| p.to_string())
            .unwrap_or_else(|_| hash.chars().take(7).collect());

        let msg_ref = commit.message().map_err(|err| GitError::Gix {
            message: format!("failed to decode commit message: {err}"),
        })?;
        let summary = msg_ref.title.to_str_lossy().trim().to_owned();
        let body = msg_ref
            .body
            .map(|b| b.to_str_lossy().trim().to_owned())
            .filter(|b| !b.is_empty());

        let (author_name, author_email) = commit
            .author()
            .map(|sig| {
                (
                    sig.name.to_str_lossy().into_owned(),
                    sig.email.to_str_lossy().into_owned(),
                )
            })
            .unwrap_or_else(|_| ("Unknown".to_owned(), String::new()));

        let committed_at = commit
            .time()
            .ok()
            .and_then(|t| Utc.timestamp_opt(t.seconds, 0).single())
            .unwrap_or_else(Utc::now);

        let changed_files = collect_commit_changed_files(&repo, &commit);

        records.push(CommitRecord {
            is_unpushed: unpushed_ids.contains(&commit.id),
            hash,
            short_hash,
            summary,
            body,
            author_name,
            author_email,
            committed_at,
            changed_files,
        });
    }

    Ok(records)
}

fn collect_commit_changed_files(repo: &gix::Repository, commit: &gix::Commit<'_>) -> Vec<String> {
    let Ok(commit_tree) = commit.tree() else {
        return Vec::new();
    };
    let parent_tree = commit
        .parent_ids()
        .next()
        .and_then(|pid| pid.object().ok())
        .and_then(|obj| obj.into_commit().tree().ok());

    let mut opts = gix::diff::Options::default();
    opts.track_path();

    let Ok(changes) = repo.diff_tree_to_tree(parent_tree.as_ref(), Some(&commit_tree), Some(opts))
    else {
        return Vec::new();
    };

    let mut files: BTreeSet<String> = BTreeSet::new();
    for change in changes {
        let loc = change.location().to_str_lossy().replace('\\', "/");
        if is_safe_history_path(&loc) {
            files.insert(loc);
        }
    }
    files.into_iter().collect()
}

// =============================================================================
// Hardened Non-Interactive `git` CLI Subprocess Execution & `index.lock` Retry
// =============================================================================

/// Index file for one commit, removed when dropped.
struct PrivateIndex(PathBuf);

impl PrivateIndex {
    fn new(git_dir: &Path) -> Self {
        Self(git_dir.join(format!("stoke-index-{}", std::process::id())))
    }
}

impl Drop for PrivateIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Waits for another Git process to release the user's index, which is updated after the commit.
pub(crate) async fn wait_for_index_lock(git_dir: &Path) -> Result<(), GitError> {
    let lock = git_dir.join("index.lock");
    for delay_ms in INDEX_LOCK_BACKOFF_MS {
        if !lock.exists() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
    }
    if lock.exists() {
        return Err(GitError::IndexLocked {
            path: ".git/index.lock".to_owned(),
            attempts: INDEX_LOCK_MAX_ATTEMPTS,
        });
    }
    Ok(())
}

async fn run_git_with_lock_retry(
    canonical_root: &Path,
    subcommand: &str,
    args: &[String],
    author: &GitAuthor,
    committer: &GitAuthor,
    index: Option<&Path>,
) -> Result<String, GitError> {
    for (attempt, &base_delay_ms) in INDEX_LOCK_BACKOFF_MS.iter().enumerate() {
        let output =
            run_git_once(canonical_root, subcommand, args, author, committer, index).await?;
        if output.status.success() {
            return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
        }

        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let combined = if stderr.is_empty() {
            stdout
        } else {
            stderr.clone()
        };

        if is_index_lock_error(&combined) {
            if attempt + 1 < INDEX_LOCK_MAX_ATTEMPTS {
                let jitter_ms = u64::try_from((attempt * 7) % 25).unwrap_or(0);
                let wait = Duration::from_millis(base_delay_ms + jitter_ms);
                tracing::debug!(
                    target: "stoke::git",
                    subcommand,
                    attempt = attempt + 1,
                    wait_ms = wait.as_millis(),
                    "transient .git/index.lock contention; retrying"
                );
                tokio::time::sleep(wait).await;
                continue;
            }
            return Err(GitError::IndexLocked {
                path: ".git/index.lock".to_owned(),
                attempts: INDEX_LOCK_MAX_ATTEMPTS,
            });
        }

        return Err(GitError::CommandFailed {
            subcommand: subcommand.to_owned(),
            stderr: combined,
        });
    }

    Err(GitError::IndexLocked {
        path: ".git/index.lock".to_owned(),
        attempts: INDEX_LOCK_MAX_ATTEMPTS,
    })
}

pub(crate) fn is_index_lock_error(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("index.lock")
        && (lower.contains("file exists")
            || lower.contains("unable to create")
            || lower.contains("another git process"))
}

/// Strips inherited Git/SSH override environment variables that could redirect a `git`
/// subprocess away from `canonical_root`, and marks `canonical_root` as an explicit
/// `safe.directory` so containerized non-root UIDs (e.g. Docker UID `10001` with a host
/// `.git` bind mount) are not rejected by Git's ownership check.
pub(crate) fn apply_hardened_git_env_and_safe_dir(
    cmd: &mut Command,
    canonical_root: &Path,
    custom_index: Option<&Path>,
) {
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_PROXY_COMMAND",
        "SSH_AUTH_SOCK",
    ] {
        cmd.env_remove(var);
    }
    if let Some(index) = custom_index {
        cmd.env("GIT_INDEX_FILE", index);
    } else {
        cmd.env_remove("GIT_INDEX_FILE");
    }
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("-c")
        .arg(format!("safe.directory={}", canonical_root.display()));
}

async fn run_git_once(
    canonical_root: &Path,
    subcommand: &str,
    args: &[String],
    author: &GitAuthor,
    committer: &GitAuthor,
    index: Option<&Path>,
) -> Result<std::process::Output, GitError> {
    let mut cmd = Command::new("git");
    apply_hardened_git_env_and_safe_dir(&mut cmd, canonical_root, index);
    cmd.current_dir(canonical_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // Strict non-interactive, literal-pathspec & network-disabled guards (`R5.1 §3.2`).
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("SSH_ASKPASS", "/usr/bin/false")
        .env("GIT_SSH_COMMAND", "false")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("LC_ALL", "C")
        .env("GIT_AUTHOR_NAME", &author.name)
        .env("GIT_AUTHOR_EMAIL", &author.email)
        .env("GIT_COMMITTER_NAME", &committer.name)
        .env("GIT_COMMITTER_EMAIL", &committer.email)
        // Hardened per-invocation Git config flags (disable ext protocol, gpg pinentry, fsmonitor, and hooks).
        .arg("-c")
        .arg("protocol.ext.allow=never")
        .arg("-c")
        .arg("commit.gpgsign=false")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        // Record a rename that changes only letter case instead of keeping the old name.
        .arg("-c")
        .arg("core.ignorecase=false")
        .arg("-c")
        .arg(format!("user.name={}", committer.name))
        .arg("-c")
        .arg(format!("user.email={}", committer.email))
        .args(args);

    let child = cmd.spawn()?;
    match tokio::time::timeout(GIT_COMMAND_TIMEOUT, child.wait_with_output()).await {
        Ok(res) => res.map_err(GitError::Io),
        Err(_) => Err(GitError::CommandTimeout {
            subcommand: subcommand.to_owned(),
            timeout_secs: GIT_COMMAND_TIMEOUT.as_secs(),
        }),
    }
}

// =============================================================================
// Unit & Integration Tests (`cargo test -p stoke-git`)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;
    use tempfile::TempDir;

    fn git_setup(root: &Path, args: &[&str]) {
        let output = StdCommand::new("git")
            .current_dir(root)
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(["-c", "user.name=Init Bot", "-c", "user.email=init@stoke.test"])
            .args(args)
            .output()
            .expect("spawn git setup command");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn write_file(root: &Path, rel: &str, bytes: &[u8]) {
        let abs = root.join(rel);
        if let Some(parent) = abs.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&abs, bytes).unwrap();
    }

    fn git_output(dir: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git").current_dir(dir).args(args).output().unwrap();
        String::from_utf8(output.stdout).unwrap()
    }

    fn init_fixture_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        git_setup(dir.path(), &["init", "-b", "main"]);
        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            b"---\ntitle: Hello Stoke\nstatus: draft\n---\nInitial body line.\n",
        );
        write_file(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            b"handle: article\ntitle: Article\n",
        );
        git_setup(dir.path(), &["add", "."]);
        git_setup(dir.path(), &["commit", "-m", "chore: initial content"]);
        dir
    }

    #[tokio::test]
    async fn status_diff_log_and_attributed_commit_work_end_to_end() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());

        // Initially clean
        let summary = svc.summary("main").await;
        assert!(summary.is_repo);
        assert_eq!(summary.branch, "main");
        assert!(!summary.unborn);
        assert!(!summary.detached);
        assert_eq!(summary.changed_count, 0);
        assert!(svc.status().await.unwrap().is_empty());

        // Modify an existing article, add a new article, delete blueprint, and create ignored sensitive files.
        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            b"---\ntitle: Hello Stoke\nstatus: published\n---\nInitial body line.\nSecond paragraph.\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/new-post.md",
            b"---\ntitle: New Post\n---\nFresh post.\n",
        );
        fs::remove_file(dir.path().join("blueprints/collections/articles/article.yaml")).unwrap();
        // Sensitive & non-allowlisted files MUST NOT appear in status
        write_file(dir.path(), ".env", b"APP_KEY=super-secret\n");
        write_file(dir.path(), "storage/stoke.sqlite", b"sqlite-bytes");
        write_file(dir.path(), "README.md", b"outside allowlist");

        let changes = svc.status().await.unwrap();
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "blueprints/collections/articles/article.yaml",
                "content/collections/articles/hello.md",
                "content/collections/articles/new-post.md",
            ]
        );
        assert_eq!(changes[0].status, FileChangeStatus::Deleted);
        assert_eq!(changes[0].status_code, "D");
        assert_eq!(changes[1].status, FileChangeStatus::Modified);
        assert_eq!(changes[1].status_code, "M");
        assert_eq!(changes[1].additions, 2);
        assert_eq!(changes[1].deletions, 1);
        assert_eq!(changes[2].status, FileChangeStatus::Added);
        assert_eq!(changes[2].status_code, "A");

        // Diff modified file
        let diff = svc
            .diff_file("content/collections/articles/hello.md")
            .await
            .unwrap();
        assert!(!diff.is_binary);
        assert!(!diff.truncated);
        assert_eq!(diff.additions, 2);
        assert_eq!(diff.deletions, 1);
        assert!(!diff.hunks.is_empty());
        assert!(diff.unified.contains("-status: draft"));
        assert!(diff.unified.contains("+status: published"));
        assert!(diff.unified.contains("+Second paragraph."));

        // Stage an unrelated outside file in git directly and verify `--only` does NOT sweep it into our commit!
        git_setup(dir.path(), &["add", "README.md"]);

        let author = GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev");
        let commit_res = svc
            .stage_and_commit(
                &[
                    "content/collections/articles/hello.md".to_owned(),
                    "content/collections/articles/new-post.md".to_owned(),
                    "blueprints/collections/articles/article.yaml".to_owned(),
                ],
                "content: publish hello and add new post",
                &author,
            )
            .await
            .unwrap();

        assert_eq!(commit_res.branch, "main");
        assert_eq!(commit_res.author_name, "Theo Brennan");
        assert_eq!(commit_res.author_email, "theo@fieldnotes.dev");
        assert_eq!(commit_res.committed_files.len(), 3);
        assert!(!commit_res.hash.is_empty());
        assert!(!commit_res.short_hash.is_empty());

        // Verify log reflects exact author & changed files (and did NOT commit README.md or .env)
        let log = svc.log(10).await.unwrap();
        assert_eq!(log.len(), 2);
        assert_eq!(log[0].summary, "content: publish hello and add new post");
        assert_eq!(log[0].author_name, "Theo Brennan");
        assert_eq!(log[0].author_email, "theo@fieldnotes.dev");
        assert!(
            !log[0].changed_files.iter().any(|p| p == "README.md" || p == ".env"),
            "unrelated staged file must never be swept into CMS commit: {:?}",
            log[0].changed_files
        );
        assert!(log[0]
            .changed_files
            .contains(&"content/collections/articles/hello.md".to_owned()));

        // Working tree allowlisted files are now clean
        assert!(svc.status().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn unborn_repository_handles_status_diff_log_and_initial_commit() {
        let dir = TempDir::new().unwrap();
        git_setup(dir.path(), &["init", "-b", "main"]);
        write_file(
            dir.path(),
            "content/collections/pages/home.md",
            b"---\ntitle: Home\n---\nWelcome!\n",
        );

        let svc = GitService::new(dir.path());
        let summary = svc.summary("main").await;
        assert!(summary.is_repo);
        assert!(summary.unborn);
        assert_eq!(summary.branch, "main");
        assert_eq!(summary.changed_count, 1);

        assert!(svc.log(10).await.unwrap().is_empty());

        let changes = svc.status().await.unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].status, FileChangeStatus::Added);

        let diff = svc
            .diff_file("content/collections/pages/home.md")
            .await
            .unwrap();
        assert_eq!(diff.status, FileChangeStatus::Added);
        assert_eq!(diff.additions, 4);
        assert_eq!(diff.deletions, 0);

        let res = svc
            .stage_and_commit(
                &["content/collections/pages/home.md".to_owned()],
                "content: initial home page",
                &GitAuthor::mcp_agent(Some("editorial-bot via MCP")),
            )
            .await
            .unwrap();
        assert_eq!(res.author_name, "editorial-bot via MCP");
        assert_eq!(res.author_email, "mcp@stoke.local");
        assert_eq!(svc.log(10).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn rejects_sensitive_paths_traversal_flags_and_symlinks() {
        let dir = init_fixture_repo();
        let outside = TempDir::new().unwrap();
        write_file(outside.path(), "secret.txt", b"outside secret");
        write_file(dir.path(), ".env", b"SECRET=1");
        write_file(dir.path(), ".env.production", b"SECRET=2");
        write_file(dir.path(), "config/.env", b"SECRET=3");
        write_file(dir.path(), "storage/stoke.sqlite", b"db");
        write_file(dir.path(), "storage/stoke.sqlite-wal", b"wal");
        write_file(dir.path(), "content/leak.sqlite", b"db");
        write_file(dir.path(), "config/private.key", b"key");
        write_file(dir.path(), "src/main.rs", b"fn main() {}");

        let svc = GitService::new(dir.path());
        let author = GitAuthor::stoke_default();

        for forbidden in [
            ".env",
            ".env.production",
            "config/.env",
            "config/.env.local",
            "storage/stoke.sqlite",
            "storage/stoke.sqlite-wal",
            "content/leak.sqlite",
            "config/private.key",
            ".git/config",
            "src/main.rs",
            "../secret.txt",
            "content/../../.env",
            "/etc/passwd",
            "content\\evil.md",
            "-rf",
            "--all",
            "content/*",
            "content/collections/articles/*.md",
            "content/collections/articles/h?llo.md",
            "content/collections/articles/[a-z].md",
            ":(top)content/collections/articles/hello.md",
            "content/foo\0bar.md",
            "",
        ] {
            let err = svc
                .stage_and_commit(&[forbidden.to_owned()], "bad attempt", &author)
                .await
                .expect_err(&format!("expected '{forbidden}' to be rejected"));
            assert!(
                matches!(err, GitError::DisallowedPath { .. }),
                "expected DisallowedPath for '{forbidden}', got {err:?}"
            );
            assert!(
                matches!(
                    svc.diff_file(forbidden).await,
                    Err(GitError::DisallowedPath { .. })
                ),
                "diff_file must also reject '{forbidden}'"
            );
        }

        // Symlink rejection (both escaping symlink and in-repo symlink inside content/)
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let escape_link = dir.path().join("content/escape.md");
            symlink(outside.path().join("secret.txt"), &escape_link).unwrap();
            assert!(matches!(
                svc.stage_and_commit(&["content/escape.md".to_owned()], "sym", &author)
                    .await,
                Err(GitError::DisallowedPath { .. })
            ));

            let internal_link = dir.path().join("content/alias.md");
            symlink(
                dir.path().join("content/collections/articles/hello.md"),
                &internal_link,
            )
            .unwrap();
            assert!(matches!(
                svc.stage_and_commit(&["content/alias.md".to_owned()], "sym2", &author)
                    .await,
                Err(GitError::DisallowedPath { .. })
            ));
        }
    }

    #[tokio::test]
    async fn does_not_climb_into_parent_git_repository() {
        let parent = init_fixture_repo();
        let child_workspace = parent.path().join("nested_non_git_project");
        fs::create_dir_all(&child_workspace).unwrap();

        let svc = GitService::new(&child_workspace);
        assert!(!svc.is_repo_sync());
        let summary = svc.summary("main").await;
        assert!(!summary.is_repo);
        assert_eq!(summary.synced_label, "local files");
        assert!(matches!(
            svc.status().await,
            Err(GitError::NotARepository { .. })
        ));
    }

    #[tokio::test]
    async fn handles_binary_files_and_empty_or_unchanged_commits() {
        let dir = init_fixture_repo();
        write_file(
            dir.path(),
            "content/binary-blob.bin",
            &[0x89, 0x50, 0x4E, 0x47, 0x00, 0x01, 0x02],
        );
        let svc = GitService::new(dir.path());
        let diff = svc.diff_file("content/binary-blob.bin").await.unwrap();
        assert!(diff.is_binary);
        assert!(diff.hunks.is_empty());

        // Empty commit message rejected
        assert!(matches!(
            svc.stage_and_commit(
                &["content/binary-blob.bin".to_owned()],
                "   \n  ",
                &GitAuthor::stoke_default()
            )
            .await,
            Err(GitError::InvalidCommitMessage { .. })
        ));

        // Unchanged file yields NothingToCommit
        assert!(matches!(
            svc.stage_and_commit(
                &["content/collections/articles/hello.md".to_owned()],
                "noop",
                &GitAuthor::stoke_default()
            )
            .await,
            Err(GitError::NothingToCommit)
        ));
    }

    #[tokio::test]
    async fn retries_transient_index_lock_and_never_deletes_persistent_lock() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());
        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            b"---\ntitle: Updated While Locked\n---\nBody.\n",
        );

        let lock_path = dir.path().join(".git/index.lock");
        fs::write(&lock_path, b"external-lock").unwrap();

        // 1. Persistent lock -> fails after INDEX_LOCK_MAX_ATTEMPTS and preserves lock file!
        let err = svc
            .stage_and_commit(
                &["content/collections/articles/hello.md".to_owned()],
                "content: locked attempt",
                &GitAuthor::stoke_default(),
            )
            .await
            .expect_err("persistent index.lock must fail");
        assert!(
            matches!(
                err,
                GitError::IndexLocked {
                    attempts: INDEX_LOCK_MAX_ATTEMPTS,
                    ..
                }
            ),
            "expected IndexLocked, got {err:?}"
        );
        assert!(
            lock_path.exists(),
            "GitService MUST NEVER delete .git/index.lock!"
        );

        // 2. Transient lock released after 120ms -> retry succeeds automatically!
        let lock_to_release = lock_path.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            let _ = fs::remove_file(lock_to_release);
        });

        let ok = svc
            .stage_and_commit(
                &["content/collections/articles/hello.md".to_owned()],
                "content: succeeds after lock release",
                &GitAuthor::stoke_default(),
            )
            .await
            .expect("transient lock retry should succeed");
        assert_eq!(ok.summary, "content: succeeds after lock release");
    }

    #[tokio::test]
    async fn auto_commit_handles_untracked_deletes_moves_and_large_saves() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());
        let config = GitConfig {
            enabled: true,
            auto_commit: true,
            ..GitConfig::default()
        };
        let commit = async |paths: &[&str]| {
            let paths: Vec<String> = paths.iter().map(|p| (*p).to_owned()).collect();
            svc.auto_commit_paths(&config, &paths, "tags", "delete", "x", &GitAuthor::stoke_default())
                .await
        };

        // Created and deleted without a commit in between: Git never knew the second path.
        let kept = "content/taxonomies/tags/kept.yaml";
        write_file(dir.path(), kept, b"title: Kept\n");
        let result = commit(&[kept, "content/taxonomies/tags/gone.yaml"]).await.unwrap();
        assert_eq!(result.committed_files, [kept]);
        assert!(commit(&["content/taxonomies/tags/gone.yaml"]).await.is_none());

        // A move commits the new file and the removal of the old one.
        let moved = "content/taxonomies/tags/moved.yaml";
        fs::rename(dir.path().join(kept), dir.path().join(moved)).unwrap();
        commit(&[moved, kept]).await.unwrap();
        assert!(svc.status().await.unwrap().iter().all(|f| !f.path.contains("taxonomies")));

        // A rename that changes only letter case drops the old name, also where the disk ignores case.
        let upper = "content/taxonomies/tags/MOVED.yaml";
        fs::rename(dir.path().join(moved), dir.path().join(upper)).unwrap();
        assert_eq!(commit(&[upper, moved]).await.unwrap().committed_files, [upper, moved]);
        let tree = git_output(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]);
        assert!(tree.contains(upper) && !tree.contains(moved), "{tree}");

        // macOS hands out decomposed names that Git stores composed.
        let decomposed = "content/taxonomies/tags/cafe\u{301}.yaml";
        write_file(dir.path(), decomposed, b"title: Cafe\n");
        commit(&[decomposed]).await.unwrap();
        fs::remove_file(dir.path().join(decomposed)).unwrap();
        commit(&[decomposed]).await.unwrap();
        assert!(!git_output(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]).contains("caf"));

        let many: Vec<String> = (0..MAX_STAGE_PATHS + 1)
            .map(|i| format!("content/taxonomies/tags/t{i}.yaml"))
            .collect();
        for path in &many {
            write_file(dir.path(), path, b"title: T\n");
        }
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        commit(&many).await.unwrap();
        assert!(svc.status().await.unwrap().iter().all(|f| !f.path.contains("taxonomies")));
    }

    #[tokio::test]
    async fn the_first_commit_of_a_repository_works() {
        let dir = TempDir::new().unwrap();
        git_setup(dir.path(), &["init", "-b", "main"]);
        let path = "content/taxonomies/tags/first.yaml".to_owned();
        write_file(dir.path(), &path, b"title: First\n");
        let svc = GitService::new(dir.path());
        let paths = [path.clone()];
        let author = GitAuthor::stoke_default();
        let result = svc.stage_and_commit(&paths, "content: first", &author).await.unwrap();
        assert_eq!(result.committed_files, [path]);
        assert!(svc.status().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn commits_skip_ignored_files_and_never_touch_what_the_user_staged() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());
        let author = GitAuthor::stoke_default();
        let [public, secret, theirs] =
            ["public", "secret", "theirs"].map(|n| format!("content/taxonomies/tags/{n}.yaml"));
        write_file(dir.path(), ".gitignore", b"secret.yaml\n");
        for path in [&public, &secret, &theirs] {
            write_file(dir.path(), path, b"title: T\n");
        }
        git_setup(dir.path(), &["add", &theirs]);
        let staged = || git_output(dir.path(), &["diff", "--cached", "--name-only"]);

        let paths = [public.clone(), secret.clone()];
        let result = svc.stage_and_commit(&paths, "content: tags", &author).await.unwrap();
        assert_eq!(result.committed_files, std::slice::from_ref(&public));
        assert_eq!(staged().trim(), theirs);
        assert!(matches!(
            svc.stage_and_commit(&[secret], "content: secret", &author).await,
            Err(GitError::NothingToCommit)
        ));

        // A commit that can't go through leaves the index as it was.
        write_file(dir.path(), &public, b"title: Changed\n");
        fs::write(dir.path().join(".git/MERGE_HEAD"), "").unwrap();
        assert!(svc.stage_and_commit(&[public], "content: merge", &author).await.is_err());
        assert_eq!(staged().trim(), theirs);
        assert!(!fs::read_dir(dir.path().join(".git")).unwrap().any(|entry| {
            entry.unwrap().file_name().to_string_lossy().starts_with("stoke-index")
        }));
    }

    #[tokio::test]
    async fn auto_commit_helper_respects_config_and_fails_safely() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());
        write_file(
            dir.path(),
            "content/collections/articles/auto.md",
            b"---\ntitle: Auto\n---\nAuto body.\n",
        );

        // Disabled -> None
        let mut cfg = GitConfig::default();
        assert!(
            svc.auto_commit_paths(
                &cfg,
                &["content/collections/articles/auto.md".to_owned()],
                "articles",
                "create",
                "auto",
                &GitAuthor::stoke_default(),
            )
            .await
            .is_none()
        );

        // Enabled + auto_commit: true -> commits cleanly with formatted template
        cfg.enabled = true;
        cfg.auto_commit = true;
        let committed = svc
            .auto_commit_paths(
                &cfg,
                &["content/collections/articles/auto.md".to_owned()],
                "articles",
                "create",
                "auto",
                &GitAuthor::new("Elena Vance", "elena@fieldnotes.dev"),
            )
            .await
            .expect("auto_commit should succeed");
        assert_eq!(committed.summary, "content(articles): create auto");
        assert_eq!(committed.author_name, "Elena Vance");
    }

    #[tokio::test]
    async fn tracks_upstream_ahead_count_and_unpushed_commits() {
        let bare = TempDir::new().unwrap();
        git_setup(bare.path(), &["init", "--bare"]);

        let dir = init_fixture_repo();
        let bare_url = bare.path().to_string_lossy().into_owned();
        git_setup(dir.path(), &["remote", "add", "origin", &bare_url]);
        git_setup(dir.path(), &["push", "-u", "origin", "main"]);

        let svc = GitService::new(dir.path());
        let initial_summary = svc.summary("main").await;
        assert!(initial_summary.has_upstream);
        assert_eq!(initial_summary.ahead, 0);
        assert_eq!(initial_summary.behind, 0);

        // Make 2 local commits -> ahead == 2, top 2 commits flagged `is_unpushed: true`
        for idx in 1..=2 {
            let rel = format!("content/collections/articles/post-{idx}.md");
            write_file(dir.path(), &rel, format!("---\ntitle: Post {idx}\n---\nBody {idx}\n").as_bytes());
            svc.stage_and_commit(
                &[rel],
                &format!("content: add post {idx}"),
                &GitAuthor::new("Theo Brennan", "theo@fieldnotes.dev"),
            )
            .await
            .unwrap();
        }

        let after_summary = svc.summary("main").await;
        assert!(after_summary.has_upstream);
        assert_eq!(after_summary.ahead, 2);
        assert_eq!(after_summary.behind, 0);

        let commits = svc.log(10).await.unwrap();
        assert_eq!(commits.len(), 3);
        assert!(commits[0].is_unpushed);
        assert!(commits[1].is_unpushed);
        assert!(!commits[2].is_unpushed);
    }

    #[tokio::test]
    async fn working_tree_status_reports_non_repo_clean_and_dirty_paths_outside_allowlist() {
        let non_repo = TempDir::new().unwrap();
        let non_repo_status = GitService::new(non_repo.path())
            .working_tree_status()
            .await
            .unwrap();
        assert!(!non_repo_status.is_repo);
        assert!(!non_repo_status.dirty);
        assert_eq!(non_repo_status.changed_count, 0);

        let repo = init_fixture_repo();
        let svc = GitService::new(repo.path());
        let clean = svc.working_tree_status().await.unwrap();
        assert!(clean.is_repo);
        assert!(!clean.dirty);
        assert_eq!(clean.changed_count, 0);

        // Editing a file outside `ALLOWED_PREFIXES` (e.g., `AGENTS.md`) still marks the
        // repository dirty for CLI upgrade pre-flight warnings.
        write_file(repo.path(), "AGENTS.md", b"# Edited\n");
        let dirty = svc.working_tree_status().await.unwrap();
        assert!(dirty.is_repo);
        assert!(dirty.dirty);
        assert_eq!(dirty.changed_count, 1);
        assert_eq!(dirty.sample_paths, vec!["AGENTS.md"]);
    }

    #[tokio::test]
    async fn media_folder_and_sidecars_appear_in_status_diff_and_commit_while_other_storage_stays_blocked() {
        let dir = init_fixture_repo();
        let cfg = StokeConfig::default();
        assert!(cfg.git.track_media);
        let svc = GitService::with_config(dir.path(), &cfg);
        assert_eq!(
            svc.allowed_media_prefix().as_deref(),
            Some("storage/app/public/assets/")
        );

        // Starter-style `.gitignore` ignores sqlite/cache/logs but NOT `storage/app/public/assets/`.
        write_file(
            dir.path(),
            ".gitignore",
            b"/storage/stoke.sqlite\n/storage/cache/\n/storage/logs/*\n",
        );

        // Add binary PNG, text SVG, and their `.meta/*.yaml` sidecars inside the media folder.
        let png_path = "storage/app/public/assets/home/hero.png";
        let png_sidecar = "storage/app/public/assets/home/.meta/hero.png.yaml";
        let svg_path = "storage/app/public/assets/home/whale.svg";
        let svg_sidecar = "storage/app/public/assets/home/.meta/whale.svg.yaml";
        write_file(dir.path(), png_path, &[0x89, b'P', b'N', b'G', 0x00, 0x01]);
        write_file(dir.path(), png_sidecar, b"alt: Hero image\nmime_type: image/png\n");
        write_file(
            dir.path(),
            svg_path,
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"4\"/></svg>\n",
        );
        write_file(
            dir.path(),
            svg_sidecar,
            b"alt: Whale icon\nmime_type: image/svg+xml\n",
        );

        // Sensitive / operational files outside & inside the media folder MUST remain refused.
        write_file(dir.path(), "storage/stoke.sqlite", b"sqlite");
        write_file(dir.path(), "storage/stoke.sqlite-wal", b"wal");
        write_file(dir.path(), "storage/cache/images/thumb.webp", b"cached");
        write_file(dir.path(), "storage/logs/stoke.log", b"log");
        write_file(dir.path(), "storage/app/private/secret.txt", b"private");
        write_file(dir.path(), "storage/app/public/other.txt", b"sibling");
        write_file(dir.path(), "storage/app/public/assets/.env", b"SECRET=1");
        write_file(dir.path(), "storage/app/public/assets/leak.sqlite", b"db");
        write_file(dir.path(), "storage/app/public/assets/priv.key", b"key");

        let outside = TempDir::new().unwrap();
        write_file(outside.path(), "secret.txt", b"outside");
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("storage/app/public/assets/escape.png"),
        )
        .unwrap();

        let changes = svc.status().await.unwrap();
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(
            paths,
            vec![png_sidecar, svg_sidecar, png_path, svg_path]
        );
        for change in &changes {
            assert_eq!(change.category, "media");
            assert_eq!(change.status, FileChangeStatus::Added);
        }

        // Diff works for binary media, text SVG, and YAML sidecars.
        let png_diff = svc.diff_file(png_path).await.unwrap();
        assert!(png_diff.is_binary);
        let sidecar_diff = svc.diff_file(svg_sidecar).await.unwrap();
        assert!(!sidecar_diff.is_binary);
        assert!(sidecar_diff.unified.contains("+alt: Whale icon"));

        // Sensitive paths are refused for both diff and commit.
        let author = GitAuthor::new("Editor", "editor@fieldnotes.dev");
        for forbidden in [
            "storage/stoke.sqlite",
            "storage/stoke.sqlite-wal",
            "storage/cache/images/thumb.webp",
            "storage/logs/stoke.log",
            "storage/app/private/secret.txt",
            "storage/app/public/other.txt",
            "storage/app/public/assets/.env",
            "storage/app/public/assets/leak.sqlite",
            "storage/app/public/assets/priv.key",
            "storage/app/public/assets/../../storage/stoke.sqlite",
        ] {
            assert!(
                matches!(svc.diff_file(forbidden).await, Err(GitError::DisallowedPath { .. })),
                "diff_file must reject '{forbidden}'"
            );
            assert!(
                matches!(
                    svc.stage_and_commit(&[forbidden.to_owned()], "nope", &author)
                        .await,
                    Err(GitError::DisallowedPath { .. })
                ),
                "stage_and_commit must reject '{forbidden}'"
            );
        }
        #[cfg(unix)]
        assert!(matches!(
            svc.stage_and_commit(
                &["storage/app/public/assets/escape.png".to_owned()],
                "symlink",
                &author,
            )
            .await,
            Err(GitError::DisallowedPath { .. })
        ));

        // Commit media + sidecars succeeds and cleans status.
        let committed = svc
            .stage_and_commit(
                &[
                    png_path.to_owned(),
                    png_sidecar.to_owned(),
                    svg_path.to_owned(),
                    svg_sidecar.to_owned(),
                ],
                "assets: upload hero and whale",
                &author,
            )
            .await
            .unwrap();
        assert_eq!(committed.committed_files.len(), 4);
        assert!(svc.status().await.unwrap().is_empty());

        // Move/rename media + sidecar commits removal of old files and addition of new files.
        let moved_svg = "storage/app/public/assets/brand/whale-v2.svg";
        let moved_sidecar = "storage/app/public/assets/brand/.meta/whale-v2.svg.yaml";
        fs::create_dir_all(dir.path().join("storage/app/public/assets/brand/.meta")).unwrap();
        fs::rename(dir.path().join(svg_path), dir.path().join(moved_svg)).unwrap();
        fs::rename(dir.path().join(svg_sidecar), dir.path().join(moved_sidecar)).unwrap();
        let moved_res = svc
            .stage_and_commit(
                &[
                    svg_path.to_owned(),
                    svg_sidecar.to_owned(),
                    moved_svg.to_owned(),
                    moved_sidecar.to_owned(),
                ],
                "assets: move whale to brand",
                &author,
            )
            .await
            .unwrap();
        assert_eq!(moved_res.committed_files.len(), 4);
        assert!(svc.status().await.unwrap().is_empty());
        let tree = git_output(dir.path(), &["ls-tree", "-r", "--name-only", "HEAD"]);
        assert!(tree.contains(moved_svg) && tree.contains(moved_sidecar), "{tree}");
        assert!(!tree.contains(svg_path) && !tree.contains(svg_sidecar), "{tree}");
    }

    #[tokio::test]
    async fn custom_media_folder_track_media_off_s3_and_unsafe_media_roots_behave_safely() {
        let dir = init_fixture_repo();
        let author = GitAuthor::stoke_default();

        // 1. Custom local media folder (`media/library`) works and excludes default `storage/app/public/assets/`.
        let mut custom_cfg = StokeConfig::default();
        custom_cfg.storage.asset_root = "media/library".to_owned();
        let custom_svc = GitService::with_config(dir.path(), &custom_cfg);
        assert_eq!(
            custom_svc.allowed_media_prefix().as_deref(),
            Some("media/library/")
        );

        let custom_file = "media/library/banner.png";
        let custom_meta = "media/library/.meta/banner.png.yaml";
        write_file(dir.path(), custom_file, &[0x89, b'P', b'N', b'G', 0x00]);
        write_file(dir.path(), custom_meta, b"alt: Banner\n");
        write_file(
            dir.path(),
            "storage/app/public/assets/ignored.png",
            &[0x89, b'P', b'N', b'G', 0x00],
        );

        let custom_changes = custom_svc.status().await.unwrap();
        let custom_paths: Vec<&str> = custom_changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(custom_paths, vec![custom_meta, custom_file]);
        custom_svc
            .stage_and_commit(
                &[custom_file.to_owned(), custom_meta.to_owned()],
                "assets: custom folder",
                &author,
            )
            .await
            .unwrap();
        assert!(matches!(
            custom_svc
                .stage_and_commit(
                    &["storage/app/public/assets/ignored.png".to_owned()],
                    "old default",
                    &author,
                )
                .await,
            Err(GitError::DisallowedPath { .. })
        ));

        // 2. Setting `git.track_media = false` disables media tracking completely.
        let mut off_cfg = StokeConfig::default();
        off_cfg.git.track_media = false;
        let off_svc = GitService::with_config(dir.path(), &off_cfg);
        assert_eq!(off_svc.allowed_media_prefix(), None);
        assert!(off_svc.status().await.unwrap().is_empty());
        assert!(matches!(
            off_svc
                .stage_and_commit(
                    &["storage/app/public/assets/ignored.png".to_owned()],
                    "track_media off",
                    &author,
                )
                .await,
            Err(GitError::DisallowedPath { .. })
        ));

        // 3. Non-local disk (`driver: s3`) does nothing in Git.
        let mut s3_cfg = StokeConfig::default();
        s3_cfg.storage.default_disk = "s3".to_owned();
        s3_cfg.storage.disks.insert(
            "s3".to_owned(),
            stoke_core::config::DiskSettings {
                driver: "s3".to_owned(),
                bucket: Some("fieldnotes-media".to_owned()),
                ..Default::default()
            },
        );
        let s3_svc = GitService::with_config(dir.path(), &s3_cfg);
        assert_eq!(s3_svc.allowed_media_prefix(), None);
        assert!(s3_svc.status().await.unwrap().is_empty());

        // 4. Unsafe media folders (outside repo, broad `storage`, cache, logs, private, `.git`,
        //    `public`, symlinked folder, or overlapping custom cache dir) are all refused!
        let outside = TempDir::new().unwrap();
        let outside_abs = outside.path().to_string_lossy().into_owned();
        for unsafe_root in [
            "",
            ".",
            "/",
            "../outside-media",
            outside_abs.as_str(),
            "storage",
            "storage/",
            "storage/backups",
            "storage/backups/nightly",
            "storage/cache",
            "storage/cache/images",
            "storage/cache/html",
            "storage/logs",
            "storage/logs/sub",
            "storage/framework",
            "storage/app",
            "storage/app/private",
            "storage/app/private/docs",
            "public",
            "public/build",
            "public/vendor/stoke-cp",
            ".git",
            ".github",
            ".github/workflows",
            ".ssh",
            "storage/.hidden",
            "node_modules",
            "target",
            "storage/stoke.sqlite",
        ] {
            let mut unsafe_cfg = StokeConfig::default();
            unsafe_cfg.storage.asset_root = unsafe_root.to_owned();
            assert_eq!(
                resolve_allowed_media_prefix(dir.path(), &unsafe_cfg),
                None,
                "unsafe media root '{unsafe_root}' must be rejected"
            );
        }

        // Custom `image_cache_dir` overlap is rejected too.
        let mut cache_overlap_cfg = StokeConfig::default();
        cache_overlap_cfg.storage.image_cache_dir = "custom-cache/img".to_owned();
        cache_overlap_cfg.storage.asset_root = "custom-cache".to_owned();
        assert_eq!(
            resolve_allowed_media_prefix(dir.path(), &cache_overlap_cfg),
            None
        );

        // Symlinked media directory is rejected even if its relative name looks benign.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), dir.path().join("linked-media")).unwrap();
            let mut symlink_cfg = StokeConfig::default();
            symlink_cfg.storage.asset_root = "linked-media".to_owned();
            assert_eq!(
                resolve_allowed_media_prefix(dir.path(), &symlink_cfg),
                None
            );
        }

        // On case-insensitive filesystems, configured casing resolves to canonical on-disk casing
        // so `gix status` paths still match the allowlisted media prefix.
        let lower_dir = dir.path().join("cased-media");
        fs::create_dir_all(&lower_dir).unwrap();
        if dir.path().join("Cased-Media").is_dir() {
            let mut cased_cfg = StokeConfig::default();
            cased_cfg.storage.asset_root = "Cased-Media".to_owned();
            let cased_svc = GitService::with_config(dir.path(), &cased_cfg);
            assert_eq!(
                cased_svc.allowed_media_prefix().as_deref(),
                Some("cased-media/")
            );
            write_file(dir.path(), "cased-media/pic.png", &[0x89, b'P', b'N', b'G', 0x00]);
            let status = cased_svc.status().await.unwrap();
            assert!(
                status.iter().any(|f| f.path == "cased-media/pic.png"),
                "expected canonical on-disk path in status: {status:?}"
            );
        }
    }

    #[test]
    fn parse_remote_url_rejects_ssh_option_injection_hosts_and_usernames() {
        for bad in [
            "-oProxyCommand=sh:acme/repo.git",
            "git@-oProxyCommand=sh:acme/repo.git",
            "-oUser@github.com:acme/repo.git",
            "ssh://-oProxyCommand=sh/acme/repo.git",
            "ssh://-baduser@github.com/acme/repo.git",
            "ssh://%2doProxyCommand=sh@github.com/acme/repo.git",
            "ssh://git@%2doProxyCommand=sh/acme/repo.git",
        ] {
            let parsed = parse_remote_url_info("origin", bad, None);
            assert_eq!(
                parsed.protocol,
                GitRemoteProtocol::Unsupported,
                "malicious SSH remote '{bad}' must be classified as Unsupported"
            );
        }

        // Case-insensitive `EXT::` must also be redacted and rejected.
        let ext_upper = parse_remote_url_info("origin", "EXT::sh -c evil", None);
        assert_eq!(ext_upper.protocol, GitRemoteProtocol::Unsupported);
        assert_eq!(ext_upper.url, "ext::[BLOCKED]");

        // Standard SCP (with or without `user@`) & ssh:// remotes remain valid.
        let scp = parse_remote_url_info("origin", "git@github.com:acme/site.git", None);
        assert_eq!(scp.protocol, GitRemoteProtocol::Ssh);
        assert_eq!(scp.host.as_deref(), Some("github.com"));

        let host_only_scp = parse_remote_url_info("origin", "github.com:acme/site.git", None);
        assert_eq!(host_only_scp.protocol, GitRemoteProtocol::Ssh);
        assert_eq!(host_only_scp.host.as_deref(), Some("github.com"));
        assert_eq!(host_only_scp.path.as_deref(), Some("acme/site.git"));

        let ssh_url = parse_remote_url_info("origin", "ssh://git@github.com/acme/site.git", None);
        assert_eq!(ssh_url.protocol, GitRemoteProtocol::Ssh);
        assert_eq!(ssh_url.host.as_deref(), Some("github.com"));
    }

    #[tokio::test]
    async fn forms_flat_files_are_allowlisted_and_private_form_uploads_are_blocked() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());

        write_file(dir.path(), "content/forms/contact.yaml", b"handle: contact\ntitle: Contact\n");
        write_file(dir.path(), "blueprints/forms/contact.yaml", b"handle: contact\nnamespace: forms\ntitle: Contact\n");
        write_file(
            dir.path(),
            "storage/app/private/form-uploads/contact/2026-12/fil_01.pdf",
            b"%PDF-1.7 private upload",
        );

        let status = svc.status().await.unwrap();
        let paths: Vec<&str> = status.iter().map(|f| f.path.as_str()).collect();
        assert!(paths.contains(&"content/forms/contact.yaml"), "status={paths:?}");
        assert!(paths.contains(&"blueprints/forms/contact.yaml"), "status={paths:?}");
        assert!(
            !paths.iter().any(|p| p.contains("form-uploads")),
            "private form uploads must NEVER appear in Git status: {paths:?}"
        );

        let err = svc
            .validate_path("storage/app/private/form-uploads/contact/2026-12/fil_01.pdf")
            .unwrap_err();
        assert!(matches!(err, GitError::DisallowedPath { .. }));
    }

    #[tokio::test]
    async fn line_stats_mark_non_utf8_without_nul_as_binary_and_cap_large_head_blobs() {
        let dir = init_fixture_repo();
        let svc = GitService::new(dir.path());

        // 1. Non-UTF-8 file with zero NUL bytes must be treated as binary (matching file_diff).
        write_file(
            dir.path(),
            "content/collections/articles/latin1.md",
            b"invalid utf8: \xff\xfe\xfd\n",
        );
        // 2. Tracked >1 MiB file modified by 1 line must not report thousands of bogus deletions.
        let mut big = String::with_capacity(MAX_DIFF_BYTES + 20_000);
        for i in 0..70_000 {
            big.push_str(&format!("line-{i:06}-padding-text\n"));
        }
        assert!(big.len() > MAX_DIFF_BYTES);
        write_file(dir.path(), "content/collections/articles/big.md", big.as_bytes());
        svc.stage_and_commit(
            &["content/collections/articles/big.md".to_owned()],
            "seed large file",
            &GitAuthor::new("Tester", "tester@example.com"),
        )
        .await
        .unwrap();

        let edited = big.replacen("line-000000", "line-edited", 1);
        write_file(dir.path(), "content/collections/articles/big.md", edited.as_bytes());

        let status = svc.status().await.unwrap();
        let latin1 = status
            .iter()
            .find(|f| f.path == "content/collections/articles/latin1.md")
            .expect("latin1.md in status");
        assert!(latin1.is_binary);
        assert_eq!((latin1.additions, latin1.deletions), (0, 0));

        let big_stat = status
            .iter()
            .find(|f| f.path == "content/collections/articles/big.md")
            .expect("big.md in status");
        assert!(!big_stat.is_binary);
        assert!(
            big_stat.deletions <= 5,
            "capped HEAD vs worktree diff must not report bogus deletions, got {}",
            big_stat.deletions
        );
    }
}
