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
use stoke_core::scaffold::{ScaffoldFrontend, ScaffoldOptions, ScaffoldPreset, init_workspace};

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
    #[arg(long, default_value = "My Stoke Site")]
    pub name: String,

    /// Starter preset (minimal, editorial, or agency).
    #[arg(long, default_value = "minimal")]
    pub preset: String,

    /// Public frontend toolchain (vite for Vite+ + Tailwind CSS v4 + vanilla JS, or none for static CSS).
    #[arg(long, default_value = "vite")]
    pub frontend: String,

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

        let frontend: ScaffoldFrontend = match self.frontend.parse() {
            Ok(f) => f,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let target_root = match self.path {
            Some(dir) => dir,
            None => std::env::current_dir().map_err(|err| {
                std::io::Error::other(format!("failed to determine current directory: {err}"))
            })?,
        };

        let options = ScaffoldOptions {
            name: self.name,
            preset,
            frontend,
            force: self.force,
        };

        let report = match init_workspace(&target_root, &options) {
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
        if options.frontend == ScaffoldFrontend::Vite {
            console.info(
                "Frontend kickstart ready: run `stoke serve` immediately with the prebuilt starter bundle, or `npm install && stoke dev` for live Vite+ + Tailwind CSS v4 HMR.",
            );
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
