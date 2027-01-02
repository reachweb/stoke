//! `stoke init [--name "My Site"] [--preset minimal|editorial|agency] [--frontend vite|none] [--force] [--path <DIR>]`
//! console command (`T3.7`).
//!
//! Non-destructively scaffolds a Stoke CMS workspace (config, starter Blueprints, Fieldsets,
//! Blocks, sample content, MiniJinja templates, optional Vite+ + Tailwind CSS v4 frontend
//! kickstart with pre-compiled starter bundle, `.mcp.json`, `AGENTS.md`, `CLAUDE.md`, and all
//! 6 embedded Agent Skills) and automatically runs `stoke validate` at the end to prove the
//! freshly initialized workspace passes with 0 errors.

use std::path::PathBuf;

use laravel::console::{Console, clap};
use stoke_core::config::StokeConfig;
use stoke_core::scaffold::{
    ScaffoldDeployTarget, ScaffoldFrontend, ScaffoldOptions, ScaffoldPreset,
    apply_laravel_cloud_deploy, init_workspace_with_deploy, workspace_has_vite_frontend,
};

use crate::console::validate::run_workspace_validation;

/// CLI command scaffolding a fresh Stoke CMS site workspace.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "init",
    alias = "stoke:init",
    about = "Scaffold a Stoke CMS workspace with starter Blueprints, Vite+ + Tailwind v4 templates, and AI Agent Skills"
)]
pub struct InitCommand {
    /// Site display name written into config/stoke.yaml, globals, homepage, and AGENTS.md.
    #[arg(long)]
    pub name: Option<String>,

    /// Starter preset (minimal, editorial, or agency).
    #[arg(long, default_value = "minimal")]
    pub preset: String,

    /// Public frontend toolchain (vite for Vite+ + Tailwind CSS v4 + vanilla JS, or none for static CSS).
    #[arg(long)]
    pub frontend: Option<String>,

    /// Deployment target scaffolding (`laravel-cloud` by default, or `none` to omit cloud helpers).
    #[arg(long, value_name = "TARGET")]
    pub deploy: Option<String>,

    /// Overwrite existing files instead of preserving them.
    #[arg(long)]
    pub force: bool,

    /// Optional target directory (defaults to the current working directory).
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[laravel::console::command]
impl InitCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let preset: ScaffoldPreset = match self.preset.parse() {
            Ok(p) => p,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let explicit_frontend: Option<ScaffoldFrontend> = match self.frontend.as_deref() {
            Some(raw) => match raw.parse() {
                Ok(f) => Some(f),
                Err(err) => {
                    console.error(err);
                    return Ok(1);
                }
            },
            None => None,
        };

        let explicit_deploy: Option<ScaffoldDeployTarget> = match self.deploy.as_deref() {
            Some(raw) => match raw.parse() {
                Ok(target) => Some(target),
                Err(err) => {
                    console.error(err);
                    return Ok(1);
                }
            },
            None => None,
        };
        let deploy = explicit_deploy.unwrap_or_default();

        let target_root = match self.path {
            Some(dir) => dir,
            None => std::env::current_dir().map_err(|err| {
                std::io::Error::other(format!("failed to determine current directory: {err}"))
            })?,
        };

        // When adding `--deploy laravel-cloud` to an existing Stoke workspace (`config/stoke.yaml`
        // already present) without `--force`, apply only the Laravel Cloud deployment files instead
        // of running the full starter scaffold (which would resurrect deleted content or drop Vite
        // files into a static-CSS site).
        let is_existing_workspace = target_root.join("config/stoke.yaml").is_file();
        if explicit_deploy == Some(ScaffoldDeployTarget::LaravelCloud)
            && is_existing_workspace
            && !self.force
        {
            let site_name = match self.name {
                Some(explicit) => explicit,
                None => StokeConfig::load_from_file_or_default(target_root.join("config/stoke.yaml"))
                    .ok()
                    .map(|cfg| cfg.brand.name)
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| "My Stoke Site".to_owned()),
            };
            let frontend = explicit_frontend.unwrap_or_else(|| {
                if workspace_has_vite_frontend(&target_root) {
                    ScaffoldFrontend::Vite
                } else {
                    ScaffoldFrontend::None
                }
            });

            let report = match apply_laravel_cloud_deploy(&target_root, &site_name, frontend, false)
            {
                Ok(r) => r,
                Err(err) => {
                    console.error(format!("stoke init --deploy laravel-cloud failed: {err}"));
                    return Ok(1);
                }
            };

            console.info(format!(
                "Added Laravel Cloud deployment files to existing Stoke workspace '{}' (frontend: {}) at {}",
                site_name,
                frontend,
                target_root.display()
            ));
            console.line(format!(
                "Files: {} created, {} updated, {} unchanged, {} skipped",
                report.created.len(),
                report.overwritten.len(),
                report.unchanged.len(),
                report.skipped.len()
            ));
            let pkg_skipped = report.skipped.iter().any(|p| p == "package.json");
            let gitignore_skipped = report.skipped.iter().any(|p| p == ".gitignore");
            if pkg_skipped || gitignore_skipped {
                console.warn(
                    "Laravel Cloud files created (`scripts/install-stoke.sh`, `docs/LARAVEL_CLOUD.md`), but existing `package.json` or `.gitignore` could not be auto-updated. Ensure `package.json` defines `\"build:cloud\"` and `.gitignore` excludes `/bin/stoke`.",
                );
            } else {
                console.info(
                    "Laravel Cloud scaffolding ready (`scripts/install-stoke.sh`, root `package.json`, `docs/LARAVEL_CLOUD.md`).",
                );
            }

            let validation = run_workspace_validation(&target_root, false, false).await;
            if validation.valid {
                console.info(format!(
                    "Automatic stoke validate PASSED ({} routes checked, 0 errors, {} warnings).",
                    validation.checked_routes, validation.warning_count
                ));
                return Ok(0);
            }
            console.error(format!(
                "Automatic stoke validate FAILED ({} errors, {} warnings):",
                validation.error_count, validation.warning_count
            ));
            for diag in &validation.diagnostics {
                console.error(format!(
                    "  [{:?}] {} ({}): {}",
                    diag.severity, diag.file, diag.rule, diag.message
                ));
            }
            return Ok(1);
        }

        let options = ScaffoldOptions {
            name: self.name.unwrap_or_else(|| "My Stoke Site".to_owned()),
            preset,
            frontend: explicit_frontend.unwrap_or_default(),
            force: self.force,
        };

        let report = match init_workspace_with_deploy(&target_root, &options, deploy) {
            Ok(r) => r,
            Err(err) => {
                console.error(format!("stoke init failed: {err}"));
                return Ok(1);
            }
        };

        console.info(format!(
            "Initialized Stoke workspace '{}' (preset: {}, frontend: {}) at {}",
            options.name,
            options.preset,
            options.frontend,
            target_root.display()
        ));
        console.line(format!(
            "Files: {} created, {} overwritten, {} unchanged, {} skipped",
            report.created.len(),
            report.overwritten.len(),
            report.unchanged.len(),
            report.skipped.len()
        ));
        if deploy == ScaffoldDeployTarget::LaravelCloud {
            let pkg_skipped = report.skipped.iter().any(|p| p == "package.json");
            let gitignore_skipped = report.skipped.iter().any(|p| p == ".gitignore");
            if pkg_skipped || gitignore_skipped {
                console.warn(
                    "Laravel Cloud files created (`scripts/install-stoke.sh`, `docs/LARAVEL_CLOUD.md`), but existing `package.json` or `.gitignore` could not be auto-updated. Ensure `package.json` defines `\"build:cloud\"` and `.gitignore` excludes `/bin/stoke`.",
                );
            } else {
                console.info(
                    "Laravel Cloud scaffolding ready (`scripts/install-stoke.sh`, `build:cloud`, `docs/LARAVEL_CLOUD.md`).",
                );
            }
        }
        if options.frontend == ScaffoldFrontend::Vite {
            console.info(
                "Frontend kickstart ready: run `stoke serve` immediately with the prebuilt starter bundle, or `npm install && stoke dev` for live Vite+ + Tailwind CSS v4 HMR.",
            );
            warn_if_unsupported_node_for_vite(console);
        }

        // Automatically run `stoke validate` at the end of `stoke init` (`T3.7`).
        let validation = run_workspace_validation(&target_root, false, false).await;
        if validation.valid {
            console.info(format!(
                "Automatic stoke validate PASSED ({} routes checked, 0 errors, {} warnings).",
                validation.checked_routes, validation.warning_count
            ));
            Ok(0)
        } else {
            console.error(format!(
                "Automatic stoke validate FAILED ({} errors, {} warnings):",
                validation.error_count, validation.warning_count
            ));
            for diag in &validation.diagnostics {
                console.error(format!(
                    "  [{:?}] {} ({}): {}",
                    diag.severity, diag.file, diag.rule, diag.message
                ));
            }
            Ok(1)
        }
    }
}

/// Checks whether a parsed Node.js version string (such as `"v22.18.0"`) satisfies the Vite+
/// starter toolchain requirement (`^22.18.0 || ^24.11.0 || >=26.0.0`).
pub(crate) fn check_node_version_for_vite(raw_version: &str) -> Result<semver::Version, String> {
    let trimmed = raw_version.trim().trim_start_matches(['v', 'V']);
    let version = semver::Version::parse(trimmed)
        .map_err(|_| format!("could not parse Node.js version '{raw_version}'"))?;
    let supported = (version.major == 22 && version.minor >= 18)
        || (version.major == 24 && version.minor >= 11)
        || version.major >= 26;
    if supported {
        Ok(version)
    } else {
        Err(format!(
            "Detected Node.js v{version}, but the Vite+ frontend starter requires Node.js ^22.18.0 || ^24.11.0 || >=26.0.0. Upgrade Node.js before running `npm install`, or re-run with `--frontend none` for static CSS."
        ))
    }
}

/// Emits a non-fatal warning when the local `node` binary is missing or older than the Vite+
/// starter requirement (`^22.18.0 || ^24.11.0 || >=26.0.0`).
pub(crate) fn warn_if_unsupported_node_for_vite(console: &mut Console) {
    match std::process::Command::new("node").arg("--version").output() {
        Ok(out) if out.status.success() => {
            let raw = String::from_utf8_lossy(&out.stdout);
            if let Err(warning) = check_node_version_for_vite(&raw) {
                console.warn(warning);
            }
        }
        _ => {
            console.warn(
                "Node.js was not found on PATH. The prebuilt starter bundle works immediately with `stoke serve`, but running `npm install` / `stoke dev` requires Node.js ^22.18.0 || ^24.11.0 || >=26.0.0.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_version_check_accepts_supported_vite_plus_releases_and_warns_on_older_ones() {
        assert!(check_node_version_for_vite("v22.18.0\n").is_ok());
        assert!(check_node_version_for_vite("v22.21.3").is_ok());
        assert!(check_node_version_for_vite("v24.11.0").is_ok());
        assert!(check_node_version_for_vite("v26.0.0").is_ok());

        let warn_22_14 = check_node_version_for_vite("v22.14.0\n").unwrap_err();
        assert!(warn_22_14.contains("v22.14.0"));
        assert!(warn_22_14.contains("^22.18.0"));
        assert!(check_node_version_for_vite("v20.19.0").is_err());
        assert!(check_node_version_for_vite("v23.7.0").is_err());
        assert!(check_node_version_for_vite("v24.10.0").is_err());
    }
}
