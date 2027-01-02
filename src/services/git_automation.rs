//! Durable queued Git automation, burst coalescing, multi-author `Co-authored-by:` attribution,
//! cross-process locking, `JobProcessed` trailing-edge follow-up, and optional single-process
//! debounced fallback (`T9.3`, `R9.1 §4.2`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read as _;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use chrono::Utc;
use indexmap::IndexMap;
use laravel::container::Inject;
use laravel::context::{self, Context};
use laravel::db::{self, FromRow};
use laravel::event::{self, Dispatcher as EventDispatcher, Event};
use laravel::model::{create, update};
use laravel::queue::events::{JobOutcome, JobProcessed};
use laravel::queue::{Attempt, Job as _, JobId};
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use stoke_core::config::{GitConfig, GitPushMode};
use stoke_core::fs::SafePath;
use stoke_git::{
    ApiFileChange, ApiFileMutation, ApiSyncRequest, CommitRecord, EffectiveGitTransport,
    FetchResult, GitAuthSecrets, GitAuthor, GitError, GitHubClient, GitRemoteError,
    GitRemoteOptions, GitSummary, InstallationTokenCache, MAX_API_BLOB_BYTES, PushOutcome,
    RemoteConnectionTestResult, list_commits_api, resolve_committer_identity_api,
    resolve_effective_transport_for_env, sanitize_git_error_message, summary_api,
    sync_via_github_api, test_remote_connection_api, validate_allowlisted_path_lexical_with_media,
    validate_allowlisted_path_with_media,
};
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::console::workspace_db::{parse_dotenv_file, paths_match};
use crate::events::GitSyncUpdated;
use crate::models::{GitPendingMutation, GitSyncRun};
use crate::state::AppState;

/// Cross-process cache lock key serializing all Stoke Git commit/fetch/rebase/push runs.
pub const GIT_SYNC_LOCK_KEY: &str = "stoke:git:sync";

/// Cross-process cache lock TTL (3 minutes, periodically refreshed while held).
const GIT_SYNC_LOCK_TTL_SECS: i64 = 180;

/// Interval (seconds) between background `lock.refresh()` heartbeats while holding `stoke:git:sync`.
const GIT_SYNC_LOCK_RENEW_INTERVAL_SECS: u64 = 45;

/// Inner execution timeout for queued Git sync jobs (4 minutes — 60s below the 300s job timeout so
/// SQL telemetry & clean rebase abort complete before worker termination).
const GIT_SYNC_INNER_TIMEOUT_SECS: u64 = 240;

/// Maximum sanitized error length stored in `git_sync_runs.error_message`.
const MAX_SYNC_ERROR_CHARS: usize = 512;

/// Byte ceiling for batched commit messages including `Co-authored-by:` trailers (safely below
/// `stoke_git`'s 4,096-byte `MAX_COMMIT_MESSAGE_BYTES` limit).
const MAX_BATCH_COMMIT_MESSAGE_BYTES: usize = 3_800;

/// Maximum consecutive 500-row batches drained in a single sync/in-process flush pass.
const MAX_DRAIN_BATCHES: usize = 10;

/// Number of tries configured on [`GitSyncJob`] and [`GitManualPushJob`].
const GIT_SYNC_MAX_TRIES: u32 = 4;

/// Maximum in-memory job-to-run correlation entries kept for timeout fallback.
const MAX_CORRELATION_ENTRIES: usize = 2048;

/// Age threshold (seconds) after which a `"queued"` run signals a likely idle queue worker.
pub const STALLED_QUEUE_THRESHOLD_SECS: i64 = 120;

/// Maximum raw file size stored inline as base64 in `git_pending_mutations.content_base64`
/// (larger files up to `MAX_API_BLOB_BYTES` are staged on the private `StokeDisk` when available).
const INLINE_MUTATION_PAYLOAD_MAX_BYTES: usize = 512 * 1024;

/// Key prefix for temporary >512 KiB stateless Git API mutation payloads on private `StokeDisk`.
const GIT_STAGING_KEY_PREFIX: &str = "_private/git-staging/";

/// Batch ID prefix marking rows quarantined after a GitHub API `RebaseConflict` so unrelated
/// follow-up edits cannot silently fast-forward over the conflicting remote commit.
const CONFLICT_BATCH_PREFIX: &str = "conflict:";

/// Sub-prefix marking quarantined rows currently claimed by an in-flight conflict-PR recovery run
/// (`conflict:claiming:<orig_run_id>:<ulid>`). Keeping the `conflict:` prefix invariant guarantees
/// that crashed PR recoveries or concurrent normal syncs can NEVER reclaim quarantined rows onto
/// the base branch.
const CONFLICT_CLAIMING_PREFIX: &str = "conflict:claiming:";

fn extract_conflict_run_id(batch_id: &str) -> Option<&str> {
    if let Some(rest) = batch_id.strip_prefix(CONFLICT_CLAIMING_PREFIX) {
        let orig = rest.split(':').next().unwrap_or("");
        return (!orig.is_empty()).then_some(orig);
    }
    batch_id
        .strip_prefix(CONFLICT_BATCH_PREFIX)
        .filter(|s| !s.is_empty())
}

fn canonical_conflict_tag(batch_id: &str) -> Option<String> {
    extract_conflict_run_id(batch_id).map(|rid| format!("{CONFLICT_BATCH_PREFIX}{rid}"))
}

/// Lightweight projection of `git_pending_mutations` omitting `content_base64` blobs for UI display.
#[derive(Debug, Clone, FromRow)]
pub struct PendingMutationSummary {
    pub id: i64,
    pub path: String,
    pub action: String,
    pub author_name: String,
    pub actor_type: String,
    pub operation: Option<String>,
}

const CTX_GIT_RUN_ID: &str = "stoke_git_sync_run_id";

/// Sync execution mode persisted in `git_sync_runs.mode` and job payloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitSyncMode {
    CommitOnly,
    PushOnly,
    CommitAndPush,
    PullRequest,
}

impl GitSyncMode {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CommitOnly => "commit_only",
            Self::PushOnly => "push_only",
            Self::CommitAndPush => "commit_and_push",
            Self::PullRequest => "pull_request",
        }
    }

    #[must_use]
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim() {
            "commit_only" => Self::CommitOnly,
            "push_only" => Self::PushOnly,
            "pull_request" => Self::PullRequest,
            _ => Self::CommitAndPush,
        }
    }

    #[must_use]
    pub const fn should_commit(self) -> bool {
        !matches!(self, Self::PushOnly)
    }

    #[must_use]
    pub const fn should_push(self) -> bool {
        !matches!(self, Self::CommitOnly)
    }
}

/// Trigger source persisted in `git_sync_runs.trigger`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitSyncTrigger {
    Manual,
    AutoDebounced,
    Cli,
    Scheduled,
}

impl GitSyncTrigger {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AutoDebounced => "auto_debounced",
            Self::Cli => "cli",
            Self::Scheduled => "scheduled",
        }
    }
}

/// Test-only overrides for injecting local bare-repo remotes, mock GitHub REST clients, or
/// isolated credentials without mutating global environment variables.
#[derive(Clone, Default)]
pub struct GitAutomationOverrides {
    pub allow_local_remotes_for_tests: bool,
    pub github_client_override: Option<GitHubClient>,
    pub secrets_override: Option<GitAuthSecrets>,
}

impl std::fmt::Debug for GitAutomationOverrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitAutomationOverrides")
            .field("allow_local_remotes_for_tests", &self.allow_local_remotes_for_tests)
            .field("has_github_client_override", &self.github_client_override.is_some())
            .field("has_secrets_override", &self.secrets_override.is_some())
            .finish()
    }
}

/// Queue worker health diagnostic surfaced on `/cp/git` and `stoke git:status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitWorkerHealth {
    pub queue_connection: String,
    pub is_sync_queue: bool,
    pub queued_count: usize,
    pub oldest_queued_seconds: Option<i64>,
    pub worker_likely_idle: bool,
    pub hint: Option<String>,
}

/// Compact summary of the latest Git sync run surfaced in the CP Studio Rail footer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LatestGitSyncSnapshot {
    pub status: Option<String>,
    pub syncing: bool,
    pub has_conflict: bool,
    pub pr_url: Option<String>,
}

/// Summary returned when enqueueing or immediately running a Git sync operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSyncDispatchResult {
    pub run_id: String,
    pub job_id: Option<String>,
    pub status: String,
    pub mode: String,
    pub trigger: String,
    pub queued: bool,
    pub absorbed_by_unique_lock: bool,
}

/// Structured execution outcome of a single sync cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitSyncExecutionReport {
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
    pub duration_ms: i64,
}

/// Shared application service orchestrating queued Git commits, remote pushes, token caching,
/// trailing-edge coalescing, and optional single-process debouncing.
#[derive(Clone, Default)]
pub struct GitAutomationService {
    token_cache: InstallationTokenCache,
    overrides: Arc<RwLock<GitAutomationOverrides>>,
    attempt_correlation: Arc<Mutex<HashMap<String, String>>>,
    in_process_tx: Arc<OnceLock<mpsc::Sender<Duration>>>,
    /// Per-path async locks serializing local file snapshot + SQL insert for the SAME path
    /// without stalling unrelated saves behind large S3 staging uploads.
    path_snapshot_locks: Arc<Mutex<HashMap<String, Arc<AsyncMutex<()>>>>>,
}

impl std::fmt::Debug for GitAutomationService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitAutomationService")
            .field("has_in_process_worker", &self.in_process_tx.get().is_some())
            .finish_non_exhaustive()
    }
}

impl GitAutomationService {
    /// Creates a new [`GitAutomationService`] with an empty GitHub App IAT cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the shared GitHub App Installation Access Token cache.
    #[must_use]
    pub fn token_cache(&self) -> InstallationTokenCache {
        self.token_cache.clone()
    }

    /// Configures test-only remote/credential overrides (never used in production).
    pub fn set_overrides(&self, overrides: GitAutomationOverrides) {
        let mut guard = self
            .overrides
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = overrides;
    }

    /// Attaches the single-process debounced worker sender (called once from `StokeCoreProvider::boot`
    /// during `stoke serve`).
    pub fn attach_in_process_sender(&self, tx: mpsc::Sender<Duration>) {
        let _ = self.in_process_tx.set(tx);
    }

    /// Loads workspace `.env` + process environment Git secrets (or test override when configured).
    #[must_use]
    pub fn resolve_secrets(&self, workspace_root: &Path) -> GitAuthSecrets {
        if let Some(ref overridden) = self
            .overrides
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .secrets_override
        {
            return overridden.clone();
        }
        resolve_workspace_git_secrets(workspace_root)
    }

    /// Builds [`GitRemoteOptions`] from live `GitConfig`, lazily loaded `.env` secrets, and the
    /// shared installation token cache.
    #[must_use]
    pub fn build_remote_options(
        &self,
        workspace_root: &Path,
        git_config: GitConfig,
    ) -> GitRemoteOptions {
        let secrets = self.resolve_secrets(workspace_root);
        let overrides = self
            .overrides
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let mut opts = GitRemoteOptions::new(git_config, secrets, self.token_cache.clone());
        opts.allow_local_remotes_for_tests = overrides.allow_local_remotes_for_tests;
        opts.github_client_override = overrides.github_client_override;
        opts
    }

    fn record_attempt_correlation(&self, job_id: String, run_id: String) {
        let mut guard = self
            .attempt_correlation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= MAX_CORRELATION_ENTRIES && !guard.contains_key(&job_id) {
            guard.clear();
        }
        guard.insert(job_id, run_id);
    }

    fn take_attempt_correlation(&self, job_id: &str) -> Option<String> {
        let mut guard = self
            .attempt_correlation
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.remove(job_id)
    }

    fn acquire_path_snapshot_mutexes(&self, paths: &[String]) -> Vec<Arc<AsyncMutex<()>>> {
        let mut sorted: Vec<String> = paths
            .iter()
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        sorted.sort();
        sorted.dedup();

        let mut map = self
            .path_snapshot_locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if map.len() > 512 {
            map.retain(|_, lock| Arc::strong_count(lock) > 1);
        }
        sorted
            .into_iter()
            .map(|p| {
                Arc::clone(
                    map.entry(p)
                        .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
                )
            })
            .collect()
    }

    /// Persists pending flat-file mutations inside `db::transaction` and schedules a debounced
    /// [`GitSyncJob`] (coalescing multiple writes within the same HTTP request onto
    /// `context::on_finish_for` and collapsing cross-request bursts via `unique_for = 15.minutes()`).
    #[allow(clippy::too_many_arguments)]
    pub async fn enqueue_auto_mutation(
        &self,
        state: &AppState,
        git_cfg: &GitConfig,
        paths: &[String],
        collection: &str,
        action: &str,
        slug: &str,
        author: &GitAuthor,
        actor_type: &str,
    ) -> laravel::Result<Option<GitSyncDispatchResult>> {
        if !git_cfg.enabled || !git_cfg.auto_commit || paths.is_empty() {
            return Ok(None);
        }

        // Filter strictly to allowlisted flat-file paths before writing to SQL so a disallowed
        // path can never poison a subsequent coalesced batch commit.
        let allowed_paths = filter_allowlisted_paths_async(state, paths).await;
        if allowed_paths.is_empty() {
            return Ok(None);
        }

        let is_laravel_cloud =
            Context::current().is_some() && laravel::config().app.laravel_cloud;
        let effective_transport = resolve_effective_transport_for_state(state, git_cfg).await;
        let capture_snapshots =
            effective_transport == EffectiveGitTransport::GithubApi || is_laravel_cloud;

        let clean_author = author.sanitized();
        let inserted = if capture_snapshots {
            // Serialize snapshot capture + SQL insert ONLY per affected path (in canonical sorted
            // order to prevent deadlock) so concurrent edits to the same path preserve order
            // without stalling unrelated saves behind large S3 uploads.
            let path_locks = self.acquire_path_snapshot_mutexes(&allowed_paths);
            let mut path_guards = Vec::with_capacity(path_locks.len());
            for lock in &path_locks {
                path_guards.push(lock.lock().await);
            }
            let snapshots = capture_mutation_snapshots(state, &allowed_paths).await?;
            let count = persist_pending_mutation_snapshots(
                state,
                snapshots,
                collection,
                action,
                slug,
                &clean_author,
                actor_type,
            )
            .await?;
            drop(path_guards);
            count
        } else {
            persist_pending_mutations(
                &allowed_paths,
                collection,
                action,
                slug,
                &clean_author,
                actor_type,
            )
            .await?
        };
        if inserted == 0 {
            return Ok(None);
        }

        let mode = effective_auto_sync_mode(git_cfg);
        // In stateless `github_api` mode there is no local `.git` repository for `commit_only`.
        // Keep the durable snapshots queued in SQL for manual push instead of looping `CommitOnly` jobs.
        if effective_transport == EffectiveGitTransport::GithubApi && !mode.should_push() {
            return Ok(None);
        }
        let delay_secs = git_cfg.queue.dispatch_delay_seconds;
        let is_sync_queue = is_sync_queue_connection();
        let run_sync_directly = is_sync_queue || !git_cfg.queue.enabled;

        // Single-process debounced fallback when `QUEUE_CONNECTION=sync` and explicitly opted in.
        if is_sync_queue
            && git_cfg.queue.enabled
            && git_cfg.queue.in_process_fallback
            && let Some(tx) = self.in_process_tx.get()
        {
            match tx.try_send(Duration::from_secs(delay_secs)) {
                Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {
                    return Ok(Some(GitSyncDispatchResult {
                        run_id: ulid::Ulid::generate().to_string(),
                        job_id: None,
                        status: "queued".to_owned(),
                        mode: mode.as_str().to_owned(),
                        trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
                        queued: true,
                        absorbed_by_unique_lock: false,
                    }));
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    tracing::warn!(
                        target: "stoke::git",
                        "in-process Git fallback worker channel closed; falling back to synchronous sync"
                    );
                }
            }
        }

        let in_http_request = Context::current().is_some_and(|ctx| ctx.is_request());
        let remote = effective_remote_label(git_cfg, effective_transport);
        let (effective_branch, target_branch) = effective_sync_branches(git_cfg, mode);

        if in_http_request && !run_sync_directly {
            let run_id = ulid::Ulid::generate().to_string();
            let run_id_for_finish = run_id.clone();
            context::on_finish_for("stoke:git:auto_sync", move || async move {
                let _ = dispatch_auto_sync_job(
                    run_id_for_finish,
                    mode,
                    delay_secs,
                    remote,
                    effective_branch,
                    target_branch,
                )
                .await?;
                Ok(())
            });
            return Ok(Some(GitSyncDispatchResult {
                run_id,
                job_id: None,
                status: "queued".to_owned(),
                mode: mode.as_str().to_owned(),
                trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
                queued: true,
                absorbed_by_unique_lock: false,
            }));
        }

        // If `git.queue.enabled == false` or `QUEUE_CONNECTION=sync` without in_process_fallback,
        // execute directly (draining >500-row bursts in bounded batches).
        if run_sync_directly {
            let mut last_result: Option<GitSyncDispatchResult> = None;
            for _ in 0..MAX_DRAIN_BATCHES {
                let run_id = ulid::Ulid::generate().to_string();
                create_sync_run_row(
                    &run_id,
                    None,
                    GitSyncTrigger::AutoDebounced,
                    mode,
                    "queued",
                    &remote,
                    &effective_branch,
                    target_branch.as_deref(),
                    None,
                )
                .await?;
                match self
                    .execute_sync_run(
                        state,
                        &run_id,
                        GitSyncTrigger::AutoDebounced,
                        mode,
                        None,
                        1,
                        false,
                        false,
                    )
                    .await
                {
                    Ok(report) => {
                        last_result = Some(GitSyncDispatchResult {
                            run_id: report.run_id,
                            job_id: None,
                            status: report.status,
                            mode: report.mode,
                            trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
                            queued: false,
                            absorbed_by_unique_lock: false,
                        });
                        if !has_unclaimed_pending_mutations().await.unwrap_or(false) {
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            target: "stoke::git",
                            run_id = %run_id,
                            error = %err,
                            "synchronous Git auto-sync failed"
                        );
                        return Ok(Some(GitSyncDispatchResult {
                            run_id,
                            job_id: None,
                            status: sync_status_for_error(&err).to_owned(),
                            mode: mode.as_str().to_owned(),
                            trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
                            queued: false,
                            absorbed_by_unique_lock: false,
                        }));
                    }
                }
            }
            return Ok(last_result);
        }

        let run_id = ulid::Ulid::generate().to_string();
        let res = dispatch_auto_sync_job(
            run_id,
            mode,
            delay_secs,
            remote,
            effective_branch,
            target_branch,
        )
        .await?;
        Ok(Some(res))
    }

    /// Enqueues an immediate manual push (or executes synchronously when `QUEUE_CONNECTION=sync`).
    pub async fn dispatch_manual_push(
        &self,
        state: &AppState,
        mode: GitSyncMode,
        triggered_by_user_id: Option<i64>,
    ) -> Result<GitSyncDispatchResult, GitRemoteError> {
        let git_cfg = state.content_store.config().git.clone();
        let effective_transport = resolve_effective_transport_for_state(state, &git_cfg).await;
        // Keep `mode` exact so `PushOnly` never silently gains commit permission in PR mode;
        // `execute_sync_run_unlocked` still honors `git.push_mode == PullRequest` for pushing.
        let effective_mode = mode;
        let uses_pr_branch = effective_mode == GitSyncMode::PullRequest
            || (effective_mode.should_push() && git_cfg.push_mode == GitPushMode::PullRequest);
        let remote = effective_remote_label(&git_cfg, effective_transport);
        let branch = if uses_pr_branch {
            git_cfg.pr_branch.clone()
        } else {
            git_cfg.branch.clone()
        };
        let target_branch = uses_pr_branch.then(|| git_cfg.branch.clone());
        let run_id = ulid::Ulid::generate().to_string();

        if is_sync_queue_connection() {
            let _ = create_sync_run_row(
                &run_id,
                None,
                GitSyncTrigger::Manual,
                effective_mode,
                "queued",
                &remote,
                &branch,
                target_branch.as_deref(),
                triggered_by_user_id,
            )
            .await;

            let report = self
                .execute_sync_run(
                    state,
                    &run_id,
                    GitSyncTrigger::Manual,
                    effective_mode,
                    triggered_by_user_id,
                    1,
                    false,
                    false,
                )
                .await?;

            return Ok(GitSyncDispatchResult {
                run_id: report.run_id,
                job_id: None,
                status: report.status,
                mode: report.mode,
                trigger: GitSyncTrigger::Manual.as_str().to_owned(),
                queued: false,
                absorbed_by_unique_lock: false,
            });
        }

        // Pre-insert the `queued` telemetry row BEFORE `job.dispatch()` so an immediately-popping
        // worker never races `create_sync_run_row` on `run_id UNIQUE` or observes a missing row.
        let _ = create_sync_run_row(
            &run_id,
            None,
            GitSyncTrigger::Manual,
            effective_mode,
            "queued",
            &remote,
            &branch,
            target_branch.as_deref(),
            triggered_by_user_id,
        )
        .await;

        let job = GitManualPushJob {
            run_id: run_id.clone(),
            trigger: GitSyncTrigger::Manual.as_str().to_owned(),
            mode: effective_mode.as_str().to_owned(),
            triggered_by_user_id,
        };
        let job_id: Option<JobId> = match job.dispatch().await {
            Ok(dispatched) => dispatched,
            Err(err) => {
                let _ = delete_unstarted_queued_run(&run_id).await;
                return Err(GitRemoteError::CommandFailed {
                    subcommand: "queue:dispatch".to_owned(),
                    stderr: format!("failed to enqueue manual Git push job: {err}"),
                });
            }
        };

        let Some(job_id) = job_id else {
            let _ = delete_unstarted_queued_run(&run_id).await;
            return Ok(GitSyncDispatchResult {
                run_id,
                job_id: None,
                status: "queued".to_owned(),
                mode: effective_mode.as_str().to_owned(),
                trigger: GitSyncTrigger::Manual.as_str().to_owned(),
                queued: true,
                absorbed_by_unique_lock: true,
            });
        };

        let job_id_str = job_id.to_string();
        let still_queued = attach_job_id_and_check_still_queued(&run_id, &job_id_str)
            .await
            .unwrap_or(true);
        if still_queued {
            broadcast_git_sync_updated(
                &run_id,
                "queued",
                effective_mode.as_str(),
                "manual",
                &branch,
                0,
                None,
            )
            .await;
        }

        Ok(GitSyncDispatchResult {
            run_id,
            job_id: Some(job_id_str),
            status: "queued".to_owned(),
            mode: effective_mode.as_str().to_owned(),
            trigger: GitSyncTrigger::Manual.as_str().to_owned(),
            queued: true,
            absorbed_by_unique_lock: false,
        })
    }

    /// Executes a single serialized Git sync cycle (cross-process cache lock with periodic
    /// renewal -> atomic `git_pending_mutations` claim -> attributed batch commit -> optional
    /// remote push/PR -> SQL telemetry update -> immediate Reverb broadcast).
    ///
    /// When `stage_all_allowlisted_if_no_pending` is `true` (used by `stoke git:sync`), any
    /// uncommitted allowlisted files in the working tree are staged even if no
    /// `git_pending_mutations` rows exist.
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_sync_run(
        &self,
        state: &AppState,
        run_id: &str,
        trigger: GitSyncTrigger,
        mode: GitSyncMode,
        triggered_by_user_id: Option<i64>,
        attempt_number: u32,
        stage_all_allowlisted_if_no_pending: bool,
        will_retry_in_queue: bool,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        self.execute_sync_run_with_overrides(
            state,
            run_id,
            trigger,
            mode,
            triggered_by_user_id,
            attempt_number,
            stage_all_allowlisted_if_no_pending,
            will_retry_in_queue,
            None,
            None,
        )
        .await
    }

    /// Same as [`Self::execute_sync_run`], with optional per-invocation `remote` and `branch`
    /// overrides (used by `stoke git:push --remote/--branch` so CLI overrides still serialize
    /// under `stoke:git:sync` and emit full telemetry/Reverb updates).
    #[allow(clippy::too_many_arguments)]
    pub async fn execute_sync_run_with_overrides(
        &self,
        state: &AppState,
        run_id: &str,
        trigger: GitSyncTrigger,
        mode: GitSyncMode,
        triggered_by_user_id: Option<i64>,
        attempt_number: u32,
        stage_all_allowlisted_if_no_pending: bool,
        will_retry_in_queue: bool,
        remote_override: Option<String>,
        branch_override: Option<String>,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        let started = Instant::now();
        let run_id_owned = run_id.to_owned();
        let state_clone = state.clone();
        let this = self.clone();
        let remote_ov = remote_override.clone();
        let branch_ov = branch_override.clone();

        let locked = with_git_sync_lock(|| async move {
            Box::pin(this.execute_sync_run_unlocked(
                &state_clone,
                &run_id_owned,
                trigger,
                mode,
                triggered_by_user_id,
                attempt_number,
                stage_all_allowlisted_if_no_pending,
                will_retry_in_queue,
                remote_ov.as_deref(),
                branch_ov.as_deref(),
            ))
            .await
        })
        .await?;

        match locked {
            Some(result) => result,
            None => {
                let err = GitRemoteError::Network {
                    message: if will_retry_in_queue {
                        "another Git sync worker currently holds the workspace lock; will retry"
                            .to_owned()
                    } else {
                        "another Git sync worker currently holds the workspace lock".to_owned()
                    },
                };
                if !will_retry_in_queue {
                    let mut git_cfg = state.content_store.config().git.clone();
                    if let Some(ref r) = remote_override {
                        git_cfg.remote = r.clone();
                    }
                    if let Some(ref b) = branch_override {
                        git_cfg.branch = b.clone();
                    }
                    let (effective_branch, _) = effective_sync_branches(&git_cfg, mode);
                    return self
                        .record_and_return_error(
                            state,
                            run_id,
                            trigger,
                            mode,
                            &effective_branch,
                            attempt_number,
                            started,
                            err,
                            &[],
                            false,
                        )
                        .await;
                }
                Err(err)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_sync_run_unlocked(
        &self,
        state: &AppState,
        run_id: &str,
        trigger: GitSyncTrigger,
        mode: GitSyncMode,
        triggered_by_user_id: Option<i64>,
        attempt_number: u32,
        stage_all_allowlisted_if_no_pending: bool,
        will_retry_in_queue: bool,
        remote_override: Option<&str>,
        branch_override: Option<&str>,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        let started = Instant::now();
        let mut git_cfg = state.content_store.config().git.clone();
        if let Some(r) = remote_override {
            git_cfg.remote = r.to_owned();
        }
        if let Some(b) = branch_override {
            git_cfg.branch = b.to_owned();
        }
        let effective_transport = resolve_effective_transport_for_state(state, &git_cfg).await;
        let remote_name = effective_remote_label(&git_cfg, effective_transport);
        let (effective_branch, target_branch) = effective_sync_branches(&git_cfg, mode);

        let _ = mark_sync_run_running(
            run_id,
            trigger,
            mode,
            &remote_name,
            &effective_branch,
            target_branch.as_deref(),
            triggered_by_user_id,
            attempt_number,
        )
        .await;
        broadcast_git_sync_updated(
            run_id,
            "running",
            mode.as_str(),
            trigger.as_str(),
            &effective_branch,
            0,
            None,
        )
        .await;

        let remote_opts = self.build_remote_options(&state.root_dir, git_cfg.clone());
        let active_secrets_owned: Vec<String> = remote_opts
            .secrets
            .active_redaction_values()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let active_secrets: Vec<&str> = active_secrets_owned.iter().map(String::as_str).collect();

        if effective_transport == EffectiveGitTransport::GithubApi {
            return Box::pin(self.execute_github_api_sync_run(
                state,
                &git_cfg,
                remote_opts,
                &active_secrets,
                run_id,
                trigger,
                mode,
                attempt_number,
                started,
                will_retry_in_queue,
            ))
            .await;
        }

        let mut committed_hash: Option<String> = None;
        let mut committed_files: Vec<String> = Vec::new();

        // 1. Commit stage (if mode includes committing).
        if mode.should_commit() {
            let batch_id = ulid::Ulid::generate().to_string();
            let claimed = match claim_pending_mutations(&batch_id).await {
                Ok(rows) => rows,
                Err(err) => {
                    let remote_err = GitRemoteError::Network {
                        message: format!("failed to claim pending Git mutations from SQL: {err}"),
                    };
                    return self
                        .record_and_return_error(
                            state,
                            run_id,
                            trigger,
                            mode,
                            &effective_branch,
                            attempt_number,
                            started,
                            remote_err,
                            &active_secrets,
                            will_retry_in_queue,
                        )
                        .await;
                }
            };

            // Filter out any claimed paths that are no longer allowlisted (for example if
            // `git.track_media` was disabled during the debounce window) so poison rows never
            // permanently block valid edits.
            let (valid_claimed, disallowed_claimed) =
                partition_allowlisted_rows_async(state, claimed).await;
            if !disallowed_claimed.is_empty() {
                let drop_ids: Vec<i64> = disallowed_claimed.iter().map(|r| r.id).collect();
                tracing::warn!(
                    target: "stoke::git",
                    dropped = drop_ids.len(),
                    "dropping pending Git mutations whose paths are no longer allowlisted"
                );
                if delete_mutation_ids(&drop_ids).await.is_ok() {
                    cleanup_staged_keys_for_rows(state, &disallowed_claimed).await;
                }
            }

            if !valid_claimed.is_empty() {
                if let Some(plan) = build_batch_commit_plan_from_rows(&git_cfg, &valid_claimed) {
                    let committer = resolve_optional_bot_committer(
                        &state.git_service,
                        &remote_opts,
                    )
                    .await;

                    match state
                        .git_service
                        .stage_and_commit_with_committer(
                            &plan.paths,
                            &plan.message,
                            &plan.author,
                            committer.as_ref(),
                        )
                        .await
                    {
                        Ok(res) => {
                            committed_hash = Some(res.hash);
                            committed_files = res.committed_files;
                            if delete_claimed_mutations(&batch_id).await.is_ok() {
                                cleanup_staged_keys_for_rows(state, &valid_claimed).await;
                            }
                            state.invalidate_git_summary_cache();
                        }
                        Err(GitError::NothingToCommit) => {
                            // Pending files already match HEAD; safe to clear claimed rows.
                            if delete_claimed_mutations(&batch_id).await.is_ok() {
                                cleanup_staged_keys_for_rows(state, &valid_claimed).await;
                            }
                        }
                        Err(err) => {
                            // Never re-queue permanently invalid paths or commit messages, or the
                            // same poison batch will fail every future sync forever.
                            if matches!(
                                err,
                                GitError::DisallowedPath { .. }
                                    | GitError::InvalidCommitMessage { .. }
                            ) {
                                tracing::warn!(
                                    target: "stoke::git",
                                    batch_id = %batch_id,
                                    error = %err,
                                    "dropping non-retryable poison pending Git mutation batch"
                                );
                                if delete_claimed_mutations(&batch_id).await.is_ok() {
                                    cleanup_staged_keys_for_rows(state, &valid_claimed).await;
                                }
                            } else {
                                // Release transient failures so mutations are retried rather than lost.
                                let _ = release_claimed_mutations(&batch_id).await;
                            }
                            let remote_err = map_local_commit_error(err, &active_secrets);
                            return self
                                .record_and_return_error(
                                    state,
                                    run_id,
                                    trigger,
                                    mode,
                                    &effective_branch,
                                    attempt_number,
                                    started,
                                    remote_err,
                                    &active_secrets,
                                    will_retry_in_queue,
                                )
                                .await;
                        }
                    }
                } else if delete_claimed_mutations(&batch_id).await.is_ok() {
                    cleanup_staged_keys_for_rows(state, &valid_claimed).await;
                }
            } else if stage_all_allowlisted_if_no_pending {
                // CLI `stoke git:sync` fallback when edits happened outside CP/MCP.
                // Chunk by `MAX_STAGE_PATHS` so large workspaces (>500 changed files) commit cleanly.
                let changes = match state.git_service.status().await {
                    Ok(changes) => changes,
                    Err(err) => {
                        let remote_err = map_local_commit_error(err, &active_secrets);
                        return self
                            .record_and_return_error(
                                state,
                                run_id,
                                trigger,
                                mode,
                                &effective_branch,
                                attempt_number,
                                started,
                                remote_err,
                                &active_secrets,
                                will_retry_in_queue,
                            )
                            .await;
                    }
                };
                if !changes.is_empty() {
                    let paths: Vec<String> = changes.into_iter().map(|c| c.path).collect();
                    let author = GitAuthor::stoke_default();
                    let committer =
                        resolve_optional_bot_committer(&state.git_service, &remote_opts).await;
                    let total_chunks = paths.len().div_ceil(stoke_git::repo::MAX_STAGE_PATHS);
                    for (idx, chunk) in paths
                        .chunks(stoke_git::repo::MAX_STAGE_PATHS)
                        .enumerate()
                    {
                        let synthetic = if total_chunks > 1 {
                            format!(
                                "{} (part {}/{})",
                                build_cli_sync_message(&git_cfg, chunk),
                                idx + 1,
                                total_chunks
                            )
                        } else {
                            build_cli_sync_message(&git_cfg, chunk)
                        };
                        match state
                            .git_service
                            .stage_and_commit_with_committer(
                                chunk,
                                &synthetic,
                                &author,
                                committer.as_ref(),
                            )
                            .await
                        {
                            Ok(res) => {
                                committed_hash = Some(res.hash);
                                committed_files.extend(res.committed_files);
                                state.invalidate_git_summary_cache();
                            }
                            Err(GitError::NothingToCommit) => {}
                            Err(err) => {
                                let remote_err = map_local_commit_error(err, &active_secrets);
                                return self
                                    .record_and_return_error(
                                        state,
                                        run_id,
                                        trigger,
                                        mode,
                                        &effective_branch,
                                        attempt_number,
                                        started,
                                        remote_err,
                                        &active_secrets,
                                        will_retry_in_queue,
                                    )
                                    .await;
                            }
                        }
                    }
                }
            }
        }

        // 2. Push / Pull Request stage (if mode includes pushing).
        if !mode.should_push() {
            let status = if committed_hash.is_some() {
                "committed"
            } else {
                "up_to_date"
            };
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            let _ = finish_sync_run_success(
                run_id,
                status,
                &effective_branch,
                target_branch.as_deref(),
                committed_hash.as_deref(),
                0,
                None,
                None,
                &[],
                attempt_number,
                duration_ms,
            )
            .await;
            broadcast_git_sync_updated(
                run_id,
                status,
                mode.as_str(),
                trigger.as_str(),
                &effective_branch,
                0,
                None,
            )
            .await;
            return Ok(GitSyncExecutionReport {
                run_id: run_id.to_owned(),
                status: status.to_owned(),
                mode: mode.as_str().to_owned(),
                remote: remote_name,
                branch: effective_branch,
                target_branch,
                commit_hash: committed_hash,
                committed_files,
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: Vec::new(),
                duration_ms,
            });
        }

        let mut push_opts = remote_opts;
        if mode == GitSyncMode::PullRequest {
            push_opts.git_config.push_mode = GitPushMode::PullRequest;
        }
        if push_opts.committer.is_none() {
            push_opts.committer =
                resolve_optional_bot_committer(&state.git_service, &push_opts).await;
        }

        match state.git_service.sync_and_push(&push_opts).await {
            Ok(outcome) => {
                state.invalidate_git_summary_cache();
                let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let report = match outcome {
                    PushOutcome::UpToDate {
                        remote,
                        branch,
                        head_hash,
                    } => {
                        let status = if committed_hash.is_some() {
                            "committed"
                        } else {
                            "up_to_date"
                        };
                        let final_hash = committed_hash.or(Some(head_hash));
                        let _ = finish_sync_run_success(
                            run_id,
                            status,
                            &branch,
                            None,
                            final_hash.as_deref(),
                            0,
                            None,
                            None,
                            &[],
                            attempt_number,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            status,
                            mode.as_str(),
                            trigger.as_str(),
                            &branch,
                            0,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: status.to_owned(),
                            mode: mode.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: None,
                            commit_hash: final_hash,
                            committed_files,
                            commits_pushed: 0,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
                    PushOutcome::Pushed {
                        remote,
                        branch,
                        head_hash,
                        commits_pushed,
                    } => {
                        let final_hash = committed_hash.or(Some(head_hash));
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let _ = finish_sync_run_success(
                            run_id,
                            "pushed",
                            &branch,
                            None,
                            final_hash.as_deref(),
                            pushed_i32,
                            None,
                            None,
                            &[],
                            attempt_number,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "pushed",
                            mode.as_str(),
                            trigger.as_str(),
                            &branch,
                            pushed_i32,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "pushed".to_owned(),
                            mode: mode.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: None,
                            commit_hash: final_hash,
                            committed_files,
                            commits_pushed,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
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
                    } => {
                        let final_hash = committed_hash.or(Some(head_hash));
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let pr_num_i64 = i64::try_from(pr_number).ok();
                        let _ = finish_sync_run_success(
                            run_id,
                            "pr_opened",
                            &branch,
                            Some(&target_branch),
                            final_hash.as_deref(),
                            pushed_i32,
                            Some(&pr_url),
                            pr_num_i64,
                            &conflicted_files,
                            attempt_number,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "pr_opened",
                            mode.as_str(),
                            trigger.as_str(),
                            &branch,
                            pushed_i32,
                            Some(pr_url.clone()),
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "pr_opened".to_owned(),
                            mode: mode.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(target_branch),
                            commit_hash: final_hash,
                            committed_files,
                            commits_pushed,
                            pr_url: Some(pr_url),
                            pr_number: Some(pr_number),
                            conflicted_files,
                            duration_ms,
                        }
                    }
                };
                Ok(report)
            }
            Err(err) => {
                self.record_and_return_error(
                    state,
                    run_id,
                    trigger,
                    mode,
                    &effective_branch,
                    attempt_number,
                    started,
                    err,
                    &active_secrets,
                    will_retry_in_queue,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_and_return_error(
        &self,
        state: &AppState,
        run_id: &str,
        trigger: GitSyncTrigger,
        mode: GitSyncMode,
        branch: &str,
        attempt_number: u32,
        started: Instant,
        err: GitRemoteError,
        active_secrets: &[&str],
        will_retry_in_queue: bool,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        state.invalidate_git_summary_cache();
        let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        let is_terminal = !will_retry_in_queue || !err.is_retryable() || attempt_number >= GIT_SYNC_MAX_TRIES;
        let status = if is_terminal {
            sync_status_for_error(&err)
        } else {
            "queued"
        };
        let error_code = err.error_code();
        let sanitized_msg =
            sanitize_git_error_message(&err.to_string(), active_secrets, MAX_SYNC_ERROR_CHARS);
        let conflicted_files: Vec<String> = match &err {
            GitRemoteError::RebaseConflict {
                conflicted_files, ..
            } => conflicted_files.clone(),
            _ => Vec::new(),
        };

        let _ = update_sync_run_error(
            run_id,
            status,
            error_code,
            &sanitized_msg,
            &conflicted_files,
            attempt_number,
            duration_ms,
            is_terminal,
        )
        .await;

        broadcast_git_sync_updated(
            run_id,
            status,
            mode.as_str(),
            trigger.as_str(),
            branch,
            0,
            None,
        )
        .await;

        Err(err)
    }

    /// Runs a serialized non-interactive `git fetch` under the cross-process `stoke:git:sync`
    /// lock, refreshes the cached repository summary, and returns updated ahead/behind counts.
    pub async fn fetch_remote(&self, state: &AppState) -> Result<FetchResult, GitRemoteError> {
        let state_clone = state.clone();
        let this = self.clone();

        let locked = with_git_sync_lock(|| async move {
            let git_cfg = state_clone.content_store.config().git.clone();
            let opts = this.build_remote_options(&state_clone.root_dir, git_cfg);
            let result = state_clone.git_service.fetch_remote(&opts).await;
            if result.is_ok() {
                state_clone.invalidate_git_summary_cache();
            }
            result
        })
        .await?;

        match locked {
            Some(result) => result,
            None => Err(GitRemoteError::IndexLocked {
                path: GIT_SYNC_LOCK_KEY.to_owned(),
                attempts: 1,
            }),
        }
    }

    /// Executes an atomic stateless sync run over GitHub's Git Data REST API using durable
    /// payload snapshots stored in `git_pending_mutations` (zero `.git` / `git` CLI required).
    #[allow(clippy::too_many_arguments)]
    async fn execute_github_api_sync_run(
        &self,
        state: &AppState,
        git_cfg: &GitConfig,
        mut push_opts: GitRemoteOptions,
        active_secrets: &[&str],
        run_id: &str,
        trigger: GitSyncTrigger,
        mode: GitSyncMode,
        attempt_number: u32,
        started: Instant,
        will_retry_in_queue: bool,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        let remote_name = git_cfg
            .repository
            .clone()
            .unwrap_or_else(|| git_cfg.remote.clone());
        let (effective_branch, target_branch) = effective_sync_branches(git_cfg, mode);

        if !mode.should_push() {
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            let _ = finish_sync_run_success(
                run_id,
                "up_to_date",
                &effective_branch,
                target_branch.as_deref(),
                None,
                0,
                None,
                None,
                &[],
                attempt_number,
                duration_ms,
            )
            .await;
            broadcast_git_sync_updated(
                run_id,
                "up_to_date",
                mode.as_str(),
                trigger.as_str(),
                &effective_branch,
                0,
                None,
            )
            .await;
            return Ok(GitSyncExecutionReport {
                run_id: run_id.to_owned(),
                status: "up_to_date".to_owned(),
                mode: mode.as_str().to_owned(),
                remote: remote_name,
                branch: effective_branch,
                target_branch,
                commit_hash: None,
                committed_files: Vec::new(),
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: Vec::new(),
                duration_ms,
            });
        }

        let batch_id = ulid::Ulid::generate().to_string();
        let claimed = match claim_pending_mutations(&batch_id).await {
            Ok(rows) => rows,
            Err(err) => {
                let remote_err = GitRemoteError::Network {
                    message: format!("failed to claim pending Git mutations from SQL: {err}"),
                };
                return self
                    .record_and_return_error(
                        state,
                        run_id,
                        trigger,
                        mode,
                        &effective_branch,
                        attempt_number,
                        started,
                        remote_err,
                        active_secrets,
                        will_retry_in_queue,
                    )
                    .await;
            }
        };

        let (valid_claimed, disallowed_claimed) =
            partition_allowlisted_rows_async(state, claimed).await;
        if !disallowed_claimed.is_empty() {
            let drop_ids: Vec<i64> = disallowed_claimed.iter().map(|r| r.id).collect();
            if delete_mutation_ids(&drop_ids).await.is_ok() {
                cleanup_staged_keys_for_rows(state, &disallowed_claimed).await;
            }
        }

        if valid_claimed.is_empty() {
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            let _ = finish_sync_run_success(
                run_id,
                "up_to_date",
                &effective_branch,
                target_branch.as_deref(),
                None,
                0,
                None,
                None,
                &[],
                attempt_number,
                duration_ms,
            )
            .await;
            broadcast_git_sync_updated(
                run_id,
                "up_to_date",
                mode.as_str(),
                trigger.as_str(),
                &effective_branch,
                0,
                None,
            )
            .await;
            return Ok(GitSyncExecutionReport {
                run_id: run_id.to_owned(),
                status: "up_to_date".to_owned(),
                mode: mode.as_str().to_owned(),
                remote: remote_name,
                branch: effective_branch,
                target_branch,
                commit_hash: None,
                committed_files: Vec::new(),
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: Vec::new(),
                duration_ms,
            });
        }

        let allowed_media_prefix = state.git_service.allowed_media_prefix_async().await;
        let built = match build_api_mutations_from_rows(
            state,
            &valid_claimed,
            allowed_media_prefix.as_deref(),
        )
        .await
        {
            Ok(built) => built,
            Err(err) => {
                let _ = release_claimed_mutations(&batch_id).await;
                return self
                    .record_and_return_error(
                        state,
                        run_id,
                        trigger,
                        mode,
                        &effective_branch,
                        attempt_number,
                        started,
                        err,
                        active_secrets,
                        will_retry_in_queue,
                    )
                    .await;
            }
        };

        // Isolate corrupt/poison rows individually by row ID so one bad row never drops valid
        // mutations in the same batch.
        if !built.poison_rows.is_empty() {
            let poison_ids: Vec<i64> = built.poison_rows.iter().map(|r| r.id).collect();
            tracing::warn!(
                target: "stoke::git",
                batch_id = %batch_id,
                poison_count = poison_ids.len(),
                reason = ?built.first_poison_error,
                "dropping individual corrupt/poison Git API mutation row(s) without discarding valid batch siblings"
            );
            if delete_mutation_ids(&poison_ids).await.is_ok() {
                cleanup_staged_keys_for_rows(state, &built.poison_rows).await;
            }
        }

        if built.mutations.is_empty() {
            if let Some(poison_err) = built.first_poison_error {
                return self
                    .record_and_return_error(
                        state,
                        run_id,
                        trigger,
                        mode,
                        &effective_branch,
                        attempt_number,
                        started,
                        poison_err,
                        active_secrets,
                        will_retry_in_queue,
                    )
                    .await;
            }
            if delete_claimed_mutations(&batch_id).await.is_ok() {
                cleanup_staged_keys_for_rows(state, &valid_claimed).await;
            }
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            let _ = finish_sync_run_success(
                run_id,
                "up_to_date",
                &effective_branch,
                target_branch.as_deref(),
                None,
                0,
                None,
                None,
                &[],
                attempt_number,
                duration_ms,
            )
            .await;
            broadcast_git_sync_updated(
                run_id,
                "up_to_date",
                mode.as_str(),
                trigger.as_str(),
                &effective_branch,
                0,
                None,
            )
            .await;
            return Ok(GitSyncExecutionReport {
                run_id: run_id.to_owned(),
                status: "up_to_date".to_owned(),
                mode: mode.as_str().to_owned(),
                remote: remote_name,
                branch: effective_branch,
                target_branch,
                commit_hash: None,
                committed_files: Vec::new(),
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: Vec::new(),
                duration_ms,
            });
        }

        let Some(plan) = build_batch_commit_plan_from_rows(git_cfg, &built.kept_rows) else {
            if delete_claimed_mutations(&batch_id).await.is_ok() {
                cleanup_staged_keys_for_rows(state, &built.kept_rows).await;
            }
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            let _ = finish_sync_run_success(
                run_id,
                "up_to_date",
                &effective_branch,
                target_branch.as_deref(),
                None,
                0,
                None,
                None,
                &[],
                attempt_number,
                duration_ms,
            )
            .await;
            broadcast_git_sync_updated(
                run_id,
                "up_to_date",
                mode.as_str(),
                trigger.as_str(),
                &effective_branch,
                0,
                None,
            )
            .await;
            return Ok(GitSyncExecutionReport {
                run_id: run_id.to_owned(),
                status: "up_to_date".to_owned(),
                mode: mode.as_str().to_owned(),
                remote: remote_name,
                branch: effective_branch,
                target_branch,
                commit_hash: None,
                committed_files: Vec::new(),
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: Vec::new(),
                duration_ms,
            });
        };

        if mode == GitSyncMode::PullRequest {
            push_opts.git_config.push_mode = GitPushMode::PullRequest;
        }
        let committer = if push_opts.committer.is_some() {
            push_opts.committer.clone()
        } else {
            resolve_committer_identity_api(&push_opts).await
        };

        let api_req = ApiSyncRequest {
            mutations: built.mutations,
            message: plan.message.clone(),
            author: plan.author.clone(),
            committer,
            allowed_media_prefix,
            push_mode_override: (mode == GitSyncMode::PullRequest)
                .then_some(GitPushMode::PullRequest),
        };

        match Box::pin(sync_via_github_api(&push_opts, &api_req)).await {
            Ok(outcome) => {
                // Delete DB rows FIRST so a transient DB error never reclaims rows whose staged
                // object was already deleted.
                if delete_claimed_mutations(&batch_id).await.is_ok() {
                    cleanup_staged_keys_for_rows(state, &built.kept_rows).await;
                }
                state.invalidate_git_summary_cache();
                let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let report = match outcome {
                    PushOutcome::UpToDate {
                        remote,
                        branch,
                        head_hash,
                    } => {
                        let _ = finish_sync_run_success(
                            run_id,
                            "up_to_date",
                            &branch,
                            None,
                            Some(&head_hash),
                            0,
                            None,
                            None,
                            &[],
                            attempt_number,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "up_to_date",
                            mode.as_str(),
                            trigger.as_str(),
                            &branch,
                            0,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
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
                            duration_ms,
                        }
                    }
                    PushOutcome::Pushed {
                        remote,
                        branch,
                        head_hash,
                        commits_pushed,
                    } => {
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let _ = finish_sync_run_success(
                            run_id,
                            "pushed",
                            &branch,
                            None,
                            Some(&head_hash),
                            pushed_i32,
                            None,
                            None,
                            &[],
                            attempt_number,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "pushed",
                            mode.as_str(),
                            trigger.as_str(),
                            &branch,
                            pushed_i32,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "pushed".to_owned(),
                            mode: mode.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: None,
                            commit_hash: Some(head_hash),
                            committed_files: plan.paths,
                            commits_pushed,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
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
                    } => {
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let pr_num_i64 = i64::try_from(pr_number).ok();
                        let _ = finish_sync_run_success(
                            run_id,
                            "pr_opened",
                            &branch,
                            Some(&target_branch),
                            Some(&head_hash),
                            pushed_i32,
                            Some(&pr_url),
                            pr_num_i64,
                            &conflicted_files,
                            attempt_number,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "pr_opened",
                            mode.as_str(),
                            trigger.as_str(),
                            &branch,
                            pushed_i32,
                            Some(pr_url.clone()),
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "pr_opened".to_owned(),
                            mode: mode.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(target_branch),
                            commit_hash: Some(head_hash),
                            committed_files: plan.paths,
                            commits_pushed,
                            pr_url: Some(pr_url),
                            pr_number: Some(pr_number),
                            conflicted_files,
                            duration_ms,
                        }
                    }
                };
                Ok(report)
            }
            Err(err) => {
                if matches!(
                    err,
                    GitRemoteError::Local(
                        GitError::DisallowedPath { .. } | GitError::InvalidCommitMessage { .. }
                    )
                ) {
                    if delete_claimed_mutations(&batch_id).await.is_ok() {
                        cleanup_staged_keys_for_rows(state, &built.kept_rows).await;
                    }
                } else if matches!(err, GitRemoteError::RebaseConflict { .. }) {
                    // Quarantine conflicted rows (and any follow-up `batch_id IS NULL` edits saved
                    // on those same paths while this sync was in flight) atomically under the
                    // per-path Postgres advisory lock so subsequent normal syncs cannot silently
                    // fast-forward over the conflicting remote commit.
                    let mut quarantine_paths: Vec<String> =
                        built.kept_rows.iter().map(|r| r.path.clone()).collect();
                    quarantine_paths.sort();
                    quarantine_paths.dedup();
                    let _ =
                        quarantine_claimed_mutations(&batch_id, run_id, &quarantine_paths).await;
                } else {
                    let _ = release_claimed_mutations(&batch_id).await;
                }
                self.record_and_return_error(
                    state,
                    run_id,
                    trigger,
                    mode,
                    &effective_branch,
                    attempt_number,
                    started,
                    err,
                    active_secrets,
                    will_retry_in_queue,
                )
                .await
            }
        }
    }

    /// Tests remote reachability and GitHub repository push permissions without mutating branches.
    pub async fn test_remote_connection(
        &self,
        state: &AppState,
    ) -> Result<RemoteConnectionTestResult, GitRemoteError> {
        let git_cfg = state.content_store.config().git.clone();
        let transport = resolve_effective_transport_for_state(state, &git_cfg).await;
        let opts = self.build_remote_options(&state.root_dir, git_cfg);
        match transport {
            EffectiveGitTransport::GithubApi => test_remote_connection_api(&opts).await,
            EffectiveGitTransport::LocalCli => state.git_service.test_remote_connection(&opts).await,
        }
    }

    /// Builds a transport-aware [`GitSummary`] (local `gix` summary or GitHub API summary).
    pub async fn summary_for_transport(&self, state: &AppState) -> GitSummary {
        let git_cfg = state.content_store.config().git.clone();
        match resolve_effective_transport_for_state(state, &git_cfg).await {
            EffectiveGitTransport::LocalCli => state.git_summary_cached().await,
            EffectiveGitTransport::GithubApi => {
                let pending = count_pending_mutations().await;
                let opts = self.build_remote_options(&state.root_dir, git_cfg);
                summary_api(&opts, pending).await
            }
        }
    }

    /// Lists recent commits using the active transport (`gix` log or GitHub REST API commits).
    pub async fn list_commits_for_transport(
        &self,
        state: &AppState,
        limit: usize,
    ) -> Result<Vec<CommitRecord>, GitRemoteError> {
        let git_cfg = state.content_store.config().git.clone();
        match resolve_effective_transport_for_state(state, &git_cfg).await {
            EffectiveGitTransport::LocalCli => state
                .git_service
                .log(limit)
                .await
                .map_err(GitRemoteError::Local),
            EffectiveGitTransport::GithubApi => {
                let opts = self.build_remote_options(&state.root_dir, git_cfg);
                list_commits_api(&opts, limit).await
            }
        }
    }

    /// Pushes local `HEAD` to a new `<pr_branch_prefix>conflict-<ulid>` branch and opens a GitHub
    /// Pull Request against `git.branch`, serialized under `stoke:git:sync` with full SQL
    /// telemetry and immediate Reverb broadcasting.
    pub async fn push_conflict_branch_and_open_pr(
        &self,
        state: &AppState,
        conflicted_files: &[String],
        reason: Option<&str>,
        triggered_by_user_id: Option<i64>,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        let state_clone = state.clone();
        let this = self.clone();
        let files_owned = conflicted_files.to_vec();
        let reason_owned = reason.map(str::to_owned);

        let locked = with_git_sync_lock(|| async move {
            Box::pin(this.push_conflict_branch_unlocked(
                &state_clone,
                &files_owned,
                reason_owned.as_deref(),
                triggered_by_user_id,
            ))
            .await
        })
        .await?;

        match locked {
            Some(result) => result,
            None => Err(GitRemoteError::IndexLocked {
                path: GIT_SYNC_LOCK_KEY.to_owned(),
                attempts: 1,
            }),
        }
    }

    async fn push_conflict_branch_unlocked(
        &self,
        state: &AppState,
        conflicted_files: &[String],
        reason: Option<&str>,
        triggered_by_user_id: Option<i64>,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        let started = Instant::now();
        let git_cfg = state.content_store.config().git.clone();
        let effective_transport = resolve_effective_transport_for_state(state, &git_cfg).await;
        let remote_name = effective_remote_label(&git_cfg, effective_transport);
        let base_branch = git_cfg.branch.clone();
        let run_id = ulid::Ulid::generate().to_string();

        let _ = mark_sync_run_running(
            &run_id,
            GitSyncTrigger::Manual,
            GitSyncMode::PullRequest,
            &remote_name,
            &base_branch,
            Some(&base_branch),
            triggered_by_user_id,
            1,
        )
        .await;
        broadcast_git_sync_updated(
            &run_id,
            "running",
            GitSyncMode::PullRequest.as_str(),
            GitSyncTrigger::Manual.as_str(),
            &base_branch,
            0,
            None,
        )
        .await;

        let remote_opts = self.build_remote_options(&state.root_dir, git_cfg.clone());
        let active_secrets_owned: Vec<String> = remote_opts
            .secrets
            .active_redaction_values()
            .into_iter()
            .map(str::to_owned)
            .collect();
        let active_secrets: Vec<&str> = active_secrets_owned.iter().map(String::as_str).collect();

        if effective_transport == EffectiveGitTransport::GithubApi {
            return Box::pin(self.push_conflict_branch_github_api(
                state,
                &git_cfg,
                remote_opts,
                &active_secrets,
                &run_id,
                &base_branch,
                conflicted_files,
                reason,
                started,
            ))
            .await;
        }

        match state
            .git_service
            .push_to_conflict_branch_and_open_pr(&remote_opts, conflicted_files, reason)
            .await
        {
            Ok(outcome) => {
                state.invalidate_git_summary_cache();
                let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let report = match outcome {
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
                    } => {
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let pr_num_i64 = i64::try_from(pr_number).ok();
                        let _ = finish_sync_run_success(
                            &run_id,
                            "pr_opened",
                            &branch,
                            Some(&target_branch),
                            Some(&head_hash),
                            pushed_i32,
                            Some(&pr_url),
                            pr_num_i64,
                            &conflicted_files,
                            1,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            &run_id,
                            "pr_opened",
                            GitSyncMode::PullRequest.as_str(),
                            GitSyncTrigger::Manual.as_str(),
                            &branch,
                            pushed_i32,
                            Some(pr_url.clone()),
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id,
                            status: "pr_opened".to_owned(),
                            mode: GitSyncMode::PullRequest.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(target_branch),
                            commit_hash: Some(head_hash),
                            committed_files: Vec::new(),
                            commits_pushed,
                            pr_url: Some(pr_url),
                            pr_number: Some(pr_number),
                            conflicted_files,
                            duration_ms,
                        }
                    }
                    PushOutcome::Pushed {
                        remote,
                        branch,
                        head_hash,
                        commits_pushed,
                    } => {
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let _ = finish_sync_run_success(
                            &run_id,
                            "pushed",
                            &branch,
                            Some(&base_branch),
                            Some(&head_hash),
                            pushed_i32,
                            None,
                            None,
                            &[],
                            1,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            &run_id,
                            "pushed",
                            GitSyncMode::PullRequest.as_str(),
                            GitSyncTrigger::Manual.as_str(),
                            &branch,
                            pushed_i32,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id,
                            status: "pushed".to_owned(),
                            mode: GitSyncMode::PullRequest.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(base_branch),
                            commit_hash: Some(head_hash),
                            committed_files: Vec::new(),
                            commits_pushed,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
                    PushOutcome::UpToDate {
                        remote,
                        branch,
                        head_hash,
                    } => {
                        let _ = finish_sync_run_success(
                            &run_id,
                            "up_to_date",
                            &branch,
                            Some(&base_branch),
                            Some(&head_hash),
                            0,
                            None,
                            None,
                            &[],
                            1,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            &run_id,
                            "up_to_date",
                            GitSyncMode::PullRequest.as_str(),
                            GitSyncTrigger::Manual.as_str(),
                            &branch,
                            0,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id,
                            status: "up_to_date".to_owned(),
                            mode: GitSyncMode::PullRequest.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(base_branch),
                            commit_hash: Some(head_hash),
                            committed_files: Vec::new(),
                            commits_pushed: 0,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
                };
                Ok(report)
            }
            Err(err) => {
                self.record_and_return_error(
                    state,
                    &run_id,
                    GitSyncTrigger::Manual,
                    GitSyncMode::PullRequest,
                    &base_branch,
                    1,
                    started,
                    err,
                    &active_secrets,
                    false,
                )
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn push_conflict_branch_github_api(
        &self,
        state: &AppState,
        git_cfg: &GitConfig,
        mut remote_opts: GitRemoteOptions,
        active_secrets: &[&str],
        run_id: &str,
        base_branch: &str,
        conflicted_files: &[String],
        reason: Option<&str>,
        started: Instant,
    ) -> Result<GitSyncExecutionReport, GitRemoteError> {
        let remote_name = effective_remote_label(git_cfg, EffectiveGitTransport::GithubApi);
        let claim_nonce = ulid::Ulid::generate().to_string();
        let (claimed, active_batch_id, restore_conflict_tag) =
            match claim_quarantined_conflict_mutations(&claim_nonce).await {
                Ok((rows, Some(claim_batch_id), Some(orig_tag))) if !rows.is_empty() => {
                    (rows, claim_batch_id, Some(orig_tag))
                }
                Ok(_) => {
                    // Also support conflict-PR recovery after `ProtectedBranch` or
                    // `NonFastForward` failures where pending rows were released (`batch_id IS NULL`)
                    // rather than quarantined under `conflict:*`.
                    match claim_pending_mutations(&claim_nonce).await {
                        Ok(rows) => (rows, claim_nonce.clone(), None),
                        Err(err) => {
                            let remote_err = GitRemoteError::Network {
                                message: format!(
                                    "failed to claim pending Git mutations from SQL: {err}"
                                ),
                            };
                            return self
                                .record_and_return_error(
                                    state,
                                    run_id,
                                    GitSyncTrigger::Manual,
                                    GitSyncMode::PullRequest,
                                    base_branch,
                                    1,
                                    started,
                                    remote_err,
                                    active_secrets,
                                    false,
                                )
                                .await;
                        }
                    }
                }
                Err(err) => {
                    let remote_err = GitRemoteError::Network {
                        message: format!("failed to claim pending Git mutations from SQL: {err}"),
                    };
                    return self
                        .record_and_return_error(
                            state,
                            run_id,
                            GitSyncTrigger::Manual,
                            GitSyncMode::PullRequest,
                            base_branch,
                            1,
                            started,
                            remote_err,
                            active_secrets,
                            false,
                        )
                        .await;
                }
            };

        let (valid_claimed, disallowed_claimed) =
            partition_allowlisted_rows_async(state, claimed).await;
        if !disallowed_claimed.is_empty() {
            let drop_ids: Vec<i64> = disallowed_claimed.iter().map(|r| r.id).collect();
            if delete_mutation_ids(&drop_ids).await.is_ok() {
                cleanup_staged_keys_for_rows(state, &disallowed_claimed).await;
            }
        }

        if valid_claimed.is_empty() {
            let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
            let _ = finish_sync_run_success(
                run_id,
                "up_to_date",
                base_branch,
                Some(base_branch),
                None,
                0,
                None,
                None,
                &[],
                1,
                duration_ms,
            )
            .await;
            broadcast_git_sync_updated(
                run_id,
                "up_to_date",
                GitSyncMode::PullRequest.as_str(),
                GitSyncTrigger::Manual.as_str(),
                base_branch,
                0,
                None,
            )
            .await;
            return Ok(GitSyncExecutionReport {
                run_id: run_id.to_owned(),
                status: "up_to_date".to_owned(),
                mode: GitSyncMode::PullRequest.as_str().to_owned(),
                remote: remote_name,
                branch: base_branch.to_owned(),
                target_branch: Some(base_branch.to_owned()),
                commit_hash: None,
                committed_files: Vec::new(),
                commits_pushed: 0,
                pr_url: None,
                pr_number: None,
                conflicted_files: Vec::new(),
                duration_ms,
            });
        }

        let allowed_media_prefix = state.git_service.allowed_media_prefix_async().await;
        let built = match build_api_mutations_from_rows(
            state,
            &valid_claimed,
            allowed_media_prefix.as_deref(),
        )
        .await
        {
            Ok(built) => built,
            Err(err) => {
                if let Some(ref tag) = restore_conflict_tag {
                    let _ = restore_conflict_batch_tag(&active_batch_id, tag).await;
                } else {
                    let _ = release_claimed_mutations(&active_batch_id).await;
                }
                return self
                    .record_and_return_error(
                        state,
                        run_id,
                        GitSyncTrigger::Manual,
                        GitSyncMode::PullRequest,
                        base_branch,
                        1,
                        started,
                        err,
                        active_secrets,
                        false,
                    )
                    .await;
            }
        };

        if !built.poison_rows.is_empty() {
            let poison_ids: Vec<i64> = built.poison_rows.iter().map(|r| r.id).collect();
            if delete_mutation_ids(&poison_ids).await.is_ok() {
                cleanup_staged_keys_for_rows(state, &built.poison_rows).await;
            }
        }

        if built.mutations.is_empty() {
            let err = built
                .first_poison_error
                .unwrap_or(GitRemoteError::Local(GitError::NothingToCommit));
            return self
                .record_and_return_error(
                    state,
                    run_id,
                    GitSyncTrigger::Manual,
                    GitSyncMode::PullRequest,
                    base_branch,
                    1,
                    started,
                    err,
                    active_secrets,
                    false,
                )
                .await;
        }

        let plan = build_batch_commit_plan_from_rows(git_cfg, &built.kept_rows);
        let commit_message = plan
            .as_ref()
            .map(|p| p.message.clone())
            .unwrap_or_else(|| format!("content: conflict recovery ({base_branch})"));
        let commit_author = plan
            .as_ref()
            .map(|p| p.author.clone())
            .unwrap_or_else(GitAuthor::stoke_default);
        let committed_paths = plan
            .as_ref()
            .map(|p| p.paths.clone())
            .unwrap_or_else(|| built.mutations.iter().map(|m| m.path.clone()).collect());

        let prefix = git_cfg.pr_branch_prefix.trim_end_matches('/');
        let conflict_branch = if prefix.is_empty() {
            format!("conflict-{}", ulid::Ulid::generate().to_string().to_lowercase())
        } else {
            format!(
                "{prefix}/conflict-{}",
                ulid::Ulid::generate().to_string().to_lowercase()
            )
        };
        remote_opts.git_config.push_mode = GitPushMode::PullRequest;
        remote_opts.git_config.pr_branch = conflict_branch.clone();
        remote_opts.pr_title = Some(format!("Stoke CMS conflict recovery ({base_branch})"));
        let mut pr_body = format!(
            "Stoke CMS opened this conflict-recovery Pull Request via GitHub API for `{base_branch}`.\n"
        );
        if let Some(reason_text) = reason.map(str::trim).filter(|s| !s.is_empty()) {
            pr_body.push_str(&format!("\n### Reason\n{reason_text}\n"));
        }
        if !conflicted_files.is_empty() {
            pr_body.push_str("\n### Conflicting file(s)\n");
            for f in conflicted_files {
                pr_body.push_str(&format!("- `{f}`\n"));
            }
        }
        pr_body.push_str(&format!("\n### Commit\n{commit_message}\n"));
        remote_opts.pr_body = Some(pr_body);

        let committer = if remote_opts.committer.is_some() {
            remote_opts.committer.clone()
        } else {
            resolve_committer_identity_api(&remote_opts).await
        };

        let api_req = ApiSyncRequest {
            mutations: built.mutations,
            message: commit_message,
            author: commit_author,
            committer,
            allowed_media_prefix,
            push_mode_override: Some(GitPushMode::PullRequest),
        };

        match Box::pin(sync_via_github_api(&remote_opts, &api_req)).await {
            Ok(outcome) => {
                if delete_claimed_mutations(&active_batch_id).await.is_ok() {
                    cleanup_staged_keys_for_rows(state, &built.kept_rows).await;
                }
                state.invalidate_git_summary_cache();
                let duration_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(0);
                let report = match outcome {
                    PushOutcome::PullRequestOpened {
                        remote,
                        branch,
                        target_branch,
                        head_hash,
                        commits_pushed,
                        pr_url,
                        pr_number,
                        ..
                    } => {
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let pr_num_i64 = i64::try_from(pr_number).ok();
                        let _ = finish_sync_run_success(
                            run_id,
                            "pr_opened",
                            &branch,
                            Some(&target_branch),
                            Some(&head_hash),
                            pushed_i32,
                            Some(&pr_url),
                            pr_num_i64,
                            conflicted_files,
                            1,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "pr_opened",
                            GitSyncMode::PullRequest.as_str(),
                            GitSyncTrigger::Manual.as_str(),
                            &branch,
                            pushed_i32,
                            Some(pr_url.clone()),
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "pr_opened".to_owned(),
                            mode: GitSyncMode::PullRequest.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(target_branch),
                            commit_hash: Some(head_hash),
                            committed_files: committed_paths,
                            commits_pushed,
                            pr_url: Some(pr_url),
                            pr_number: Some(pr_number),
                            conflicted_files: conflicted_files.to_vec(),
                            duration_ms,
                        }
                    }
                    PushOutcome::Pushed {
                        remote,
                        branch,
                        head_hash,
                        commits_pushed,
                    } => {
                        let pushed_i32 = i32::try_from(commits_pushed).unwrap_or(i32::MAX);
                        let _ = finish_sync_run_success(
                            run_id,
                            "pushed",
                            &branch,
                            Some(base_branch),
                            Some(&head_hash),
                            pushed_i32,
                            None,
                            None,
                            &[],
                            1,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "pushed",
                            GitSyncMode::PullRequest.as_str(),
                            GitSyncTrigger::Manual.as_str(),
                            &branch,
                            pushed_i32,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "pushed".to_owned(),
                            mode: GitSyncMode::PullRequest.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(base_branch.to_owned()),
                            commit_hash: Some(head_hash),
                            committed_files: committed_paths,
                            commits_pushed,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
                    PushOutcome::UpToDate {
                        remote,
                        branch,
                        head_hash,
                    } => {
                        let _ = finish_sync_run_success(
                            run_id,
                            "up_to_date",
                            &branch,
                            Some(base_branch),
                            Some(&head_hash),
                            0,
                            None,
                            None,
                            &[],
                            1,
                            duration_ms,
                        )
                        .await;
                        broadcast_git_sync_updated(
                            run_id,
                            "up_to_date",
                            GitSyncMode::PullRequest.as_str(),
                            GitSyncTrigger::Manual.as_str(),
                            &branch,
                            0,
                            None,
                        )
                        .await;
                        GitSyncExecutionReport {
                            run_id: run_id.to_owned(),
                            status: "up_to_date".to_owned(),
                            mode: GitSyncMode::PullRequest.as_str().to_owned(),
                            remote,
                            branch,
                            target_branch: Some(base_branch.to_owned()),
                            commit_hash: Some(head_hash),
                            committed_files: Vec::new(),
                            commits_pushed: 0,
                            pr_url: None,
                            pr_number: None,
                            conflicted_files: Vec::new(),
                            duration_ms,
                        }
                    }
                };
                Ok(report)
            }
            Err(err) => {
                // Keep quarantined rows intact under their original `conflict:<orig_run_id>` tag
                // on failure (or release non-quarantined rows back to `NULL` for ProtectedBranch /
                // NonFastForward PR recoveries) so edits are neither stranded nor mis-tagged.
                if let Some(ref tag) = restore_conflict_tag {
                    let _ = restore_conflict_batch_tag(&active_batch_id, tag).await;
                } else {
                    let _ = release_claimed_mutations(&active_batch_id).await;
                }
                self.record_and_return_error(
                    state,
                    run_id,
                    GitSyncTrigger::Manual,
                    GitSyncMode::PullRequest,
                    base_branch,
                    1,
                    started,
                    err,
                    active_secrets,
                    false,
                )
                .await
            }
        }
    }
}

// =============================================================================
// Laravel Rust Queue Jobs (`GitSyncJob`, `GitManualPushJob`) & `JobProcessed`
// =============================================================================

/// Debounced background Git commit + optional push job (`queue = "git"`, `unique_for = 15.minutes()`).
///
/// Stores ZERO secrets in its serialized queue payload; credentials are loaded lazily from `.env`
/// at execution time inside the worker.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct GitSyncJob {
    /// Stable ULID correlating this job to its `git_sync_runs` row.
    pub run_id: String,
    /// Trigger source (`"auto_debounced"`, `"cli"`, `"scheduled"`).
    pub trigger: String,
    /// Sync mode (`"commit_only"`, `"commit_and_push"`, `"pull_request"`).
    pub mode: String,
    /// Optional initiating CP user ID.
    pub triggered_by_user_id: Option<i64>,
}

#[laravel::queue::job(
    queue = "git",
    tries = 4,
    backoff = [10.seconds(), 30.seconds(), 120.seconds()],
    timeout = 300.seconds(),
    unique_for = 75.minutes()
)]
impl GitSyncJob {
    fn unique_id(&self) -> &str {
        "workspace"
    }

    async fn handle(
        self,
        state: Inject<AppState>,
        automation: Inject<GitAutomationService>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        handle_queued_git_job(
            self.run_id,
            self.trigger,
            self.mode,
            self.triggered_by_user_id,
            &state,
            &automation,
            attempt,
        )
        .await
    }
}

/// Immediate manual push job triggered from the Control Panel (`queue = "git"`, `unique_id = "manual-push"`).
///
/// Uses a distinct `unique_id` from [`GitSyncJob`] so clicking **Push now** in `/cp/git` is never
/// blocked or absorbed by an in-progress 60-second debounced auto-commit timer, while both jobs
/// still serialize strictly on the cross-process `stoke:git:sync` cache lock.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct GitManualPushJob {
    /// Stable ULID correlating this job to its `git_sync_runs` row.
    pub run_id: String,
    /// Trigger source (`"manual"`).
    pub trigger: String,
    /// Sync mode (`"push_only"`, `"commit_and_push"`, `"pull_request"`).
    pub mode: String,
    /// Authenticated Control Panel user ID who clicked Push.
    pub triggered_by_user_id: Option<i64>,
}

#[laravel::queue::job(
    queue = "git",
    tries = 4,
    backoff = [10.seconds(), 30.seconds(), 120.seconds()],
    timeout = 300.seconds(),
    unique_for = 5.minutes()
)]
impl GitManualPushJob {
    fn unique_id(&self) -> &str {
        "manual-push"
    }

    async fn handle(
        self,
        state: Inject<AppState>,
        automation: Inject<GitAutomationService>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        handle_queued_git_job(
            self.run_id,
            self.trigger,
            self.mode,
            self.triggered_by_user_id,
            &state,
            &automation,
            attempt,
        )
        .await
    }
}

async fn handle_queued_git_job(
    run_id: String,
    trigger_raw: String,
    mode_raw: String,
    triggered_by_user_id: Option<i64>,
    state: &AppState,
    automation: &GitAutomationService,
    attempt: &Attempt,
) -> laravel::Result<()> {
    automation.record_attempt_correlation(attempt.id().to_string(), run_id.clone());
    context::add(CTX_GIT_RUN_ID, run_id.clone());

    let trigger = match trigger_raw.as_str() {
        "manual" => GitSyncTrigger::Manual,
        "cli" => GitSyncTrigger::Cli,
        "scheduled" => GitSyncTrigger::Scheduled,
        _ => GitSyncTrigger::AutoDebounced,
    };
    let mode = GitSyncMode::from_str_lossy(&mode_raw);

    let git_cfg = state.content_store.config().git.clone();
    // Only skip automated debounced syncs when `git.enabled == false`; explicit manual/CLI pushes
    // must behave identically under `QUEUE_CONNECTION=database` and `QUEUE_CONNECTION=sync`.
    if !git_cfg.enabled && trigger == GitSyncTrigger::AutoDebounced {
        let _ = finish_sync_run_success(
            &run_id,
            "up_to_date",
            &git_cfg.branch,
            None,
            None,
            0,
            None,
            None,
            &[],
            attempt.number(),
            0,
        )
        .await;
        broadcast_git_sync_updated(
            &run_id,
            "up_to_date",
            mode.as_str(),
            trigger.as_str(),
            &git_cfg.branch,
            0,
            None,
        )
        .await;
        attempt.delete();
        return Ok(());
    }

    let will_retry_in_queue = attempt.number() < GIT_SYNC_MAX_TRIES;
    let exec_result = match tokio::time::timeout(
        Duration::from_secs(GIT_SYNC_INNER_TIMEOUT_SECS),
        automation.execute_sync_run(
            state,
            &run_id,
            trigger,
            mode,
            triggered_by_user_id,
            attempt.number(),
            false,
            will_retry_in_queue,
        ),
    )
    .await
    {
        Ok(res) => res,
        Err(_) => {
            let timeout_err = GitRemoteError::CommandTimeout {
                subcommand: "git:sync".to_owned(),
                timeout_secs: GIT_SYNC_INNER_TIMEOUT_SECS,
            };
            let (effective_branch, _) = effective_sync_branches(&git_cfg, mode);
            let _ = automation
                .record_and_return_error(
                    state,
                    &run_id,
                    trigger,
                    mode,
                    &effective_branch,
                    attempt.number(),
                    Instant::now(),
                    GitRemoteError::CommandTimeout {
                        subcommand: "git:sync".to_owned(),
                        timeout_secs: GIT_SYNC_INNER_TIMEOUT_SECS,
                    },
                    &[],
                    will_retry_in_queue,
                )
                .await;
            Err(timeout_err)
        }
    };

    match exec_result {
        Ok(_) => Ok(()),
        Err(err) => {
            let secrets = automation.resolve_secrets(&state.root_dir);
            let secret_refs = secrets.active_redaction_values();
            let safe_msg =
                sanitize_git_error_message(&err.to_string(), &secret_refs, MAX_SYNC_ERROR_CHARS);

            if !err.is_retryable() || attempt.number() >= GIT_SYNC_MAX_TRIES {
                attempt.fail(std::io::Error::other(safe_msg));
                return Ok(());
            }
            Err(std::io::Error::other(safe_msg).into())
        }
    }
}

/// Registers the [`JobProcessed`] listener handling timeout finalization and SQL-backed
/// trailing-edge re-dispatch for [`GitSyncJob`] and [`GitManualPushJob`].
pub fn register_git_job_listeners(events: &mut EventDispatcher) {
    events.listen(on_git_job_processed);
}

fn is_git_sync_job_name(name: &str) -> bool {
    name == GitSyncJob::NAME || name == GitManualPushJob::NAME
}

async fn on_git_job_processed(event: Event<JobProcessed>) {
    if !is_git_sync_job_name(&event.job.name) {
        return;
    }

    let automation = laravel::resolve::<GitAutomationService>().await.ok();
    let job_id_str = event.job.id.to_string();
    let fallback_run_id = automation
        .as_deref()
        .and_then(|svc| svc.take_attempt_correlation(&job_id_str));
    let mut run_id = context::get::<String>(CTX_GIT_RUN_ID).or(fallback_run_id);
    if run_id.is_none() {
        // Cross-worker crash/exhaustion fallback: look up the indexed `job_id` column in SQL so a
        // run never stays stuck in `"running"`/`"queued"` after another worker crashed mid-attempt.
        run_id = GitSyncRun::query()
            .filter(GitSyncRun::job_id.eq(&job_id_str))
            .order_by(GitSyncRun::id.desc())
            .first()
            .await
            .ok()
            .flatten()
            .map(|row| row.run_id);
    }

    let is_terminal = matches!(
        event.outcome,
        JobOutcome::Succeeded
            | JobOutcome::Failed
            | JobOutcome::Deleted
            | JobOutcome::Debounced
            | JobOutcome::MissingModels
    );

    let state = laravel::resolve::<AppState>().await.ok();

    // Finalize `git_sync_runs` if a job timed out or panicked before `execute_sync_run` could update it.
    if is_terminal
        && matches!(event.outcome, JobOutcome::Failed)
        && let Some(ref run_id) = run_id
    {
        let active_secrets_owned: Vec<String> = match (automation.as_deref(), state.as_deref()) {
            (Some(svc), Some(st)) => svc
                .resolve_secrets(&st.root_dir)
                .active_redaction_values()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            _ => Vec::new(),
        };
        let secret_refs: Vec<&str> = active_secrets_owned.iter().map(String::as_str).collect();
        let err_msg = event
            .error
            .as_ref()
            .map(|e| sanitize_git_error_message(&e.to_string(), &secret_refs, MAX_SYNC_ERROR_CHARS))
            .unwrap_or_else(|| "Git sync job failed or timed out".to_owned());
        let attempts = event.job.attempt;
        let duration_ms = i64::try_from(Duration::from(event.duration).as_millis()).unwrap_or(0);
        let _ = finalize_unsettled_failed_run(run_id, &err_msg, attempts, duration_ms).await;
    }

    // Trailing-edge follow-up: strictly on `JobOutcome::Succeeded` (never on terminal failure,
    // which would otherwise spin an infinite re-dispatch loop on released pending mutations),
    // check SQL for unclaimed `git_pending_mutations` (`batch_id IS NULL`) that arrived while
    // this sync was in flight, and schedule a fresh debounced `GitSyncJob`.
    if matches!(event.outcome, JobOutcome::Succeeded)
        && has_unclaimed_pending_mutations().await.unwrap_or(false)
        && let Some(state) = state
    {
        let git_cfg = state.content_store.config().git.clone();
        if git_cfg.enabled && git_cfg.auto_commit && !is_sync_queue_connection() {
            let effective_transport = resolve_effective_transport_for_state(&state, &git_cfg).await;
            let mode = effective_auto_sync_mode(&git_cfg);
            if effective_transport == EffectiveGitTransport::GithubApi && !mode.should_push() {
                return;
            }
            let branch = if mode == GitSyncMode::PullRequest {
                git_cfg.pr_branch.clone()
            } else {
                git_cfg.branch.clone()
            };
            let target_branch =
                (mode == GitSyncMode::PullRequest).then(|| git_cfg.branch.clone());
            let remote = effective_remote_label(&git_cfg, effective_transport);
            let follow_up_run_id = ulid::Ulid::generate().to_string();
            if let Err(err) = dispatch_auto_sync_job(
                follow_up_run_id,
                mode,
                git_cfg.queue.dispatch_delay_seconds,
                remote,
                branch,
                target_branch,
            )
            .await
            {
                tracing::warn!(
                    target: "stoke::git",
                    error = %err,
                    "failed to re-dispatch trailing-edge GitSyncJob"
                );
            }
        }
    }
}

/// Spawns the optional single-process debounced fallback worker inside `stoke serve` for sites
/// running `QUEUE_CONNECTION=sync` with `git.queue.in_process_fallback: true`.
pub fn spawn_in_process_git_worker(
    state: AppState,
    automation: GitAutomationService,
    mut rx: mpsc::Receiver<Duration>,
) -> tokio::task::JoinHandle<()> {
    laravel::task::spawn(async move {
        while let Some(mut delay) = rx.recv().await {
            // Coalesce rapid incoming triggers during the debounce window while capping total wait
            // so continuous editorial bursts cannot starve commits indefinitely.
            let first_received = tokio::time::Instant::now();
            let max_wait = if delay.is_zero() {
                Duration::ZERO
            } else {
                delay
                    .saturating_mul(3)
                    .max(Duration::from_secs(30))
                    .min(Duration::from_secs(300))
            };
            let max_deadline = first_received + max_wait;
            let mut deadline = (first_received + delay).min(max_deadline);
            let mut channel_closed = false;
            loop {
                tokio::select! {
                    _ = tokio::time::sleep_until(deadline) => break,
                    next = rx.recv() => {
                        match next {
                            Some(next_delay) => {
                                delay = next_delay;
                                deadline = (tokio::time::Instant::now() + delay).min(max_deadline);
                            }
                            None => {
                                // Flush the already-coalesced pending mutations before exiting.
                                channel_closed = true;
                                break;
                            }
                        }
                    }
                }
            }

            for _ in 0..MAX_DRAIN_BATCHES {
                let git_cfg = state.content_store.config().git.clone();
                if !git_cfg.enabled || !git_cfg.auto_commit {
                    break;
                }
                let effective_transport =
                    resolve_effective_transport_for_state(&state, &git_cfg).await;
                let mode = effective_auto_sync_mode(&git_cfg);
                if effective_transport == EffectiveGitTransport::GithubApi && !mode.should_push() {
                    break;
                }
                let run_id = ulid::Ulid::generate().to_string();
                let (branch, target_branch) = effective_sync_branches(&git_cfg, mode);
                let remote = effective_remote_label(&git_cfg, effective_transport);
                let _ = create_sync_run_row(
                    &run_id,
                    None,
                    GitSyncTrigger::AutoDebounced,
                    mode,
                    "queued",
                    &remote,
                    &branch,
                    target_branch.as_deref(),
                    None,
                )
                .await;

                match automation
                    .execute_sync_run(
                        &state,
                        &run_id,
                        GitSyncTrigger::AutoDebounced,
                        mode,
                        None,
                        1,
                        false,
                        false,
                    )
                    .await
                {
                    Ok(_) => {
                        if !has_unclaimed_pending_mutations().await.unwrap_or(false) {
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::warn!(
                            target: "stoke::git",
                            run_id = %run_id,
                            error = %err,
                            "in-process debounced Git sync failed"
                        );
                        break;
                    }
                }
            }

            if channel_closed {
                return;
            }
        }
    })
}

// =============================================================================
// Worker Health & Operational Diagnostics
// =============================================================================

/// Evaluates whether queued Git jobs appear to be stalling without an active `queue:work` process.
pub async fn check_git_worker_health() -> GitWorkerHealth {
    let queue_connection = laravel::config().queue.default.clone();
    let is_sync_queue = matches!(queue_connection.as_str(), "sync" | "discard");

    if is_sync_queue {
        return GitWorkerHealth {
            queue_connection,
            is_sync_queue: true,
            queued_count: 0,
            oldest_queued_seconds: None,
            worker_likely_idle: false,
            hint: None,
        };
    }

    let dispatch_delay_secs: i64 = laravel::resolve::<AppState>()
        .await
        .ok()
        .and_then(|st| i64::try_from(st.content_store.config().git.queue.dispatch_delay_seconds).ok())
        .unwrap_or(60);

    let queued_rows = GitSyncRun::query()
        .filter(GitSyncRun::status.eq("queued"))
        .order_by(GitSyncRun::dispatched_at.asc())
        .limit(50)
        .get()
        .await
        .unwrap_or_default();

    let queued_count = queued_rows.len();
    let now_utc = crate::compat::workflow::jiff_to_chrono(laravel::now().timestamp())
        .unwrap_or_else(|_| Utc::now());
    let row_age_secs = |row: &GitSyncRun| -> Option<i64> {
        crate::compat::workflow::jiff_to_chrono(row.dispatched_at)
            .ok()
            .map(|dt| now_utc.signed_duration_since(dt).num_seconds().max(0))
    };

    let oldest_queued_seconds = queued_rows.first().and_then(row_age_secs);
    let worker_likely_idle = queued_rows.iter().any(|row| {
        let Some(age) = row_age_secs(row) else {
            return false;
        };
        let threshold = if row.trigger == GitSyncTrigger::AutoDebounced.as_str() {
            STALLED_QUEUE_THRESHOLD_SECS.saturating_add(dispatch_delay_secs.max(0))
        } else {
            STALLED_QUEUE_THRESHOLD_SECS
        };
        age >= threshold
    });
    let hint = worker_likely_idle.then(|| {
        if queue_connection == "cloud" {
            "Background Git sync is queued on Laravel Cloud Managed Queues — ensure your worker cluster or `stoke serve --worker` is draining the `git` queue, or run `stoke git:sync`.".to_owned()
        } else {
            "Background Git sync is queued — ensure `stoke serve --worker` or `stoke queue:work --queue=default,workflows,webhooks,mail,ai,git` is running, or run `stoke git:sync`.".to_owned()
        }
    });

    GitWorkerHealth {
        queue_connection,
        is_sync_queue,
        queued_count,
        oldest_queued_seconds,
        worker_likely_idle,
        hint,
    }
}

/// Counts pending `git_pending_mutations` rows waiting for sync (including quarantined conflict rows).
pub async fn count_pending_mutations() -> usize {
    let count: i64 = db::query!(
        "SELECT COUNT(*) FROM git_pending_mutations WHERE batch_id IS NULL OR batch_id LIKE 'conflict:%'"
    )
    .scalar()
    .await
    .ok()
    .flatten()
    .unwrap_or(0);
    usize::try_from(count.max(0)).unwrap_or(0)
}

/// Lists lightweight pending `git_pending_mutations` metadata rows (excluding `content_base64`
/// blobs to prevent OOM on large batches) for `/cp/git` API mode.
pub async fn list_pending_mutations(limit: usize) -> Vec<PendingMutationSummary> {
    let clamped = i64::try_from(limit.clamp(1, 500)).unwrap_or(500);
    db::query!(
        "SELECT id, path, action, author_name, actor_type, operation \
         FROM git_pending_mutations \
         WHERE batch_id IS NULL OR batch_id LIKE 'conflict:%' \
         ORDER BY id ASC LIMIT {clamped}"
    )
    .select_as::<PendingMutationSummary>()
    .await
    .unwrap_or_default()
}

/// Returns all distinct allowlisted file paths currently queued in `git_pending_mutations`
/// (including both unclaimed and quarantined rows) so inbound GitHub webhooks and boot sync never
/// overwrite or delete unpushed local CP/MCP edits.
pub async fn list_pending_mutation_paths() -> BTreeSet<String> {
    #[derive(FromRow)]
    struct PathRow {
        path: String,
    }
    match db::query!("SELECT DISTINCT path FROM git_pending_mutations")
        .select_as::<PathRow>()
        .await
    {
        Ok(rows) => rows
            .into_iter()
            .map(|r| r.path)
            .filter(|p| !p.trim().is_empty())
            .collect(),
        Err(err) => {
            tracing::debug!(
                target: "stoke::git::automation",
                error = %err,
                "could not read git_pending_mutations paths (table may not be migrated yet)"
            );
            BTreeSet::new()
        }
    }
}

/// Returns active quarantined conflict metadata (`(conflict_run_id, distinct_paths)`) if any
/// `git_pending_mutations` rows are currently quarantined under `conflict:<run_id>` (or being
/// recovered under `conflict:claiming:<run_id>:<ulid>`).
pub async fn load_active_quarantined_conflict_info() -> Option<(String, Vec<String>)> {
    #[derive(FromRow)]
    struct ConflictRow {
        batch_id: String,
        path: String,
    }
    let rows = db::query!(
        "SELECT batch_id, path FROM git_pending_mutations \
         WHERE batch_id LIKE 'conflict:%' ORDER BY id ASC LIMIT 500"
    )
    .select_as::<ConflictRow>()
    .await
    .ok()?;
    if rows.is_empty() {
        return None;
    }
    let mut latest_run_id: Option<String> = None;
    let mut paths: BTreeSet<String> = BTreeSet::new();
    for row in rows {
        if let Some(orig_run_id) = extract_conflict_run_id(&row.batch_id) {
            latest_run_id = Some(orig_run_id.to_owned());
        }
        if !row.path.trim().is_empty() {
            paths.insert(row.path);
        }
    }
    Some((
        latest_run_id.unwrap_or_else(|| "quarantined".to_owned()),
        paths.into_iter().collect(),
    ))
}

/// Loads a lightweight summary of the latest `git_sync_runs` status for the CP Studio Rail footer.
///
/// Fails gracefully to default (`syncing: false, has_conflict: false`) if the database or
/// `git_sync_runs` table is unavailable (e.g. minimal non-DB smoke apps).
pub async fn load_latest_git_sync_snapshot() -> LatestGitSyncSnapshot {
    let Ok(rows) = GitSyncRun::query()
        .order_by(GitSyncRun::id.desc())
        .limit(10)
        .get()
        .await
    else {
        return LatestGitSyncSnapshot::default();
    };

    let has_quarantined_conflict = load_active_quarantined_conflict_info().await.is_some();

    let Some(latest) = rows.first() else {
        if has_quarantined_conflict {
            return LatestGitSyncSnapshot {
                status: Some("conflict".to_owned()),
                syncing: false,
                has_conflict: true,
                pr_url: None,
            };
        }
        return LatestGitSyncSnapshot::default();
    };

    let syncing = rows
        .iter()
        .any(|r| matches!(r.status.as_str(), "queued" | "running"));

    // Determine unresolved conflict status from the latest push-capable run directly in SQL AND
    // from live quarantined `conflict:*` pending rows so unrelated pushes/retries never hide an
    // active GitHub API conflict.
    let latest_push_run = GitSyncRun::query()
        .filter(GitSyncRun::mode.ne("commit_only"))
        .order_by(GitSyncRun::id.desc())
        .first()
        .await
        .ok()
        .flatten();
    let has_conflict = has_quarantined_conflict
        || latest_push_run
            .as_ref()
            .is_some_and(|r| r.status == "conflict");
    let pr_url = latest_push_run
        .as_ref()
        .filter(|r| r.status == "pr_opened")
        .and_then(|r| r.pr_url.clone());

    let effective_status = if syncing {
        rows.iter()
            .find(|r| r.status == "running")
            .or_else(|| rows.iter().find(|r| r.status == "queued"))
            .map(|r| r.status.clone())
    } else if has_conflict {
        Some("conflict".to_owned())
    } else {
        Some(latest.status.clone())
    };

    LatestGitSyncSnapshot {
        status: effective_status,
        syncing,
        has_conflict,
        pr_url,
    }
}

/// Resolves Git secrets lazily from process env with `<workspace_root>/.env` fallback.
///
/// When `workspace_root` differs from the current working directory (e.g. CLI `--path /other/site`),
/// prevents secrets that `Application::run()` loaded from CWD's `.env` into `std::env` from
/// bleeding into the external workspace while still honoring explicit shell overrides and
/// `<workspace_root>/.env`.
#[must_use]
pub fn resolve_workspace_git_secrets(workspace_root: &Path) -> GitAuthSecrets {
    let target_dotenv = parse_dotenv_file(&workspace_root.join(".env"));
    let cwd_dotenv: Option<HashMap<String, String>> = std::env::current_dir()
        .ok()
        .filter(|cwd| !paths_match(cwd, workspace_root))
        .map(|cwd| parse_dotenv_file(&cwd.join(".env")));

    GitAuthSecrets::from_env_lookup(|key| {
        if let Some(ref cwd_map) = cwd_dotenv {
            let explicit_env = std::env::var(key)
                .ok()
                .filter(|v| !v.trim().is_empty())
                .filter(|v| cwd_map.get(key).map(String::as_str) != Some(v.as_str()));
            return explicit_env.or_else(|| target_dotenv.get(key).cloned());
        }
        std::env::var(key)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| target_dotenv.get(key).cloned())
    })
}

/// Infers `actor_type` (`"mcp_agent"` vs `"cp_user"`) from a [`GitAuthor`].
#[must_use]
pub fn infer_actor_type(author: &GitAuthor) -> &'static str {
    let email = author.email.trim().to_ascii_lowercase();
    if email == "mcp@stoke.local" {
        "mcp_agent"
    } else if email == "cms@stoke.local" {
        "system"
    } else {
        "cp_user"
    }
}

// =============================================================================
// Batch Commit Message & `Co-authored-by:` Attribution Builder
// =============================================================================

/// Planned commit inputs derived from a batch of claimed [`GitPendingMutation`] rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchCommitPlan {
    pub paths: Vec<String>,
    pub message: String,
    pub author: GitAuthor,
}

/// Lightweight mutation descriptor used by [`build_batch_commit_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMutationItem {
    pub path: String,
    pub collection: String,
    pub action: String,
    pub slug: String,
    pub author_name: String,
    pub author_email: String,
}

impl From<&GitPendingMutation> for PendingMutationItem {
    fn from(row: &GitPendingMutation) -> Self {
        Self {
            path: row.path.clone(),
            collection: row.collection.clone(),
            action: row.action.clone(),
            slug: row.slug.clone(),
            author_name: row.author_name.clone(),
            author_email: row.author_email.clone(),
        }
    }
}

/// Builds a deterministic commit plan from claimed [`GitPendingMutation`] database rows.
#[must_use]
pub fn build_batch_commit_plan_from_rows(
    git_cfg: &GitConfig,
    rows: &[GitPendingMutation],
) -> Option<BatchCommitPlan> {
    let items: Vec<PendingMutationItem> = rows.iter().map(PendingMutationItem::from).collect();
    build_batch_commit_plan(git_cfg, &items)
}

/// Builds a deterministic commit plan from pending mutation descriptors, preserving the
/// latest editor as `GIT_AUTHOR_*` and appending GitHub-native `Co-authored-by:` trailers for
/// every additional distinct contributor (human editor or MCP agent).
#[must_use]
pub fn build_batch_commit_plan(
    git_cfg: &GitConfig,
    mutations: &[PendingMutationItem],
) -> Option<BatchCommitPlan> {
    if mutations.is_empty() {
        return None;
    }

    let mut unique_paths = BTreeSet::new();
    for m in mutations {
        let p = m.path.trim();
        if !p.is_empty() {
            unique_paths.insert(p.to_owned());
        }
    }
    if unique_paths.is_empty() {
        return None;
    }
    let paths: Vec<String> = unique_paths.into_iter().collect();

    // Primary author = most recent mutation in the batch.
    let latest = mutations.last()?;
    let primary_author = GitAuthor::new(&latest.author_name, &latest.author_email).sanitized();
    let primary_key = primary_author.email.to_ascii_lowercase();

    // Collect distinct secondary authors for `Co-authored-by:` trailers.
    let mut co_authors: BTreeMap<String, GitAuthor> = BTreeMap::new();
    for m in mutations {
        let candidate = GitAuthor::new(&m.author_name, &m.author_email).sanitized();
        let email_key = candidate.email.to_ascii_lowercase();
        if email_key != primary_key {
            co_authors.entry(email_key).or_insert(candidate);
        }
    }

    // Determine whether all mutations share a single logical `(collection, action, slug)` target.
    let mut logical_targets: Vec<(&str, &str, &str)> = Vec::new();
    let mut seen_targets: HashSet<(&str, &str, &str)> = HashSet::new();
    for m in mutations {
        let key = (m.collection.as_str(), m.action.as_str(), m.slug.as_str());
        if seen_targets.insert(key) {
            logical_targets.push(key);
        }
    }

    let mut subject = if logical_targets.len() == 1 {
        let (collection, action, slug) = logical_targets[0];
        let tpl = if git_cfg.commit_template.trim().is_empty() {
            "content({collection}): {action} {slug}"
        } else {
            git_cfg.commit_template.as_str()
        };
        tpl.replace("{collection}", &clean_token(collection))
            .replace("{action}", &clean_token(action))
            .replace("{slug}", &clean_token(slug))
    } else {
        let summary = build_batch_summary(&logical_targets);
        let tpl = if git_cfg.batch_commit_template.trim().is_empty() {
            "content: update {count} files ({summary})"
        } else {
            git_cfg.batch_commit_template.as_str()
        };
        tpl.replace("{count}", &paths.len().to_string())
            .replace("{summary}", &summary)
    };

    if git_cfg.commit_ci_skip && !subject.to_ascii_lowercase().contains("[skip ci]") {
        subject.push_str(" [skip ci]");
    }

    // Clamp subject safely on UTF-8 boundaries so the message never violates `MAX_COMMIT_MESSAGE_BYTES`.
    if subject.len() > 1000 {
        let mut end = 1000;
        while end > 0 && !subject.is_char_boundary(end) {
            end -= 1;
        }
        subject.truncate(end);
    }

    let mut message = subject;
    if !co_authors.is_empty() {
        let total_co_authors = co_authors.len();
        let mut added = 0usize;
        let mut trailer_block = String::new();
        for co in co_authors.values() {
            let line = format!("Co-authored-by: {} <{}>", co.name, co.email);
            let sep_len = usize::from(!trailer_block.is_empty());
            // Reserve 64 bytes for an optional overflow summary line.
            if message.len() + 2 + trailer_block.len() + sep_len + line.len() + 64
                > MAX_BATCH_COMMIT_MESSAGE_BYTES
            {
                break;
            }
            if !trailer_block.is_empty() {
                trailer_block.push('\n');
            }
            trailer_block.push_str(&line);
            added += 1;
        }
        let omitted = total_co_authors.saturating_sub(added);
        if !trailer_block.is_empty() || omitted > 0 {
            message.push_str("\n\n");
            message.push_str(&trailer_block);
            if omitted > 0 {
                if !trailer_block.is_empty() {
                    message.push('\n');
                }
                message.push_str(&format!("... and {omitted} more contributor(s)"));
            }
        }
    }

    Some(BatchCommitPlan {
        paths,
        message,
        author: primary_author,
    })
}

fn build_batch_summary(targets: &[(&str, &str, &str)]) -> String {
    let mut unique_labels: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for &(collection, _action, slug) in targets {
        let col = clean_token(collection);
        let sl = clean_token(slug);
        let label = if col.is_empty() {
            sl
        } else if sl.is_empty() {
            col
        } else {
            format!("{col}/{sl}")
        };
        if !label.is_empty() && seen.insert(label.clone()) {
            unique_labels.push(label);
        }
    }
    let total = unique_labels.len();
    let mut shown: Vec<String> = unique_labels.into_iter().take(3).collect();
    let remaining = total.saturating_sub(3);
    if remaining > 0 {
        shown.push(format!("+{remaining} more"));
    }
    shown.join(", ")
}

fn build_cli_sync_message(git_cfg: &GitConfig, paths: &[String]) -> String {
    let tpl = if git_cfg.batch_commit_template.trim().is_empty() {
        "content: update {count} files ({summary})"
    } else {
        git_cfg.batch_commit_template.as_str()
    };
    let sample: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
    let mut summary = sample.join(", ");
    if paths.len() > 3 {
        summary.push_str(&format!(", +{} more", paths.len() - 3));
    }
    let mut msg = tpl
        .replace("{count}", &paths.len().to_string())
        .replace("{summary}", &summary);
    if git_cfg.commit_ci_skip && !msg.to_ascii_lowercase().contains("[skip ci]") {
        msg.push_str(" [skip ci]");
    }
    msg
}

fn clean_token(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && c != '\0')
        .collect::<String>()
        .trim()
        .chars()
        .take(80)
        .collect()
}

// =============================================================================
// Internal SQL & Helper Functions (Transactional Inserts per laravel-rust v0.5+)
// =============================================================================

fn is_sync_queue_connection() -> bool {
    matches!(laravel::config().queue.default.as_str(), "sync" | "discard")
}

fn effective_remote_label(git_cfg: &GitConfig, transport: EffectiveGitTransport) -> String {
    if transport == EffectiveGitTransport::GithubApi {
        git_cfg
            .repository
            .clone()
            .filter(|r| !r.trim().is_empty())
            .unwrap_or_else(|| git_cfg.remote.clone())
    } else {
        git_cfg.remote.clone()
    }
}

/// Resolves the effective Git transport off the Tokio async worker thread, honoring
/// `LARAVEL_CLOUD=1` so `auto` mode prefers `github_api` on ephemeral cloud pods even if `.git`
/// was baked into the image.
pub async fn resolve_effective_transport_for_state(
    state: &AppState,
    git_cfg: &GitConfig,
) -> EffectiveGitTransport {
    let is_laravel_cloud = Context::current().is_some() && laravel::config().app.laravel_cloud;
    let root = state.root().to_path_buf();
    let cfg = git_cfg.clone();
    tokio::task::spawn_blocking(move || {
        resolve_effective_transport_for_env(&root, &cfg, is_laravel_cloud)
    })
    .await
    .unwrap_or_else(|_| resolve_effective_transport_for_env(state.root(), git_cfg, is_laravel_cloud))
}

async fn filter_allowlisted_paths_async(state: &AppState, paths: &[String]) -> Vec<String> {
    let git_service = state.git_service.clone();
    let paths_owned = paths.to_vec();
    tokio::task::spawn_blocking(move || {
        paths_owned
            .into_iter()
            .filter(|p| git_service.is_allowlisted_path(p))
            .collect()
    })
    .await
    .unwrap_or_default()
}

async fn partition_allowlisted_rows_async(
    state: &AppState,
    rows: Vec<GitPendingMutation>,
) -> (Vec<GitPendingMutation>, Vec<GitPendingMutation>) {
    let git_service = state.git_service.clone();
    tokio::task::spawn_blocking(move || {
        rows.into_iter()
            .partition(|row| git_service.is_allowlisted_path(&row.path))
    })
    .await
    .unwrap_or_else(|_| (Vec::new(), Vec::new()))
}

fn is_valid_git_staging_key(key: &str) -> bool {
    let Some(suffix) = key.strip_prefix(GIT_STAGING_KEY_PREFIX) else {
        return false;
    };
    !suffix.contains('/')
        && !suffix.contains('\\')
        && !suffix.contains("..")
        && ulid::Ulid::from_string(suffix).is_ok()
}

fn can_use_staging_disk_for_snapshots(state: &AppState) -> bool {
    if state.form_uploads.is_remote() {
        return true;
    }
    if state.form_uploads.raw_disk().is_none() {
        return false;
    }
    if Context::current().is_none() {
        return true;
    }
    let cfg = laravel::config();
    if cfg.app.laravel_cloud {
        return false;
    }
    is_sync_queue_connection() || cfg.database.default == "sqlite"
}

/// Sweeps orphaned `_private/git-staging/<ULID>` objects older than 1 hour that are no longer
/// referenced by any row in `git_pending_mutations`.
pub async fn prune_orphaned_git_staging_objects(state: &AppState, dry_run: bool) -> u64 {
    let Some(disk) = state.form_uploads.raw_disk() else {
        return 0;
    };
    let Ok(objects) = disk
        .list_files(GIT_STAGING_KEY_PREFIX.trim_end_matches('/'), false)
        .await
    else {
        return 0;
    };
    if objects.is_empty() {
        return 0;
    }

    #[derive(FromRow)]
    struct StagingKeyRow {
        content_storage_key: String,
    }
    // Fail closed on SQL error: never treat a failed query as "zero referenced keys", which would
    // delete actively queued >512 KiB staged mutation payloads.
    let referenced_rows = match db::query!(
        "SELECT content_storage_key FROM git_pending_mutations WHERE content_storage_key IS NOT NULL"
    )
    .select_as::<StagingKeyRow>()
    .await
    {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(
                target: "stoke::git",
                error = %err,
                "aborting orphaned Git staging prune because referenced keys could not be queried"
            );
            return 0;
        }
    };
    let referenced: HashSet<String> = referenced_rows
        .into_iter()
        .map(|row| row.content_storage_key)
        .collect();

    let cutoff_ms = u64::try_from((Utc::now() - chrono::Duration::hours(1)).timestamp_millis())
        .unwrap_or(0);
    let mut stale_keys = Vec::new();
    for key in objects {
        if !is_valid_git_staging_key(&key) || referenced.contains(&key) {
            continue;
        }
        if let Some(suffix) = key.strip_prefix(GIT_STAGING_KEY_PREFIX)
            && let Ok(parsed) = ulid::Ulid::from_string(suffix)
            && parsed.timestamp_ms() < cutoff_ms
        {
            stale_keys.push(key);
        }
    }

    if dry_run || stale_keys.is_empty() {
        return stale_keys.len() as u64;
    }

    match disk.delete_many(&stale_keys).await {
        Ok(()) => stale_keys.len() as u64,
        Err(err) => {
            tracing::warn!(
                target: "stoke::git",
                error = %err,
                count = stale_keys.len(),
                "failed pruning orphaned Git staging objects"
            );
            0
        }
    }
}

fn effective_auto_sync_mode(git_cfg: &GitConfig) -> GitSyncMode {
    if !git_cfg.auto_push {
        GitSyncMode::CommitOnly
    } else if git_cfg.push_mode == GitPushMode::PullRequest {
        GitSyncMode::PullRequest
    } else {
        GitSyncMode::CommitAndPush
    }
}

/// Computes the effective `(branch, target_branch)` pair for a given Git config and sync mode.
#[must_use]
pub fn effective_sync_branches(git_cfg: &GitConfig, mode: GitSyncMode) -> (String, Option<String>) {
    let uses_pr_branch = mode == GitSyncMode::PullRequest
        || (mode.should_push() && git_cfg.push_mode == GitPushMode::PullRequest);
    if uses_pr_branch {
        (git_cfg.pr_branch.clone(), Some(git_cfg.branch.clone()))
    } else {
        (git_cfg.branch.clone(), None)
    }
}

/// Maps a [`GitRemoteError`] to its persisted/CLI sync status (`"conflict"` vs `"failed"`).
#[must_use]
pub const fn sync_status_for_error(err: &GitRemoteError) -> &'static str {
    match err {
        GitRemoteError::RebaseConflict { .. }
        | GitRemoteError::NonFastForward { .. }
        | GitRemoteError::ProtectedBranch { .. } => "conflict",
        _ => "failed",
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Acquires the cross-process `stoke:git:sync` cache lock, spawns a scoped heartbeat task calling
/// `lock.refresh()` every 45 seconds so long operations never lose mutual exclusion, executes `f`,
/// and guarantees lock release when `f` completes.
async fn with_git_sync_lock<F, Fut, T>(f: F) -> Result<Option<T>, GitRemoteError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = T>,
{
    let lock = laravel::cache::lock(GIT_SYNC_LOCK_KEY, GIT_SYNC_LOCK_TTL_SECS.seconds()).map_err(
        |err| GitRemoteError::Network {
            message: format!("failed to initialize cross-process Git sync lock: {err}"),
        },
    )?;

    let acquired = lock.acquire().await.map_err(|err| GitRemoteError::Network {
        message: format!("cross-process Git sync lock error: {err}"),
    })?;
    if !acquired {
        return Ok(None);
    }

    let renew_lock = lock.clone();
    let _renew_guard = AbortOnDrop(laravel::task::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(GIT_SYNC_LOCK_RENEW_INTERVAL_SECS));
        ticker.tick().await; // skip immediate tick
        loop {
            ticker.tick().await;
            if let Err(err) = renew_lock.refresh().await {
                tracing::warn!(
                    target: "stoke::git",
                    error = %err,
                    "failed to refresh cross-process stoke:git:sync cache lock"
                );
                break;
            }
        }
    }));

    let output = f().await;
    drop(_renew_guard);
    if let Err(err) = lock.release().await {
        tracing::warn!(
            target: "stoke::git",
            error = %err,
            "failed to release cross-process stoke:git:sync cache lock"
        );
    }
    Ok(Some(output))
}

fn map_local_commit_error(err: GitError, active_secrets: &[&str]) -> GitRemoteError {
    match err {
        GitError::IndexLocked { path, attempts } => GitRemoteError::IndexLocked { path, attempts },
        GitError::CommandTimeout {
            subcommand,
            timeout_secs,
        } => GitRemoteError::CommandTimeout {
            subcommand,
            timeout_secs,
        },
        GitError::CommandFailed { subcommand, stderr } => GitRemoteError::CommandFailed {
            subcommand,
            stderr: sanitize_git_error_message(&stderr, active_secrets, MAX_SYNC_ERROR_CHARS),
        },
        other => GitRemoteError::Local(other),
    }
}

/// Resolves an optional bot committer identity when `bot_name`/`bot_email` or `github_app` auth
/// is configured, shared by queued workers and CLI commands.
pub async fn resolve_optional_bot_committer(
    git_service: &stoke_git::GitService,
    opts: &GitRemoteOptions,
) -> Option<GitAuthor> {
    let auth = &opts.git_config.auth;
    if auth.bot_name.is_some()
        || auth.bot_email.is_some()
        || auth.method == stoke_core::config::GitAuthMethod::GithubApp
    {
        Some(git_service.resolve_committer_identity(opts).await)
    } else {
        None
    }
}

struct CapturedMutationSnapshot {
    path: String,
    operation: String,
    content_base64: Option<String>,
    content_storage_key: Option<String>,
    content_sha256: Option<String>,
}

async fn capture_mutation_snapshots(
    state: &AppState,
    paths: &[String],
) -> laravel::Result<Vec<CapturedMutationSnapshot>> {
    let root = state.root().to_path_buf();
    let allowed_media_prefix = state.git_service.allowed_media_prefix_async().await;
    let staging_disk = can_use_staging_disk_for_snapshots(state)
        .then(|| state.form_uploads.raw_disk())
        .flatten();
    let mut snapshots = Vec::with_capacity(paths.len());
    let mut uploaded_staging_keys: Vec<String> = Vec::new();

    let capture_result: laravel::Result<()> = async {
        for raw_path in paths {
            let trimmed = raw_path.trim().to_owned();
            if trimmed.is_empty() {
                continue;
            }
            let root_clone = root.clone();
            let path_clone = trimmed.clone();
            let mp_clone = allowed_media_prefix.clone();
            let read_res = tokio::task::spawn_blocking(
                move || -> std::io::Result<Option<(String, Vec<u8>)>> {
                    let normalized = validate_allowlisted_path_with_media(
                        &root_clone,
                        &path_clone,
                        mp_clone.as_deref(),
                    )
                    .map_err(|err| {
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, err.to_string())
                    })?;
                    let safe = SafePath::resolve(&root_clone, &normalized).map_err(|err| {
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, err.to_string())
                    })?;
                    let meta = match std::fs::symlink_metadata(safe.as_path()) {
                        Ok(m) => m,
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                        Err(err) => return Err(err),
                    };
                    if !meta.file_type().is_file() {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidInput,
                            format!(
                                "refusing to snapshot non-regular file '{normalized}' for Git mutation"
                            ),
                        ));
                    }
                    if meta.len() > MAX_API_BLOB_BYTES as u64 {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "file '{normalized}' ({} bytes) exceeds GitHub API mutation cap ({MAX_API_BLOB_BYTES} bytes)",
                                meta.len()
                            ),
                        ));
                    }
                    let file = std::fs::File::open(safe.as_path())?;
                    let mut bytes = Vec::with_capacity(meta.len().min(MAX_API_BLOB_BYTES as u64) as usize);
                    file.take((MAX_API_BLOB_BYTES + 1) as u64)
                        .read_to_end(&mut bytes)?;
                    if bytes.len() > MAX_API_BLOB_BYTES {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "file '{normalized}' ({} bytes) exceeds GitHub API mutation cap ({MAX_API_BLOB_BYTES} bytes)",
                                bytes.len()
                            ),
                        ));
                    }
                    Ok(Some((normalized, bytes)))
                },
            )
            .await
            .map_err(|err| {
                std::io::Error::other(format!("mutation snapshot task failed: {err}"))
            })??;

            match read_res {
                Some((normalized, bytes)) => {
                    let sha256_hex = hex::encode(Sha256::digest(&bytes));
                    let (content_base64, content_storage_key) =
                        if bytes.len() <= INLINE_MUTATION_PAYLOAD_MAX_BYTES {
                            (Some(BASE64_STD.encode(&bytes)), None)
                        } else if let Some(ref disk) = staging_disk {
                            let key =
                                format!("{GIT_STAGING_KEY_PREFIX}{}", ulid::Ulid::generate());
                            disk.put(&key, bytes).await?;
                            uploaded_staging_keys.push(key.clone());
                            (None, Some(key))
                        } else {
                            tracing::warn!(
                                target: "stoke::git",
                                path = %normalized,
                                bytes = bytes.len(),
                                "inlining >512 KiB Git mutation payload in SQL because no shared private staging disk is configured"
                            );
                            (Some(BASE64_STD.encode(&bytes)), None)
                        };
                    snapshots.push(CapturedMutationSnapshot {
                        path: normalized,
                        operation: "upsert".to_owned(),
                        content_base64,
                        content_storage_key,
                        content_sha256: Some(sha256_hex),
                    });
                }
                None => {
                    let normalized = validate_allowlisted_path_lexical_with_media(
                        &trimmed,
                        allowed_media_prefix.as_deref(),
                    )
                    .unwrap_or(trimmed);
                    snapshots.push(CapturedMutationSnapshot {
                        path: normalized,
                        operation: "delete".to_owned(),
                        content_base64: None,
                        content_storage_key: None,
                        content_sha256: None,
                    });
                }
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = capture_result {
        if let Some(ref disk) = staging_disk
            && !uploaded_staging_keys.is_empty()
        {
            let _ = disk.delete_many(&uploaded_staging_keys).await;
        }
        return Err(err);
    }

    Ok(snapshots)
}

async fn persist_pending_mutation_snapshots(
    state: &AppState,
    snapshots: Vec<CapturedMutationSnapshot>,
    collection: &str,
    action: &str,
    slug: &str,
    author: &GitAuthor,
    actor_type: &str,
) -> laravel::Result<usize> {
    if snapshots.is_empty() {
        return Ok(0);
    }
    let staged_keys_for_rollback: Vec<String> = snapshots
        .iter()
        .filter_map(|s| s.content_storage_key.clone())
        .collect();
    let collection_owned = clean_token(collection);
    let action_owned = clean_token(action);
    let slug_owned = clean_token(slug);
    let author_name = author.name.clone();
    let author_email = author.email.clone();
    let actor_type_owned = clean_token(actor_type);

    let res = db::transaction(async move |tx| {
        if tx.driver() == laravel::db::Driver::Postgres {
            let mut sorted_paths: Vec<&str> = snapshots.iter().map(|s| s.path.as_str()).collect();
            sorted_paths.sort_unstable();
            sorted_paths.dedup();
            for lock_path in sorted_paths {
                let lock_key = format!("stoke:git:snap:{lock_path}");
                db::query!(
                    tx,
                    "SELECT pg_advisory_xact_lock(hashtextextended({lock_key}, 0))"
                )
                .statement()
                .await?;
            }
        }

        // Preserve conflict quarantine per path: if an active `conflict:*` row exists for a path
        // (whether idle `conflict:<run_id>` or in-flight `conflict:claiming:<run_id>:<ulid>`),
        // attach the follow-up save to the canonical `conflict:<run_id>` batch (NEVER to the
        // in-flight `claiming` batch ID, so finishing PR recovery never deletes the newer save)
        // and fail closed (`?`) on SQL errors instead of bypassing quarantine.
        #[derive(FromRow)]
        struct ConflictPathRow {
            path: String,
            batch_id: String,
        }
        let existing_conflicts: HashMap<String, String> = db::query!(
            tx,
            "SELECT path, batch_id FROM git_pending_mutations \
             WHERE batch_id LIKE 'conflict:%' ORDER BY id ASC"
        )
        .select_as::<ConflictPathRow>()
        .await?
        .into_iter()
        .filter_map(|row| {
            canonical_conflict_tag(&row.batch_id).map(|tag| (row.path, tag))
        })
        .collect();

        let mut count = 0usize;
        for snap in snapshots {
            let batch_id = existing_conflicts.get(&snap.path).cloned();
            create!(GitPendingMutation {
                batch_id: batch_id,
                path: snap.path,
                collection: collection_owned.clone(),
                action: action_owned.clone(),
                slug: slug_owned.clone(),
                author_name: author_name.clone(),
                author_email: author_email.clone(),
                actor_type: actor_type_owned.clone(),
                operation: Some(snap.operation),
                content_base64: snap.content_base64,
                content_storage_key: snap.content_storage_key,
                content_sha256: snap.content_sha256,
            })
            .await?;
            count += 1;
        }
        Ok::<usize, laravel::Error>(count)
    })
    .await;

    if res.is_err()
        && let Some(disk) = state.form_uploads.raw_disk()
    {
        for key in staged_keys_for_rollback {
            let _ = disk.delete(&key).await;
        }
    }
    res
}

async fn cleanup_staged_keys_for_rows(state: &AppState, rows: &[GitPendingMutation]) {
    let Some(disk) = state.form_uploads.raw_disk() else {
        return;
    };
    let valid_keys: Vec<String> = rows
        .iter()
        .filter_map(|r| r.content_storage_key.as_deref())
        .filter(|key| is_valid_git_staging_key(key))
        .map(str::to_owned)
        .collect();
    if valid_keys.is_empty() {
        return;
    }
    let _ = disk.delete_many(&valid_keys).await;
}

struct BuiltApiMutations {
    mutations: Vec<ApiFileMutation>,
    kept_rows: Vec<GitPendingMutation>,
    poison_rows: Vec<GitPendingMutation>,
    first_poison_error: Option<GitRemoteError>,
}

async fn build_api_mutations_from_rows(
    state: &AppState,
    rows: &[GitPendingMutation],
    allowed_media_prefix: Option<&str>,
) -> Result<BuiltApiMutations, GitRemoteError> {
    let staging_disk = state.form_uploads.raw_disk();
    // Coalesce chronological rows by canonical normalized allowlisted path using IndexMap so
    // chronological order is preserved and lexically equivalent paths never reorder older over newer.
    let mut latest_by_path: IndexMap<String, Vec<&GitPendingMutation>> = IndexMap::new();
    let mut poison_rows: Vec<GitPendingMutation> = Vec::new();
    let mut first_poison_error: Option<GitRemoteError> = None;

    for row in rows {
        match validate_allowlisted_path_lexical_with_media(&row.path, allowed_media_prefix) {
            Ok(normalized) => {
                latest_by_path.entry(normalized).or_default().push(row);
            }
            Err(err) => {
                poison_rows.push(row.clone());
                if first_poison_error.is_none() {
                    first_poison_error = Some(GitRemoteError::Local(err));
                }
            }
        }
    }

    let mut mutations = Vec::with_capacity(latest_by_path.len());
    let mut kept_rows: Vec<GitPendingMutation> = Vec::with_capacity(rows.len());

    for (normalized_path, path_rows) in latest_by_path {
        let Some(&row) = path_rows.last() else {
            continue;
        };
        let row_outcome: Result<ApiFileMutation, GitRemoteError> = match row.operation.as_deref() {
            Some("delete") => Ok(ApiFileMutation {
                path: normalized_path.clone(),
                change: ApiFileChange::Delete,
            }),
            Some("upsert") => {
                let bytes_res: Result<Vec<u8>, GitRemoteError> = if let Some(ref b64) =
                    row.content_base64
                {
                    BASE64_STD.decode(b64).map_err(|err| {
                        GitRemoteError::Local(GitError::DisallowedPath {
                            path: normalized_path.clone(),
                            reason: format!("corrupt base64 mutation snapshot: {err}"),
                        })
                    })
                } else if let Some(ref key) = row.content_storage_key {
                    if !is_valid_git_staging_key(key) {
                        Err(GitRemoteError::Local(GitError::DisallowedPath {
                            path: normalized_path.clone(),
                            reason: "invalid staged mutation storage key".to_owned(),
                        }))
                    } else if let Some(disk) = staging_disk.as_ref() {
                        match disk.get_bytes(key, MAX_API_BLOB_BYTES as u64).await {
                            Ok(Some(loaded)) => Ok(loaded.to_vec()),
                            Ok(None) => Err(GitRemoteError::Local(GitError::DisallowedPath {
                                path: normalized_path.clone(),
                                reason: "staged Git mutation blob is missing".to_owned(),
                            })),
                            Err(err) => Err(GitRemoteError::Network {
                                message: format!(
                                    "failed reading staged Git mutation payload: {err}"
                                ),
                            }),
                        }
                    } else {
                        Err(GitRemoteError::Network {
                            message:
                                "private staging disk unavailable while loading queued Git payload"
                                    .to_owned(),
                        })
                    }
                } else {
                    Err(GitRemoteError::Local(GitError::DisallowedPath {
                        path: normalized_path.clone(),
                        reason: "upsert mutation row missing payload snapshot".to_owned(),
                    }))
                };

                bytes_res.and_then(|bytes| {
                    if let Some(ref expected_sha) = row.content_sha256 {
                        let actual_sha = hex::encode(Sha256::digest(&bytes));
                        if !actual_sha.eq_ignore_ascii_case(expected_sha.trim()) {
                            return Err(GitRemoteError::Local(GitError::DisallowedPath {
                                path: normalized_path.clone(),
                                reason: "mutation payload SHA-256 integrity verification failed"
                                    .to_owned(),
                            }));
                        }
                    }
                    Ok(ApiFileMutation {
                        path: normalized_path.clone(),
                        change: ApiFileChange::Upsert { bytes },
                    })
                })
            }
            _ => {
                // Legacy pre-T12.7 row without `operation`: read from local disk symlink-safely.
                // Strictly map only `ErrorKind::NotFound` to `Delete`; fail on >10 MiB, symlink,
                // or I/O errors so live remote files are never silently deleted.
                let root_clone = state.root().to_path_buf();
                let path_clone = normalized_path.clone();
                let mp_clone = allowed_media_prefix.map(str::to_owned);
                let disk_res = tokio::task::spawn_blocking(
                    move || -> Result<Option<Vec<u8>>, GitRemoteError> {
                        let validated = validate_allowlisted_path_with_media(
                            &root_clone,
                            &path_clone,
                            mp_clone.as_deref(),
                        )
                        .map_err(GitRemoteError::Local)?;
                        let safe = SafePath::resolve(&root_clone, &validated).map_err(|err| {
                            GitRemoteError::Local(GitError::DisallowedPath {
                                path: path_clone.clone(),
                                reason: err.to_string(),
                            })
                        })?;
                        let meta = match std::fs::symlink_metadata(safe.as_path()) {
                            Ok(m) => m,
                            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                                return Ok(None);
                            }
                            Err(err) => {
                                return Err(GitRemoteError::Network {
                                    message: format!(
                                        "failed inspecting legacy mutation file '{path_clone}': {err}"
                                    ),
                                });
                            }
                        };
                        if !meta.file_type().is_file() {
                            return Err(GitRemoteError::Local(GitError::DisallowedPath {
                                path: path_clone,
                                reason: "legacy mutation path is not a regular file".to_owned(),
                            }));
                        }
                        if meta.len() > MAX_API_BLOB_BYTES as u64 {
                            return Err(GitRemoteError::Local(GitError::DisallowedPath {
                                path: path_clone,
                                reason: format!(
                                    "legacy mutation file exceeds {MAX_API_BLOB_BYTES}-byte API limit"
                                ),
                            }));
                        }
                        let file = std::fs::File::open(safe.as_path()).map_err(|err| {
                            GitRemoteError::Network {
                                message: format!(
                                    "failed opening legacy mutation file '{path_clone}': {err}"
                                ),
                            }
                        })?;
                        let mut bytes = Vec::new();
                        file.take((MAX_API_BLOB_BYTES + 1) as u64)
                            .read_to_end(&mut bytes)
                            .map_err(|err| GitRemoteError::Network {
                                message: format!(
                                    "failed reading legacy mutation file '{path_clone}': {err}"
                                ),
                            })?;
                        if bytes.len() > MAX_API_BLOB_BYTES {
                            return Err(GitRemoteError::Local(GitError::DisallowedPath {
                                path: path_clone,
                                reason: format!(
                                    "legacy mutation file exceeds {MAX_API_BLOB_BYTES}-byte API limit"
                                ),
                            }));
                        }
                        Ok(Some(bytes))
                    },
                )
                .await
                .map_err(|err| GitRemoteError::Network {
                    message: format!("legacy mutation read task failed: {err}"),
                })?;

                disk_res.map(|opt_bytes| {
                    let change = match opt_bytes {
                        Some(bytes) => ApiFileChange::Upsert { bytes },
                        None => ApiFileChange::Delete,
                    };
                    ApiFileMutation {
                        path: normalized_path.clone(),
                        change,
                    }
                })
            }
        };

        match row_outcome {
            Ok(mutation) => {
                mutations.push(mutation);
                kept_rows.extend(path_rows.into_iter().cloned());
            }
            Err(err @ GitRemoteError::Local(GitError::DisallowedPath { .. })) => {
                poison_rows.extend(path_rows.into_iter().cloned());
                if first_poison_error.is_none() {
                    first_poison_error = Some(err);
                }
            }
            Err(transient_err) => return Err(transient_err),
        }
    }

    Ok(BuiltApiMutations {
        mutations,
        kept_rows,
        poison_rows,
        first_poison_error,
    })
}

async fn persist_pending_mutations(
    paths: &[String],
    collection: &str,
    action: &str,
    slug: &str,
    author: &GitAuthor,
    actor_type: &str,
) -> laravel::Result<usize> {
    let items: Vec<String> = paths
        .iter()
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
        .collect();
    if items.is_empty() {
        return Ok(0);
    }
    // Truncate tokens safely well below Postgres `VARCHAR(255)` limits (e.g. long media paths).
    let collection_owned = clean_token(collection);
    let action_owned = clean_token(action);
    let slug_owned = clean_token(slug);
    let author_name = author.name.clone();
    let author_email = author.email.clone();
    let actor_type_owned = clean_token(actor_type);

    // Wrap non-unique SQL inserts in `db::transaction(...)` per `laravel-rust v0.5+` retry rules.
    db::transaction(async move |_tx| {
        let mut count = 0usize;
        for path in items {
            create!(GitPendingMutation {
                batch_id: None,
                path: path,
                collection: collection_owned.clone(),
                action: action_owned.clone(),
                slug: slug_owned.clone(),
                author_name: author_name.clone(),
                author_email: author_email.clone(),
                actor_type: actor_type_owned.clone(),
                operation: None,
                content_base64: None,
                content_storage_key: None,
                content_sha256: None,
            })
            .await?;
            count += 1;
        }
        Ok::<usize, laravel::Error>(count)
    })
    .await
}

/// Atomically reclaims any stale batch from a crashed worker and claims all unclaimed mutations
/// under `batch_id` inside a single SQL transaction, excluding quarantined `conflict:*` rows
/// **directly in SQL** so `>= 500` quarantined rows can never starve normal pending edits.
async fn claim_pending_mutations(batch_id: &str) -> laravel::Result<Vec<GitPendingMutation>> {
    let batch_id_owned = batch_id.to_owned();
    db::transaction(async move |_tx| {
        #[derive(FromRow)]
        struct IdRow {
            id: i64,
        }
        // Filter `conflict:%` directly in SQL BEFORE `LIMIT 500` so quarantined rows never
        // occupy the 500-row claim window and wedge normal syncs.
        let ids: Vec<i64> = db::query!(
            "SELECT id FROM git_pending_mutations \
             WHERE batch_id IS NULL OR batch_id NOT LIKE 'conflict:%' \
             ORDER BY id ASC LIMIT 500"
        )
        .select_as::<IdRow>()
        .await?
        .into_iter()
        .map(|r| r.id)
        .collect();

        if ids.is_empty() {
            return Ok::<Vec<GitPendingMutation>, laravel::Error>(Vec::new());
        }

        let mut rows = GitPendingMutation::query()
            .filter(GitPendingMutation::id.is_in(ids))
            .order_by(GitPendingMutation::id.asc())
            .get()
            .await?;

        for row in &mut rows {
            update!(row {
                batch_id: Some(batch_id_owned.clone()),
            })
            .await?;
        }
        Ok(rows)
    })
    .await
}

/// Claims ONLY quarantined `conflict:*` rows for explicit conflict-PR recovery
/// (`push_conflict_branch_and_open_pr`), tagging claimed rows with
/// `conflict:claiming:<orig_run_id>:<claim_nonce>` so `batch_id LIKE 'conflict:%'` remains
/// invariant across crashes and in-flight requests (normal `claim_pending_mutations` can NEVER
/// reclaim them onto the base branch).
///
/// Returns `(claimed_rows, Some(claim_batch_id), Some(original_conflict_tag))` when rows were
/// claimed, or `(Vec::new(), None, None)` when no quarantined rows exist.
async fn claim_quarantined_conflict_mutations(
    claim_nonce: &str,
) -> laravel::Result<(Vec<GitPendingMutation>, Option<String>, Option<String>)> {
    let nonce_owned = claim_nonce.to_owned();
    db::transaction(async move |_tx| {
        #[derive(FromRow)]
        struct IdRow {
            id: i64,
        }
        let ids: Vec<i64> = db::query!(
            "SELECT id FROM git_pending_mutations \
             WHERE batch_id LIKE 'conflict:%' \
             ORDER BY id ASC LIMIT 500"
        )
        .select_as::<IdRow>()
        .await?
        .into_iter()
        .map(|r| r.id)
        .collect();

        if ids.is_empty() {
            return Ok::<
                (Vec<GitPendingMutation>, Option<String>, Option<String>),
                laravel::Error,
            >((Vec::new(), None, None));
        }

        let mut rows = GitPendingMutation::query()
            .filter(GitPendingMutation::id.is_in(ids))
            .order_by(GitPendingMutation::id.asc())
            .get()
            .await?;

        let orig_run_id = rows
            .iter()
            .rev()
            .find_map(|r| r.batch_id.as_deref().and_then(extract_conflict_run_id))
            .unwrap_or("quarantined")
            .to_owned();
        let original_tag = format!("{CONFLICT_BATCH_PREFIX}{orig_run_id}");
        let claim_batch_id = format!("{CONFLICT_CLAIMING_PREFIX}{orig_run_id}:{nonce_owned}");

        for row in &mut rows {
            update!(row {
                batch_id: Some(claim_batch_id.clone()),
            })
            .await?;
        }
        Ok((rows, Some(claim_batch_id), Some(original_tag)))
    })
    .await
}

async fn restore_conflict_batch_tag(batch_id: &str, conflict_tag: &str) -> laravel::Result<()> {
    let batch_id_owned = batch_id.to_owned();
    let tag_owned = conflict_tag.to_owned();
    db::transaction(async move |_tx| {
        db::query!(
            "UPDATE git_pending_mutations SET batch_id = {tag_owned} WHERE batch_id = {batch_id_owned}"
        )
        .update()
        .await?;
        Ok::<(), laravel::Error>(())
    })
    .await
}

async fn quarantine_claimed_mutations(
    batch_id: &str,
    run_id: &str,
    paths: &[String],
) -> laravel::Result<()> {
    let conflict_tag = format!("{CONFLICT_BATCH_PREFIX}{run_id}");
    let batch_id_owned = batch_id.to_owned();
    let mut sorted_paths: Vec<String> = paths.to_vec();
    sorted_paths.sort();
    sorted_paths.dedup();
    db::transaction(async move |tx| {
        if tx.driver() == laravel::db::Driver::Postgres {
            for lock_path in &sorted_paths {
                let lock_key = format!("stoke:git:snap:{lock_path}");
                db::query!(
                    tx,
                    "SELECT pg_advisory_xact_lock(hashtextextended({lock_key}, 0))"
                )
                .statement()
                .await?;
            }
        }
        let tag_ref = conflict_tag.as_str();
        db::query!(
            tx,
            "UPDATE git_pending_mutations SET batch_id = {tag_ref} WHERE batch_id = {batch_id_owned}"
        )
        .update()
        .await?;
        for path in &sorted_paths {
            let path_ref = path.as_str();
            db::query!(
                tx,
                "UPDATE git_pending_mutations SET batch_id = {tag_ref} WHERE batch_id IS NULL AND path = {path_ref}"
            )
            .update()
            .await?;
        }
        Ok::<(), laravel::Error>(())
    })
    .await
}

async fn delete_claimed_mutations(batch_id: &str) -> laravel::Result<u64> {
    let batch_id_owned = batch_id.to_owned();
    db::transaction(async move |_tx| {
        GitPendingMutation::query()
            .filter(GitPendingMutation::batch_id.eq(batch_id_owned))
            .delete()
            .await
    })
    .await
}

async fn delete_mutation_ids(ids: &[i64]) -> laravel::Result<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let ids_owned = ids.to_vec();
    db::transaction(async move |_tx| {
        GitPendingMutation::query()
            .filter(GitPendingMutation::id.is_in(ids_owned))
            .delete()
            .await
    })
    .await
}

async fn delete_unstarted_queued_run(run_id: &str) -> laravel::Result<u64> {
    let run_id_owned = run_id.to_owned();
    db::transaction(async move |_tx| {
        GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(run_id_owned))
            .filter(GitSyncRun::status.eq("queued"))
            .filter(GitSyncRun::job_id.is_null())
            .delete()
            .await
    })
    .await
}

async fn attach_job_id_and_check_still_queued(run_id: &str, job_id: &str) -> laravel::Result<bool> {
    let run_id_tx = run_id.to_owned();
    let job_id_tx = job_id.to_owned();
    db::transaction(async move |_tx| {
        let Some(mut existing) = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id_tx))
            .lock_for_update()
            .first()
            .await?
        else {
            return Ok::<bool, laravel::Error>(false);
        };
        let still_queued = existing.status == "queued";
        if existing.job_id.is_none() {
            update!(existing {
                job_id: Some(job_id_tx),
            })
            .await?;
        }
        Ok(still_queued)
    })
    .await
}

async fn release_claimed_mutations(batch_id: &str) -> laravel::Result<()> {
    let batch_id_owned = batch_id.to_owned();
    db::transaction(async move |_tx| {
        db::query!(
            "UPDATE git_pending_mutations SET batch_id = NULL WHERE batch_id = {batch_id_owned}"
        )
        .update()
        .await?;
        Ok::<(), laravel::Error>(())
    })
    .await
}

async fn has_unclaimed_pending_mutations() -> laravel::Result<bool> {
    let count = GitPendingMutation::query()
        .filter(GitPendingMutation::batch_id.is_null())
        .count()
        .await?;
    Ok(count > 0)
}

async fn dispatch_auto_sync_job(
    run_id: String,
    mode: GitSyncMode,
    delay_secs: u64,
    remote: String,
    branch: String,
    target_branch: Option<String>,
) -> laravel::Result<GitSyncDispatchResult> {
    // Pre-insert the `queued` row BEFORE dispatching the job so an immediate worker (e.g. when
    // `delay_secs == 0`) never races `create_sync_run_row` on `run_id UNIQUE` or broadcasts out of order.
    create_sync_run_row(
        &run_id,
        None,
        GitSyncTrigger::AutoDebounced,
        mode,
        "queued",
        &remote,
        &branch,
        target_branch.as_deref(),
        None,
    )
    .await?;

    let job = GitSyncJob {
        run_id: run_id.clone(),
        trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
        mode: mode.as_str().to_owned(),
        triggered_by_user_id: None,
    };

    let delay_i64 = i64::try_from(delay_secs).unwrap_or(60);
    let dispatched: Option<JobId> = match if delay_i64 > 0 {
        job.dispatch().delay(delay_i64.seconds()).await
    } else {
        job.dispatch().await
    } {
        Ok(dispatched) => dispatched,
        Err(err) => {
            let _ = delete_unstarted_queued_run(&run_id).await;
            return Err(err);
        }
    };

    let Some(job_id) = dispatched else {
        let _ = delete_unstarted_queued_run(&run_id).await;
        return Ok(GitSyncDispatchResult {
            run_id,
            job_id: None,
            status: "queued".to_owned(),
            mode: mode.as_str().to_owned(),
            trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
            queued: true,
            absorbed_by_unique_lock: true,
        });
    };

    let job_id_str = job_id.to_string();
    let still_queued = attach_job_id_and_check_still_queued(&run_id, &job_id_str)
        .await
        .unwrap_or(true);
    if still_queued {
        broadcast_git_sync_updated(
            &run_id,
            "queued",
            mode.as_str(),
            GitSyncTrigger::AutoDebounced.as_str(),
            &branch,
            0,
            None,
        )
        .await;
    }

    Ok(GitSyncDispatchResult {
        run_id,
        job_id: Some(job_id_str),
        status: "queued".to_owned(),
        mode: mode.as_str().to_owned(),
        trigger: GitSyncTrigger::AutoDebounced.as_str().to_owned(),
        queued: true,
        absorbed_by_unique_lock: false,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn create_sync_run_row(
    run_id: &str,
    job_id: Option<&str>,
    trigger: GitSyncTrigger,
    mode: GitSyncMode,
    status: &str,
    remote: &str,
    branch: &str,
    target_branch: Option<&str>,
    triggered_by_user_id: Option<i64>,
) -> laravel::Result<()> {
    let run_id_tx = run_id.to_owned();
    let job_id_tx = job_id.map(str::to_owned);
    let trigger_tx = trigger.as_str().to_owned();
    let mode_tx = mode.as_str().to_owned();
    let status_tx = status.to_owned();
    let remote_tx = remote.to_owned();
    let branch_tx = branch.to_owned();
    let target_branch_tx = target_branch.map(str::to_owned);
    let now = laravel::now().timestamp();

    db::transaction(async move |_tx| {
        if GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id_tx))
            .first()
            .await?
            .is_some()
        {
            return Ok::<(), laravel::Error>(());
        }
        create!(GitSyncRun {
            run_id: run_id_tx,
            job_id: job_id_tx,
            trigger: trigger_tx,
            mode: mode_tx,
            status: status_tx,
            remote: remote_tx,
            branch: branch_tx,
            target_branch: target_branch_tx,
            commit_hash: None,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: None,
            triggered_by_user_id: triggered_by_user_id,
            attempts: 0,
            duration_ms: None,
            error_code: None,
            error_message: None,
            dispatched_at: now,
            completed_at: None,
        })
        .await?;
        Ok(())
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn mark_sync_run_running(
    run_id: &str,
    trigger: GitSyncTrigger,
    mode: GitSyncMode,
    remote: &str,
    branch: &str,
    target_branch: Option<&str>,
    triggered_by_user_id: Option<i64>,
    attempt_number: u32,
) -> laravel::Result<()> {
    let run_id_tx = run_id.to_owned();
    let trigger_tx = trigger.as_str().to_owned();
    let mode_tx = mode.as_str().to_owned();
    let remote_tx = remote.to_owned();
    let branch_tx = branch.to_owned();
    let target_branch_tx = target_branch.map(str::to_owned);
    let attempts_i32 = i32::try_from(attempt_number).unwrap_or(i32::MAX);
    let now = laravel::now().timestamp();

    db::transaction(async move |_tx| {
        if let Some(mut existing) = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id_tx))
            .lock_for_update()
            .first()
            .await?
        {
            update!(existing {
                status: "running".to_owned(),
                attempts: attempts_i32,
            })
            .await?;
            return Ok::<(), laravel::Error>(());
        }

        create!(GitSyncRun {
            run_id: run_id_tx,
            job_id: None,
            trigger: trigger_tx,
            mode: mode_tx,
            status: "running".to_owned(),
            remote: remote_tx,
            branch: branch_tx,
            target_branch: target_branch_tx,
            commit_hash: None,
            commits_pushed: 0,
            pr_url: None,
            pr_number: None,
            conflicted_files: None,
            triggered_by_user_id: triggered_by_user_id,
            attempts: attempts_i32,
            duration_ms: None,
            error_code: None,
            error_message: None,
            dispatched_at: now,
            completed_at: None,
        })
        .await?;
        Ok(())
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn finish_sync_run_success(
    run_id: &str,
    status: &str,
    branch: &str,
    target_branch: Option<&str>,
    commit_hash: Option<&str>,
    commits_pushed: i32,
    pr_url: Option<&str>,
    pr_number: Option<i64>,
    conflicted_files: &[String],
    attempt_number: u32,
    duration_ms: i64,
) -> laravel::Result<()> {
    let run_id_tx = run_id.to_owned();
    let status_tx = status.to_owned();
    let branch_tx = branch.to_owned();
    let target_branch_tx = target_branch.map(str::to_owned);
    let commit_hash_tx = commit_hash.map(str::to_owned);
    let pr_url_tx = pr_url.map(str::to_owned);
    let conflicted_json = (!conflicted_files.is_empty())
        .then(|| serde_json::to_string(conflicted_files).ok())
        .flatten();
    let attempts_i32 = i32::try_from(attempt_number).unwrap_or(i32::MAX);
    let now: Timestamp = laravel::now().timestamp();

    db::transaction(async move |_tx| {
        if let Some(mut existing) = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id_tx))
            .lock_for_update()
            .first()
            .await?
        {
            update!(existing {
                status: status_tx,
                branch: branch_tx,
                target_branch: target_branch_tx,
                commit_hash: commit_hash_tx,
                commits_pushed: commits_pushed,
                pr_url: pr_url_tx,
                pr_number: pr_number,
                conflicted_files: conflicted_json,
                attempts: attempts_i32,
                duration_ms: Some(duration_ms),
                error_code: None,
                error_message: None,
                completed_at: Some(now),
            })
            .await?;
        }
        Ok::<(), laravel::Error>(())
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn update_sync_run_error(
    run_id: &str,
    status: &str,
    error_code: &str,
    error_message: &str,
    conflicted_files: &[String],
    attempt_number: u32,
    duration_ms: i64,
    is_terminal: bool,
) -> laravel::Result<()> {
    let run_id_tx = run_id.to_owned();
    let status_tx = status.to_owned();
    let error_code_tx = error_code.to_owned();
    let error_msg_tx = error_message.to_owned();
    let conflicted_json = (!conflicted_files.is_empty())
        .then(|| serde_json::to_string(conflicted_files).ok())
        .flatten();
    let attempts_i32 = i32::try_from(attempt_number).unwrap_or(i32::MAX);
    let completed_at = is_terminal.then(|| laravel::now().timestamp());

    db::transaction(async move |_tx| {
        if let Some(mut existing) = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id_tx))
            .lock_for_update()
            .first()
            .await?
        {
            update!(existing {
                status: status_tx,
                error_code: Some(error_code_tx),
                error_message: Some(error_msg_tx),
                conflicted_files: conflicted_json,
                attempts: attempts_i32,
                duration_ms: Some(duration_ms),
                completed_at: completed_at,
            })
            .await?;
        }
        Ok::<(), laravel::Error>(())
    })
    .await
}

async fn finalize_unsettled_failed_run(
    run_id: &str,
    error_message: &str,
    attempts: u32,
    duration_ms: i64,
) -> laravel::Result<()> {
    let run_id_tx = run_id.to_owned();
    let error_msg_tx = error_message.to_owned();
    let attempts_i32 = i32::try_from(attempts).unwrap_or(i32::MAX);
    let now = laravel::now().timestamp();

    let updated_row = db::transaction(async move |_tx| {
        if let Some(mut existing) = GitSyncRun::query()
            .filter(GitSyncRun::run_id.eq(&run_id_tx))
            .lock_for_update()
            .first()
            .await?
            && matches!(existing.status.as_str(), "queued" | "running")
        {
            let mode = existing.mode.clone();
            let trigger = existing.trigger.clone();
            let branch = existing.branch.clone();
            update!(existing {
                status: "failed".to_owned(),
                attempts: attempts_i32,
                duration_ms: Some(duration_ms),
                error_code: Some("job_failed".to_owned()),
                error_message: Some(error_msg_tx),
                completed_at: Some(now),
            })
            .await?;
            return Ok::<Option<(String, String, String)>, laravel::Error>(Some((
                mode, trigger, branch,
            )));
        }
        Ok(None)
    })
    .await?;

    if let Some((mode, trigger, branch)) = updated_row {
        broadcast_git_sync_updated(run_id, "failed", &mode, &trigger, &branch, 0, None).await;
    }
    Ok(())
}

async fn broadcast_git_sync_updated(
    run_id: &str,
    status: &str,
    mode: &str,
    trigger: &str,
    branch: &str,
    commits_pushed: i32,
    pr_url: Option<String>,
) {
    let event = GitSyncUpdated {
        run_id: run_id.to_owned(),
        status: status.to_owned(),
        mode: mode.to_owned(),
        trigger: trigger.to_owned(),
        branch: branch.to_owned(),
        commits_pushed,
        pr_url,
        updated_at: Utc::now().to_rfc3339(),
    };
    if let Err(err) = event::dispatch(event).await {
        tracing::debug!(
            target: "stoke::git",
            run_id = %run_id,
            error = %err,
            "failed to broadcast GitSyncUpdated"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_mutation(
        path: &str,
        collection: &str,
        action: &str,
        slug: &str,
        author_name: &str,
        author_email: &str,
    ) -> PendingMutationItem {
        PendingMutationItem {
            path: path.to_owned(),
            collection: collection.to_owned(),
            action: action.to_owned(),
            slug: slug.to_owned(),
            author_name: author_name.to_owned(),
            author_email: author_email.to_owned(),
        }
    }

    #[test]
    fn batch_commit_plan_builds_single_and_multi_author_co_authored_by_trailers() {
        let mut cfg = GitConfig::default();

        // 1. Single mutation uses `commit_template` with zero Co-authored-by trailers.
        let single = vec![fake_mutation(
            "content/collections/articles/hello.md",
            "articles",
            "update",
            "hello",
            "Elena Vance",
            "elena@fieldnotes.dev",
        )];
        let plan = build_batch_commit_plan(&cfg, &single).unwrap();
        assert_eq!(plan.paths, vec!["content/collections/articles/hello.md"]);
        assert_eq!(plan.message, "content(articles): update hello");
        assert_eq!(plan.author.name, "Elena Vance");
        assert_eq!(plan.author.email, "elena@fieldnotes.dev");

        // 2. Multi-author burst uses `batch_commit_template`, latest editor as primary author,
        //    and deduplicated `Co-authored-by:` trailers for other contributors.
        let burst = vec![
            fake_mutation(
                "content/collections/articles/a.md",
                "articles",
                "create",
                "a",
                "Stoke MCP Agent",
                "mcp@stoke.local",
            ),
            fake_mutation(
                "content/collections/articles/b.md",
                "articles",
                "update",
                "b",
                "Elena Vance",
                "elena@fieldnotes.dev",
            ),
            fake_mutation(
                "content/collections/articles/a.md",
                "articles",
                "update",
                "a",
                "Theo Brennan",
                "theo@fieldnotes.dev",
            ),
        ];
        cfg.commit_ci_skip = true;
        let burst_plan = build_batch_commit_plan(&cfg, &burst).unwrap();
        assert_eq!(
            burst_plan.paths,
            vec![
                "content/collections/articles/a.md",
                "content/collections/articles/b.md",
            ]
        );
        assert_eq!(burst_plan.author.name, "Theo Brennan");
        assert_eq!(burst_plan.author.email, "theo@fieldnotes.dev");
        assert!(
            burst_plan
                .message
                .starts_with("content: update 2 files (articles/a, articles/b) [skip ci]\n\n"),
            "unexpected message: {}",
            burst_plan.message
        );
        assert!(
            burst_plan
                .message
                .contains("Co-authored-by: Elena Vance <elena@fieldnotes.dev>")
        );
        assert!(
            burst_plan
                .message
                .contains("Co-authored-by: Stoke MCP Agent <mcp@stoke.local>")
        );
        assert!(!burst_plan.message.contains("Co-authored-by: Theo Brennan"));

        // 3. Large multi-author burst caps commit message strictly under 4,096 bytes.
        let huge_burst: Vec<PendingMutationItem> = (0..120)
            .map(|i| {
                fake_mutation(
                    &format!("content/collections/articles/post-{i}.md"),
                    "articles",
                    "update",
                    &format!("post-{i}"),
                    &format!("Contributor Number {i:03} With Long Editorial Name"),
                    &format!("contributor-{i:03}@editorial-publications.example.com"),
                )
            })
            .collect();
        let capped_plan = build_batch_commit_plan(&cfg, &huge_burst).unwrap();
        assert!(
            capped_plan.message.len() <= MAX_BATCH_COMMIT_MESSAGE_BYTES,
            "commit message exceeded cap: {} bytes",
            capped_plan.message.len()
        );
        assert!(
            capped_plan.message.contains("more contributor(s)"),
            "expected overflow summary line in: {}",
            capped_plan.message
        );
    }
}
