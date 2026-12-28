//! `stoke validate [--strict] [--json] [--skip-links] [--path <DIR>]` console command (`T2.8`).
//!
//! Runs [`ProjectValidator`] (YAML syntax, Blueprint/referential/asset/navigation/unused-field
//! validation, MiniJinja compilation, and missing partial/template checks) and — unless
//! `--skip-links` is passed — [`LinkChecker`] (in-memory HTML5 rendering & broken internal link,
//! missing local image, and missing `alt` attribute checks).

use std::path::{Path, PathBuf};

use laravel::console::{Console, clap};
use serde::{Deserialize, Serialize};
use stoke_core::store::ContentStore;
use stoke_core::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic, truncate_actual,
};
use stoke_templates::{
    BrokenImage, BrokenLink, LinkCheckOptions, LinkCheckReport, LinkChecker, MissingAltImage,
    ProjectValidator, SiteRouter, TemplateEngine, ValidationReport,
};

use crate::state::AppState;

/// Unified JSON & CLI validation report emitted by `stoke validate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidateCommandReport {
    /// `true` when `error_count == 0` and (`!strict || warning_count == 0`).
    pub valid: bool,
    /// Whether warnings fail validation (`--strict`).
    pub strict: bool,
    /// Total number of [`DiagnosticSeverity::Error`] diagnostics.
    pub error_count: usize,
    /// Total number of [`DiagnosticSeverity::Warning`] diagnostics.
    pub warning_count: usize,
    /// Number of public routes rendered and checked in memory (`0` if `--skip-links`).
    pub checked_routes: usize,
    /// Broken internal links discovered across rendered HTML.
    pub broken_links: Vec<BrokenLink>,
    /// Broken or missing local images discovered across rendered HTML.
    pub broken_images: Vec<BrokenImage>,
    /// `<img>` elements missing an `alt` attribute (`alt=""` is accepted).
    pub missing_alt_images: Vec<MissingAltImage>,
    /// Unified, deduplicated, deterministically sorted diagnostics across all checks.
    pub diagnostics: Vec<ValidationDiagnostic>,
}

impl ValidateCommandReport {
    /// Merges a [`ValidationReport`] and optional [`LinkCheckReport`] into a single deterministic
    /// [`ValidateCommandReport`].
    #[must_use]
    pub fn merge(
        project: ValidationReport,
        links: Option<LinkCheckReport>,
        strict: bool,
    ) -> Self {
        let mut all_diags = project.diagnostics;
        let (checked_routes, broken_links, broken_images, missing_alt_images) = match links {
            Some(link_report) => {
                all_diags.extend(link_report.diagnostics);
                (
                    link_report.checked_routes,
                    link_report.broken_links,
                    link_report.broken_images,
                    link_report.missing_alt_images,
                )
            }
            None => (0, Vec::new(), Vec::new(), Vec::new()),
        };

        let unified = ValidationReport::from_diagnostics(all_diags, strict);
        Self {
            valid: unified.valid,
            strict: unified.strict,
            error_count: unified.error_count,
            warning_count: unified.warning_count,
            checked_routes,
            broken_links,
            broken_images,
            missing_alt_images,
            diagnostics: unified.diagnostics,
        }
    }
}

/// CLI command validating Stoke blueprints, content, templates, and internal links.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "validate",
    alias = "stoke:validate",
    about = "Validate Stoke blueprints, content, templates, and internal links"
)]
pub struct ValidateCommand {
    /// Treat warnings as errors (exit code 1 when warning_count > 0).
    #[arg(long)]
    pub strict: bool,

    /// Emit machine-readable JSON only to stdout (zero non-JSON bytes on stdout).
    #[arg(long)]
    pub json: bool,

    /// Skip in-memory HTML rendering and internal link/image checks.
    #[arg(long)]
    pub skip_links: bool,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[laravel::console::command]
impl ValidateCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let report = match &self.path {
            Some(explicit_root) => {
                run_workspace_validation(explicit_root, self.strict, self.skip_links).await
            }
            None => {
                if let Ok(state) = laravel::resolve::<AppState>().await {
                    run_state_validation(&state, self.strict, self.skip_links)
                } else {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    run_workspace_validation(&cwd, self.strict, self.skip_links).await
                }
            }
        };

        if self.json {
            // Emit ONLY valid JSON to stdout — zero human prose or banners on stdout.
            let payload = serde_json::to_string_pretty(&report)
                .map_err(|err| std::io::Error::other(format!("failed to serialize report: {err}")))?;
            console.line(payload);
        } else {
            render_human_report(console, &report);
        }

        Ok(if report.valid { 0 } else { 1 })
    }
}

/// Runs static validation and optional link checking against an already-initialized [`AppState`].
#[must_use]
pub fn run_state_validation(
    state: &AppState,
    strict: bool,
    skip_links: bool,
) -> ValidateCommandReport {
    let project_report = ProjectValidator::validate_all_with_options(
        &state.content_store,
        &state.templates,
        None,
        strict,
    );

    let link_report = if skip_links {
        None
    } else {
        Some(LinkChecker::check_all_with_options(
            &state.content_store,
            &state.templates,
            Some(&state.site_router),
            None,
            &LinkCheckOptions::default(),
        ))
    };

    ValidateCommandReport::merge(project_report, link_report, strict)
}

/// Opens a Stoke workspace at `root` from disk and runs static validation and optional link
/// checking.
///
/// Even if `config/stoke.yaml` or blueprint/content YAML fails to load into a [`ContentStore`],
/// this function gracefully captures YAML syntax diagnostics, the load error diagnostic, and
/// template compilation diagnostics so `stoke validate --json` always emits valid JSON.
pub async fn run_workspace_validation(
    root: &Path,
    strict: bool,
    skip_links: bool,
) -> ValidateCommandReport {
    let templates_dir = root.join("templates");
    let templates_res = TemplateEngine::new(&templates_dir);
    let dotenv = std::sync::Arc::new(crate::console::workspace_db::parse_dotenv_file(
        &root.join(".env"),
    ));
    let env_lookup = std::sync::Arc::new(move |key: &str| {
        std::env::var(key)
            .ok()
            .or_else(|| dotenv.get(key).cloned())
    });

    match ContentStore::open_from_disk_with_env(root, env_lookup).await {
        Ok(store) => {
            let templates = match templates_res {
                Ok(engine) => engine,
                Err(err) => {
                    let report = ValidationReport::from_diagnostics(
                        vec![err.to_validation_diagnostic()],
                        strict,
                    );
                    return ValidateCommandReport::merge(report, None, strict);
                }
            };

            let project_report =
                ProjectValidator::validate_all_with_options(&store, &templates, None, strict);
            let link_report = if skip_links {
                None
            } else {
                let router = SiteRouter::new();
                Some(LinkChecker::check_all_with_options(
                    &store,
                    &templates,
                    Some(&router),
                    None,
                    &LinkCheckOptions::default(),
                ))
            };
            ValidateCommandReport::merge(project_report, link_report, strict)
        }
        Err(store_err) => {
            let mut diagnostics = ProjectValidator::validate_yaml_files(root);

            let err_text = store_err.to_string();
            let config_yaml_syntax_covered = matches!(
                store_err,
                stoke_core::store::StoreError::Config(stoke_core::config::ConfigError::YamlParse(_))
            ) && diagnostics
                .iter()
                .any(|d| d.file == "config/stoke.yaml" && d.rule == "yaml_syntax");
            if !config_yaml_syntax_covered {
                let (field_path, rule, message, fix_hint) = match &store_err {
                    stoke_core::store::StoreError::Config(
                        stoke_core::config::ConfigError::UnknownKey { key, .. },
                    ) => (
                        Some(key.clone()),
                        "unknown_config_key".to_owned(),
                        format!("Unknown configuration key '{key}' in config/stoke.yaml."),
                        "This file may have been written by a newer version of Stoke. Run `stoke upgrade --binary-only` to update Stoke, or remove the key if it is a typo.".to_owned(),
                    ),
                    _ => (
                        None,
                        "workspace_load".to_owned(),
                        format!("Failed to load Stoke workspace: {err_text}"),
                        "Fix the reported configuration, blueprint, or content error and re-run `stoke validate`.".to_owned(),
                    ),
                };
                diagnostics.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Schema,
                    file: "config/stoke.yaml".to_owned(),
                    field_path,
                    rule,
                    expected: "Valid Stoke workspace configuration, schemas, and content".to_owned(),
                    actual: truncate_actual(&err_text),
                    message,
                    fix_hint,
                });
            }

            match templates_res {
                Ok(templates) => {
                    diagnostics.extend(ProjectValidator::validate_templates_only(&templates));
                }
                Err(err) => {
                    diagnostics.push(err.to_validation_diagnostic());
                }
            }

            let report = ValidationReport::from_diagnostics(diagnostics, strict);
            ValidateCommandReport::merge(report, None, strict)
        }
    }
}

fn render_human_report(console: &mut Console, report: &ValidateCommandReport) {
    for diag in &report.diagnostics {
        let level = match diag.severity {
            DiagnosticSeverity::Error => "ERROR",
            DiagnosticSeverity::Warning => "WARN ",
        };
        let location = match diag.field_path.as_deref() {
            Some(fp) => format!("{} ({fp})", diag.file),
            None => diag.file.clone(),
        };
        console.line(format!("[{level}] [{}] {location}: {}", diag.rule, diag.message));
        if !diag.fix_hint.is_empty() {
            console.line(format!("        hint: {}", diag.fix_hint));
        }
    }

    let status = if report.valid { "PASSED" } else { "FAILED" };
    let strict_suffix = if report.strict { " (strict)" } else { "" };
    console.info(format!(
        "Stoke validation {status}{strict_suffix}: {} error(s), {} warning(s), {} route(s) checked.",
        report.error_count, report.warning_count, report.checked_routes
    ));
}

#[cfg(test)]
mod tests {
    use std::fs;

    use laravel::Application;
    use laravel::testing::prelude::*;
    use tempfile::TempDir;

    use super::*;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    fn build_cli_fixture(with_unused_field: bool, with_broken_link: bool) -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: Stoke CLI Test
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
"#,
        );

        let extra_field = if with_unused_field {
            "      - handle: unused_note\n        display: Unused Note\n        type: text\n"
        } else {
            ""
        };
        write_file(
            root,
            "blueprints/collections/pages/page.yaml",
            &format!(
                "handle: page\ntitle: Page\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n{extra_field}"
            ),
        );

        write_file(
            root,
            "content/collections/pages/collection.yaml",
            r#"
title: Pages
route: /{slug}
template: pages/show.html
default_blueprint: collections/pages/page
"#,
        );

        write_file(
            root,
            "content/collections/pages/home.md",
            r#"---
id: page_home
blueprint: collections/pages/page
slug: home
status: published
title: Home
---

Welcome home.
"#,
        );

        let link_target = if with_broken_link {
            "/missing-destination"
        } else {
            "/home"
        };
        write_file(
            root,
            "templates/pages/show.html",
            &format!(
                "<!doctype html><html><body><h1>{{{{ title }}}}</h1><a href=\"{link_target}\">Link</a></body></html>"
            ),
        );

        dir
    }

    fn test_console_app() -> Application {
        Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_commands(|commands, _| {
                commands.add::<ValidateCommand>();
            })
            .create()
    }

    #[laravel::test(app = test_console_app)]
    async fn json_output_on_clean_workspace_is_valid_json_and_exits_zero(app: Application) {
        let dir = build_cli_fixture(false, false);
        let cmd = format!("validate --json --path {}", dir.path().display());

        let result = app.command(&cmd).await;
        result.assert_successful();

        let stdout = result.output();
        assert!(
            result.error_output().is_empty(),
            "expected empty stderr in --json mode, got: {:?}",
            result.error_output()
        );
        let parsed: ValidateCommandReport =
            serde_json::from_str(stdout).expect("stdout must contain ONLY valid parseable JSON");
        assert!(parsed.valid);
        assert!(!parsed.strict);
        assert_eq!(parsed.error_count, 0);
        assert_eq!(parsed.warning_count, 0);
        assert_eq!(parsed.checked_routes, 1);
        assert!(parsed.broken_links.is_empty());
        assert!(parsed.diagnostics.is_empty());

        // Alias `stoke:validate` works identically.
        let alias_cmd = format!("stoke:validate --json --path {}", dir.path().display());
        let alias_res = app.command(&alias_cmd).await;
        alias_res.assert_successful();
        let alias_parsed: ValidateCommandReport =
            serde_json::from_str(alias_res.output()).expect("alias stdout must be pure JSON");
        assert!(alias_parsed.valid);
    }

    #[laravel::test]
    async fn defaults_to_app_state_root_when_path_is_omitted() {
        let dir = build_cli_fixture(false, false);
        let state = AppState::load_from_root(dir.path()).expect("load state");
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_services(move |services| {
                services.instance(state);
            })
            .with_commands(|commands, _| {
                commands.add::<ValidateCommand>();
            })
            .create();

        let result = app.command("validate --json").await;
        result.assert_successful();
        let parsed: ValidateCommandReport =
            serde_json::from_str(result.output()).expect("stdout must be pure JSON");
        assert!(parsed.valid);
        assert_eq!(parsed.checked_routes, 1);

        // Human-readable output writes summary to stderr via console.info.
        let human = app.command("validate").await;
        human
            .assert_successful()
            .assert_error_output_contains("Stoke validation PASSED");
    }

    #[laravel::test(app = test_console_app)]
    async fn broken_workspace_exits_one_and_reports_errors_in_json(app: Application) {
        let dir = build_cli_fixture(false, true);
        let cmd = format!("validate --json --path {}", dir.path().display());

        let result = app.command(&cmd).await;
        result.assert_exit_code(1);

        let parsed: ValidateCommandReport =
            serde_json::from_str(result.output()).expect("stdout must be pure JSON");
        assert!(!parsed.valid);
        assert_eq!(parsed.error_count, 1);
        assert_eq!(parsed.broken_links.len(), 1);
        assert_eq!(parsed.broken_links[0].resolved_uri, "/missing-destination");

        // `--skip-links` skips link checking so the broken HTML link is not checked.
        let skip_cmd = format!("validate --json --skip-links --path {}", dir.path().display());
        let skip_res = app.command(&skip_cmd).await;
        skip_res.assert_successful();
        let skip_parsed: ValidateCommandReport =
            serde_json::from_str(skip_res.output()).expect("stdout must be pure JSON");
        assert!(skip_parsed.valid);
        assert_eq!(skip_parsed.checked_routes, 0);
    }

    #[laravel::test(app = test_console_app)]
    async fn warnings_exit_zero_by_default_and_one_in_strict_mode(app: Application) {
        let dir = build_cli_fixture(true, false);

        // Non-strict mode: warnings do not fail (exit 0).
        let standard_cmd = format!("validate --json --path {}", dir.path().display());
        let standard_res = app.command(&standard_cmd).await;
        standard_res.assert_successful();
        let standard_parsed: ValidateCommandReport =
            serde_json::from_str(standard_res.output()).expect("stdout must be pure JSON");
        assert!(standard_parsed.valid);
        assert!(!standard_parsed.strict);
        assert_eq!(standard_parsed.error_count, 0);
        assert_eq!(standard_parsed.warning_count, 1);
        assert_eq!(standard_parsed.diagnostics[0].rule, "unused_blueprint_field");

        // Strict mode: warnings fail with exit code 1.
        let strict_cmd = format!("validate --strict --json --path {}", dir.path().display());
        let strict_res = app.command(&strict_cmd).await;
        strict_res.assert_exit_code(1);
        let strict_parsed: ValidateCommandReport =
            serde_json::from_str(strict_res.output()).expect("stdout must be pure JSON");
        assert!(!strict_parsed.valid);
        assert!(strict_parsed.strict);
        assert_eq!(strict_parsed.error_count, 0);
        assert_eq!(strict_parsed.warning_count, 1);
    }

    #[laravel::test(app = test_console_app)]
    async fn broken_config_yaml_still_emits_valid_json_and_exits_one(app: Application) {
        let dir = build_cli_fixture(false, false);
        write_file(dir.path(), "config/stoke.yaml", "brand: [broken yaml\n");

        let cmd = format!("validate --json --path {}", dir.path().display());
        let result = app.command(&cmd).await;
        result.assert_exit_code(1);

        let parsed: ValidateCommandReport =
            serde_json::from_str(result.output()).expect("stdout must be pure JSON");
        assert!(!parsed.valid);
        assert!(parsed.error_count >= 1);
        assert!(
            parsed
                .diagnostics
                .iter()
                .any(|d| d.rule == "yaml_syntax" && d.file == "config/stoke.yaml")
        );
    }
}
