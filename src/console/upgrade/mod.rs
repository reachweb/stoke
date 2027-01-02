//! `stoke upgrade` console command — upgrades the `stoke` binary from GitHub Releases
//! (verifying `SHA256SUMS.txt` and pre-swap `--version` smoke check) and upgrades a Stoke site
//! workspace in place (Git dirty check, pre-migration SQLite `VACUUM INTO` backup, operational DB
//! migrations, embedded Agent Skills sync, editable scaffold drift inspection or `--sync-scaffold`,
//! compatibility/override advisories, FTS5/semantic search reindex, and `stoke validate`).

pub mod backup;
pub mod binary;
pub mod checks;
pub mod migrations;

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::time::Instant;

use laravel::console::{Console, clap};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use stoke_core::config::StokeConfig;
use stoke_core::fs::SafePath;
use stoke_core::lockfile::{
    AddonCompatibilityIssue, LOCKFILE_FILENAME, LockfileVersionComparison, StokeLockfile,
};
use stoke_core::scaffold::ScaffoldReport;
use stoke_core::scaffold::skills::sync_skills;
use stoke_core::scaffold::upgrade::{EditableScaffoldReport, inspect_or_sync_editable_scaffold};
use stoke_git::{GitService, WorkingTreeStatus};

use crate::console::reindex::{
    SemanticReindexSummary, rebuild_semantic_embeddings, sync_operational_content_fts,
};
use crate::console::upgrade::backup::BackupReport;
use crate::console::upgrade::binary::{
    BinaryUpgradeOptions, BinaryUpgradeReport, BinaryUpgradeStatus, binary_report_from_reexec_env,
    check_or_update_binary, reexec_site_upgrade,
};
use crate::console::upgrade::checks::{
    AdvisorySeverity, UpgradeAdvisory, run_compatibility_checks, run_lockfile_compatibility_checks,
};
use crate::console::upgrade::migrations::{
    MigrationsReport, MigrationsStatus, run_database_upgrade,
};
use crate::console::validate::{ValidateCommandReport, run_workspace_validation};
use crate::console::workspace_db::parse_dotenv_file;
use crate::console::{load_cli_workspace_state_async, normalized_lock_id};

mod generated {
    include!(concat!(env!("OUT_DIR"), "/upgrade_metadata.rs"));
}

/// Compile-time target triple used to select prebuilt GitHub Release tarballs.
pub const BUILD_TARGET: &str = generated::BUILD_TARGET;

/// Deterministically sorted list of SQL migrations embedded in this Stoke binary.
pub const EMBEDDED_MIGRATIONS: &[&str] = generated::EMBEDDED_MIGRATIONS;

/// Status of the search reindex phase inside [`UpgradeReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchUpgradeStatus {
    /// Search index rebuilt (and operational `content_fts` synced when present).
    Rebuilt,
    /// Dry-run mode: search index would be rebuilt during a real upgrade.
    WouldRebuild,
    /// Skipped via `--skip-reindex` or because no operational `content_fts` table exists.
    Skipped,
}

/// Summary of the search reindex phase inside [`UpgradeReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchUpgradeReport {
    /// Outcome status.
    pub status: SearchUpgradeStatus,
    /// Number of entries indexed into FTS5.
    pub indexed_entries: usize,
    /// Number of taxonomy terms present in the loaded content graph.
    pub indexed_terms: usize,
    /// `true` when the workspace's SQL `content_fts` table was synced atomically.
    pub sql_fts_synced: bool,
    /// Optional semantic vector embedding summary (when `--semantic` is passed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic: Option<SemanticReindexSummary>,
    /// Optional explanatory note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Summary of the Agent Skills sync phase inside [`UpgradeReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillsUpgradeReport {
    /// Newly created Stoke skill files.
    pub created: Vec<String>,
    /// Outdated Stoke skill files updated (or needing update in `--dry-run`).
    pub updated: Vec<String>,
    /// Stoke skill files already matching this binary byte-for-byte.
    pub unchanged: Vec<String>,
}

impl SkillsUpgradeReport {
    fn from_scaffold_report(report: ScaffoldReport) -> Self {
        Self {
            created: report.created,
            updated: report.overwritten,
            unchanged: report.unchanged,
        }
    }

    /// Returns `true` when any Stoke-managed skill file was created or updated (or needs update).
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.created.is_empty() || !self.updated.is_empty()
    }
}

/// Status of the `stoke.lock` synchronization phase inside [`UpgradeReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockfileUpgradeStatus {
    /// `stoke.lock` already existed and matched the running Stoke version (zero bytes written).
    UpToDate,
    /// `stoke.lock` was created for a workspace that did not have one yet.
    Created,
    /// `stoke.lock` `stoke.version` was updated to the running Stoke version (preserving addons).
    Updated,
    /// Dry-run / `--check`: `stoke.lock` does not exist and would be created.
    WouldCreate,
    /// Dry-run / `--check`: `stoke.lock` pins an older Stoke version and would be updated.
    WouldUpdate,
}

/// Summary of the `stoke.lock` synchronization phase inside [`UpgradeReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockfileUpgradeReport {
    /// Outcome status.
    pub status: LockfileUpgradeStatus,
    /// Lockfile format version (currently `1`).
    pub lockfile_version: u32,
    /// Previously locked Stoke version in `stoke.lock` (`None` when newly created).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_version: Option<String>,
    /// Target Stoke version recorded in `stoke.lock`.
    pub target_version: String,
    /// Number of locked addons preserved in `stoke.lock`.
    pub addon_count: usize,
    /// Enabled locked addons whose `stoke` requirement is incompatible with `target_version`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incompatible_addons: Vec<AddonCompatibilityIssue>,
}

/// Complete structured report emitted by `stoke upgrade --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeReport {
    /// `true` when the upgrade (or dry-run / `--check`) succeeded cleanly.
    pub ok: bool,
    /// Running Stoke binary version at the end of execution.
    pub stoke_version: String,
    /// Whether this run was read-only (`--dry-run` or `--check`).
    pub dry_run: bool,
    /// Whether `--check` (CI drift check) mode was active.
    pub check: bool,
    /// `true` when updates (binary, migrations, skills, lockfile, or requested scaffold sync) are pending.
    pub updates_available: bool,
    /// Optional top-level error message when the command aborted early.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Binary self-update summary.
    pub binary: BinaryUpgradeReport,
    /// Target workspace directory path (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_path: Option<String>,
    /// Git working-tree cleanliness snapshot (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<WorkingTreeStatus>,
    /// Pre-migration SQLite backup summary (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<BackupReport>,
    /// Operational database migrations summary (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrations: Option<MigrationsReport>,
    /// Embedded Agent Skills sync summary (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillsUpgradeReport>,
    /// Workspace `stoke.lock` synchronization summary (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile: Option<LockfileUpgradeReport>,
    /// Editable starter scaffold drift / sync summary (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scaffold: Option<EditableScaffoldReport>,
    /// Read-only compatibility, CP override, and `.env` advisories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisories: Vec<UpgradeAdvisory>,
    /// Search index rebuild summary (omitted when `--binary-only`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search: Option<SearchUpgradeReport>,
    /// Final `stoke validate` report (omitted when `--binary-only` or `--skip-validate`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation: Option<ValidateCommandReport>,
    /// Total wall-clock duration in milliseconds.
    pub duration_ms: u64,
}

/// CLI command upgrading the Stoke binary and/or site workspace to the latest version.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "upgrade",
    alias = "stoke:upgrade",
    about = "Upgrade the Stoke binary and site workspace (migrations, Agent Skills, search index, and validation)"
)]
pub struct UpgradeCommand {
    /// Skip checking or updating the `stoke` binary from GitHub Releases; upgrade only the site workspace.
    #[arg(long)]
    pub site_only: bool,

    /// Only check and update the `stoke` binary from GitHub Releases; skip site workspace steps.
    #[arg(long, conflicts_with = "site_only")]
    pub binary_only: bool,

    /// Target a specific Stoke release version/tag for the binary upgrade (e.g. `0.3.0` or `v0.3.0`).
    #[arg(long)]
    pub version: Option<String>,

    /// Allow upgrading the binary to prerelease GitHub Releases (e.g. `-rc.1`).
    #[arg(long)]
    pub prerelease: bool,

    /// Preview available binary updates, pending migrations, outdated skills, scaffold drift, and checks without making changes.
    #[arg(long)]
    pub dry_run: bool,

    /// Check whether upgrades are needed without modifying disk (implies `--dry-run`; exits 1 if updates or validation errors exist).
    #[arg(long)]
    pub check: bool,

    /// Refresh drifted or missing editable starter files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, `herd.yml`, `.env.example`). Never touches `.env`, `config/stoke.yaml`, content, schemas, or templates.
    #[arg(long)]
    pub sync_scaffold: bool,

    /// Skip creating a timestamped SQLite backup in `storage/backups/` before applying migrations.
    #[arg(long)]
    pub no_backup: bool,

    /// Skip operational database migrations (and pre-migration backup).
    #[arg(long)]
    pub skip_migrations: bool,

    /// Skip rebuilding the full-text search index (`content_fts`).
    #[arg(long)]
    pub skip_reindex: bool,

    /// Also rebuild semantic vector embeddings in `entry_embeddings` during reindexing.
    #[arg(long)]
    pub semantic: bool,

    /// Skip the final `stoke validate` verification pass.
    #[arg(long)]
    pub skip_validate: bool,

    /// Treat validation warnings as errors in the final `stoke validate` pass.
    #[arg(long)]
    pub strict: bool,

    /// Skip in-memory HTML rendering and internal link/image checks in the final `stoke validate` pass.
    #[arg(long)]
    pub skip_links: bool,

    /// Emit machine-readable JSON only to stdout (zero non-JSON bytes on stdout).
    #[arg(long)]
    pub json: bool,

    /// Optional workspace root override (defaults to the current working directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,
}

impl UpgradeCommand {
    /// Serializes site-phase CLI flags to forward when re-execing into a newly downloaded binary.
    fn forwarded_site_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        if self.dry_run {
            args.push("--dry-run".to_owned());
        }
        if self.check {
            args.push("--check".to_owned());
        }
        if self.sync_scaffold {
            args.push("--sync-scaffold".to_owned());
        }
        if self.no_backup {
            args.push("--no-backup".to_owned());
        }
        if self.skip_migrations {
            args.push("--skip-migrations".to_owned());
        }
        if self.skip_reindex {
            args.push("--skip-reindex".to_owned());
        }
        if self.semantic {
            args.push("--semantic".to_owned());
        }
        if self.skip_validate {
            args.push("--skip-validate".to_owned());
        }
        if self.strict {
            args.push("--strict".to_owned());
        }
        if self.skip_links {
            args.push("--skip-links".to_owned());
        }
        if self.json {
            args.push("--json".to_owned());
        }
        if let Some(ref path) = self.path {
            args.push("--path".to_owned());
            args.push(path.to_string_lossy().into_owned());
        }
        args
    }
}

#[laravel::console::command]
impl UpgradeCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let started = Instant::now();
        let dry_run = self.dry_run || self.check;

        // Fail fast before hitting GitHub Releases if we are upgrading a site workspace and the
        // target directory does not look like a Stoke CMS workspace.
        let target_root = if self.binary_only {
            None
        } else {
            let root = match self.path.clone() {
                Some(dir) => dir,
                None => match std::env::current_dir() {
                    Ok(dir) => dir,
                    Err(err) => {
                        return emit_error_report(
                            console,
                            &self,
                            started,
                            None,
                            &format!("failed to determine current working directory: {err}"),
                        );
                    }
                },
            };
            if let Err(err) = verify_stoke_workspace_dir(&root) {
                return emit_error_report(console, &self, started, None, &err);
            }
            Some(root)
        };

        // Phase 1: Binary self-update (unless `--site-only` or already re-execed from old binary).
        let binary_report = if let Some(carried) = binary_report_from_reexec_env() {
            carried
        } else if self.site_only {
            BinaryUpgradeReport {
                status: BinaryUpgradeStatus::Skipped,
                current_version: env!("CARGO_PKG_VERSION").to_owned(),
                target_version: None,
                release_tag: None,
                release_url: None,
                target: BUILD_TARGET.to_owned(),
                asset_name: None,
                sha256: None,
                executable_path: std::env::current_exe()
                    .ok()
                    .map(|p| p.display().to_string()),
                reexeced: false,
                note: Some("Skipped because --site-only was passed.".to_owned()),
            }
        } else {
            let opts = match BinaryUpgradeOptions::from_runtime(
                self.version.clone(),
                self.prerelease,
                dry_run,
                self.binary_only,
            ) {
                Ok(o) => o,
                Err(err) => {
                    return emit_error_report(console, &self, started, None, &err);
                }
            };

            match check_or_update_binary(&opts).await {
                Ok(outcome) => {
                    if outcome.should_reexec && !self.binary_only {
                        if !self.json {
                            console.info(format!(
                                "Upgraded Stoke binary v{} -> v{}; continuing site upgrade with the new binary...",
                                outcome.report.current_version,
                                outcome
                                    .report
                                    .target_version
                                    .as_deref()
                                    .unwrap_or("latest")
                            ));
                        }
                        let exe = outcome
                            .report
                            .executable_path
                            .as_deref()
                            .map(PathBuf::from)
                            .unwrap_or(opts.executable_path);
                        let forwarded = self.forwarded_site_args();
                        return match reexec_site_upgrade(&exe, &forwarded, &outcome.report).await {
                            Ok(code) => Ok(code),
                            Err(err) => emit_error_report(
                                console,
                                &self,
                                started,
                                Some(outcome.report),
                                &err,
                            ),
                        };
                    }
                    outcome.report
                }
                Err(err) => {
                    return emit_error_report(console, &self, started, None, &err);
                }
            }
        };

        // Binary-only mode stops cleanly after binary check/update.
        if self.binary_only {
            let updates_available =
                binary_report.status == BinaryUpgradeStatus::UpdateAvailable;
            let ok = !(self.check && updates_available);
            let report = UpgradeReport {
                ok,
                stoke_version: env!("CARGO_PKG_VERSION").to_owned(),
                dry_run,
                check: self.check,
                updates_available,
                error: None,
                binary: binary_report,
                workspace_path: None,
                git: None,
                backup: None,
                migrations: None,
                skills: None,
                lockfile: None,
                scaffold: None,
                advisories: Vec::new(),
                search: None,
                validation: None,
                duration_ms: elapsed_ms(started),
            };
            return emit_final_report(console, &report, self.json);
        }

        // Phase 2: Site workspace upgrade.
        let target_root = target_root.expect("target_root verified when !binary_only");

        if dry_run {
            return execute_site_upgrade(self, console, started, binary_report, target_root, true)
                .await;
        }

        // Acquire workspace-scoped mutual exclusion ONLY for mutating site upgrades (never held
        // across binary re-exec so the child binary never contends with its parent):
        //
        // 1. Always take an OS advisory file lock on `<target_root>/storage/cache/.stoke-upgrade.lock`
        //    (gitignored in every Stoke workspace) so single-host SQLite, pre-migration DBs, and
        //    external `--path <OTHER_DIR>` runs serialize cleanly across processes with automatic
        //    kernel release on crash/panic.
        // 2. Also take `laravel::cache::lock` so multi-host PostgreSQL/Redis deployments serialize
        //    across containers (tolerating a missing `cache_locks` table on pre-migration Postgres
        //    while the OS file lock is held).
        let as_json = self.json;
        let cmd_for_err = self.clone();
        let binary_for_err = binary_report.clone();

        let _workspace_file_lock = match acquire_workspace_file_lock(&target_root) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                let msg = "The [upgrade] command is already running for this workspace.";
                return if as_json {
                    emit_error_report(console, &cmd_for_err, started, Some(binary_for_err), msg)
                } else {
                    console.error(msg);
                    Ok(1)
                };
            }
            Err(err) => {
                return emit_error_report(console, &cmd_for_err, started, Some(binary_for_err), &err);
            }
        };

        let lock_key = format!("framework/command:upgrade:{}", normalized_lock_id(&target_root));
        let distributed_lock = match laravel::cache::lock(&lock_key, 10.minutes()) {
            Ok(lock) => match lock.acquire().await {
                Ok(true) => Some(lock),
                Ok(false) => {
                    let msg = "The [upgrade] command is already running for this workspace.";
                    return if as_json {
                        emit_error_report(
                            console,
                            &cmd_for_err,
                            started,
                            Some(binary_for_err),
                            msg,
                        )
                    } else {
                        console.error(msg);
                        Ok(1)
                    };
                }
                Err(err) if crate::app::is_missing_operational_table_error(&err) => {
                    tracing::debug!(
                        target: "stoke::upgrade",
                        error = %err,
                        "cache_locks table not yet migrated; proceeding with workspace OS file lock"
                    );
                    None
                }
                Err(err) => {
                    return emit_error_report(
                        console,
                        &cmd_for_err,
                        started,
                        Some(binary_for_err),
                        &format!("failed to acquire upgrade isolation lock: {err}"),
                    );
                }
            },
            Err(err) => {
                return emit_error_report(
                    console,
                    &cmd_for_err,
                    started,
                    Some(binary_for_err),
                    &format!("failed to initialize upgrade isolation lock: {err}"),
                );
            }
        };

        let run_res =
            execute_site_upgrade(self, console, started, binary_report, target_root, false).await;

        if let Some(lock) = distributed_lock {
            let _ = lock.release().await;
        }

        match run_res {
            Ok(code) => Ok(code),
            Err(err) => emit_error_report(
                console,
                &cmd_for_err,
                started,
                Some(binary_for_err),
                &format!("failed while running upgrade: {err}"),
            ),
        }
    }
}

/// Process-lifetime OS advisory file lock guarding a single workspace against concurrent mutating
/// `stoke upgrade` runs (automatically released by the kernel on drop, panic, or crash).
struct WorkspaceUpgradeLock {
    _file: std::fs::File,
}

fn ensure_non_symlink_dir(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "refusing to use unsafe non-directory or symlink at '{}'",
                    path.display()
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(path)
            .map_err(|create_err| {
                format!(
                    "failed to create directory '{}' for upgrade lock: {create_err}",
                    path.display()
                )
            }),
        Err(err) => Err(format!(
            "failed to inspect directory '{}' for upgrade lock: {err}",
            path.display()
        )),
    }
}

fn acquire_workspace_file_lock(target_root: &Path) -> Result<Option<WorkspaceUpgradeLock>, String> {
    let canonical_root = std::fs::canonicalize(target_root).map_err(|err| {
        format!(
            "failed to resolve workspace root '{}' for upgrade lock: {err}",
            target_root.display()
        )
    })?;

    ensure_non_symlink_dir(&canonical_root.join("storage"))?;
    ensure_non_symlink_dir(&canonical_root.join("storage/cache"))?;

    let lock_safe = SafePath::resolve(&canonical_root, "storage/cache/.stoke-upgrade.lock")
        .map_err(|err| format!("unsafe workspace upgrade lock path: {err}"))?;
    let lock_path = lock_safe.as_path();

    if let Ok(meta) = std::fs::symlink_metadata(lock_path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(format!(
            "refusing to open unsafe upgrade lock path '{}'",
            lock_path.display()
        ));
    }

    let mut open_opts = OpenOptions::new();
    open_opts.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        open_opts.mode(0o600);
    }
    let file = open_opts.open(lock_path).map_err(|err| {
        format!(
            "failed to open workspace upgrade lock '{}': {err}",
            lock_path.display()
        )
    })?;

    // Verify the opened handle is a regular file matching the non-symlink path metadata.
    let fd_meta = file
        .metadata()
        .map_err(|err| format!("failed to inspect workspace upgrade lock handle: {err}"))?;
    if !fd_meta.is_file() {
        return Err(format!(
            "refusing to lock non-regular file '{}'",
            lock_path.display()
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let path_meta = std::fs::symlink_metadata(lock_path).map_err(|err| {
            format!(
                "failed to verify workspace upgrade lock '{}': {err}",
                lock_path.display()
            )
        })?;
        if path_meta.file_type().is_symlink() || path_meta.ino() != fd_meta.ino() {
            return Err(format!(
                "refusing to lock replaced or symlinked path '{}'",
                lock_path.display()
            ));
        }
    }

    match file.try_lock() {
        Ok(()) => Ok(Some(WorkspaceUpgradeLock { _file: file })),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => Err(format!(
            "failed to acquire workspace upgrade lock '{}': {err}",
            lock_path.display()
        )),
    }
}

async fn execute_site_upgrade(
    cmd: UpgradeCommand,
    console: &mut Console,
    started: Instant,
    binary_report: BinaryUpgradeReport,
    target_root: PathBuf,
    dry_run: bool,
) -> laravel::Result<u8> {
    let target_version = env!("CARGO_PKG_VERSION");

    // 1. Inspect Git working-tree cleanliness (non-blocking warning).
    let mut git_status = match GitService::new(&target_root).working_tree_status().await {
        Ok(status) => status,
        Err(err) => {
            tracing::warn!(
                target: "stoke::upgrade",
                error = %err,
                "failed to inspect Git working-tree status before upgrade"
            );
            WorkingTreeStatus::default()
        }
    };
    if !dry_run {
        let before = git_status.sample_paths.len();
        git_status
            .sample_paths
            .retain(|p| p != "storage/cache/.stoke-upgrade.lock");
        let removed = before.saturating_sub(git_status.sample_paths.len());
        if removed > 0 {
            git_status.changed_count = git_status.changed_count.saturating_sub(removed);
            git_status.dirty = git_status.changed_count > 0;
        }
    }

    // 2. Load workspace StokeConfig (with target `.env` placeholder expansion).
    let stoke_config = match load_workspace_config(&target_root) {
        Ok(cfg) => cfg,
        Err(err) => {
            return emit_error_report(console, &cmd, started, Some(binary_report), &err);
        }
    };

    // 2b. Preflight `stoke.lock` BEFORE touching DB or files so corrupt lockfiles, unsupported
    // future lockfile versions, or sites pinned to a newer Stoke binary fail fast and closed.
    let existing_lockfile = match StokeLockfile::load_from_workspace(&target_root) {
        Ok(lock) => lock,
        Err(err) => {
            return emit_error_report(
                console,
                &cmd,
                started,
                Some(binary_report),
                &format!("failed to read {LOCKFILE_FILENAME}: {err}"),
            );
        }
    };
    let (effective_lock_target, lock_target_is_planned_binary): (String, bool) = if dry_run
        && binary_report.status == BinaryUpgradeStatus::UpdateAvailable
        && let Some(ref planned_binary) = binary_report.target_version
    {
        (planned_binary.clone(), true)
    } else {
        (target_version.to_owned(), false)
    };
    if let Some(ref lock) = existing_lockfile {
        match lock.compare_stoke_version(&effective_lock_target) {
            Ok(
                LockfileVersionComparison::Matches | LockfileVersionComparison::SiteOlder { .. },
            ) => {}
            Ok(LockfileVersionComparison::SiteNewer { site, binary }) => {
                let target_desc = if lock_target_is_planned_binary {
                    format!("the planned target release v{binary}")
                } else {
                    format!("the installed binary v{binary}")
                };
                let hint = if cmd.site_only {
                    format!(
                        "Run `stoke upgrade` (without `--site-only`) or `stoke upgrade --binary-only --version v{site}` first."
                    )
                } else {
                    format!(
                        "Run `stoke upgrade --binary-only --version v{site}` (or install Stoke v{site}+) first."
                    )
                };
                return emit_error_report(
                    console,
                    &cmd,
                    started,
                    Some(binary_report),
                    &format!(
                        "{LOCKFILE_FILENAME} pins Stoke v{site}, which is newer than {target_desc}. {hint}"
                    ),
                );
            }
            Err(err) => {
                return emit_error_report(
                    console,
                    &cmd,
                    started,
                    Some(binary_report),
                    &format!("failed to compare {LOCKFILE_FILENAME} version: {err}"),
                );
            }
        }
    }

    // 3. Pre-migration SQLite backup + operational DB migrations.
    let db_outcome = match run_database_upgrade(
        &target_root,
        target_version,
        cmd.skip_migrations,
        cmd.no_backup,
        dry_run,
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(err) => {
            return emit_error_report(console, &cmd, started, Some(binary_report), &err);
        }
    };

    // 4. Sync Stoke-managed embedded Agent Skills (always runs; leaves custom skills untouched).
    let skills_raw = match sync_skills(&target_root, true, dry_run) {
        Ok(report) => report,
        Err(err) => {
            return emit_error_report(
                console,
                &cmd,
                started,
                Some(binary_report),
                &format!("failed to sync Agent Skills: {err}"),
            );
        }
    };
    let skills_report = SkillsUpgradeReport::from_scaffold_report(skills_raw);

    // 5. Inspect (and optionally refresh with `--sync-scaffold`) editable companion scaffold files.
    let scaffold_report = match inspect_or_sync_editable_scaffold(
        &target_root,
        &stoke_config,
        cmd.sync_scaffold,
        dry_run,
    ) {
        Ok(report) => report,
        Err(err) => {
            return emit_error_report(
                console,
                &cmd,
                started,
                Some(binary_report),
                &format!("failed to inspect editable scaffold files: {err}"),
            );
        }
    };

    // 6. Read-only compatibility, CP override, `.env`, lockfile, and hygiene checks.
    let mut advisories = run_compatibility_checks(&target_root, &stoke_config, git_status.is_repo);
    advisories.extend(run_lockfile_compatibility_checks(
        existing_lockfile.as_ref(),
        &effective_lock_target,
    ));

    // 7. Rebuild FTS5 (and optional `--semantic`) search index.
    let search_report = match run_search_upgrade(&target_root, &cmd, dry_run, console).await {
        Ok(report) => report,
        Err(err) => {
            return emit_error_report(console, &cmd, started, Some(binary_report), &err);
        }
    };

    // 8. Synchronize `stoke.lock` AFTER migrations, skills, scaffold, and search reindex succeed
    // (creating if missing, or advancing `stoke.version` while preserving `addons`,
    // `stoke.constraint`, and forward-compatible `extra` fields verbatim).
    let lockfile_report = match sync_workspace_lockfile(
        &target_root,
        existing_lockfile.as_ref(),
        &effective_lock_target,
        dry_run,
    ) {
        Ok(report) => report,
        Err(err) => {
            return emit_error_report(
                console,
                &cmd,
                started,
                Some(binary_report),
                &format!("failed to update {LOCKFILE_FILENAME}: {err}"),
            );
        }
    };

    // 9. Final workspace validation (`stoke validate`).
    let validation_report = if cmd.skip_validate {
        None
    } else {
        let raw = run_workspace_validation(&target_root, cmd.strict, cmd.skip_links).await;
        let reconciled = if dry_run {
            reconcile_dry_run_lockfile_validation(
                raw,
                &lockfile_report,
                lock_target_is_planned_binary,
            )
        } else {
            raw
        };
        Some(reconciled)
    };

    let lockfile_pending = matches!(
        lockfile_report.status,
        LockfileUpgradeStatus::WouldCreate | LockfileUpgradeStatus::WouldUpdate
    );
    let updates_available = binary_report.status == BinaryUpgradeStatus::UpdateAvailable
        || db_outcome.migrations.status == MigrationsStatus::Pending
        || (dry_run && skills_report.has_changes())
        || (dry_run && lockfile_pending)
        || (dry_run && cmd.sync_scaffold && scaffold_report.has_drift());

    let validation_ok = validation_report.as_ref().is_none_or(|v| v.valid);
    let ok = if cmd.check {
        validation_ok && !updates_available
    } else {
        validation_ok
    };

    let report = UpgradeReport {
        ok,
        stoke_version: target_version.to_owned(),
        dry_run,
        check: cmd.check,
        updates_available,
        error: None,
        binary: binary_report,
        workspace_path: Some(target_root.display().to_string()),
        git: Some(git_status),
        backup: Some(db_outcome.backup),
        migrations: Some(db_outcome.migrations),
        skills: Some(skills_report),
        lockfile: Some(lockfile_report),
        scaffold: Some(scaffold_report),
        advisories,
        search: Some(search_report),
        validation: validation_report,
        duration_ms: elapsed_ms(started),
    };

    emit_final_report(console, &report, cmd.json)
}

fn reconcile_dry_run_lockfile_validation(
    mut report: ValidateCommandReport,
    lockfile: &LockfileUpgradeReport,
    planned_binary_upgrade: bool,
) -> ValidateCommandReport {
    let drop_site_older = lockfile.status == LockfileUpgradeStatus::WouldUpdate;
    let drop_binary_older = planned_binary_upgrade;
    if !drop_site_older && !drop_binary_older {
        return report;
    }

    let before = report.diagnostics.len();
    report.diagnostics.retain(|d| {
        !(d.file == LOCKFILE_FILENAME
            && ((drop_site_older && d.rule == "lockfile_site_older")
                || (drop_binary_older && d.rule == "lockfile_binary_older")))
    });
    if report.diagnostics.len() != before {
        report.error_count = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == stoke_core::validation::DiagnosticSeverity::Error)
            .count();
        report.warning_count = report
            .diagnostics
            .iter()
            .filter(|d| d.severity == stoke_core::validation::DiagnosticSeverity::Warning)
            .count();
        report.valid = report.error_count == 0 && (!report.strict || report.warning_count == 0);
    }
    report
}

fn sync_workspace_lockfile(
    target_root: &Path,
    existing: Option<&StokeLockfile>,
    target_version: &str,
    dry_run: bool,
) -> Result<LockfileUpgradeReport, String> {
    let (desired, previous_version, needs_write) = match existing {
        Some(prev) => {
            if prev.stoke.version == target_version {
                (prev.clone(), Some(prev.stoke.version.clone()), false)
            } else {
                let updated = prev
                    .with_stoke_version(target_version)
                    .map_err(|err| err.to_string())?;
                (updated, Some(prev.stoke.version.clone()), true)
            }
        }
        None => {
            let fresh =
                StokeLockfile::for_version(target_version).map_err(|err| err.to_string())?;
            (fresh, None, true)
        }
    };

    let incompatible_addons = desired
        .incompatible_addons_for(target_version)
        .map_err(|err| err.to_string())?;
    let addon_count = desired.addons.len();
    let lockfile_version = desired.lockfile_version;

    let status = if !needs_write {
        LockfileUpgradeStatus::UpToDate
    } else if dry_run {
        if existing.is_none() {
            LockfileUpgradeStatus::WouldCreate
        } else {
            LockfileUpgradeStatus::WouldUpdate
        }
    } else {
        desired
            .write_to_workspace(target_root)
            .map_err(|err| err.to_string())?;
        if existing.is_none() {
            LockfileUpgradeStatus::Created
        } else {
            LockfileUpgradeStatus::Updated
        }
    };

    Ok(LockfileUpgradeReport {
        status,
        lockfile_version,
        previous_version,
        target_version: target_version.to_owned(),
        addon_count,
        incompatible_addons,
    })
}

async fn run_search_upgrade(
    target_root: &Path,
    cmd: &UpgradeCommand,
    dry_run: bool,
    console: &mut Console,
) -> Result<SearchUpgradeReport, String> {
    if cmd.skip_reindex {
        return Ok(SearchUpgradeReport {
            status: SearchUpgradeStatus::Skipped,
            indexed_entries: 0,
            indexed_terms: 0,
            sql_fts_synced: false,
            semantic: None,
            note: Some("Skipped because --skip-reindex was passed.".to_owned()),
        });
    }

    if dry_run {
        return Ok(SearchUpgradeReport {
            status: SearchUpgradeStatus::WouldRebuild,
            indexed_entries: 0,
            indexed_terms: 0,
            sql_fts_synced: false,
            semantic: None,
            note: Some(if cmd.semantic {
                "Would rebuild FTS5 `content_fts` and semantic vector embeddings.".to_owned()
            } else {
                "Would rebuild FTS5 `content_fts` search index.".to_owned()
            }),
        });
    }

    let state = load_cli_workspace_state_async(target_root).await?;
    state
        .content_store
        .reload_full()
        .await
        .map_err(|err| format!("failed to load workspace content for reindex: {err}"))?;
    let graph = state.content_store.load();

    let sql_fts_synced = sync_operational_content_fts(&graph, state.root(), true, console)
        .await
        .map_err(|err| format!("failed to sync operational SQL content_fts: {err}"))?;

    let semantic = if cmd.semantic {
        Some(rebuild_semantic_embeddings(&state, &graph).await?)
    } else {
        None
    };

    let (status, note) = if sql_fts_synced || semantic.is_some() {
        (SearchUpgradeStatus::Rebuilt, None)
    } else {
        (
            SearchUpgradeStatus::Skipped,
            Some("Operational `content_fts` table not found; skipped SQL FTS sync.".to_owned()),
        )
    };

    Ok(SearchUpgradeReport {
        status,
        indexed_entries: graph.entries_by_id.len(),
        indexed_terms: graph.terms_by_id.len(),
        sql_fts_synced,
        semantic,
        note,
    })
}

fn verify_stoke_workspace_dir(root: &Path) -> Result<(), String> {
    if !root.is_dir() {
        return Err(format!(
            "workspace directory '{}' does not exist or is not a directory",
            root.display()
        ));
    }

    let looks_like_site = root.join("config/stoke.yaml").is_file()
        || root.join(LOCKFILE_FILENAME).is_file()
        || root.join("content").is_dir()
        || root.join("blueprints").is_dir()
        || root.join("fieldsets").is_dir()
        || root.join("blocks").is_dir()
        || root.join("templates").is_dir();

    if !looks_like_site {
        return Err(format!(
            "directory '{}' does not look like a Stoke CMS workspace (missing `config/stoke.yaml`, `content/`, `blueprints/`, and `templates/`). Run `stoke init` first, or pass `--binary-only` to update only the CLI binary.",
            root.display()
        ));
    }

    Ok(())
}

fn load_workspace_config(root: &Path) -> Result<StokeConfig, String> {
    let dotenv = parse_dotenv_file(&root.join(".env"));
    let config_path = root.join("config/stoke.yaml");
    StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
        std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
    })
    .map_err(|err| match err {
        stoke_core::config::ConfigError::UnknownKey { .. } => {
            format!("invalid Stoke config: {err}")
        }
        other => format!("invalid Stoke config at '{}': {other}", config_path.display()),
    })
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(0)
}

fn emit_error_report(
    console: &mut Console,
    cmd: &UpgradeCommand,
    started: Instant,
    binary: Option<BinaryUpgradeReport>,
    message: &str,
) -> laravel::Result<u8> {
    let safe_message = crate::services::ai_audit::redact_secrets(message);
    if cmd.json {
        let binary = binary.unwrap_or(BinaryUpgradeReport {
            status: BinaryUpgradeStatus::Skipped,
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            target_version: None,
            release_tag: None,
            release_url: None,
            target: BUILD_TARGET.to_owned(),
            asset_name: None,
            sha256: None,
            executable_path: None,
            reexeced: false,
            note: None,
        });
        let report = UpgradeReport {
            ok: false,
            stoke_version: env!("CARGO_PKG_VERSION").to_owned(),
            dry_run: cmd.dry_run || cmd.check,
            check: cmd.check,
            updates_available: false,
            error: Some(safe_message),
            binary,
            workspace_path: cmd.path.as_ref().map(|p| p.display().to_string()),
            git: None,
            backup: None,
            migrations: None,
            skills: None,
            lockfile: None,
            scaffold: None,
            advisories: Vec::new(),
            search: None,
            validation: None,
            duration_ms: elapsed_ms(started),
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize upgrade error report: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(format!("stoke upgrade failed: {safe_message}"));
    }
    Ok(1)
}

fn emit_final_report(
    console: &mut Console,
    report: &UpgradeReport,
    as_json: bool,
) -> laravel::Result<u8> {
    if as_json {
        let payload = serde_json::to_string_pretty(report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize upgrade report: {err}"))
        })?;
        console.line(payload);
    } else {
        render_human_report(console, report);
    }
    Ok(if report.ok { 0 } else { 1 })
}

fn render_human_report(console: &mut Console, report: &UpgradeReport) {
    let mode = if report.check {
        "check"
    } else if report.dry_run {
        "dry-run"
    } else {
        "apply"
    };
    console.info(format!(
        "Stoke upgrade ({mode}) — v{}",
        report.stoke_version
    ));

    // Binary summary
    match report.binary.status {
        BinaryUpgradeStatus::Skipped => {
            console.line(format!(
                "  Binary:     skipped (v{}, --site-only)",
                report.binary.current_version
            ));
        }
        BinaryUpgradeStatus::UpToDate => {
            console.line(format!(
                "  Binary:     up to date (v{})",
                report.binary.current_version
            ));
        }
        BinaryUpgradeStatus::UpdateAvailable => {
            console.warn(format!(
                "  Binary:     update available v{} -> v{} ({})",
                report.binary.current_version,
                report
                    .binary
                    .target_version
                    .as_deref()
                    .unwrap_or("latest"),
                report.binary.asset_name.as_deref().unwrap_or("release")
            ));
        }
        BinaryUpgradeStatus::Updated => {
            console.info(format!(
                "  Binary:     updated v{} -> v{}",
                report.binary.current_version,
                report
                    .binary
                    .target_version
                    .as_deref()
                    .unwrap_or(&report.stoke_version)
            ));
            if let Some(ref note) = report.binary.note {
                console.warn(format!("              {note}"));
            }
        }
    }

    // Git working-tree check
    if let Some(ref git) = report.git
        && git.is_repo
        && git.dirty
    {
        let sample = if git.sample_paths.is_empty() {
            String::new()
        } else {
            format!(" ({})", git.sample_paths.iter().take(4).cloned().collect::<Vec<_>>().join(", "))
        };
        console.warn(format!(
            "  Git:        working tree has {} uncommitted change(s){sample}; consider committing before upgrading.",
            git.changed_count
        ));
    }

    // SQLite backup
    if let Some(ref backup) = report.backup {
        match backup.status {
            backup::BackupStatus::Created => {
                console.line(format!(
                    "  Backup:     created {} ({} bytes)",
                    backup.path.as_deref().unwrap_or("storage/backups"),
                    backup.bytes.unwrap_or(0)
                ));
            }
            backup::BackupStatus::WouldCreate => {
                console.line(format!(
                    "  Backup:     would create {}",
                    backup.path.as_deref().unwrap_or("storage/backups")
                ));
            }
            backup::BackupStatus::Skipped => {
                if let Some(ref reason) = backup.reason
                    && !reason.contains("no pending migrations")
                {
                    console.line(format!("  Backup:     skipped ({reason})"));
                }
            }
        }
    }

    // Database migrations
    if let Some(ref mig) = report.migrations {
        match mig.status {
            MigrationsStatus::UpToDate => {
                console.line(format!(
                    "  Migrations: up to date ({}/{} applied)",
                    mig.previously_applied, mig.total_embedded
                ));
            }
            MigrationsStatus::Pending => {
                console.warn(format!(
                    "  Migrations: {} pending ({})",
                    mig.pending.len(),
                    mig.pending.join(", ")
                ));
            }
            MigrationsStatus::Migrated => {
                console.info(format!(
                    "  Migrations: applied {} migration(s) ({})",
                    mig.applied_now.len(),
                    mig.applied_now.join(", ")
                ));
            }
            MigrationsStatus::Skipped => {
                console.line(format!(
                    "  Migrations: skipped ({})",
                    mig.note.as_deref().unwrap_or("not configured")
                ));
            }
        }
    }

    // Agent Skills
    if let Some(ref skills) = report.skills {
        if skills.has_changes() {
            let verb = if report.dry_run { "would sync" } else { "synced" };
            console.info(format!(
                "  Skills:     {verb} ({} created, {} updated, {} unchanged)",
                skills.created.len(),
                skills.updated.len(),
                skills.unchanged.len()
            ));
        } else {
            console.line(format!(
                "  Skills:     up to date ({} unchanged)",
                skills.unchanged.len()
            ));
        }
    }

    // Lockfile (`stoke.lock`)
    if let Some(ref lock) = report.lockfile {
        let addon_suffix = match lock.addon_count {
            0 => String::new(),
            1 => ", 1 addon locked".to_owned(),
            n => format!(", {n} addons locked"),
        };
        match lock.status {
            LockfileUpgradeStatus::UpToDate => {
                console.line(format!(
                    "  Lockfile:   up to date (v{}{addon_suffix})",
                    lock.target_version
                ));
            }
            LockfileUpgradeStatus::Created => {
                console.info(format!(
                    "  Lockfile:   created {LOCKFILE_FILENAME} (v{}{addon_suffix})",
                    lock.target_version
                ));
            }
            LockfileUpgradeStatus::Updated => {
                console.info(format!(
                    "  Lockfile:   updated v{} -> v{}{addon_suffix}",
                    lock.previous_version.as_deref().unwrap_or("?"),
                    lock.target_version
                ));
            }
            LockfileUpgradeStatus::WouldCreate => {
                console.warn(format!(
                    "  Lockfile:   would create {LOCKFILE_FILENAME} (v{}{addon_suffix})",
                    lock.target_version
                ));
            }
            LockfileUpgradeStatus::WouldUpdate => {
                console.warn(format!(
                    "  Lockfile:   would update v{} -> v{}{addon_suffix}",
                    lock.previous_version.as_deref().unwrap_or("?"),
                    lock.target_version
                ));
            }
        }
    }

    // Editable starter scaffold drift
    if let Some(ref scaffold) = report.scaffold {
        if scaffold.sync_requested {
            let verb = if report.dry_run { "would refresh" } else { "refreshed" };
            console.line(format!(
                "  Scaffold:   {verb} ({} created, {} updated, {} unchanged)",
                scaffold.created.len(),
                scaffold.updated.len(),
                scaffold.unchanged.len()
            ));
        } else if scaffold.has_drift() {
            let mut items = Vec::new();
            for f in &scaffold.files {
                match f.status {
                    stoke_core::scaffold::upgrade::EditableFileStatus::Drifted => {
                        items.push(format!("{} (+{}/-{})", f.path, f.lines_added, f.lines_removed));
                    }
                    stoke_core::scaffold::upgrade::EditableFileStatus::Missing => {
                        items.push(format!("{} (missing)", f.path));
                    }
                    stoke_core::scaffold::upgrade::EditableFileStatus::UpToDate => {}
                }
            }
            console.warn(format!(
                "  Scaffold:   drift detected in editable starter files: {}",
                items.join(", ")
            ));
            console.line(
                "              Run `stoke upgrade --site-only --sync-scaffold` to refresh starter files (preserves .env, config/stoke.yaml, schemas, content, and templates).",
            );
        } else {
            console.line(format!(
                "  Scaffold:   up to date ({} companion files unchanged)",
                scaffold.unchanged.len()
            ));
        }
    }

    // Search index
    if let Some(ref search) = report.search {
        match search.status {
            SearchUpgradeStatus::Rebuilt => {
                if let Some(ref sem) = search.semantic {
                    console.line(format!(
                        "  Search:     rebuilt ({} entries, sql_fts_synced={}, semantic: indexed={}, skipped={}, removed={})",
                        search.indexed_entries,
                        search.sql_fts_synced,
                        sem.indexed,
                        sem.skipped,
                        sem.removed
                    ));
                } else {
                    console.line(format!(
                        "  Search:     rebuilt ({} entries, {} terms, sql_fts_synced={})",
                        search.indexed_entries, search.indexed_terms, search.sql_fts_synced
                    ));
                }
            }
            SearchUpgradeStatus::WouldRebuild => {
                console.line(format!(
                    "  Search:     {}",
                    search
                        .note
                        .as_deref()
                        .unwrap_or("would rebuild FTS5 index")
                ));
            }
            SearchUpgradeStatus::Skipped => {
                console.line(format!(
                    "  Search:     skipped ({})",
                    search.note.as_deref().unwrap_or("skipped")
                ));
            }
        }
    }

    // Compatibility & override advisories
    if !report.advisories.is_empty() {
        console.line(format!(
            "  Advisories: {} item(s)",
            report.advisories.len()
        ));
        for adv in &report.advisories {
            let prefix = match adv.severity {
                AdvisorySeverity::Warning => "WARN",
                AdvisorySeverity::Info => "INFO",
            };
            let loc = adv
                .path
                .as_deref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default();
            match adv.severity {
                AdvisorySeverity::Warning => {
                    console.warn(format!("    [{prefix}] [{}]{loc}: {}", adv.code, adv.message));
                }
                AdvisorySeverity::Info => {
                    console.line(format!("    [{prefix}] [{}]{loc}: {}", adv.code, adv.message));
                }
            }
            console.line(format!("           hint: {}", adv.hint));
        }
    }

    // Final validation
    if let Some(ref val) = report.validation {
        if val.valid {
            console.info(format!(
                "  Validate:   PASSED ({} routes checked, 0 errors, {} warning(s))",
                val.checked_routes, val.warning_count
            ));
        } else {
            console.error(format!(
                "  Validate:   FAILED ({} error(s), {} warning(s), {} routes checked)",
                val.error_count, val.warning_count, val.checked_routes
            ));
            for diag in &val.diagnostics {
                console.line(format!(
                    "    [{:?}] {} ({}): {}",
                    diag.severity, diag.file, diag.rule, diag.message
                ));
            }
        }
    }

    if report.check && report.updates_available {
        console.warn(format!(
            "Stoke upgrade check found pending updates ({}ms). Run `stoke upgrade` to apply.",
            report.duration_ms
        ));
    } else if report.ok {
        console.info(format!(
            "Stoke upgrade completed in {}ms.",
            report.duration_ms
        ));
    } else {
        console.error(format!(
            "Stoke upgrade finished with errors in {}ms.",
            report.duration_ms
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_file_lock_enforces_mutual_exclusion_and_releases_on_drop() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let first = acquire_workspace_file_lock(dir.path())
            .expect("first lock call succeeds")
            .expect("first lock acquired");

        // Second concurrent lock acquisition against the same workspace must fail contention.
        let second = acquire_workspace_file_lock(dir.path()).expect("second lock call succeeds");
        assert!(
            second.is_none(),
            "expected second concurrent workspace lock acquisition to block/return None"
        );

        drop(first);

        // Once the first guard drops, acquisition succeeds again.
        let third = acquire_workspace_file_lock(dir.path())
            .expect("third lock call succeeds")
            .expect("third lock acquired after drop");
        drop(third);
    }

    #[cfg(unix)]
    #[test]
    fn workspace_file_lock_rejects_symlinked_lock_file_and_cache_dir() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::TempDir::new().expect("temp dir");
        let outside = tempfile::TempDir::new().expect("outside dir");
        std::fs::create_dir_all(dir.path().join("storage/cache")).unwrap();
        let target = outside.path().join("evil.lock");
        std::fs::write(&target, b"").unwrap();
        symlink(
            &target,
            dir.path().join("storage/cache/.stoke-upgrade.lock"),
        )
        .unwrap();

        let err = acquire_workspace_file_lock(dir.path())
            .err()
            .expect("symlinked lock file must be rejected");
        assert!(err.contains("unsafe") || err.contains("symlink"), "err: {err}");
    }
}
