//! `stoke version [--json] [--check] [--path <DIR>]` console command.
//!
//! Displays the installed `stoke` binary version alongside the target workspace's `stoke.lock`
//! pinned Stoke version, optional version constraint, and locked addons (including Stoke version
//! compatibility checks).

use std::path::{Path, PathBuf};

use laravel::console::{Console, clap};
use serde::{Deserialize, Serialize};
use stoke_core::lockfile::{
    AddonCompatibilityIssue, LOCKFILE_FILENAME, LockfileVersionComparison, StokeLockfile,
};

/// Relationship between the installed `stoke` binary and the workspace's `stoke.lock`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionSyncStatus {
    /// `stoke.lock` exists and matches the installed binary version.
    Matches,
    /// `stoke.lock` pins an older Stoke version than the installed binary.
    SiteOlder,
    /// `stoke.lock` pins a newer Stoke version than the installed binary.
    SiteNewer,
    /// Directory looks like a Stoke workspace, but `stoke.lock` does not exist yet.
    MissingLockfile,
    /// Directory is not a Stoke workspace and has no `stoke.lock`.
    NotAWorkspace,
    /// `stoke.lock` exists, but could not be parsed or failed validation.
    InvalidLockfile,
}

/// Per-addon summary emitted by `stoke version --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionAddonSummary {
    /// Addon identifier key in `stoke.lock`.
    pub handle: String,
    /// Locked addon semantic version.
    pub version: String,
    /// Origin transport kind (`git`, `npm`, `registry`, `path`, etc.).
    pub source_type: String,
    /// Optional Stoke version requirement declared by the addon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stoke: Option<String>,
    /// Whether the addon is enabled.
    pub enabled: bool,
    /// Whether the addon's `stoke` constraint is satisfied by the installed binary version.
    pub compatible: bool,
}

/// Complete structured report emitted by `stoke version --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionReport {
    /// `true` unless the lockfile is invalid or `--check` failed due to mismatch/incompatibility.
    pub ok: bool,
    /// Version of the running `stoke` CLI binary.
    pub binary_version: String,
    /// Whether the target directory looks like a Stoke CMS workspace.
    pub workspace_detected: bool,
    /// Inspected directory path.
    pub workspace_path: String,
    /// Whether `<workspace>/stoke.lock` exists on disk.
    pub lockfile_present: bool,
    /// Schema format version declared in `stoke.lock`, when valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lockfile_version: Option<u32>,
    /// Stoke version pinned in `stoke.lock`, when valid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_version: Option<String>,
    /// Optional `stoke.constraint` semver requirement declared in `stoke.lock`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stoke_constraint: Option<String>,
    /// Whether `binary_version` satisfies `stoke.constraint` (`None` when no constraint is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub constraint_satisfied: Option<bool>,
    /// Sync state between the binary and workspace lockfile.
    pub status: VersionSyncStatus,
    /// Locked addons recorded in `stoke.lock`.
    #[serde(default)]
    pub addons: Vec<VersionAddonSummary>,
    /// Enabled locked addons whose `stoke` constraint is incompatible with `binary_version`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incompatible_addons: Vec<AddonCompatibilityIssue>,
    /// Optional error message (malformed/unsupported `stoke.lock` or invalid `--path`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// CLI command inspecting installed Stoke binary version, site `stoke.lock`, and locked addons.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "version",
    alias = "stoke:version",
    about = "Show the installed Stoke binary version, site stoke.lock version, and locked addons"
)]
pub struct VersionCommand {
    /// Exit with code 1 if stoke.lock is missing, invalid, out of sync with the binary, or has incompatible addons.
    #[arg(long)]
    pub check: bool,

    /// Emit machine-readable JSON only to stdout (zero non-JSON bytes on stdout).
    #[arg(long)]
    pub json: bool,

    /// Optional workspace root override (defaults to the current working directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,
}

#[laravel::console::command]
impl VersionCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let target_root = match self.path {
            Some(dir) => dir,
            None => std::env::current_dir().map_err(|err| {
                std::io::Error::other(format!("failed to determine current directory: {err}"))
            })?,
        };

        let report = inspect_workspace_version(&target_root, env!("CARGO_PKG_VERSION"), self.check);

        if self.json {
            let payload = serde_json::to_string_pretty(&report).map_err(|err| {
                std::io::Error::other(format!("failed to serialize version report: {err}"))
            })?;
            console.line(payload);
        } else {
            render_human_report(console, &report, self.check);
        }

        Ok(if report.ok { 0 } else { 1 })
    }
}

fn looks_like_stoke_workspace(root: &Path) -> bool {
    root.join("config/stoke.yaml").is_file()
        || root.join(LOCKFILE_FILENAME).exists()
        || root.join("content").is_dir()
        || root.join("blueprints").is_dir()
        || root.join("fieldsets").is_dir()
        || root.join("blocks").is_dir()
        || root.join("templates").is_dir()
}

/// Inspects `root` for `stoke.lock` and compares it against `binary_version`.
#[must_use]
pub fn inspect_workspace_version(
    root: &Path,
    binary_version: &str,
    strict_check: bool,
) -> VersionReport {
    let workspace_path = root.display().to_string();

    if !root.is_dir() {
        return VersionReport {
            ok: false,
            binary_version: binary_version.to_owned(),
            workspace_detected: false,
            workspace_path,
            lockfile_present: false,
            lockfile_version: None,
            site_version: None,
            stoke_constraint: None,
            constraint_satisfied: None,
            status: VersionSyncStatus::NotAWorkspace,
            addons: Vec::new(),
            incompatible_addons: Vec::new(),
            error: Some(format!(
                "workspace directory '{}' does not exist or is not a directory",
                root.display()
            )),
        };
    }

    let workspace_detected = looks_like_stoke_workspace(root);

    match StokeLockfile::load_from_workspace(root) {
        Ok(Some(lockfile)) => {
            let status = match lockfile.compare_stoke_version(binary_version) {
                Ok(LockfileVersionComparison::Matches) => VersionSyncStatus::Matches,
                Ok(LockfileVersionComparison::SiteOlder { .. }) => VersionSyncStatus::SiteOlder,
                Ok(LockfileVersionComparison::SiteNewer { .. }) => VersionSyncStatus::SiteNewer,
                Err(_) => VersionSyncStatus::InvalidLockfile,
            };
            let constraint_satisfied = lockfile
                .stoke
                .constraint
                .as_ref()
                .map(|_| lockfile.satisfies_stoke_constraint(binary_version).unwrap_or(false));
            let incompatible_addons = lockfile
                .incompatible_addons_for(binary_version)
                .unwrap_or_default();

            let addons = lockfile
                .addons
                .iter()
                .map(|(handle, addon)| {
                    let compatible = !incompatible_addons.iter().any(|i| i.addon == *handle);
                    VersionAddonSummary {
                        handle: handle.clone(),
                        version: addon.version.clone(),
                        source_type: addon.source.kind.clone(),
                        stoke: addon.stoke.clone(),
                        enabled: addon.enabled,
                        compatible,
                    }
                })
                .collect();

            let synced = status == VersionSyncStatus::Matches
                && constraint_satisfied.unwrap_or(true)
                && incompatible_addons.is_empty();
            let ok = if strict_check { synced } else { true };

            VersionReport {
                ok,
                binary_version: binary_version.to_owned(),
                workspace_detected: true,
                workspace_path,
                lockfile_present: true,
                lockfile_version: Some(lockfile.lockfile_version),
                site_version: Some(lockfile.stoke.version),
                stoke_constraint: lockfile.stoke.constraint,
                constraint_satisfied,
                status,
                addons,
                incompatible_addons,
                error: None,
            }
        }
        Ok(None) => {
            let status = if workspace_detected {
                VersionSyncStatus::MissingLockfile
            } else {
                VersionSyncStatus::NotAWorkspace
            };
            VersionReport {
                ok: !strict_check,
                binary_version: binary_version.to_owned(),
                workspace_detected,
                workspace_path,
                lockfile_present: false,
                lockfile_version: None,
                site_version: None,
                stoke_constraint: None,
                constraint_satisfied: None,
                status,
                addons: Vec::new(),
                incompatible_addons: Vec::new(),
                error: None,
            }
        }
        Err(err) => VersionReport {
            ok: false,
            binary_version: binary_version.to_owned(),
            workspace_detected,
            workspace_path,
            lockfile_present: true,
            lockfile_version: None,
            site_version: None,
            stoke_constraint: None,
            constraint_satisfied: None,
            status: VersionSyncStatus::InvalidLockfile,
            addons: Vec::new(),
            incompatible_addons: Vec::new(),
            error: Some(err.to_string()),
        },
    }
}

fn render_human_report(console: &mut Console, report: &VersionReport, strict_check: bool) {
    console.line(format!("Binary:   Stoke {}", report.binary_version));

    if let Some(ref err) = report.error {
        if report.status == VersionSyncStatus::InvalidLockfile {
            console.error(format!("Site:     invalid {LOCKFILE_FILENAME} — {err}"));
        } else {
            console.error(err);
        }
        return;
    }

    match report.status {
        VersionSyncStatus::Matches => {
            console.line(format!(
                "Site:     {} ({LOCKFILE_FILENAME}, up to date)",
                report.site_version.as_deref().unwrap_or(&report.binary_version)
            ));
        }
        VersionSyncStatus::SiteOlder => {
            let site = report.site_version.as_deref().unwrap_or("unknown");
            console.warn(format!(
                "Site:     {site} ({LOCKFILE_FILENAME} — behind installed binary v{})",
                report.binary_version
            ));
            console.line(
                "          Run `stoke upgrade --site-only` to upgrade this workspace and update stoke.lock.",
            );
        }
        VersionSyncStatus::SiteNewer => {
            let site = report.site_version.as_deref().unwrap_or("unknown");
            console.warn(format!(
                "Site:     {site} ({LOCKFILE_FILENAME} — newer than installed binary v{})",
                report.binary_version
            ));
            console.line(format!(
                "          Run `stoke upgrade --binary-only --version v{site}` (or `stoke upgrade --binary-only`) to update Stoke."
            ));
        }
        VersionSyncStatus::MissingLockfile => {
            console.warn(format!("Site:     no {LOCKFILE_FILENAME} found"));
            console.line(
                "          Run `stoke upgrade --site-only` to generate stoke.lock for this site.",
            );
        }
        VersionSyncStatus::NotAWorkspace => {
            console.line("Site:     not in a Stoke workspace");
        }
        VersionSyncStatus::InvalidLockfile => {
            console.error(format!("Site:     invalid {LOCKFILE_FILENAME}"));
        }
    }

    if let Some(ref constraint) = report.stoke_constraint {
        if report.constraint_satisfied == Some(false) {
            console.warn(format!(
                "Constraint: {constraint} (NOT satisfied by binary v{})",
                report.binary_version
            ));
        } else {
            console.line(format!("Constraint: {constraint}"));
        }
    }

    if report.lockfile_present {
        if report.addons.is_empty() {
            console.line("Addons:   none");
        } else {
            console.line(format!("Addons:   {} locked", report.addons.len()));
            for addon in &report.addons {
                let mut notes = vec![addon.source_type.clone()];
                if !addon.enabled {
                    notes.push("disabled".to_owned());
                }
                if !addon.compatible {
                    if let Some(ref req) = addon.stoke {
                        notes.push(format!(
                            "incompatible with Stoke {}: requires {}",
                            report.binary_version, req
                        ));
                    } else {
                        notes.push("incompatible".to_owned());
                    }
                }
                let line = format!(
                    "  - {}  {}  ({})",
                    addon.handle,
                    addon.version,
                    notes.join(", ")
                );
                if addon.compatible {
                    console.line(line);
                } else {
                    console.warn(line);
                }
            }
        }
    }

    if strict_check && !report.ok {
        console.error("Version check failed.");
    }
}
