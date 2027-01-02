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
use crate::lockfile::{LOCKFILE_FILENAME, LockfileVersionComparison, StokeLockfile};
use crate::scaffold::skills::sync_skills;
use crate::scaffold::templates::{
    build_laravel_cloud_deploy_files, build_starter_files_with_deploy, render_local_env,
    sanitize_npm_package_name,
};
pub use crate::scaffold::upgrade::workspace_has_vite_frontend;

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

/// Deployment target scaffolding for `stoke new` / `stoke init --deploy <target>`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScaffoldDeployTarget {
    /// Standard local/VPS workspace without platform-specific build helper scripts.
    None,
    /// Laravel Cloud one-click scaffolding (`scripts/install-stoke.sh`, root `package.json`,
    /// zero-dep `package-lock.json` for `--frontend none`, and `docs/LARAVEL_CLOUD.md`).
    #[default]
    LaravelCloud,
}

impl ScaffoldDeployTarget {
    /// Canonical lowercase CLI name for this deploy target.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::LaravelCloud => "laravel-cloud",
        }
    }

    /// All supported deploy targets in canonical order.
    pub const ALL: [Self; 2] = [Self::None, Self::LaravelCloud];
}

impl fmt::Display for ScaffoldDeployTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ScaffoldDeployTarget {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "none" => Ok(Self::None),
            "laravel-cloud" | "laravel_cloud" | "cloud" => Ok(Self::LaravelCloud),
            other => Err(format!(
                "invalid deploy target '{other}': expected one of none, laravel-cloud"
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

/// Scaffolds a complete Stoke CMS workspace at `root` using `options` with the default
/// deployment target ([`ScaffoldDeployTarget::LaravelCloud`]).
///
/// Non-destructive by default (`options.force == false`): existing files are never clobbered
/// and are listed in [`ScaffoldReport::skipped`]. Always creates `storage/app/public/assets`
/// so media checks resolve cleanly.
pub fn init_workspace(
    root: &Path,
    options: &ScaffoldOptions,
) -> Result<ScaffoldReport, ScaffoldError> {
    init_workspace_with_deploy(root, options, ScaffoldDeployTarget::default())
}

/// Surgically adds Laravel Cloud deployment files (`scripts/install-stoke.sh`,
/// `docs/LARAVEL_CLOUD.md`, root `package.json`, zero-dependency `package-lock.json` when
/// `frontend == ScaffoldFrontend::None`, `.gitignore` `/bin/stoke` entry, and `stoke.lock` if
/// missing) to an **existing** Stoke workspace without creating or overwriting starter content,
/// blueprints, templates, Vite files, or `.env`.
pub fn apply_laravel_cloud_deploy(
    root: &Path,
    site_name: &str,
    frontend: ScaffoldFrontend,
    force: bool,
) -> Result<ScaffoldReport, ScaffoldError> {
    std::fs::create_dir_all(root).map_err(|source| ScaffoldError::Io {
        path: root.to_path_buf(),
        source,
    })?;

    let mut report = ScaffoldReport::default();

    for file in build_laravel_cloud_deploy_files(site_name, frontend) {
        let safe = resolve_non_symlink_scaffold_path(root, &file.rel_path)?;
        let path = safe.as_path();

        let mut wrote = false;
        if path.exists() {
            if force {
                let existing =
                    std::fs::read_to_string(path).map_err(|source| ScaffoldError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?;
                if existing == file.content {
                    report.unchanged.push(file.rel_path.clone());
                } else {
                    atomic_write_string(path, &file.content)?;
                    report.overwritten.push(file.rel_path.clone());
                    wrote = true;
                }
            } else if file.rel_path == "package.json" {
                match merge_cloud_scripts_into_package_json(path, site_name, frontend)? {
                    CloudMergeOutcome::Updated => {
                        report.overwritten.push(file.rel_path.clone());
                        wrote = true;
                    }
                    CloudMergeOutcome::AlreadyPresent => {
                        report.unchanged.push(file.rel_path.clone());
                    }
                    CloudMergeOutcome::Skipped => {
                        report.skipped.push(file.rel_path.clone());
                    }
                }
            } else if file.rel_path == ".gitignore" {
                match merge_cloud_bin_ignore_into_gitignore(path)? {
                    CloudMergeOutcome::Updated => {
                        report.overwritten.push(file.rel_path.clone());
                        wrote = true;
                    }
                    CloudMergeOutcome::AlreadyPresent => {
                        report.unchanged.push(file.rel_path.clone());
                    }
                    CloudMergeOutcome::Skipped => {
                        report.skipped.push(file.rel_path.clone());
                    }
                }
            } else {
                let existing =
                    std::fs::read_to_string(path).map_err(|source| ScaffoldError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?;
                if existing == file.content {
                    report.unchanged.push(file.rel_path.clone());
                } else {
                    report.skipped.push(file.rel_path.clone());
                }
            }
        } else if file.rel_path == "package-lock.json"
            && package_json_has_dependencies(&root.join("package.json"))
        {
            report.skipped.push(file.rel_path.clone());
        } else {
            atomic_write_string(path, &file.content)?;
            report.created.push(file.rel_path.clone());
            wrote = true;
        }

        #[cfg(unix)]
        if (wrote || force) && file.rel_path.ends_with(".sh") && path.is_file() {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).map_err(
                |source| ScaffoldError::Io {
                    path: path.to_path_buf(),
                    source,
                },
            )?;
        }
        #[cfg(not(unix))]
        let _ = wrote;
    }

    // Ensure `stoke.lock` exists so `scripts/install-stoke.sh` can pin and verify the binary.
    let lock_safe = resolve_non_symlink_scaffold_path(root, LOCKFILE_FILENAME)?;
    let lock_path = lock_safe.as_path();
    let map_lock_err = |err: crate::lockfile::LockfileError| ScaffoldError::Io {
        path: lock_path.to_path_buf(),
        source: std::io::Error::other(err.to_string()),
    };
    match std::fs::symlink_metadata(lock_path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(ScaffoldError::Io {
                    path: lock_path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "stoke.lock must be a regular file",
                    ),
                });
            }
            report.unchanged.push(LOCKFILE_FILENAME.to_owned());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            StokeLockfile::for_current_version()
                .write_to_workspace(root)
                .map_err(map_lock_err)?;
            report.created.push(LOCKFILE_FILENAME.to_owned());
        }
        Err(source) => {
            return Err(ScaffoldError::Io {
                path: lock_path.to_path_buf(),
                source,
            });
        }
    }

    Ok(report)
}

/// Scaffolds a complete Stoke CMS workspace at `root` using `options` and an optional
/// [`ScaffoldDeployTarget`] (such as `ScaffoldDeployTarget::LaravelCloud`).
pub fn init_workspace_with_deploy(
    root: &Path,
    options: &ScaffoldOptions,
    deploy: ScaffoldDeployTarget,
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

    for file in build_starter_files_with_deploy(&options.name, options.preset, options.frontend, deploy) {
        let safe = resolve_non_symlink_scaffold_path(root, &file.rel_path)?;
        let path = safe.as_path();

        let mut wrote = false;
        if path.exists() {
            if options.force {
                let existing =
                    std::fs::read_to_string(path).map_err(|source| ScaffoldError::Io {
                        path: path.to_path_buf(),
                        source,
                    })?;
                if existing == file.content {
                    report.unchanged.push(file.rel_path.clone());
                } else {
                    atomic_write_string(safe.as_path(), &file.content)?;
                    report.overwritten.push(file.rel_path.clone());
                    wrote = true;
                }
            } else if deploy == ScaffoldDeployTarget::LaravelCloud
                && file.rel_path == "package.json"
            {
                match merge_cloud_scripts_into_package_json(
                    safe.as_path(),
                    &options.name,
                    options.frontend,
                )? {
                    CloudMergeOutcome::Updated => {
                        report.overwritten.push(file.rel_path.clone());
                        wrote = true;
                    }
                    CloudMergeOutcome::AlreadyPresent => {
                        report.unchanged.push(file.rel_path.clone());
                    }
                    CloudMergeOutcome::Skipped => {
                        report.skipped.push(file.rel_path.clone());
                    }
                }
            } else if deploy == ScaffoldDeployTarget::LaravelCloud
                && file.rel_path == ".gitignore"
            {
                match merge_cloud_bin_ignore_into_gitignore(safe.as_path())? {
                    CloudMergeOutcome::Updated => {
                        report.overwritten.push(file.rel_path.clone());
                        wrote = true;
                    }
                    CloudMergeOutcome::AlreadyPresent => {
                        report.unchanged.push(file.rel_path.clone());
                    }
                    CloudMergeOutcome::Skipped => {
                        report.skipped.push(file.rel_path.clone());
                    }
                }
            } else {
                report.skipped.push(file.rel_path.clone());
            }
        } else if deploy == ScaffoldDeployTarget::LaravelCloud
            && file.rel_path == "package-lock.json"
            && package_json_has_dependencies(&root.join("package.json"))
        {
            report.skipped.push(file.rel_path.clone());
        } else {
            atomic_write_string(safe.as_path(), &file.content)?;
            report.created.push(file.rel_path.clone());
            wrote = true;
        }

        #[cfg(unix)]
        if (wrote || options.force) && file.rel_path.ends_with(".sh") && safe.as_path().is_file() {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(safe.as_path(), std::fs::Permissions::from_mode(0o755))
                .map_err(|source| ScaffoldError::Io {
                    path: safe.as_path().to_path_buf(),
                    source,
                })?;
        }
        #[cfg(not(unix))]
        let _ = wrote;
    }

    let skills_report = sync_skills(root, options.force, false)?;
    report.extend(skills_report);

    // Create or refresh `stoke.lock` pinning the workspace's Stoke version while preserving
    // any locked addons, version constraints, and forward-compatible extension fields.
    // Always routes through `StokeLockfile` safe I/O so symlinks, oversized files, corrupt YAML,
    // newer `lockfile_version` manifests, and newer pinned Stoke versions fail closed.
    let lock_safe = resolve_non_symlink_scaffold_path(root, LOCKFILE_FILENAME)?;
    let lock_path = lock_safe.as_path();
    let map_lock_err = |err: crate::lockfile::LockfileError| ScaffoldError::Io {
        path: lock_path.to_path_buf(),
        source: std::io::Error::other(err.to_string()),
    };
    match std::fs::symlink_metadata(lock_path) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(ScaffoldError::Io {
                    path: lock_path.to_path_buf(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "stoke.lock must be a regular file",
                    ),
                });
            }
            if options.force {
                match StokeLockfile::load_from_workspace(root).map_err(map_lock_err)? {
                    Some(parsed) => {
                        if let LockfileVersionComparison::SiteNewer { site, binary } = parsed
                            .compare_stoke_version(crate::VERSION)
                            .map_err(map_lock_err)?
                        {
                            return Err(ScaffoldError::Io {
                                path: lock_path.to_path_buf(),
                                source: std::io::Error::other(format!(
                                    "{LOCKFILE_FILENAME} pins Stoke v{site}, which is newer than the installed binary v{binary}. Run `stoke upgrade --binary-only --version v{site}` (or `stoke upgrade --binary-only`) first."
                                )),
                            });
                        }
                        let updated = parsed
                            .with_stoke_version(crate::VERSION)
                            .map_err(map_lock_err)?;
                        if updated.write_to_workspace(root).map_err(map_lock_err)? {
                            report.overwritten.push(LOCKFILE_FILENAME.to_owned());
                        } else {
                            report.unchanged.push(LOCKFILE_FILENAME.to_owned());
                        }
                    }
                    None => {
                        StokeLockfile::for_current_version()
                            .write_to_workspace(root)
                            .map_err(map_lock_err)?;
                        report.created.push(LOCKFILE_FILENAME.to_owned());
                    }
                }
            } else {
                report.skipped.push(LOCKFILE_FILENAME.to_owned());
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            StokeLockfile::for_current_version()
                .write_to_workspace(root)
                .map_err(map_lock_err)?;
            report.created.push(LOCKFILE_FILENAME.to_owned());
        }
        Err(source) => {
            return Err(ScaffoldError::Io {
                path: lock_path.to_path_buf(),
                source,
            });
        }
    }

    // Create a local `.env` with a fresh CSPRNG `APP_KEY` and SQLite defaults so
    // `stoke migrate --force` and `stoke serve` work immediately after `stoke init`.
    // Never overwrite an existing `.env` (even when `--force` is passed) to protect secrets.
    let env_safe = resolve_non_symlink_scaffold_path(root, ".env")?;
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

enum CloudMergeOutcome {
    Updated,
    AlreadyPresent,
    Skipped,
}

fn package_json_has_dependencies(pkg_path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(pkg_path) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    ["dependencies", "devDependencies", "optionalDependencies"]
        .iter()
        .any(|section| {
            doc.get(*section)
                .and_then(serde_json::Value::as_object)
                .is_some_and(|map| !map.is_empty())
        })
}

fn merge_cloud_scripts_into_package_json(
    pkg_path: &Path,
    site_name: &str,
    frontend: ScaffoldFrontend,
) -> Result<CloudMergeOutcome, ScaffoldError> {
    let raw = std::fs::read_to_string(pkg_path).map_err(|source| ScaffoldError::Io {
        path: pkg_path.to_path_buf(),
        source,
    })?;
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(CloudMergeOutcome::Skipped);
    };
    let Some(root_obj) = doc.as_object_mut() else {
        return Ok(CloudMergeOutcome::Skipped);
    };

    let mut changed = false;
    if !root_obj.contains_key("name") {
        root_obj.insert(
            "name".to_owned(),
            serde_json::Value::String(sanitize_npm_package_name(site_name)),
        );
        changed = true;
    }

    let scripts_entry = root_obj
        .entry("scripts")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let Some(scripts_map) = scripts_entry.as_object_mut() else {
        return Ok(CloudMergeOutcome::Skipped);
    };

    let has_frontend_build_script = scripts_map
        .get("build")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|cmd| {
            let trimmed = cmd.trim();
            !trimmed.is_empty() && trimmed != "sh scripts/install-stoke.sh"
        });
    let has_dev_script = scripts_map.contains_key("dev");

    if !scripts_map.contains_key("build") && !has_dev_script && frontend == ScaffoldFrontend::None {
        scripts_map.insert(
            "build".to_owned(),
            serde_json::Value::String("sh scripts/install-stoke.sh".to_owned()),
        );
        changed = true;
    }

    if !scripts_map.contains_key("build:cloud") {
        let cloud_cmd = if has_frontend_build_script {
            "sh scripts/install-stoke.sh && npm run build"
        } else {
            "sh scripts/install-stoke.sh"
        };
        scripts_map.insert(
            "build:cloud".to_owned(),
            serde_json::Value::String(cloud_cmd.to_owned()),
        );
        changed = true;
    }

    if !scripts_map.contains_key("start") {
        scripts_map.insert(
            "start".to_owned(),
            serde_json::Value::String("./bin/stoke serve --worker".to_owned()),
        );
        changed = true;
    }

    if !changed {
        return Ok(CloudMergeOutcome::AlreadyPresent);
    }

    let mut rendered = serde_json::to_string_pretty(&doc).map_err(|err| ScaffoldError::Io {
        path: pkg_path.to_path_buf(),
        source: std::io::Error::other(format!("failed serializing package.json: {err}")),
    })?;
    rendered.push('\n');
    atomic_write_string(pkg_path, &rendered)?;
    Ok(CloudMergeOutcome::Updated)
}

fn merge_cloud_bin_ignore_into_gitignore(
    gitignore_path: &Path,
) -> Result<CloudMergeOutcome, ScaffoldError> {
    let raw = std::fs::read_to_string(gitignore_path).map_err(|source| ScaffoldError::Io {
        path: gitignore_path.to_path_buf(),
        source,
    })?;
    let already_ignored = raw.lines().any(|line| {
        matches!(
            line.trim(),
            "/bin/stoke" | "bin/stoke" | "/bin/" | "bin/" | "/bin/*" | "bin/*"
        )
    });
    if already_ignored {
        return Ok(CloudMergeOutcome::AlreadyPresent);
    }
    let mut updated = raw;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(
        "\n# Prebuilt Stoke Binary (installed during cloud build via scripts/install-stoke.sh)\n/bin/stoke\n",
    );
    atomic_write_string(gitignore_path, &updated)?;
    Ok(CloudMergeOutcome::Updated)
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

                assert!(dir.path().join("scripts/install-stoke.sh").is_file());
                assert!(dir.path().join("docs/LARAVEL_CLOUD.md").is_file());

                match frontend {
                    ScaffoldFrontend::Vite => {
                        assert!(dir.path().join("package.json").is_file());
                        assert!(!dir.path().join("package-lock.json").exists());
                        assert!(dir.path().join("vite.config.js").is_file());
                        assert!(dir.path().join("resources/css/site.css").is_file());
                        assert!(dir.path().join("resources/js/site.js").is_file());
                        assert!(dir.path().join("public/build/manifest.json").is_file());
                        assert!(dir.path().join("public/favicon.svg").is_file());
                        assert!(workspace_has_vite_frontend(dir.path()));
                    }
                    ScaffoldFrontend::None => {
                        assert!(dir.path().join("package.json").is_file());
                        assert!(dir.path().join("package-lock.json").is_file());
                        assert!(!dir.path().join("vite.config.js").exists());
                        assert!(dir.path().join("public/css/site.css").is_file());
                        assert!(dir.path().join("public/favicon.svg").is_file());
                        assert!(
                            !workspace_has_vite_frontend(dir.path()),
                            "static Cloud-ready workspace must not be misclassified as Vite"
                        );
                    }
                }

                for skill in EMBEDDED_SKILLS {
                    assert!(dir.path().join(skill.rel_path).is_file());
                }
            }
        }
    }

    #[test]
    fn init_workspace_deploy_none_omits_cloud_files_and_static_package_json() {
        let dir = TempDir::new().expect("temp dir");
        let opts = ScaffoldOptions {
            name: "Bare Static Site".to_owned(),
            preset: ScaffoldPreset::Minimal,
            frontend: ScaffoldFrontend::None,
            force: false,
        };
        init_workspace_with_deploy(dir.path(), &opts, ScaffoldDeployTarget::None)
            .expect("init bare static workspace");

        assert!(!dir.path().join("package.json").exists());
        assert!(!dir.path().join("package-lock.json").exists());
        assert!(!dir.path().join("scripts/install-stoke.sh").exists());
        assert!(!dir.path().join("docs/LARAVEL_CLOUD.md").exists());
    }

    #[test]
    fn apply_laravel_cloud_deploy_updates_existing_static_site_without_resurrecting_starter_files() {
        let dir = TempDir::new().expect("temp dir");
        let opts = ScaffoldOptions {
            name: "Workshop Docs".to_owned(),
            preset: ScaffoldPreset::Minimal,
            frontend: ScaffoldFrontend::None,
            force: false,
        };
        init_workspace_with_deploy(dir.path(), &opts, ScaffoldDeployTarget::None)
            .expect("init bare static site");

        // Simulate a real customized site where starter files were removed and `stoke.lock` was missing.
        std::fs::remove_dir_all(dir.path().join("content/collections/articles")).unwrap();
        std::fs::remove_file(dir.path().join("content/collections/pages/about.md")).unwrap();
        std::fs::remove_file(dir.path().join("stoke.lock")).unwrap();

        let report =
            apply_laravel_cloud_deploy(dir.path(), "Workshop Docs", ScaffoldFrontend::None, false)
                .expect("apply cloud deploy");

        assert!(report.created.iter().any(|p| p == "scripts/install-stoke.sh"));
        assert!(report.created.iter().any(|p| p == "docs/LARAVEL_CLOUD.md"));
        assert!(report.created.iter().any(|p| p == "package.json"));
        assert!(report.created.iter().any(|p| p == "package-lock.json"));
        assert!(report.created.iter().any(|p| p == "stoke.lock"));
        assert!(report.overwritten.iter().any(|p| p == ".gitignore"));

        // Must NOT resurrect deleted starter content or drop Vite files.
        assert!(!dir.path().join("content/collections/articles").exists());
        assert!(!dir.path().join("content/collections/pages/about.md").exists());
        assert!(!dir.path().join("vite.config.js").exists());
        assert!(!dir.path().join("resources").exists());
        assert!(!workspace_has_vite_frontend(dir.path()));

        let pkg: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(dir.path().join("package.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(pkg["name"], "workshop-docs");
        assert_eq!(pkg["scripts"]["build"], "sh scripts/install-stoke.sh");
        assert_eq!(pkg["scripts"]["build:cloud"], "sh scripts/install-stoke.sh");
        assert_eq!(pkg["scripts"]["start"], "./bin/stoke serve --worker");

        // Second pass must be completely idempotent (zero created/overwritten).
        let second =
            apply_laravel_cloud_deploy(dir.path(), "Workshop Docs", ScaffoldFrontend::None, false)
                .expect("idempotent second pass");
        assert!(second.created.is_empty(), "created: {:?}", second.created);
        assert!(
            second.overwritten.is_empty(),
            "overwritten: {:?}",
            second.overwritten
        );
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

    #[test]
    fn init_workspace_force_fails_closed_on_future_malformed_or_newer_lockfile() {
        let opts = ScaffoldOptions {
            name: "Protected Lockfile Site".to_owned(),
            preset: ScaffoldPreset::Minimal,
            frontend: ScaffoldFrontend::None,
            force: true,
        };

        // 1. Future lockfile_version: 2 must fail closed without overwriting stoke.lock.
        let dir_v2 = TempDir::new().expect("temp dir v2");
        let v2_yaml = "lockfile_version: 2\nstoke:\n  version: 2.0.0\naddons: {}\n";
        std::fs::write(dir_v2.path().join(LOCKFILE_FILENAME), v2_yaml).unwrap();
        let err = init_workspace(dir_v2.path(), &opts).expect_err("must reject v2 lockfile");
        assert!(
            err.to_string().contains("stoke upgrade --binary-only"),
            "unexpected v2 error: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(dir_v2.path().join(LOCKFILE_FILENAME)).unwrap(),
            v2_yaml
        );

        // 2. Malformed stoke.lock must fail closed without wiping locked addons.
        let dir_bad = TempDir::new().expect("temp dir bad");
        let bad_yaml = "lockfile_version: 1\nstoke: [broken\n";
        std::fs::write(dir_bad.path().join(LOCKFILE_FILENAME), bad_yaml).unwrap();
        assert!(init_workspace(dir_bad.path(), &opts).is_err());
        assert_eq!(
            std::fs::read_to_string(dir_bad.path().join(LOCKFILE_FILENAME)).unwrap(),
            bad_yaml
        );

        // 3. Newer pinned Stoke version must fail closed without downgrading stoke.lock.
        let dir_newer = TempDir::new().expect("temp dir newer");
        let newer_yaml = StokeLockfile::for_version("9.9.9")
            .unwrap()
            .to_yaml()
            .unwrap();
        std::fs::write(dir_newer.path().join(LOCKFILE_FILENAME), &newer_yaml).unwrap();
        let err = init_workspace(dir_newer.path(), &opts).expect_err("must reject newer site");
        assert!(
            err.to_string().contains("newer than the installed binary"),
            "unexpected newer error: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(dir_newer.path().join(LOCKFILE_FILENAME)).unwrap(),
            newer_yaml
        );
    }
}
