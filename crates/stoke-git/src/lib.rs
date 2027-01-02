//! Git repository inspection (`gix 0.91`), hardened non-interactive `git` CLI commit & remote
//! sync wrapper, and SSRF-safe GitHub REST integration for flat-file Stoke CMS content
//! (`T5.6`, `R5.1 §3`, `T9.2`, `R9.1`).

pub mod auth;
pub mod github;
pub mod github_api_sync;
pub mod remote;
pub mod repo;

pub use auth::{
    ENV_GIT_TOKEN, ENV_GITHUB_APP_PRIVATE_KEY, ENV_GITHUB_APP_PRIVATE_KEY_PATH,
    ENV_SSH_PRIVATE_KEY, ENV_SSH_PRIVATE_KEY_PATH, EphemeralHttpsCredential, EphemeralSshConfig,
    GITHUB_PINNED_KNOWN_HOSTS, GitAuthError, GitAuthSecrets, GitSecretPresence,
    InstallationTokenCache, normalize_git_http_path, redact_git_output, run_credential_helper_cli,
    sanitize_git_error_message, sign_github_app_jwt,
};
pub use github::{
    DEFAULT_GITHUB_API_BASE_URL, GitHubClient, GitHubCommitObject, GitHubCompareResult,
    GitHubConnectionInfo, GitHubTreeEntry, GitHubTreeEntryInput, GitHubTreeResponse,
    InstallationToken, MAX_API_BLOB_BYTES, PullRequestRequest, PullRequestResult,
};
pub use github_api_sync::{
    ApiFileChange, ApiFileMutation, ApiSyncRequest, EffectiveGitTransport, MAX_BOOT_SYNC_FILES,
    MAX_WEBHOOK_SYNC_PATHS, PreparedRemoteSyncBatch, RemoteFileSyncReport,
    apply_prepared_remote_sync_batch, compare_commits_api, compute_git_blob_sha1_hex,
    fetch_changed_allowlisted_files_from_github, filter_absent_remote_paths, list_commits_api,
    parse_github_repo_slug, prepare_allowlisted_tree_sync_from_github,
    prepare_changed_allowlisted_files_from_github, resolve_committer_identity_api,
    resolve_effective_transport, resolve_effective_transport_for_env, resolve_remote_branch_tip,
    summary_api, sync_allowlisted_tree_from_github, sync_via_github_api,
    test_remote_connection_api,
};
pub use remote::{
    FetchResult, GitRemoteError, GitRemoteOptions, PushOutcome, REMOTE_GIT_COMMAND_TIMEOUT,
    RemoteConnectionTestResult, classify_remote_failure,
};
pub use repo::{
    ALLOWED_PREFIXES, ChangedFile, CommitRecord, CommitResult, DEFAULT_LOG_LIMIT, DiffHunk,
    DiffLine, DiffLineKind, FileChangeStatus, FileDiff, GitAuthor, GitError, GitHubRepoSlug,
    GitRemoteInfo, GitRemoteProtocol, GitService, GitSummary, INDEX_LOCK_MAX_ATTEMPTS,
    MAX_COMMIT_MESSAGE_BYTES, MAX_DIFF_BYTES, MAX_LOG_LIMIT, WorkingTreeStatus, category_for_path,
    category_for_path_with_media, is_allowlisted_display_path,
    is_allowlisted_display_path_with_media, parse_remote_url_info, resolve_allowed_media_prefix,
    sanitize_commit_message, validate_allowlisted_path,
    validate_allowlisted_path_lexical_with_media, validate_allowlisted_path_with_media,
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
