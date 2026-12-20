//! `stoke skills:sync [--check] [--no-overwrite] [--path <DIR>]` console command (`T3.8`).
//!
//! Refreshes the 6 Stoke-managed `.agents/skills/stoke-*/SKILL.md` files from the compiled binary
//! after CMS upgrades while leaving user-authored skills completely untouched.

use std::path::PathBuf;

use laravel::console::{Console, clap};
use laravel::time::{Span, ToSpan};
use stoke_core::scaffold::skills::sync_skills;

/// CLI command synchronizing Stoke's 6 embedded Agent Skills into `.agents/skills/`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "skills:sync",
    alias = "stoke:skills:sync",
    about = "Synchronize Stoke's 6 embedded Agent Skills into .agents/skills/"
)]
pub struct SkillsSyncCommand {
    /// Check whether skills are up to date without writing files (exits 1 if changes are needed).
    #[arg(long)]
    pub check: bool,

    /// Preserve existing skill files instead of updating outdated Stoke-managed skills.
    #[arg(long)]
    pub no_overwrite: bool,

    /// Explicit force flag accepted for symmetry with `stoke init --force` (enabled by default).
    #[arg(long)]
    pub force: bool,

    /// Optional workspace root override (defaults to the current working directory).
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[laravel::console::command(isolated, isolated_exit_code = 1)]
impl SkillsSyncCommand {
    fn isolatable_id(&self) -> String {
        let target = self
            .path
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let digest = blake3::hash(target.to_string_lossy().as_bytes()).to_hex();
        digest[..16].to_owned()
    }

    fn isolation_lock_expires_at(&self) -> Span {
        5.minutes()
    }

    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let target_root = match self.path {
            Some(dir) => dir,
            None => std::env::current_dir().map_err(|err| {
                std::io::Error::other(format!("failed to determine current directory: {err}"))
            })?,
        };

        let overwrite_existing = self.force || !self.no_overwrite;
        let report = match sync_skills(&target_root, overwrite_existing, self.check) {
            Ok(r) => r,
            Err(err) => {
                console.error(format!("stoke skills:sync failed: {err}"));
                return Ok(1);
            }
        };

        if self.check {
            if report.has_changes() {
                console.error(format!(
                    "Stoke Agent Skills are out of date ({} missing, {} outdated). Run `stoke skills:sync` to update.",
                    report.created.len(),
                    report.overwritten.len()
                ));
                return Ok(1);
            }
            console.info(format!(
                "All {} Stoke Agent Skills are up to date.",
                report.unchanged.len()
            ));
            return Ok(0);
        }

        console.info(format!(
            "Synced Stoke Agent Skills at {}: {} created, {} updated, {} unchanged, {} skipped.",
            target_root.display(),
            report.created.len(),
            report.overwritten.len(),
            report.unchanged.len(),
            report.skipped.len()
        ));
        Ok(0)
    }
}
