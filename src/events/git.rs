//! Real-time Git sync/push broadcast event for the Control Panel Git screen (`T9.3`).

use laravel::event::Event;

/// Broadcast immediately over private Reverb channel `cp.git` whenever a Git sync, push,
/// Pull Request, or conflict state changes so `/cp/git` `.live()` props update in real time.
///
/// Intentionally carries only non-secret operational metadata (zero tokens, zero raw stderr,
/// zero file diffs).
#[derive(Debug, Clone, Event)]
#[event(broadcast(private = "cp.git", name = "git.sync.updated", immediately))]
pub struct GitSyncUpdated {
    /// Unique ULID of the `git_sync_runs` record.
    #[event(rename = "runId")]
    pub run_id: String,
    /// Lifecycle status (`queued`, `running`, `committed`, `pushed`, `up_to_date`, `pr_opened`, `conflict`, `failed`).
    pub status: String,
    /// Sync mode (`commit_only`, `push_only`, `commit_and_push`, `pull_request`).
    pub mode: String,
    /// Trigger origin (`manual`, `auto_debounced`, `cli`, `scheduled`).
    pub trigger: String,
    /// Target/pushed Git branch name.
    pub branch: String,
    /// Number of commits pushed in this run (`0` when commit-only or up-to-date).
    #[event(rename = "commitsPushed")]
    pub commits_pushed: i32,
    /// Pull Request URL if a PR was opened or updated.
    #[event(rename = "prUrl")]
    pub pr_url: Option<String>,
    /// RFC 3339 UTC timestamp of the update.
    #[event(rename = "updatedAt")]
    pub updated_at: String,
}
