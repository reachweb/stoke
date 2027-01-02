//! Read-only workspace compatibility, Control Panel override, and `.env` hygiene checks
//! reported by `stoke upgrade`.
//!
//! Never reads or logs secret values from `.env` (only inspects presence or non-secret operational
//! settings like `APP_URL`, `BROADCAST_CONNECTION`, `REVERB_APP_ALLOWED_ORIGINS`, and `APP_LOCALE`).

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use stoke_core::config::StokeConfig;
use stoke_core::lockfile::StokeLockfile;

use crate::console::serve::parse_env_bool;
use crate::console::workspace_db::{parse_dotenv_file, paths_match};
use crate::embedded_cp;

/// Severity level for an upgrade advisory check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdvisorySeverity {
    /// Action strongly recommended to avoid stale overrides, security gaps, or broken assets.
    Warning,
    /// Informational upgrade tip or new feature recommendation.
    Info,
}

/// Structured read-only advisory emitted by `stoke upgrade`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeAdvisory {
    /// Advisory severity (`warning` or `info`).
    pub severity: AdvisorySeverity,
    /// Stable machine-readable diagnostic code.
    pub code: String,
    /// Optional workspace-relative path related to this advisory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Human-readable explanation.
    pub message: String,
    /// Actionable next step for the operator.
    pub hint: String,
}

/// Runs all read-only workspace compatibility, CP override, `.env`, and hygiene checks.
#[must_use]
pub fn run_compatibility_checks(
    root: &Path,
    config: &StokeConfig,
    is_git_repo: bool,
) -> Vec<UpgradeAdvisory> {
    let mut advisories = Vec::new();
    let is_stoke_source_repo = is_stoke_cms_source_repo(root);

    check_cp_overrides(root, is_stoke_source_repo, &mut advisories);
    check_dotenv_hygiene(root, config, &mut advisories);
    check_gitignore_hygiene(root, is_git_repo, &mut advisories);
    check_compose_worker_queues(root, &mut advisories);
    check_public_frontend_build(root, &mut advisories);
    check_public_templates_for_cp_leakage(root, &mut advisories);

    advisories
}

/// Detects when `root` is the Stoke CMS source repository itself so CP development builds in
/// `public/vendor/stoke-cp/` and `resources/views/app.html` don't trigger false-positive site
/// override warnings.
fn is_stoke_cms_source_repo(root: &Path) -> bool {
    root.join("src/embedded_cp.rs").is_file()
        && root.join("crates/stoke-core/Cargo.toml").is_file()
}

fn check_cp_overrides(
    root: &Path,
    is_stoke_source_repo: bool,
    out: &mut Vec<UpgradeAdvisory>,
) {
    let cp_hot = root.join("public").join(embedded_cp::CP_HOT_REL_PATH);
    if !is_stoke_source_repo && cp_hot.is_file() {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "stale_cp_hot_file".to_owned(),
            path: Some(format!("public/{}", embedded_cp::CP_HOT_REL_PATH)),
            message: "Found stale Control Panel Vite HMR hot file on disk.".to_owned(),
            hint: "Delete `public/vendor/stoke-cp/hot` unless you are actively running a local Control Panel Vite dev server.".to_owned(),
        });
    }

    if is_stoke_source_repo {
        return;
    }

    let cp_dir = root.join("public").join(embedded_cp::CP_BUILD_SUBDIR);
    let vite_manifest = cp_dir.join(".vite/manifest.json");
    let root_manifest = cp_dir.join("manifest.json");
    let on_disk_manifest = if vite_manifest.is_file() {
        Some(vite_manifest)
    } else if root_manifest.is_file() {
        Some(root_manifest)
    } else {
        None
    };

    if let Some(manifest_path) = on_disk_manifest {
        let on_disk_hash = fs::read_to_string(&manifest_path)
            .ok()
            .map(|raw| blake3::hash(raw.as_bytes()).to_hex()[..16].to_owned());
        let embedded_hash = embedded_cp::manifest_hash();
        let differs = match (on_disk_hash.as_deref(), embedded_hash) {
            (Some(disk), Some(embedded)) => disk != embedded,
            _ => true,
        };
        let message = if differs {
            format!(
                "On-disk `public/vendor/stoke-cp/` overrides the Control Panel embedded in Stoke v{} (manifest differs from the installed binary).",
                env!("CARGO_PKG_VERSION")
            )
        } else {
            format!(
                "On-disk `public/vendor/stoke-cp/` overrides the Control Panel embedded in Stoke v{}.",
                env!("CARGO_PKG_VERSION")
            )
        };
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "stale_cp_override".to_owned(),
            path: Some("public/vendor/stoke-cp".to_owned()),
            message,
            hint: "Remove `public/vendor/stoke-cp/` so Stoke serves the Control Panel compiled into the binary, or rebuild your custom CP override.".to_owned(),
        });
    }

    if root.join("resources/views/app.html").is_file() {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "custom_cp_shell_override".to_owned(),
            path: Some("resources/views/app.html".to_owned()),
            message: "On-disk `resources/views/app.html` overrides the embedded Control Panel Inertia root shell.".to_owned(),
            hint: "Verify `resources/views/app.html` stays compatible with this Stoke release, or remove it to use the embedded shell.".to_owned(),
        });
    }
}

fn check_dotenv_hygiene(root: &Path, config: &StokeConfig, out: &mut Vec<UpgradeAdvisory>) {
    let env_path = root.join(".env");
    let has_dotenv = env_path.is_file();
    let use_process_env = std::env::current_dir()
        .ok()
        .is_some_and(|cwd| paths_match(root, &cwd));

    if !has_dotenv && !use_process_env {
        return;
    }
    let dotenv = if has_dotenv {
        parse_dotenv_file(&env_path)
    } else {
        std::collections::HashMap::new()
    };

    // Process environment takes precedence over `.env` ONLY for the current workspace (avoiding
    // caller env leakage into `--path <OTHER_DIR>` checks).
    let resolve_env = |key: &str| -> Option<String> {
        if use_process_env
            && let Ok(val) = std::env::var(key)
        {
            return Some(val);
        }
        dotenv.get(key).cloned()
    };

    if has_dotenv {
        let app_key_present = resolve_env("APP_KEY").is_some_and(|v| !v.trim().is_empty());
        if !app_key_present {
            out.push(UpgradeAdvisory {
                severity: AdvisorySeverity::Warning,
                code: "missing_app_key".to_owned(),
                path: Some(".env".to_owned()),
                message: "`APP_KEY` is empty or missing in `.env`.".to_owned(),
                hint: "Run `stoke key:generate` before starting `stoke serve`.".to_owned(),
            });
        }

        if !dotenv.contains_key("APP_LOCALE") {
            out.push(UpgradeAdvisory {
                severity: AdvisorySeverity::Info,
                code: "missing_app_locale".to_owned(),
                path: Some(".env".to_owned()),
                message: "`APP_LOCALE` is not set in `.env` (defaults to `en`).".to_owned(),
                hint: "Add `APP_LOCALE=en` and `APP_FALLBACK_LOCALE=en` to `.env` if you use `laravel::lang` or multi-site `__(...)` translations.".to_owned(),
            });
        }
    }

    let is_laravel_cloud = resolve_env("LARAVEL_CLOUD")
        .as_deref()
        .and_then(parse_env_bool)
        .unwrap_or(false);

    if !is_laravel_cloud
        && let Some(app_url) = resolve_env("APP_URL")
        && app_url.trim().to_ascii_lowercase().starts_with("https://")
        && resolve_env("STOKE_TRUSTED_PROXIES").is_none_or(|v| v.trim().is_empty())
    {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Info,
            code: "https_without_trusted_proxies".to_owned(),
            path: has_dotenv.then(|| ".env".to_owned()),
            message: "`APP_URL` uses `https://` while `STOKE_TRUSTED_PROXIES` is unset.".to_owned(),
            hint: "If Stoke runs behind Caddy, Nginx, or Laravel Herd TLS, set `STOKE_TRUSTED_PROXIES=127.0.0.1` (or your proxy CIDR) so redirects and Inertia history encryption work over HTTPS.".to_owned(),
        });
    }

    if resolve_env("BROADCAST_CONNECTION")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("reverb"))
        && resolve_env("REVERB_APP_ALLOWED_ORIGINS").is_some_and(|v| v.trim() == "*")
    {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "reverb_wildcard_origin".to_owned(),
            path: has_dotenv.then(|| ".env".to_owned()),
            message: "`REVERB_APP_ALLOWED_ORIGINS=*` is ignored by Stoke's `ReverbHardeningMiddleware`.".to_owned(),
            hint: "Set `REVERB_APP_ALLOWED_ORIGINS` (or `STOKE_REVERB_ALLOWED_ORIGINS`) to your explicit Control Panel origin(s).".to_owned(),
        });
    }

    let embedded_worker_enabled = resolve_env("STOKE_EMBEDDED_WORKER")
        .as_deref()
        .and_then(parse_env_bool)
        .unwrap_or(false);
    if embedded_worker_enabled
        && resolve_env("QUEUE_CONNECTION")
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "sync" | "discard"))
    {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Info,
            code: "embedded_worker_with_sync_queue".to_owned(),
            path: has_dotenv.then(|| ".env".to_owned()),
            message: "`STOKE_EMBEDDED_WORKER=true` is set alongside `QUEUE_CONNECTION=sync` (or `discard`), so the embedded queue worker will be skipped.".to_owned(),
            hint: "Set `QUEUE_CONNECTION=database` (or `cloud` with Laravel Cloud Managed Queues) to process background jobs asynchronously.".to_owned(),
        });
    }

    let ai_enabled = config.ai.enabled
        || resolve_env("STOKE_AI_ENABLED")
            .as_deref()
            .and_then(parse_env_bool)
            .unwrap_or(false);
    if ai_enabled {
        let has_any_provider_key = [
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GEMINI_API_KEY",
            "LARAVEL_CLOUD_MODEL_GATEWAY_API_KEY",
            "TYPESAFE_API_KEY",
            "ELEVENLABS_API_KEY",
            "XAI_API_KEY",
            "OLLAMA_URL",
        ]
        .iter()
        .any(|key| resolve_env(key).is_some_and(|v| !v.trim().is_empty()));
        if !has_any_provider_key {
            out.push(UpgradeAdvisory {
                severity: AdvisorySeverity::Info,
                code: "ai_enabled_without_provider_credentials".to_owned(),
                path: has_dotenv.then(|| ".env".to_owned()),
                message: "Built-in AI is enabled but no AI provider API key or `OLLAMA_URL` was detected in `.env` or environment.".to_owned(),
                hint: "Run `stoke ai:status` to verify provider readiness and configure your provider credentials.".to_owned(),
            });
        }
    }
}

fn check_gitignore_hygiene(root: &Path, is_git_repo: bool, out: &mut Vec<UpgradeAdvisory>) {
    if !is_git_repo {
        return;
    }
    let gitignore_path = root.join(".gitignore");
    let Ok(contents) = fs::read_to_string(&gitignore_path) else {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "missing_gitignore".to_owned(),
            path: Some(".gitignore".to_owned()),
            message: "Git repository has no `.gitignore` file.".to_owned(),
            hint: "Add a `.gitignore` excluding `.env`, `storage/stoke.sqlite*`, `storage/backups/`, and `public/hot`.".to_owned(),
        });
        return;
    };

    let has_env_ignore = contents.lines().any(|line| {
        let trimmed = line.trim();
        matches!(trimmed, ".env" | "/.env" | ".env*" | "/.env*" | "**/.env")
    });
    if root.join(".env").is_file() && !has_env_ignore {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "dotenv_not_gitignored".to_owned(),
            path: Some(".gitignore".to_owned()),
            message: "`.env` exists in this Git repository without a matching `.env` entry in `.gitignore`.".to_owned(),
            hint: "Add `.env` to `.gitignore` so secrets (`APP_KEY`, provider API keys) are never committed.".to_owned(),
        });
    }

    let has_backups_ignore = contents.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            "storage/backups"
                | "/storage/backups"
                | "storage/backups/"
                | "/storage/backups/"
                | "storage/backups/*"
                | "/storage/backups/*"
                | "storage"
                | "/storage"
                | "storage/"
                | "/storage/"
                | "storage/*"
                | "/storage/*"
        )
    });
    if !has_backups_ignore {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "backups_not_gitignored".to_owned(),
            path: Some(".gitignore".to_owned()),
            message: "`storage/backups/` is not excluded in `.gitignore`.".to_owned(),
            hint: "Add `/storage/backups/` to `.gitignore` so pre-migration SQLite backups written by `stoke upgrade` are never committed to Git.".to_owned(),
        });
    }

    let mut lockfile_ignored = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if matches!(
            trimmed,
            "stoke.lock" | "/stoke.lock" | "**/stoke.lock" | "*.lock" | "/*.lock" | "**/*.lock"
        ) {
            lockfile_ignored = true;
        } else if matches!(trimmed, "!stoke.lock" | "!/stoke.lock" | "!**/stoke.lock") {
            lockfile_ignored = false;
        }
    }
    if lockfile_ignored {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "lockfile_gitignored".to_owned(),
            path: Some(".gitignore".to_owned()),
            message: "`stoke.lock` is excluded by `.gitignore`.".to_owned(),
            hint: "Remove `stoke.lock` from `.gitignore` (or add `!stoke.lock`) so every environment commits and tracks the site's Stoke version and locked addons.".to_owned(),
        });
    }
}

/// Evaluates `stoke.lock` version constraints and locked addon compatibility against
/// `target_version`, returning non-blocking advisories for `stoke upgrade`.
#[must_use]
pub fn run_lockfile_compatibility_checks(
    lockfile: Option<&StokeLockfile>,
    target_version: &str,
) -> Vec<UpgradeAdvisory> {
    let Some(lock) = lockfile else {
        return Vec::new();
    };

    let mut out = Vec::new();

    if let Some(ref constraint) = lock.stoke.constraint
        && lock
            .satisfies_stoke_constraint(target_version)
            .is_ok_and(|ok| !ok)
    {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "lockfile_constraint_mismatch".to_owned(),
            path: Some("stoke.lock".to_owned()),
            message: format!(
                "Stoke v{target_version} does not satisfy `stoke.constraint` ('{constraint}') in `stoke.lock`."
            ),
            hint: "Update `stoke.constraint` in `stoke.lock` if this upgrade is intentional, or install a matching Stoke release.".to_owned(),
        });
    }

    if let Ok(issues) = lock.incompatible_addons_for(target_version) {
        for issue in issues {
            out.push(UpgradeAdvisory {
                severity: AdvisorySeverity::Warning,
                code: "addon_stoke_version_incompatible".to_owned(),
                path: Some("stoke.lock".to_owned()),
                message: format!(
                    "Locked addon '{}' v{} requires Stoke {}, which is incompatible with Stoke v{}.",
                    issue.addon, issue.addon_version, issue.required_stoke, issue.target_stoke
                ),
                hint: format!(
                    "Update addon '{}' to a release supporting Stoke v{} before deploying.",
                    issue.addon, issue.target_stoke
                ),
            });
        }
    }

    out
}

fn check_compose_worker_queues(root: &Path, out: &mut Vec<UpgradeAdvisory>) {
    for rel in ["docker-compose.yml", "compose.yml"] {
        let path = root.join(rel);
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        if contents.contains("queue:work")
            && !contents.contains("serve --worker")
            && (!contents.contains("mail")
                || !contents.contains("webhooks")
                || !contents.contains("ai")
                || !contents.contains("git"))
        {
            out.push(UpgradeAdvisory {
                severity: AdvisorySeverity::Info,
                code: "outdated_worker_queues".to_owned(),
                path: Some(rel.to_owned()),
                message: format!(
                    "`{rel}` runs `queue:work` without subscribing to all Stoke queues (`default,mail,workflows,webhooks,ai,git`)."
                ),
                hint: "Update worker commands to `stoke queue:work --queue=default,workflows,webhooks,mail,ai,git` (or use `stoke serve --worker` for single-container setups) so scheduled publishes, form emails, webhooks, background AI, and Git sync jobs all drain.".to_owned(),
            });
        }
    }
}

fn check_public_frontend_build(root: &Path, out: &mut Vec<UpgradeAdvisory>) {
    if !stoke_core::scaffold::workspace_has_vite_frontend(root) {
        return;
    }
    let has_manifest = root.join("public/build/manifest.json").is_file()
        || root.join("public/build/.vite/manifest.json").is_file();
    if !has_manifest {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "missing_frontend_build".to_owned(),
            path: Some("public/build/manifest.json".to_owned()),
            message: "Site has `package.json` but no compiled `public/build/manifest.json`.".to_owned(),
            hint: "Run `npm install && npm run build` (or `stoke dev` locally) so `{{ vite(...) }}` resolves production assets.".to_owned(),
        });
    }
}

fn check_public_templates_for_cp_leakage(root: &Path, out: &mut Vec<UpgradeAdvisory>) {
    let base_layout = root.join("templates/layouts/base.html");
    if let Ok(contents) = fs::read_to_string(&base_layout)
        && contents.contains("/vendor/stoke-cp/")
    {
        out.push(UpgradeAdvisory {
            severity: AdvisorySeverity::Warning,
            code: "public_template_references_cp_assets".to_owned(),
            path: Some("templates/layouts/base.html".to_owned()),
            message: "Public layout `templates/layouts/base.html` references Control Panel assets under `/vendor/stoke-cp/`.".to_owned(),
            hint: "Keep public templates isolated from Control Panel React/Inertia bundles; use `{{ vite(...) }}` or `{{ asset(...) }}` instead.".to_owned(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn compatibility_checks_detect_stale_cp_overrides_env_and_build_issues() {
        let dir = TempDir::new().expect("temp dir");
        fs::create_dir_all(dir.path().join("public/vendor/stoke-cp")).unwrap();
        fs::write(
            dir.path().join("public/vendor/stoke-cp/manifest.json"),
            r#"{"resources/js/app.tsx":{"file":"assets/old.js"}}"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("public/vendor/stoke-cp/hot"),
            "http://127.0.0.1:5173\n",
        )
        .unwrap();
        fs::create_dir_all(dir.path().join("resources/views")).unwrap();
        fs::write(dir.path().join("resources/views/app.html"), "<html></html>").unwrap();
        fs::write(
            dir.path().join(".env"),
            "APP_URL=https://site.example.com\nBROADCAST_CONNECTION=reverb\nREVERB_APP_ALLOWED_ORIGINS=*\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"build":"vp build"}}"#,
        )
        .unwrap();
        fs::write(
            dir.path().join("docker-compose.yml"),
            "command: [\"queue:work\", \"--queue=default\"]\n",
        )
        .unwrap();

        let config = StokeConfig::default();
        let advisories = run_compatibility_checks(dir.path(), &config, true);
        let codes: Vec<&str> = advisories.iter().map(|a| a.code.as_str()).collect();

        assert!(codes.contains(&"stale_cp_override"), "codes: {codes:?}");
        assert!(codes.contains(&"stale_cp_hot_file"), "codes: {codes:?}");
        assert!(
            codes.contains(&"custom_cp_shell_override"),
            "codes: {codes:?}"
        );
        assert!(codes.contains(&"missing_app_key"), "codes: {codes:?}");
        assert!(codes.contains(&"missing_app_locale"), "codes: {codes:?}");
        assert!(
            codes.contains(&"https_without_trusted_proxies"),
            "codes: {codes:?}"
        );
        assert!(codes.contains(&"reverb_wildcard_origin"), "codes: {codes:?}");
        assert!(codes.contains(&"missing_gitignore"), "codes: {codes:?}");
        assert!(codes.contains(&"outdated_worker_queues"), "codes: {codes:?}");
        assert!(codes.contains(&"missing_frontend_build"), "codes: {codes:?}");

        // Existing `.gitignore` without `/storage/backups/` warns; adding `/storage/backups/` clears it.
        fs::write(dir.path().join(".gitignore"), ".env\n/storage/cache/\n").unwrap();
        let warn_codes: Vec<String> = run_compatibility_checks(dir.path(), &config, true)
            .into_iter()
            .map(|a| a.code)
            .collect();
        assert!(
            warn_codes.iter().any(|c| c == "backups_not_gitignored"),
            "warn_codes: {warn_codes:?}"
        );
        assert!(!warn_codes.iter().any(|c| c == "dotenv_not_gitignored"));

        fs::write(
            dir.path().join(".gitignore"),
            ".env\n/storage/backups/\n/storage/cache/\n",
        )
        .unwrap();
        let clean_codes: Vec<String> = run_compatibility_checks(dir.path(), &config, true)
            .into_iter()
            .map(|a| a.code)
            .collect();
        assert!(
            !clean_codes.iter().any(|c| c == "backups_not_gitignored"),
            "clean_codes: {clean_codes:?}"
        );
    }

    #[test]
    fn gitignore_lockfile_check_respects_rule_order() {
        let dir = TempDir::new().expect("temp dir");
        let config = StokeConfig::default();

        // `!stoke.lock` BEFORE `*.lock`: Git still ignores stoke.lock -> warning expected.
        fs::write(
            dir.path().join(".gitignore"),
            ".env\n/storage/backups/\n!stoke.lock\n*.lock\n",
        )
        .unwrap();
        let codes: Vec<String> = run_compatibility_checks(dir.path(), &config, true)
            .into_iter()
            .map(|a| a.code)
            .collect();
        assert!(
            codes.iter().any(|c| c == "lockfile_gitignored"),
            "expected lockfile_gitignored when *.lock appears after !stoke.lock: {codes:?}"
        );

        // `*.lock` BEFORE `!stoke.lock`: Git tracks stoke.lock -> no warning.
        fs::write(
            dir.path().join(".gitignore"),
            ".env\n/storage/backups/\n*.lock\n!stoke.lock\n",
        )
        .unwrap();
        let codes: Vec<String> = run_compatibility_checks(dir.path(), &config, true)
            .into_iter()
            .map(|a| a.code)
            .collect();
        assert!(
            !codes.iter().any(|c| c == "lockfile_gitignored"),
            "did not expect lockfile_gitignored when !stoke.lock overrides *.lock: {codes:?}"
        );

        // `**/*.lock` overridden by `!**/stoke.lock`: no warning.
        fs::write(
            dir.path().join(".gitignore"),
            ".env\n/storage/backups/\n**/*.lock\n!**/stoke.lock\n",
        )
        .unwrap();
        let codes: Vec<String> = run_compatibility_checks(dir.path(), &config, true)
            .into_iter()
            .map(|a| a.code)
            .collect();
        assert!(
            !codes.iter().any(|c| c == "lockfile_gitignored"),
            "did not expect lockfile_gitignored when !**/stoke.lock overrides **/*.lock: {codes:?}"
        );
    }
}
