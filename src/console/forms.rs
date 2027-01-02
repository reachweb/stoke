//! Forms Engine CLI commands (`T11.9`):
//!
//! - `stoke forms:list [--path <DIR>] [--json]`
//! - `stoke forms:export <handle> [--format csv|json] [--status <filter>] [--entry <id>] [--search <q>] [--redact-pii] [--output <file>] [--path <DIR>]`
//! - `stoke forms:prune [--form <handle>] [--dry-run] [--path <DIR>] [--json]`

use std::path::{Path, PathBuf};

use chrono::Utc;
use laravel::console::{Console, clap};
use serde::Serialize;
use serde_json::json;
use stoke_core::config::StokeConfig;
use stoke_core::models::validate_form_handle;

use crate::compat::cloud::resolve_storage_topology_for_workspace;
use crate::console::workspace_db::{
    parse_dotenv_file, probe_workspace_sql_connection, resolve_workspace_asset_url,
    resolve_workspace_signing_key,
};
use crate::services::form_submissions::{
    FormPruneSummary, FormSubmissionCounts, FormSubmissionService, SubmissionQueryParams,
};
use crate::state::{AppState, AppStateOptions};

const FORMS_CLI_CONN_PREFIX: &str = "stoke_forms_cli";

async fn resolve_state_for_path(path: Option<&Path>) -> Result<AppState, String> {
    if let Some(root) = path {
        let dotenv = parse_dotenv_file(&root.join(".env"));
        let config_path = root.join("config/stoke.yaml");
        let config = StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
            std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
        })
        .map_err(|err| format!("failed to load workspace config at '{}': {err}", root.display()))?;
        let signing_key = resolve_workspace_signing_key(&dotenv);
        let asset_url = resolve_workspace_asset_url(&dotenv);
        let topology = resolve_storage_topology_for_workspace(&dotenv, &config)
            .map_err(|err| format!("failed to resolve storage topology at '{}': {err}", root.display()))?;
        let state = AppState::try_from_config_with_options(
            root.to_path_buf(),
            config,
            signing_key,
            AppStateOptions::default()
                .with_asset_url(asset_url)
                .with_storage_topology(topology),
        )
        .map_err(|err| format!("failed to load content store at '{}': {err}", root.display()))?;
        if let Some(ctx) = laravel::context::Context::current() {
            state.attach_storage_context(ctx);
        }
        return Ok(state);
    }

    if let Ok(state) = laravel::resolve::<AppState>().await {
        return Ok((*state).clone());
    }

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let dotenv = parse_dotenv_file(&cwd.join(".env"));
    let config_path = cwd.join("config/stoke.yaml");
    let config = StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
        std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
    })
    .map_err(|err| format!("failed to load workspace config at '{}': {err}", cwd.display()))?;
    let signing_key = resolve_workspace_signing_key(&dotenv);
    let asset_url = resolve_workspace_asset_url(&dotenv);
    let topology = resolve_storage_topology_for_workspace(&dotenv, &config)
        .map_err(|err| format!("failed to resolve storage topology at '{}': {err}", cwd.display()))?;
    let state = AppState::try_from_config_with_options(
        cwd,
        config,
        signing_key,
        AppStateOptions::default()
            .with_asset_url(asset_url)
            .with_storage_topology(topology),
    )
    .map_err(|err| format!("failed to load content store: {err}"))?;
    if let Some(ctx) = laravel::context::Context::current() {
        state.attach_storage_context(ctx);
    }
    Ok(state)
}

async fn run_on_workspace_db<T, F, Fut>(
    root: &Path,
    conn_opt: Option<String>,
    f: F,
) -> Result<T, String>
where
    F: FnOnce() -> Fut + Send,
    Fut: std::future::Future<Output = Result<T, String>> + Send,
    T: Send,
{
    let _ = root;
    if let Some(conn_name) = conn_opt {
        laravel::db::manager()
            .using_connection(&conn_name, f())
            .await
    } else {
        f().await
    }
}

// =============================================================================
// 1. `stoke forms:list`
// =============================================================================

/// Row emitted by `stoke forms:list --json`.
#[derive(Debug, Clone, Serialize)]
pub struct FormListCliRow {
    pub handle: String,
    pub title: String,
    pub status: String,
    pub store: bool,
    pub entry_scoped: bool,
    pub automagic_url: Option<String>,
    pub submissions: u64,
    pub unread: u64,
    pub spam: u64,
}

/// Lists all configured flat-file forms with live status and submission counts.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "forms:list",
    alias = "stoke:forms:list",
    about = "List configured Stoke CMS forms and their submission counts"
)]
pub struct FormsListCommand {
    /// Optional workspace root override.
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Output structured JSON to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl FormsListCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let state = match resolve_state_for_path(self.path.as_deref()).await {
            Ok(s) => s,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let graph = state.content_store.load();
        let db_probe = probe_workspace_sql_connection(
            state.root(),
            FORMS_CLI_CONN_PREFIX,
            &[&["form_submissions"]],
        )
        .await;

        let counts_by_form = if let Some((ref conn_opt, ref probes)) = db_probe
            && probes[0]
        {
            run_on_workspace_db(state.root(), conn_opt.clone(), || async {
                FormSubmissionService::counts_by_form()
                    .await
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_default()
        } else {
            std::collections::HashMap::new()
        };

        let now = Utc::now();
        let mut rows = Vec::with_capacity(graph.forms.len());

        for (handle, form) in &graph.forms {
            let counts = counts_by_form
                .get(handle)
                .cloned()
                .unwrap_or_else(FormSubmissionCounts::default);

            let status = form
                .runtime_status(now, counts.total)
                .as_str()
                .to_owned();
            rows.push(FormListCliRow {
                handle: form.handle.clone(),
                title: form.title.clone(),
                status,
                store: form.store,
                entry_scoped: form.entry_scoped,
                automagic_url: form.automagic.enabled.then(|| format!("/f/{handle}")),
                submissions: counts.total,
                unread: counts.unread,
                spam: counts.spam,
            });
        }

        if self.json {
            let out = serde_json::to_string_pretty(&json!({
                "total": rows.len(),
                "forms": rows,
            }))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            console.line(out);
            return Ok(0);
        }

        if rows.is_empty() {
            console.info("No forms configured under content/forms/.");
            return Ok(0);
        }

        console.line(format!(
            "{:<24} {:<12} {:<14} {:<10} {:<8} {}",
            "HANDLE", "STATUS", "SUBMISSIONS", "UNREAD", "SPAM", "AUTOMAGIC"
        ));
        for row in &rows {
            console.line(format!(
                "{:<24} {:<12} {:<14} {:<10} {:<8} {}",
                row.handle,
                row.status,
                row.submissions,
                row.unread,
                row.spam,
                row.automagic_url.as_deref().unwrap_or("-")
            ));
        }

        Ok(0)
    }
}

// =============================================================================
// 2. `stoke forms:export`
// =============================================================================

/// Export format supported by `stoke forms:export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum FormExportFormat {
    Csv,
    Json,
}

/// Streams formula-safe CSV or JSON form submissions to stdout or a file.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "forms:export",
    alias = "stoke:forms:export",
    about = "Export form submissions as formula-safe CSV or JSON"
)]
pub struct FormsExportCommand {
    /// Form handle (`^[a-z0-9_]+$`).
    pub handle: String,

    /// Output format (`csv` or `json`).
    #[arg(long, value_enum, default_value_t = FormExportFormat::Csv)]
    pub format: FormExportFormat,

    /// Optional status filter (`all`, `inbox`, `unread`, `read`, `replied`, `archived`, `spam`).
    #[arg(long)]
    pub status: Option<String>,

    /// Optional entry ID filter (for entry-scoped forms).
    #[arg(long)]
    pub entry: Option<String>,

    /// Optional case-insensitive search substring.
    #[arg(long)]
    pub search: Option<String>,

    /// Redact email addresses, phone numbers, and IP addresses in the exported output.
    #[arg(long)]
    pub redact_pii: bool,

    /// Write exported output to a file path instead of stdout.
    #[arg(long, short = 'o')]
    pub output: Option<PathBuf>,

    /// Optional workspace root override.
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,
}

#[laravel::console::command]
impl FormsExportCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if let Err(err) = validate_form_handle(&self.handle) {
            console.error(format!("Invalid form handle '{}': {err}", self.handle));
            return Ok(1);
        }

        let state = match resolve_state_for_path(self.path.as_deref()).await {
            Ok(s) => s,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let graph = state.content_store.load();
        let Some(form) = graph.forms.get(&self.handle).cloned() else {
            console.error(format!("Form '{}' not found.", self.handle));
            return Ok(1);
        };
        let bp = graph.blueprints.get(&form.resolved_blueprint_key()).cloned();

        let Some((conn_opt, probes)) = probe_workspace_sql_connection(
            state.root(),
            FORMS_CLI_CONN_PREFIX,
            &[&["form_submissions", "form_submission_files"]],
        )
        .await
        else {
            console.error("Form submissions database is not available. Run `stoke migrate --force` first.");
            return Ok(1);
        };
        if !probes[0] {
            console.error("Form submissions tables are not migrated. Run `stoke migrate --force` first.");
            return Ok(1);
        }

        let query_params = SubmissionQueryParams {
            form_handle: form.handle.clone(),
            status: self.status.clone(),
            entry_id: self.entry.clone(),
            search: self.search.clone(),
            from: None,
            to: None,
            page: 1,
            per_page: 100_000,
            offset: None,
            ids: None,
        };
        let format = self.format;
        let redact_pii = self.redact_pii;
        let graph_arc = std::sync::Arc::clone(&graph);

        let rendered = match run_on_workspace_db(state.root(), conn_opt, move || async move {
            match format {
                FormExportFormat::Csv => FormSubmissionService::export_csv_with_options(
                    &form,
                    bp.as_deref(),
                    &graph_arc,
                    query_params,
                    redact_pii,
                )
                .await
                .map_err(|e| e.to_string()),
                FormExportFormat::Json => FormSubmissionService::export_json_with_blueprint(
                    &form,
                    bp.as_deref(),
                    Some(&graph_arc),
                    query_params,
                    redact_pii,
                )
                .await
                .map_err(|e| e.to_string()),
            }
        })
        .await
        {
            Ok(data) => data,
            Err(err) => {
                console.error(format!("Failed to export submissions: {err}"));
                return Ok(1);
            }
        };

        if let Some(out_path) = self.output {
            if let Ok(meta) = std::fs::symlink_metadata(&out_path)
                && meta.file_type().is_symlink()
            {
                console.error(format!(
                    "Refusing to write PII export through symlink '{}'.",
                    out_path.display()
                ));
                return Ok(1);
            }
            if let Some(parent) = out_path.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            stoke_core::fs::atomic_write_string_private(&out_path, &rendered)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            console.info(format!(
                "Exported '{}' submissions to {}.",
                self.handle,
                out_path.display()
            ));
        } else {
            console.line(rendered.trim_end_matches('\n'));
        }

        Ok(0)
    }
}

// =============================================================================
// 3. `stoke forms:prune`
// =============================================================================

/// Prunes aged form submissions, expired spam quarantine rows, and orphaned ephemeral uploads.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "forms:prune",
    alias = "stoke:forms:prune",
    about = "Prune aged form submissions, expired spam rows, and orphaned ephemeral upload files"
)]
pub struct FormsPruneCommand {
    /// Optional single form handle to prune (defaults to all configured forms).
    #[arg(long)]
    pub form: Option<String>,

    /// Count eligible records and files without deleting anything.
    #[arg(long)]
    pub dry_run: bool,

    /// Optional workspace root override.
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Output structured JSON summary to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl FormsPruneCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        if let Some(ref handle) = self.form
            && let Err(err) = validate_form_handle(handle)
        {
            console.error(format!("Invalid form handle '{handle}': {err}"));
            return Ok(1);
        }

        let state = match resolve_state_for_path(self.path.as_deref()).await {
            Ok(s) => s,
            Err(err) => {
                console.error(err);
                return Ok(1);
            }
        };

        let graph = state.content_store.load();
        if let Some(ref handle) = self.form
            && !graph.forms.contains_key(handle)
        {
            console.error(format!("Form '{handle}' not found."));
            return Ok(1);
        }

        let db_probe = probe_workspace_sql_connection(
            state.root(),
            FORMS_CLI_CONN_PREFIX,
            &[&["form_submissions"]],
        )
        .await;

        let summary = if let Some((conn_opt, probes)) = db_probe
            && probes[0]
        {
            let uploads = std::sync::Arc::clone(&state.form_uploads);
            let graph_arc = std::sync::Arc::clone(&graph);
            let form_filter = self.form.clone();
            let dry_run = self.dry_run;
            match run_on_workspace_db(state.root(), conn_opt, move || async move {
                FormSubmissionService::prune_retention_for_form(
                    uploads.as_ref(),
                    &graph_arc,
                    form_filter.as_deref(),
                    dry_run,
                )
                .await
                .map_err(|e| e.to_string())
            })
            .await
            {
                Ok(s) => s,
                Err(err) => {
                    console.error(format!("Failed to prune form submissions: {err}"));
                    return Ok(1);
                }
            }
        } else {
            FormPruneSummary {
                table_present: false,
                ..FormPruneSummary::default()
            }
        };

        if self.json {
            let out = serde_json::to_string_pretty(&json!({
                "ok": true,
                "dry_run": self.dry_run,
                "form": self.form,
                "summary": summary,
            }))
            .map_err(|e| std::io::Error::other(e.to_string()))?;
            console.line(out);
            return Ok(0);
        }

        if !summary.table_present {
            console.info("Form submissions tables are not present; nothing pruned.");
            return Ok(0);
        }

        let verb = if self.dry_run { "Would prune" } else { "Pruned" };
        console.info(format!(
            "{verb} {} submission(s), {} spam row(s), {} private file(s), and {} expired ephemeral file(s).",
            summary.submissions_deleted,
            summary.spam_deleted,
            summary.files_deleted,
            summary.ephemeral_files_deleted,
        ));
        Ok(0)
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use laravel::testing::prelude::*;
    use serde_json::Value;
    use stoke_core::models::FormStarterPreset;
    use stoke_core::schema::FieldValue;
    use tempfile::TempDir;

    use crate::services::form_submissions::{CreateSubmissionInput, FormSubmissionService};

    #[tokio::test]
    async fn forms_cli_list_export_and_prune_work_end_to_end() {
        let dir = TempDir::new().expect("temp dir");
        let (mut form, bp) = FormStarterPreset::Contact.scaffold("contact", "Contact Us", true);
        form.privacy.retention_days = Some(30);
        let form_yaml = form.to_yaml_string().expect("form yaml");
        let bp_yaml = serde_saphyr::to_string_with_options(
            &bp,
            stoke_core::codec::frontmatter_serializer_options(),
        )
        .expect("bp yaml");
        std::fs::create_dir_all(dir.path().join("content/forms")).unwrap();
        std::fs::create_dir_all(dir.path().join("blueprints/forms")).unwrap();
        std::fs::write(dir.path().join("content/forms/contact.yaml"), form_yaml).unwrap();
        std::fs::write(dir.path().join("blueprints/forms/contact.yaml"), bp_yaml).unwrap();

        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                ("APP_KEY", "base64:dGVzdC1zdG9rZS1mb3Jtcy1jbGktdGVzdC1rZXktMzJi"),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .refresh_database()
            .create();

        // Seed one submission with a CSV formula payload + email.
        app.scope(async || {
            let mut data = IndexMap::new();
            data.insert("name".to_owned(), FieldValue::String("=cmd|' /C calc'!A0".to_owned()));
            data.insert("email".to_owned(), FieldValue::String("alice@example.com".to_owned()));
            data.insert("message".to_owned(), FieldValue::String("Hello from CLI test".to_owned()));
            FormSubmissionService::create_submission(CreateSubmissionInput {
                form: &form,
                site: "default".to_owned(),
                entry_id: None,
                origin_uri: Some("/f/contact".to_owned()),
                is_spam: false,
                spam_reasons: Vec::new(),
                data,
                client_ip: Some("203.0.113.10".to_owned()),
                ip_hash_key: b"test-key",
                user_agent: None,
                user_id: None,
                file_ids: Vec::new(),
                mark_connect_dispatched: false,
            })
            .await
            .expect("seed submission");
        })
        .await;

        // 1. forms:list --json
        let list = app.command("forms:list --json").await;
        list.assert_successful();
        let list_json: Value = serde_json::from_str(list.output()).expect("forms:list json");
        assert_eq!(list_json["total"], 1);
        assert_eq!(list_json["forms"][0]["handle"], "contact");
        assert_eq!(list_json["forms"][0]["submissions"], 1);
        assert_eq!(list_json["forms"][0]["unread"], 1);

        // 2. forms:export contact --format csv --redact-pii
        let csv_res = app
            .command("forms:export contact --format csv --redact-pii")
            .await;
        csv_res.assert_successful();
        let csv_out = csv_res.output();
        assert!(
            csv_out.contains("'=cmd|' /C calc'!A0"),
            "CSV export must neutralize formula injection: {csv_out}"
        );
        assert!(
            csv_out.contains("a***@example.com") && !csv_out.contains("alice@example.com"),
            "CSV export with --redact-pii must mask emails: {csv_out}"
        );

        // 3. forms:prune --dry-run --json
        let prune = app.command("forms:prune --form contact --dry-run --json").await;
        prune.assert_successful();
        let prune_json: Value = serde_json::from_str(prune.output()).expect("forms:prune json");
        assert_eq!(prune_json["ok"], true);
        assert_eq!(prune_json["dry_run"], true);
        assert_eq!(prune_json["summary"]["table_present"], true);
    }
}
