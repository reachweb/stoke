//! `stoke ai:translate <collection> [entry_id] --to <site> [--missing] [--dry-run] [--json]`
//! isolated console command (`R8.1` Wave 3).
//!
//! Translates strictly `localizable: true` Blueprint fields + `body_markdown` using
//! [`crate::ai::agents::TranslatorAgent`], validates against `stoke-core`'s Blueprint validator
//! and V2.4 readback limits (with 1 self-healing retry), and persists localized entries as
//! Draft / InReview along with `Revision`, `EditorialReview`, `AuditLog`, and Reverb broadcasts
//! (unless `--dry-run` is passed).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use laravel::config::ai::Ai;
use laravel::console::{Console, clap};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use stoke_core::models::Entry;

use crate::ai::AiServiceError;
use crate::ai::agents::translate_entry_with_validation;
use crate::compat::ai::{AiCapability, build_ai_config_for_workspace, ensure_ai_capability};
use crate::console::workspace_db::{self, ScopedDatabaseConnection};
use crate::console::{load_cli_workspace_state_async, normalized_lock_id};
use crate::http::handlers::cp::sites::walk_to_root_origin;
use crate::state::AppState;
use crate::workflows::ai_translate::persist_translated_draft_with_broadcast;
use crate::workflows::persist_translated_draft;

/// Per-entry translation outcome emitted by `stoke ai:translate --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslateCliItem {
    pub origin_entry_id: String,
    pub origin_site: String,
    pub target_site: String,
    pub slug: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub localized_entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_id: Option<i64>,
    pub status: String,
    pub written: bool,
    pub attempts: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translator_notes: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured report emitted by `stoke ai:translate --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslateCliReport {
    pub ok: bool,
    pub collection: String,
    pub target_site: String,
    pub dry_run: bool,
    pub translated: usize,
    pub failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub items: Vec<AiTranslateCliItem>,
}

/// Isolated CLI command translating collection entries into a target multi-site locale.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "ai:translate",
    alias = "stoke:ai:translate",
    about = "Translate localizable Blueprint fields for a collection entry (or all missing localizations) into a target site"
)]
pub struct AiTranslateCommand {
    /// Collection handle containing the source entry or entries.
    pub collection: String,

    /// Optional specific entry ID to translate (omit when using `--missing`).
    pub entry_id: Option<String>,

    /// Target site handle configured in `config/stoke.yaml`.
    #[arg(long = "to")]
    pub to: String,

    /// Translate every origin entry in `<collection>` missing a localization in `--to <site>`.
    #[arg(long)]
    pub missing: bool,

    /// Allow updating an existing non-live localization in `--to <site>`.
    #[arg(long)]
    pub overwrite: bool,

    /// Preview translations and validate against Blueprint without writing files or SQL rows.
    #[arg(long)]
    pub dry_run: bool,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Emit structured JSON summary to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl AiTranslateCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let as_json = self.json;
        let collection = self.collection.clone();
        let target_site = self.to.clone();
        let dry_run = self.dry_run;

        let lock_root = match &self.path {
            Some(dir) => dir.clone(),
            None => match laravel::resolve::<AppState>().await {
                Ok(state) => state.root().to_path_buf(),
                Err(_) => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            },
        };
        let lock_id = normalized_lock_id(&lock_root);
        let lock_key = format!(
            "framework/command:ai:translate:{lock_id}:{}:{}:{}",
            sanitize_lock_segment(&collection),
            sanitize_lock_segment(&target_site),
            self.entry_id
                .as_deref()
                .map(sanitize_lock_segment)
                .unwrap_or_else(|| "batch".to_owned()),
        );

        let lock = match laravel::cache::lock(&lock_key, 15.minutes()) {
            Ok(lock) => lock,
            Err(err) => {
                return emit_translate_error(
                    console,
                    as_json,
                    &collection,
                    &target_site,
                    dry_run,
                    &format!("Failed to initialize command lock: {err}"),
                    1,
                );
            }
        };
        match lock
            .get(|| Box::pin(execute_ai_translate(self, console)))
            .await
        {
            Ok(Some(code)) => Ok(code),
            Ok(None) => emit_translate_error(
                console,
                as_json,
                &collection,
                &target_site,
                dry_run,
                "The [ai:translate] command is already running for this target.",
                1,
            ),
            Err(err) => emit_translate_error(
                console,
                as_json,
                &collection,
                &target_site,
                dry_run,
                &format!("Failed to execute [ai:translate]: {err}"),
                1,
            ),
        }
    }
}

async fn execute_ai_translate(
    cmd: AiTranslateCommand,
    console: &mut Console,
) -> laravel::Result<u8> {
    if cmd.entry_id.is_none() && !cmd.missing {
        return emit_translate_error(
            console,
            cmd.json,
            &cmd.collection,
            &cmd.to,
            cmd.dry_run,
            "Provide an [entry_id] or pass --missing to translate untranslated entries.",
            2,
        );
    }

    let (state, workspace_override) = match &cmd.path {
        Some(dir) => match load_cli_workspace_state_async(dir).await {
            Ok(s) => (s, true),
            Err(err) => {
                return emit_translate_error(
                    console,
                    cmd.json,
                    &cmd.collection,
                    &cmd.to,
                    cmd.dry_run,
                    &format!("Failed to load Stoke workspace: {err}"),
                    1,
                );
            }
        },
        None => match laravel::resolve::<AppState>().await {
            Ok(s) => ((*s).clone(), false),
            Err(err) => {
                return emit_translate_error(
                    console,
                    cmd.json,
                    &cmd.collection,
                    &cmd.to,
                    cmd.dry_run,
                    &format!("Failed to resolve AppState: {err}"),
                    1,
                );
            }
        },
    };

    let app_cfg = laravel::config();
    let base_ai_cfg = app_cfg.section::<Ai>();
    let workspace_ai_cfg = if workspace_override {
        match build_ai_config_for_workspace(base_ai_cfg, &state.config) {
            Ok(cfg) => Some(cfg),
            Err(err) => {
                return emit_translate_error(
                    console,
                    cmd.json,
                    &cmd.collection,
                    &cmd.to,
                    cmd.dry_run,
                    &err,
                    1,
                );
            }
        }
    } else {
        None
    };
    let ai_cfg = workspace_ai_cfg.as_ref().unwrap_or(base_ai_cfg);
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text) {
        return emit_translate_error(
            console,
            cmd.json,
            &cmd.collection,
            &cmd.to,
            cmd.dry_run,
            &err.to_string(),
            1,
        );
    }

    let target_site = cmd.to.trim().to_owned();
    if state.config.site(&target_site).is_none() {
        return emit_translate_error(
            console,
            cmd.json,
            &cmd.collection,
            &target_site,
            cmd.dry_run,
            &format!("Unknown target site handle '{target_site}'."),
            2,
        );
    }

    let graph = state.content_store.load();
    let Some(collection_cfg) = graph.collections.get(&cmd.collection) else {
        return emit_translate_error(
            console,
            cmd.json,
            &cmd.collection,
            &target_site,
            cmd.dry_run,
            &format!("Collection '{}' not found.", cmd.collection),
            2,
        );
    };

    if !collection_cfg.sites.is_empty()
        && !collection_cfg.sites.iter().any(|s| s == &target_site)
    {
        return emit_translate_error(
            console,
            cmd.json,
            &cmd.collection,
            &target_site,
            cmd.dry_run,
            &format!(
                "Collection '{}' is not enabled for site '{}'.",
                collection_cfg.handle, target_site
            ),
            2,
        );
    }

    let targets: Vec<Arc<Entry>> = if let Some(ref entry_id) = cmd.entry_id {
        let Some(entry) = graph
            .entries_by_id
            .get(entry_id)
            .filter(|e| e.collection == cmd.collection)
            .cloned()
        else {
            return emit_translate_error(
                console,
                cmd.json,
                &cmd.collection,
                &target_site,
                cmd.dry_run,
                &format!(
                    "Entry '{}' not found in collection '{}'.",
                    entry_id, cmd.collection
                ),
                2,
            );
        };
        vec![entry]
    } else {
        // O(N) pass: collect all root origin IDs in `collection` that already have an entry in `target_site`.
        let already_localized_roots: HashSet<&str> = graph
            .entries_by_id
            .values()
            .filter(|entry| entry.collection == cmd.collection && entry.site == target_site)
            .map(|entry| walk_to_root_origin(&graph, entry).id.as_str())
            .collect();

        let mut missing_entries: Vec<Arc<Entry>> = graph
            .entries_by_id
            .values()
            .filter(|entry| {
                entry.collection == cmd.collection
                    && entry.origin_id.is_none()
                    && entry.site != target_site
                    && !already_localized_roots.contains(entry.id.as_str())
            })
            .cloned()
            .collect();
        missing_entries.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
        missing_entries
    };

    drop(graph);

    // Isolate SQL persistence for external `--path` workspaces so writes never pollute the host
    // workspace's database or trigger host Reverb broadcasts, and fail cleanly BEFORE calling
    // the LLM or writing any flat files if the external DB is missing or unmigrated.
    let same_workspace = workspace_db::is_same_workspace(state.root()).await;
    let external_conn_guard: Option<ScopedDatabaseConnection> = if !cmd.dry_run && !same_workspace {
        let Some(conn_cfg) = workspace_db::build_external_workspace_db_config(state.root()) else {
            return emit_translate_error(
                console,
                cmd.json,
                &cmd.collection,
                &target_site,
                cmd.dry_run,
                &format!(
                    "No existing operational database found for external workspace '{}'; run `stoke migrate --force` in that workspace first.",
                    state.root().display()
                ),
                1,
            );
        };
        let conn_name =
            workspace_db::external_workspace_connection_name("stoke_ai_translate", state.root());
        let guard = ScopedDatabaseConnection::register(conn_name, conn_cfg);
        let conn = match laravel::db::manager().connection(guard.name()) {
            Ok(c) => c,
            Err(err) => {
                return emit_translate_error(
                    console,
                    cmd.json,
                    &cmd.collection,
                    &target_site,
                    cmd.dry_run,
                    &format!(
                        "Failed to open operational database for external workspace '{}': {err}",
                        state.root().display()
                    ),
                    1,
                );
            }
        };
        if !workspace_db::has_all_tables(&conn, &["editorial_reviews", "revisions", "audit_logs"])
            .await
        {
            return emit_translate_error(
                console,
                cmd.json,
                &cmd.collection,
                &target_site,
                cmd.dry_run,
                &format!(
                    "Operational database for external workspace '{}' is missing required tables (editorial_reviews, revisions, audit_logs); run `stoke migrate --force` in that workspace first.",
                    state.root().display()
                ),
                1,
            );
        }
        Some(guard)
    } else {
        None
    };

    let mut items = Vec::with_capacity(targets.len());
    let mut translated_count = 0usize;
    let mut failed_count = 0usize;

    for source_entry in targets {
        let translate_res = if let Some(ref guard) = external_conn_guard {
            laravel::db::manager()
                .using_connection(
                    guard.name(),
                    translate_entry_with_validation(
                        &state,
                        &source_entry,
                        &target_site,
                        cmd.overwrite,
                        ai_cfg,
                    ),
                )
                .await
        } else {
            translate_entry_with_validation(
                &state,
                &source_entry,
                &target_site,
                cmd.overwrite,
                ai_cfg,
            )
            .await
        };
        match translate_res {
            Ok(validated) => {
                if cmd.dry_run {
                    translated_count += 1;
                    items.push(AiTranslateCliItem {
                        origin_entry_id: validated.origin_entry_id,
                        origin_site: validated.origin_site,
                        target_site: validated.target_site,
                        slug: validated.resolved_slug,
                        localized_entry_id: validated.existing_target_id,
                        review_id: None,
                        revision_id: None,
                        status: "dry_run".to_owned(),
                        written: false,
                        attempts: validated.attempts,
                        translator_notes: validated.patch.translator_notes,
                        error: None,
                    });
                } else {
                    let persist_res = if let Some(ref guard) = external_conn_guard {
                        laravel::db::manager()
                            .using_connection(
                                guard.name(),
                                Box::pin(persist_translated_draft_with_broadcast(
                                    &state,
                                    &validated,
                                    None,
                                    Some("Stoke CLI".to_owned()),
                                    cmd.overwrite,
                                    false,
                                )),
                            )
                            .await
                    } else {
                        Box::pin(persist_translated_draft(
                            &state,
                            &validated,
                            None,
                            Some("Stoke CLI".to_owned()),
                            cmd.overwrite,
                        ))
                        .await
                    };
                    match persist_res {
                        Ok(outcome) => {
                            translated_count += 1;
                            items.push(AiTranslateCliItem {
                                origin_entry_id: outcome.origin_entry_id,
                                origin_site: outcome.origin_site,
                                target_site: outcome.target_site,
                                slug: outcome.slug,
                                localized_entry_id: Some(outcome.entry_id),
                                review_id: Some(outcome.review_id),
                                revision_id: Some(outcome.revision_id),
                                status: outcome.status,
                                written: true,
                                attempts: outcome.attempts,
                                translator_notes: outcome.translator_notes,
                                error: None,
                            });
                        }
                        Err(err) => {
                            failed_count += 1;
                            items.push(failed_cli_item(&source_entry, &target_site, &err));
                        }
                    }
                }
            }
            Err(err) => {
                failed_count += 1;
                items.push(failed_cli_item(&source_entry, &target_site, &err));
            }
        }
    }

    let report = AiTranslateCliReport {
        ok: failed_count == 0,
        collection: cmd.collection,
        target_site,
        dry_run: cmd.dry_run,
        translated: translated_count,
        failed: failed_count,
        error: None,
        items,
    };

    if cmd.json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize ai:translate report: {err}"))
        })?;
        console.line(payload);
    } else {
        let mode = if report.dry_run { "dry-run" } else { "applied" };
        console.info(format!(
            "AI translate ({mode}) for '{}' -> '{}': {} translated, {} failed.",
            report.collection, report.target_site, report.translated, report.failed
        ));
        for item in &report.items {
            if let Some(ref err) = item.error {
                console.error(format!("  [FAIL] {} ({}): {err}", item.origin_entry_id, item.slug));
            } else {
                console.line(format!(
                    "  [OK] {} -> {} (status={}, written={}, attempts={})",
                    item.origin_entry_id, item.slug, item.status, item.written, item.attempts
                ));
            }
        }
    }

    Ok(if failed_count == 0 { 0 } else { 1 })
}

fn failed_cli_item(
    source_entry: &Entry,
    target_site: &str,
    err: &AiServiceError,
) -> AiTranslateCliItem {
    AiTranslateCliItem {
        origin_entry_id: source_entry.id.clone(),
        origin_site: source_entry.site.clone(),
        target_site: target_site.to_owned(),
        slug: source_entry.slug.clone(),
        localized_entry_id: None,
        review_id: None,
        revision_id: None,
        status: "failed".to_owned(),
        written: false,
        attempts: 0,
        translator_notes: None,
        error: Some(crate::services::ai_audit::redact_secrets(&err.to_string())),
    }
}

fn emit_translate_error(
    console: &mut Console,
    as_json: bool,
    collection: &str,
    target_site: &str,
    dry_run: bool,
    message: &str,
    code: u8,
) -> laravel::Result<u8> {
    let safe_message = crate::services::ai_audit::redact_secrets(message);
    if as_json {
        let report = AiTranslateCliReport {
            ok: false,
            collection: collection.to_owned(),
            target_site: target_site.to_owned(),
            dry_run,
            translated: 0,
            failed: 0,
            error: Some(safe_message),
            items: Vec::new(),
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize ai:translate error: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(safe_message);
    }
    Ok(code)
}

fn sanitize_lock_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' })
        .take(48)
        .collect()
}
