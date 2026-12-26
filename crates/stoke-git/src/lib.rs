//! Git repository inspection (`gix 0.91`) and safe non-interactive `git` CLI commit wrapper
//! for flat-file Stoke CMS content (`T5.6`, `R5.1 §3`).

pub mod repo;

pub use repo::{
    ALLOWED_PREFIXES, ChangedFile, CommitRecord, CommitResult, DEFAULT_LOG_LIMIT, DiffHunk,
    DiffLine, DiffLineKind, FileChangeStatus, FileDiff, GitAuthor, GitError, GitService,
    GitSummary, INDEX_LOCK_MAX_ATTEMPTS, MAX_COMMIT_MESSAGE_BYTES, MAX_DIFF_BYTES, MAX_LOG_LIMIT,
    WorkingTreeStatus, category_for_path, category_for_path_with_media,
    is_allowlisted_display_path, is_allowlisted_display_path_with_media,
    resolve_allowed_media_prefix, sanitize_commit_message, validate_allowlisted_path,
    validate_allowlisted_path_with_media,
};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_populated() {
        assert!(!VERSION.is_empty());
    }
}
