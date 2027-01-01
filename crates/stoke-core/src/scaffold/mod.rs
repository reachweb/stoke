//! Non-destructive workspace scaffolding for `stoke init` (`T3.7`) and embedded Agent Skills
//! synchronization for `stoke skills:sync` (`T3.8`).
//!
//! All file writes route strictly through [`SafePath`] and [`atomic_write_string`] so traversal,
//! symlink escapes, and partial writes are impossible.

pub mod skills;
pub mod templates;
pub mod upgrade;

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use base64::Engine as _;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::fs::{
    AtomicWriteError, SafePath, SafePathError, atomic_write_string, atomic_write_string_private,
};
use crate::lockfile::{LOCKFILE_FILENAME, StokeLockfile};
use crate::scaffold::skills::sync_skills;
use crate::scaffold::templates::{build_starter_files, render_local_env};

/// Supported starter site presets for `stoke init --preset <preset>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaffoldPreset {
    /// Clean minimal site with Home, structured Pages, Articles, SEO fieldset, and Hero/Callout blocks.
    #[default]
    Minimal,
    /// Editorial publishing preset adding a `tags` taxonomy, tag archive templates, and multiple articles.
    Editorial,
    /// Agency / studio preset adding `case_studies` collection (`/work/{slug}`) and `feature_grid` block.
    Agency,
}

impl ScaffoldPreset {
    /// Canonical lowercase CLI name for this preset.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Editorial => "editorial",
            Self::Agency => "agency",
        }
    }

    /// Human-readable title shown in interactive CLI prompts.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Minimal => "Minimal",
            Self::Editorial => "Editorial",
            Self::Agency => "Agency",
        }
    }

    /// Concise explanation of what this preset scaffolds.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Minimal => {
                "Home, structured pages, dated articles, SEO fieldset, and Hero/Callout blocks"
            }
            Self::Editorial => {
                "Minimal + tags taxonomy, tag archive pages (/tags/{slug}), and multiple starter articles"
            }
            Self::Agency => {
                "Editorial + case studies collection (/work/{slug}) and a feature grid block"
            }
        }
    }

    /// All supported presets in canonical order.
    pub const ALL: [Self; 3] = [Self::Minimal, Self::Editorial, Self::Agency];
}

impl fmt::Display for ScaffoldPreset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScaffoldPreset {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "minimal" => Ok(Self::Minimal),
            "editorial" => Ok(Self::Editorial),
            "agency" => Ok(Self::Agency),
            other => Err(format!(
                "invalid preset '{other}': expected one of minimal, editorial, agency"
            )),
        }
    }
}

/// Supported starter frontend toolchains for `stoke init --frontend <frontend>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaffoldFrontend {
    /// Vite+ (`vp`) + Tailwind CSS v4 (`@tailwindcss/vite`) + progressive vanilla JS (`resources/js/site.js`).
    #[default]
    Vite,
    /// Zero-Node static CSS (`public/css/site.css`), zero `package.json`, zero JS.
    None,
}

impl ScaffoldFrontend {
    /// Canonical lowercase CLI name for this frontend mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vite => "vite",
            Self::None => "none",
        }
    }

    /// All supported frontend modes in canonical order.
    pub const ALL: [Self; 2] = [Self::Vite, Self::None];
}

impl fmt::Display for ScaffoldFrontend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScaffoldFrontend {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "vite" | "vite-plus" | "vite+" | "vp" => Ok(Self::Vite),
            "none" | "static" | "zero-js" => Ok(Self::None),
            other => Err(format!(
                "invalid frontend '{other}': expected one of vite, none"
            )),
        }
    }
}

/// Configuration options for [`init_workspace`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScaffoldOptions {
    /// Site display name written into `config/stoke.yaml`, globals, homepage, and `AGENTS.md`.
    pub name: String,
    /// Starter preset (`minimal`, `editorial`, or `agency`).
    pub preset: ScaffoldPreset,
    /// Public frontend toolchain (`vite` with Vite+ + Tailwind v4, or `none` for static CSS).
    pub frontend: ScaffoldFrontend,
    /// When `false` (default), existing files are preserved untouched and reported in `skipped`.
    /// When `true`, existing files are atomically overwritten.
    pub force: bool,
}

impl Default for ScaffoldOptions {
    fn default() -> Self {
        Self {
            name: "My Stoke Site".to_owned(),
            preset: ScaffoldPreset::default(),
            frontend: ScaffoldFrontend::default(),
            force: false,
        }
    }
}

/// Summary of files created, overwritten, unchanged, or skipped by a scaffold or skill-sync run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScaffoldReport {
    /// Newly created workspace-relative POSIX paths.
    pub created: Vec<String>,
    /// Existing workspace-relative POSIX paths overwritten with new content.
    pub overwritten: Vec<String>,
    /// Existing workspace-relative POSIX paths already matching the target content byte-for-byte.
    pub unchanged: Vec<String>,
    /// Existing workspace-relative POSIX paths left untouched because `force == false`.
    pub skipped: Vec<String>,
}

impl ScaffoldReport {
    /// Merges another [`ScaffoldReport`] into `self`.
    pub fn extend(&mut self, other: Self) {
        self.created.extend(other.created);
        self.overwritten.extend(other.overwritten);
        self.unchanged.extend(other.unchanged);
        self.skipped.extend(other.skipped);
    }

    /// Returns `true` when any file was created or overwritten.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.created.is_empty() || !self.overwritten.is_empty()
    }
}

/// Errors produced during `stoke init` or `stoke skills:sync`.
#[derive(Debug, Error)]
pub enum ScaffoldError {
    /// Path escaped the target workspace root or crossed a symlink boundary.
    #[error("unsafe scaffold path: {0}")]
    SafePath(#[from] SafePathError),

    /// Atomic file write failed.
    #[error("failed to write scaffold file: {0}")]
    AtomicWrite(#[from] AtomicWriteError),

    /// General filesystem I/O error.
    #[error("scaffold I/O error at '{path}': {source}")]
    Io {
        /// Offending filesystem path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: std::io::Error,
    },
}

/// Resolves `rel_path` strictly inside `root` via [`SafePath::resolve`] while also rejecting any
/// in-workspace symlink along `rel_path`'s component chain (so symlinks like `CLAUDE.md -> AGENTS.md`
/// or `.env.example -> .env` can never cause managed skill/scaffold reads or writes to follow and
/// overwrite another workspace file).
pub(crate) fn resolve_non_symlink_scaffold_path(
    root: &Path,
    rel_path: &str,
) -> Result<SafePath, ScaffoldError> {
    let safe = SafePath::resolve(root, rel_path)?;
    if let Ok(canonical_root) = std::fs::canonicalize(root) {
        let mut cursor = canonical_root;
        for comp in Path::new(rel_path).components() {
            if let std::path::Component::Normal(seg) = comp {
                cursor.push(seg);
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() {
                            return Err(ScaffoldError::Io {
                                path: cursor,
                                source: std::io::Error::new(
                                    std::io::ErrorKind::PermissionDenied,
                                    format!(
                                        "refusing to read or overwrite symlink at '{rel_path}'"
                                    ),
                                ),
                            });
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
                    Err(source) => {
                        return Err(ScaffoldError::Io {
                            path: cursor,
                            source,
                        });
                    }
                }
            }
        }
    }
    Ok(safe)
}

/// Scaffolds a complete Stoke CMS workspace at `root` using `options`.
///
/// Non-destructive by default (`options.force == false`): existing files are never clobbered
/// and are listed in [`ScaffoldReport::skipped`]. Always creates `storage/app/public/assets`
/// so media checks resolve cleanly.
pub fn init_workspace(
    root: &Path,
    options: &ScaffoldOptions,
) -> Result<ScaffoldReport, ScaffoldError> {
    std::fs::create_dir_all(root).map_err(|source| ScaffoldError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    // Ensure the default public asset root exists inside the workspace sandbox.
    let assets_dir = SafePath::resolve(root, "storage/app/public/assets")?;
    std::fs::create_dir_all(assets_dir.as_path()).map_err(|source| ScaffoldError::Io {
        path: assets_dir.as_path().to_path_buf(),
        source,
    })?;

    let mut report = ScaffoldReport::default();

    for file in build_starter_files(&options.name, options.preset, options.frontend) {
        let safe = SafePath::resolve(root, &file.rel_path)?;
        let path = safe.as_path();

        if path.exists() {
            if options.force {
                let existing =
                    std::fs::read_to_string(path).map_err(|source| ScaffoldError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?;
                if existing == file.content {
                    report.unchanged.push(file.rel_path);
                } else {
                    atomic_write_string(safe.as_path(), &file.content)?;
                    report.overwritten.push(file.rel_path);
                }
            } else {
                report.skipped.push(file.rel_path);
            }
        } else {
            atomic_write_string(safe.as_path(), &file.content)?;
            report.created.push(file.rel_path);
        }
    }

    let skills_report = sync_skills(root, options.force, false)?;
    report.extend(skills_report);

    // Create or refresh `stoke.lock` pinning the workspace's Stoke version while preserving
    // any locked addons, version constraints, and forward-compatible extension fields.
    let lock_safe = resolve_non_symlink_scaffold_path(root, LOCKFILE_FILENAME)?;
    let lock_path = lock_safe.as_path();
    let default_lock_yaml = StokeLockfile::for_current_version()
        .to_yaml()
        .map_err(|err| ScaffoldError::Io {
            path: lock_path.to_path_buf(),
            source: std::io::Error::other(format!("failed to render stoke.lock: {err}")),
        })?;
    if lock_path.exists() {
        if options.force {
            let existing =
                std::fs::read_to_string(lock_path).map_err(|source| ScaffoldError::Io {
                    path: lock_path.to_path_buf(),
                    source,
                })?;
            let target_yaml = match StokeLockfile::parse_yaml(&existing)
                .and_then(|parsed| parsed.with_stoke_version(crate::VERSION))
                .and_then(|updated| updated.to_yaml())
            {
                Ok(merged) => merged,
                Err(_) => default_lock_yaml,
            };
            if existing == target_yaml {
                report.unchanged.push(LOCKFILE_FILENAME.to_owned());
            } else {
                atomic_write_string(lock_path, &target_yaml)?;
                report.overwritten.push(LOCKFILE_FILENAME.to_owned());
            }
        } else {
            report.skipped.push(LOCKFILE_FILENAME.to_owned());
        }
    } else {
        atomic_write_string(lock_path, &default_lock_yaml)?;
        report.created.push(LOCKFILE_FILENAME.to_owned());
    }

    // Create a local `.env` with a fresh CSPRNG `APP_KEY` and SQLite defaults so
    // `stoke migrate --force` and `stoke serve` work immediately after `stoke init`.
    // Never overwrite an existing `.env` (even when `--force` is passed) to protect secrets.
    let env_safe = SafePath::resolve(root, ".env")?;
    if env_safe.as_path().exists() {
        report.skipped.push(".env".to_owned());
    } else {
        let app_key = generate_local_app_key()?;
        let env_content = render_local_env(&options.name, &app_key);
        atomic_write_string_private(env_safe.as_path(), &env_content)?;
        report.created.push(".env".to_owned());
    }

    Ok(report)
}

/// Generates a 32-byte CSPRNG `APP_KEY` formatted identically to `stoke key:generate`
/// (`base64:<44-char standard base64>`).
fn generate_local_app_key() -> Result<String, ScaffoldError> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|err| ScaffoldError::Io {
        path: PathBuf::from(".env"),
        source: std::io::Error::other(format!(
            "failed to read OS randomness for APP_KEY: {err}"
        )),
    })?;
    Ok(format!(
        "base64:{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scaffold::skills::EMBEDDED_SKILLS;
    use crate::store::ContentStore;
    use tempfile::TempDir;

    #[tokio::test]
    async fn init_workspace_loads_cleanly_for_all_three_presets() {
        for preset in ScaffoldPreset::ALL {
            for frontend in ScaffoldFrontend::ALL {
                let dir = TempDir::new().expect("temp dir");
                let opts = ScaffoldOptions {
                    name: format!("Studio & Co ({preset}/{frontend})"),
                    preset,
                    frontend,
                    force: false,
                };
                let report = init_workspace(dir.path(), &opts).expect("init workspace");
                assert!(!report.created.is_empty());
                assert!(report.skipped.is_empty());
                assert!(report.overwritten.is_empty());

                // Verify ContentStore opens with zero load issues.
                let store = ContentStore::open_from_disk(dir.path())
                    .await
                    .expect("ContentStore loads scaffolded workspace");
                let graph = store.load();
                assert!(
                    graph.validation_issues.is_empty(),
                    "preset {preset}/{frontend} had validation issues: {:#?}",
                    graph.validation_issues
                );

                // Verify .mcp.json, AGENTS.md, CLAUDE.md, and all 6 skills exist.
                let mcp_json: serde_json::Value = serde_json::from_str(
                    &std::fs::read_to_string(dir.path().join(".mcp.json")).expect(".mcp.json"),
                )
                .expect("valid .mcp.json");
                assert_eq!(mcp_json["mcpServers"]["stoke"]["command"], "stoke");
                assert_eq!(mcp_json["mcpServers"]["stoke"]["args"][0], "mcp");
                assert!(mcp_json["mcpServers"]["stoke"].get("type").is_none());

                let agents =
                    std::fs::read_to_string(dir.path().join("AGENTS.md")).expect("AGENTS.md");
                assert!(agents.lines().count() <= 150);

                let claude =
                    std::fs::read_to_string(dir.path().join("CLAUDE.md")).expect("CLAUDE.md");
                assert!(claude.starts_with("@AGENTS.md"));
                assert!(claude.lines().count() <= 30);

                match frontend {
                    ScaffoldFrontend::Vite => {
                        assert!(dir.path().join("package.json").is_file());
                        assert!(dir.path().join("vite.config.js").is_file());
                        assert!(dir.path().join("resources/css/site.css").is_file());
                        assert!(dir.path().join("resources/js/site.js").is_file());
                        assert!(dir.path().join("public/build/manifest.json").is_file());
                        assert!(dir.path().join("public/favicon.svg").is_file());
                    }
                    ScaffoldFrontend::None => {
                        assert!(!dir.path().join("package.json").exists());
                        assert!(!dir.path().join("vite.config.js").exists());
                        assert!(dir.path().join("public/css/site.css").is_file());
                        assert!(dir.path().join("public/favicon.svg").is_file());
                    }
                }

                for skill in EMBEDDED_SKILLS {
                    assert!(dir.path().join(skill.rel_path).is_file());
                }
            }
        }
    }

    #[test]
    fn init_workspace_is_non_destructive_unless_force_is_enabled() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::write(dir.path().join("AGENTS.md"), "# Custom User Agents\n").unwrap();

        let opts = ScaffoldOptions {
            name: "Preserved Site".to_owned(),
            preset: ScaffoldPreset::Minimal,
            frontend: ScaffoldFrontend::Vite,
            force: false,
        };
        let first = init_workspace(dir.path(), &opts).expect("first init");
        assert!(first.skipped.iter().any(|p| p == "AGENTS.md"));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("AGENTS.md")).unwrap(),
            "# Custom User Agents\n"
        );

        let forced = init_workspace(
            dir.path(),
            &ScaffoldOptions {
                force: true,
                ..opts
            },
        )
        .expect("forced init");
        assert!(forced.overwritten.iter().any(|p| p == "AGENTS.md"));
        assert!(
            std::fs::read_to_string(dir.path().join("AGENTS.md"))
                .unwrap()
                .contains("Preserved Site")
        );
    }

    #[test]
    fn sync_skills_updates_outdated_skills_and_leaves_custom_skills_untouched() {
        let dir = TempDir::new().expect("temp dir");
        let custom_skill = dir.path().join(".agents/skills/my-custom/SKILL.md");
        std::fs::create_dir_all(custom_skill.parent().unwrap()).unwrap();
        std::fs::write(&custom_skill, "---\nname: my-custom\ndescription: Custom\n---\n").unwrap();

        let created = sync_skills(dir.path(), true, false).expect("initial sync");
        assert_eq!(created.created.len(), 6);

        let outdated_path = dir.path().join(EMBEDDED_SKILLS[0].rel_path);
        std::fs::write(&outdated_path, "stale content").unwrap();

        let dry = sync_skills(dir.path(), true, true).expect("dry-run check");
        assert_eq!(dry.overwritten, vec![EMBEDDED_SKILLS[0].rel_path]);
        assert_eq!(dry.unchanged.len(), 5);
        assert_eq!(std::fs::read_to_string(&outdated_path).unwrap(), "stale content");

        let refreshed = sync_skills(dir.path(), true, false).expect("refresh sync");
        assert_eq!(refreshed.overwritten, vec![EMBEDDED_SKILLS[0].rel_path]);
        assert_eq!(
            std::fs::read_to_string(&outdated_path).unwrap(),
            EMBEDDED_SKILLS[0].content
        );
        assert!(custom_skill.is_file());
    }
}
