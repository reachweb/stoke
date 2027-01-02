//! Context-free editable scaffold drift inspection and opt-in refresh for `stoke upgrade`.
//!
//! Compares Stoke's 5 companion workspace files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`,
//! `herd.yml`, `.env.example`) against the current version's canonical generators without ever
//! touching `.env`, `config/stoke.yaml`, schemas, content, or templates.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::StokeConfig;
use crate::fs::atomic_write_string;
use crate::scaffold::templates::{INSTALL_STOKE_SH, build_editable_scaffold_files};
use crate::scaffold::{
    ScaffoldError, ScaffoldFrontend, ScaffoldPreset, resolve_non_symlink_scaffold_path,
};

/// Comparison state of a single editable companion scaffold file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditableFileStatus {
    /// On-disk file matches the current starter template byte-for-byte.
    UpToDate,
    /// On-disk file exists and differs from the current starter template.
    Drifted,
    /// Companion starter file does not exist in the workspace.
    Missing,
}

/// Action performed (or planned) on an editable scaffold file during `stoke upgrade`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditableFileAction {
    /// Already matched canonical content; no write needed.
    Unchanged,
    /// Drift or absence reported without modifying the file on disk.
    Reported,
    /// Missing file created (or would be created under `--dry-run --sync-scaffold`).
    Created,
    /// Drifted file updated (or would be updated under `--dry-run --sync-scaffold`).
    Updated,
}

/// Per-file drift details for an editable companion scaffold file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditableFileDrift {
    /// Workspace-relative POSIX path (e.g. `AGENTS.md`).
    pub path: String,
    /// Drift status relative to the current Stoke binary's starter template.
    pub status: EditableFileStatus,
    /// Action taken or planned for this file.
    pub action: EditableFileAction,
    /// Number of lines present in the current starter template that are absent on disk.
    pub lines_added: usize,
    /// Number of lines present on disk that are absent from the current starter template.
    pub lines_removed: usize,
}

/// Summary of editable companion scaffold file inspection or `--sync-scaffold` refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditableScaffoldReport {
    /// Site display name resolved from `config/stoke.yaml`.
    pub site_name: String,
    /// Auto-detected starter preset (`minimal`, `editorial`, or `agency`).
    pub detected_preset: ScaffoldPreset,
    /// Auto-detected frontend toolchain (`vite` or `none`).
    pub detected_frontend: ScaffoldFrontend,
    /// Whether `--sync-scaffold` was requested.
    pub sync_requested: bool,
    /// Detailed per-file statuses.
    pub files: Vec<EditableFileDrift>,
    /// Paths created during sync.
    pub created: Vec<String>,
    /// Paths updated during sync.
    pub updated: Vec<String>,
    /// Paths reported as drifted (not overwritten).
    pub drifted: Vec<String>,
    /// Paths reported as missing (not created).
    pub missing: Vec<String>,
    /// Paths already matching canonical starter content.
    pub unchanged: Vec<String>,
}

impl EditableScaffoldReport {
    /// Returns `true` if any companion file is missing or drifted (or was created/updated).
    #[must_use]
    pub fn has_drift(&self) -> bool {
        !self.drifted.is_empty()
            || !self.missing.is_empty()
            || !self.created.is_empty()
            || !self.updated.is_empty()
    }
}

/// Returns `true` when `root` uses a Vite / Vite+ frontend toolchain (as opposed to a static-CSS
/// `--frontend none` site that only carries a minimal `package.json` with `build:cloud`).
#[must_use]
pub fn workspace_has_vite_frontend(root: &Path) -> bool {
    if root.join("vite.config.js").is_file()
        || root.join("vite.config.ts").is_file()
        || root.join("vite.config.mjs").is_file()
        || root.join("vite.config.cjs").is_file()
    {
        return true;
    }

    let pkg_path = root.join("package.json");
    let Ok(raw) = fs::read_to_string(&pkg_path) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };

    let has_frontend_script = parsed
        .get("scripts")
        .and_then(serde_json::Value::as_object)
        .is_some_and(|scripts| {
            scripts.contains_key("dev")
                || scripts
                    .get("build")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|cmd| {
                        let trimmed = cmd.trim();
                        !trimmed.is_empty() && trimmed != "sh scripts/install-stoke.sh"
                    })
        });
    if has_frontend_script {
        return true;
    }

    for dep_section in ["dependencies", "devDependencies"] {
        if parsed
            .get(dep_section)
            .and_then(serde_json::Value::as_object)
            .is_some_and(|deps| deps.contains_key("vite") || deps.contains_key("vite-plus"))
        {
            return true;
        }
    }

    false
}

/// Detects `(site_name, preset, frontend)` from an existing Stoke workspace layout and config.
#[must_use]
pub fn detect_workspace_profile(
    root: &Path,
    config: &StokeConfig,
) -> (String, ScaffoldPreset, ScaffoldFrontend) {
    let site_name = config.brand.name.trim();
    let site_name = if site_name.is_empty() {
        "My Stoke Site".to_owned()
    } else {
        site_name.to_owned()
    };

    let preset = if root.join("blueprints/collections/case_studies").is_dir()
        || root.join("content/collections/case_studies").is_dir()
    {
        ScaffoldPreset::Agency
    } else if root.join("content/taxonomies/tags").is_dir()
        || root.join("blueprints/taxonomies/tags").is_dir()
    {
        ScaffoldPreset::Editorial
    } else {
        ScaffoldPreset::Minimal
    };

    let frontend = if workspace_has_vite_frontend(root) {
        ScaffoldFrontend::Vite
    } else {
        ScaffoldFrontend::None
    };

    (site_name, preset, frontend)
}

/// Inspects the 5 editable companion scaffold files (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`,
/// `herd.yml`, `.env.example`) for drift against the current Stoke binary, and optionally writes
/// updates when `sync_scaffold == true && !dry_run`.
pub fn inspect_or_sync_editable_scaffold(
    root: &Path,
    config: &StokeConfig,
    sync_scaffold: bool,
    dry_run: bool,
) -> Result<EditableScaffoldReport, ScaffoldError> {
    let (site_name, detected_preset, detected_frontend) = detect_workspace_profile(root, config);
    let mut expected_files =
        build_editable_scaffold_files(&site_name, detected_preset, detected_frontend);
    if root.join("scripts/install-stoke.sh").is_file() {
        expected_files.push(crate::scaffold::templates::ScaffoldFile {
            rel_path: "scripts/install-stoke.sh".to_owned(),
            content: INSTALL_STOKE_SH.to_owned(),
        });
    }

    let mut report = EditableScaffoldReport {
        site_name,
        detected_preset,
        detected_frontend,
        sync_requested: sync_scaffold,
        files: Vec::with_capacity(expected_files.len()),
        created: Vec::new(),
        updated: Vec::new(),
        drifted: Vec::new(),
        missing: Vec::new(),
        unchanged: Vec::new(),
    };

    for file in expected_files {
        let safe = resolve_non_symlink_scaffold_path(root, &file.rel_path)?;
        let path = safe.as_path();

        if !path.exists() {
            let lines_added = file.content.lines().count();
            let action = if sync_scaffold {
                if !dry_run {
                    atomic_write_string(path, &file.content)?;
                }
                report.created.push(file.rel_path.clone());
                EditableFileAction::Created
            } else {
                report.missing.push(file.rel_path.clone());
                EditableFileAction::Reported
            };
            report.files.push(EditableFileDrift {
                path: file.rel_path,
                status: EditableFileStatus::Missing,
                action,
                lines_added,
                lines_removed: 0,
            });
            continue;
        }

        let existing = std::fs::read_to_string(path).map_err(|source| ScaffoldError::Io {
            path: path.to_path_buf(),
            source,
        })?;

        if existing == file.content {
            report.unchanged.push(file.rel_path.clone());
            report.files.push(EditableFileDrift {
                path: file.rel_path,
                status: EditableFileStatus::UpToDate,
                action: EditableFileAction::Unchanged,
                lines_added: 0,
                lines_removed: 0,
            });
            continue;
        }

        let (lines_added, lines_removed) = compute_line_delta(&existing, &file.content);
        let action = if sync_scaffold {
            if !dry_run {
                atomic_write_string(path, &file.content)?;
                #[cfg(unix)]
                if file.rel_path.ends_with(".sh") {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = std::fs::set_permissions(
                        path,
                        std::fs::Permissions::from_mode(0o755),
                    );
                }
            }
            report.updated.push(file.rel_path.clone());
            EditableFileAction::Updated
        } else {
            report.drifted.push(file.rel_path.clone());
            EditableFileAction::Reported
        };
        report.files.push(EditableFileDrift {
            path: file.rel_path,
            status: EditableFileStatus::Drifted,
            action,
            lines_added,
            lines_removed,
        });
    }

    Ok(report)
}

/// Computes an exact LCS-based `(lines_added, lines_removed)` count between `existing` and
/// `expected` for concise drift reporting.
fn compute_line_delta(existing: &str, expected: &str) -> (usize, usize) {
    let old: Vec<&str> = existing.lines().collect();
    let new: Vec<&str> = expected.lines().collect();

    // Trim common prefix and suffix to keep DP tiny on typical companion files (<= 200 lines).
    let mut start = 0usize;
    let min_len = old.len().min(new.len());
    while start < min_len && old[start] == new[start] {
        start += 1;
    }
    let mut old_end = old.len();
    let mut new_end = new.len();
    while old_end > start && new_end > start && old[old_end - 1] == new[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }

    let old_mid = &old[start..old_end];
    let new_mid = &new[start..new_end];

    // Guard against quadratic blowup on unexpectedly huge user-edited files.
    if old_mid.len().saturating_mul(new_mid.len()) > 250_000 {
        return (new_mid.len(), old_mid.len());
    }

    let m = old_mid.len();
    let n = new_mid.len();
    let mut prev = vec![0usize; n + 1];
    let mut curr = vec![0usize; n + 1];

    for i in 1..=m {
        for j in 1..=n {
            if old_mid[i - 1] == new_mid[j - 1] {
                curr[j] = prev[j - 1] + 1;
            } else {
                curr[j] = prev[j].max(curr[j - 1]);
            }
        }
        std::mem::swap(&mut prev, &mut curr);
        curr.fill(0);
    }

    let lcs = prev[n];
    (n.saturating_sub(lcs), m.saturating_sub(lcs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scaffold::{ScaffoldOptions, init_workspace};
    use tempfile::TempDir;

    #[test]
    fn freshly_initialized_workspace_has_zero_editable_scaffold_drift() {
        for preset in ScaffoldPreset::ALL {
            for frontend in ScaffoldFrontend::ALL {
                let dir = TempDir::new().expect("temp dir");
                let opts = ScaffoldOptions {
                    name: "Fieldnotes Studio".to_owned(),
                    preset,
                    frontend,
                    force: false,
                };
                init_workspace(dir.path(), &opts).expect("init workspace");
                let config =
                    StokeConfig::load_from_file_or_default(dir.path().join("config/stoke.yaml"))
                        .expect("load config");

                let report = inspect_or_sync_editable_scaffold(dir.path(), &config, false, false)
                    .expect("inspect");
                assert_eq!(report.detected_preset, preset);
                assert_eq!(report.detected_frontend, frontend);
                assert!(!report.has_drift(), "unexpected drift: {report:#?}");
                // 5 core companion files + `scripts/install-stoke.sh` (Laravel Cloud ready by default).
                assert_eq!(report.unchanged.len(), 6);
            }
        }
    }

    #[test]
    fn editable_scaffold_reports_drift_by_default_and_refreshes_with_sync_flag() {
        let dir = TempDir::new().expect("temp dir");
        let opts = ScaffoldOptions {
            name: "Editorial Test".to_owned(),
            preset: ScaffoldPreset::Editorial,
            frontend: ScaffoldFrontend::Vite,
            force: false,
        };
        init_workspace(dir.path(), &opts).expect("init workspace");
        let config = StokeConfig::load_from_file_or_default(dir.path().join("config/stoke.yaml"))
            .expect("load config");

        let original_env = std::fs::read_to_string(dir.path().join(".env")).unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "# Custom Legacy Agents\n").unwrap();
        std::fs::remove_file(dir.path().join("herd.yml")).unwrap();

        // Default inspection must NOT modify disk.
        let report =
            inspect_or_sync_editable_scaffold(dir.path(), &config, false, false).expect("inspect");
        assert!(report.has_drift());
        assert_eq!(report.drifted, vec!["AGENTS.md"]);
        assert_eq!(report.missing, vec!["herd.yml"]);
        assert!(report.created.is_empty());
        assert!(report.updated.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
            "# Custom Legacy Agents\n"
        );
        assert!(!dir.path().join("herd.yml").exists());

        // Dry-run sync plans changes without modifying disk.
        let dry = inspect_or_sync_editable_scaffold(dir.path(), &config, true, true)
            .expect("dry-run sync");
        assert_eq!(dry.updated, vec!["AGENTS.md"]);
        assert_eq!(dry.created, vec!["herd.yml"]);
        assert!(!dir.path().join("herd.yml").exists());

        // Real `--sync-scaffold` refreshes starter files while keeping `.env` untouched.
        let synced = inspect_or_sync_editable_scaffold(dir.path(), &config, true, false)
            .expect("apply sync");
        assert_eq!(synced.updated, vec!["AGENTS.md"]);
        assert_eq!(synced.created, vec!["herd.yml"]);
        assert!(dir.path().join("herd.yml").is_file());
        assert!(
            std::fs::read_to_string(dir.path().join("AGENTS.md"))
                .unwrap()
                .contains("stoke upgrade")
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".env")).unwrap(),
            original_env
        );
    }

    #[cfg(unix)]
    #[test]
    fn scaffold_and_skill_sync_reject_in_workspace_symlinks_without_clobbering_targets() {
        use std::os::unix::fs::symlink;

        use crate::scaffold::skills::sync_skills;
        use crate::scaffold::{ScaffoldOptions, init_workspace};

        let dir = TempDir::new().expect("temp dir");
        init_workspace(
            dir.path(),
            &ScaffoldOptions {
                name: "Symlink Guard".to_owned(),
                preset: ScaffoldPreset::Minimal,
                frontend: ScaffoldFrontend::None,
                force: false,
            },
        )
        .expect("init workspace");
        let config = StokeConfig::load_from_file_or_default(dir.path().join("config/stoke.yaml"))
            .expect("load config");

        let original_agents = std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap();
        let original_env = std::fs::read_to_string(dir.path().join(".env")).unwrap();

        // 1. Common `CLAUDE.md -> AGENTS.md` symlink must NOT overwrite `AGENTS.md` with `@AGENTS.md`.
        std::fs::remove_file(dir.path().join("CLAUDE.md")).unwrap();
        symlink("AGENTS.md", dir.path().join("CLAUDE.md")).unwrap();
        let err = inspect_or_sync_editable_scaffold(dir.path(), &config, true, false)
            .expect_err("CLAUDE.md symlink must be rejected");
        assert!(err.to_string().contains("symlink"), "err: {err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
            original_agents
        );

        // Restore regular CLAUDE.md, then symlink `.env.example -> .env`.
        std::fs::remove_file(dir.path().join("CLAUDE.md")).unwrap();
        std::fs::write(dir.path().join("CLAUDE.md"), "@AGENTS.md\n").unwrap();
        std::fs::remove_file(dir.path().join(".env.example")).unwrap();
        symlink(".env", dir.path().join(".env.example")).unwrap();
        let err = inspect_or_sync_editable_scaffold(dir.path(), &config, true, false)
            .expect_err(".env.example -> .env symlink must be rejected");
        assert!(err.to_string().contains("symlink"), "err: {err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".env")).unwrap(),
            original_env
        );

        // 2. Skill symlink targeting `.env` must be rejected by `sync_skills`.
        let skill_path = dir.path().join(".agents/skills/stoke-architecture/SKILL.md");
        std::fs::remove_file(&skill_path).unwrap();
        symlink("../../../.env", &skill_path).unwrap();
        let err = sync_skills(dir.path(), true, false)
            .expect_err("skill symlink targeting .env must be rejected");
        assert!(err.to_string().contains("symlink"), "err: {err}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(".env")).unwrap(),
            original_env
        );
    }
}
