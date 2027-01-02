//! `stoke ai:seo-fill [--collection ...] [--entry ...] [--site ...] [--missing] [--stage-review | --apply | --dry-run] [--limit N] [--json] [--path DIR]`
//! headless bulk SEO metadata CLI command (`T10.4`).
//!
//! Scans collection entries (missing `seo_title` or `seo_description` by default when `--entry`
//! is omitted), generates validated SEO metadata via [`crate::ai::agents::generate_seo_meta_for_entry`],
//! and either:
//! - previews the generated metadata without mutating files or SQL (default / `--dry-run`),
//! - stages proposals into `ai_proposals` (`kind = "seo_metadata"`, capturing `expectedEtag`) for
//!   human approval in `/cp/ai-inbox` (`--stage-review`), or
//! - writes SEO fields directly to flat-file Markdown frontmatter with Blueprint validation
//!   (`--apply`, refusing live `Published` / `Scheduled` entries while `ai.draft_only_policy` is
//!   enabled so live pages are never mutated silently).

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::Utc;
use laravel::config::ai::Ai;
use laravel::console::{Console, clap};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::models::Entry;
use stoke_core::schema::CoercionOptions;
use stoke_core::store::UpsertEntryInput;

use crate::ai::agents::generate_seo_meta_for_entry;
use crate::ai::{AiServiceError, ensure_daily_budget_available};
use crate::compat::ai::{AiCapability, build_ai_config_for_workspace, ensure_ai_capability};
use crate::console::workspace_db::{self, ScopedDatabaseConnection};
use crate::console::{load_cli_workspace_state_async, normalized_lock_id};
use crate::events::McpActionLogged;
use crate::http::handlers::cp::ai_proposals::{
    apply_seo_field_target, entry_is_missing_seo, entry_requires_publish_permission,
    read_seo_field_target, resolve_entry_seo_field_handles, stage_ai_proposal,
};
use crate::http::handlers::cp::entries::status_slug;
use crate::state::AppState;
use crate::workflows::MAX_BULK_SEO_BATCH;

const DEFAULT_SEO_FILL_LIMIT: usize = 20;

/// Per-entry outcome emitted by `stoke ai:seo-fill --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSeoFillCliItem {
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub slug: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seo_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seo_description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_id: Option<i64>,
    pub applied: bool,
    pub staged: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured report emitted by `stoke ai:seo-fill --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSeoFillCliReport {
    pub ok: bool,
    pub mode: String,
    pub dry_run: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    pub missing_only: bool,
    pub targeted: usize,
    pub processed: usize,
    pub applied: usize,
    pub staged: usize,
    pub failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub items: Vec<AiSeoFillCliItem>,
}

/// Bulk SEO metadata generator CLI command (dry-run by default; pass `--stage-review` or `--apply`).
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "ai:seo-fill",
    alias = "stoke:ai:seo-fill",
    about = "Generate SEO metadata for collection entries (dry-run by default; pass --stage-review or --apply)"
)]
pub struct AiSeoFillCommand {
    /// Optional collection handle to scan (scans all collections when omitted).
    #[arg(long)]
    pub collection: Option<String>,

    /// Optional specific entry ID to process.
    #[arg(long)]
    pub entry: Option<String>,

    /// Optional site handle filter configured in `config/stoke.yaml`.
    #[arg(long)]
    pub site: Option<String>,

    /// Only process entries missing `seo_title` or `seo_description` (default true when `--entry` is omitted).
    #[arg(long)]
    pub missing: bool,

    /// Stage generated SEO metadata into `ai_proposals` for human approval in `/cp/ai-inbox`.
    #[arg(long, conflicts_with_all = ["apply", "dry_run"])]
    pub stage_review: bool,

    /// Write generated SEO fields directly to entry flat files (with Blueprint validation; refuses live entries when `ai.draft_only_policy` is enabled).
    #[arg(long, conflicts_with_all = ["stage_review", "dry_run"])]
    pub apply: bool,

    /// Preview generated SEO metadata without mutating files or staging SQL proposals.
    #[arg(long)]
    pub dry_run: bool,

    /// Maximum entries to process (1..=50, default 20).
    #[arg(long, default_value_t = DEFAULT_SEO_FILL_LIMIT)]
    pub limit: usize,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Emit structured JSON report to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl AiSeoFillCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let as_json = self.json;
        let dry_run = self.dry_run || (!self.apply && !self.stage_review);
        let mode = if dry_run {
            "dry_run"
        } else if self.stage_review {
            "stage_review"
        } else {
            "apply"
        };
        let missing_only = self.missing || self.entry.is_none();
        let col_clone = self.collection.clone();
        let site_clone = self.site.clone();

        let lock_root = match &self.path {
            Some(dir) => dir.clone(),
            None => match laravel::resolve::<AppState>().await {
                Ok(state) => state.root().to_path_buf(),
                Err(_) => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            },
        };
        let lock_id = normalized_lock_id(&lock_root);
        let lock_key = format!(
            "framework/command:ai:seo-fill:{lock_id}:{}:{}:{}",
            col_clone
                .as_deref()
                .map(sanitize_lock_segment)
                .unwrap_or_else(|| "all".to_owned()),
            site_clone
                .as_deref()
                .map(sanitize_lock_segment)
                .unwrap_or_else(|| "all".to_owned()),
            self.entry
                .as_deref()
                .map(sanitize_lock_segment)
                .unwrap_or_else(|| "batch".to_owned()),
        );

        let lock = match laravel::cache::lock(&lock_key, 15.minutes()) {
            Ok(lock) => lock,
            Err(err) => {
                return emit_seo_fill_error(
                    console,
                    as_json,
                    mode,
                    dry_run,
                    col_clone,
                    site_clone,
                    missing_only,
                    &format!("Failed to initialize command lock: {err}"),
                    1,
                );
            }
        };

        match lock
            .get(|| Box::pin(execute_ai_seo_fill(self, mode, dry_run, missing_only, console)))
            .await
        {
            Ok(Some(code)) => Ok(code),
            Ok(None) => emit_seo_fill_error(
                console,
                as_json,
                mode,
                dry_run,
                col_clone,
                site_clone,
                missing_only,
                "The [ai:seo-fill] command is already running for this scope.",
                1,
            ),
            Err(err) => emit_seo_fill_error(
                console,
                as_json,
                mode,
                dry_run,
                col_clone,
                site_clone,
                missing_only,
                &format!("Failed to execute [ai:seo-fill]: {err}"),
                1,
            ),
        }
    }
}

async fn execute_ai_seo_fill(
    cmd: AiSeoFillCommand,
    mode: &'static str,
    dry_run: bool,
    missing_only: bool,
    console: &mut Console,
) -> laravel::Result<u8> {
    let collection_filter = cmd
        .collection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let site_filter = cmd
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let entry_filter = cmd
        .entry
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (state, workspace_override) = match &cmd.path {
        Some(dir) => match load_cli_workspace_state_async(dir).await {
            Ok(s) => (s, true),
            Err(err) => {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
                    &format!("Failed to load Stoke workspace: {err}"),
                    1,
                );
            }
        },
        None => match laravel::resolve::<AppState>().await {
            Ok(s) => ((*s).clone(), false),
            Err(err) => {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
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
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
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
        return emit_seo_fill_error(
            console,
            cmd.json,
            mode,
            dry_run,
            collection_filter,
            site_filter,
            missing_only,
            &err.to_string(),
            1,
        );
    }

    if let Some(ref site_handle) = site_filter
        && state.config.site(site_handle).is_none()
    {
        let msg = format!("Unknown site handle '{site_handle}'.");
        return emit_seo_fill_error(
            console,
            cmd.json,
            mode,
            dry_run,
            collection_filter,
            site_filter,
            missing_only,
            &msg,
            2,
        );
    }

    let limit = cmd.limit.clamp(1, MAX_BULK_SEO_BATCH);
    let targets: Vec<Arc<Entry>> = {
        let graph = state.content_store.load();
        if let Some(ref col) = collection_filter
            && !graph.collections.contains_key(col)
        {
            let msg = format!("Collection '{col}' not found.");
            return emit_seo_fill_error(
                console,
                cmd.json,
                mode,
                dry_run,
                collection_filter,
                site_filter,
                missing_only,
                &msg,
                2,
            );
        }

        if let Some(ref entry_id) = entry_filter {
            let Some(entry) = graph
                .entries_by_id
                .get(entry_id)
                .filter(|e| collection_filter.as_deref().is_none_or(|c| e.collection == c))
                .filter(|e| site_filter.as_deref().is_none_or(|s| e.site == s))
                .cloned()
            else {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
                    &format!("Entry '{entry_id}' not found matching the provided filters."),
                    2,
                );
            };
            let (title_slot, desc_slot) = resolve_entry_seo_field_handles(&graph, &entry);
            if (title_slot.is_none() && desc_slot.is_none())
                || (missing_only && !entry_is_missing_seo(&graph, &entry))
            {
                Vec::new()
            } else {
                vec![entry]
            }
        } else {
            let mut entries: Vec<Arc<Entry>> = graph
                .entries_by_id
                .values()
                .filter(|e| collection_filter.as_deref().is_none_or(|c| e.collection == c))
                .filter(|e| site_filter.as_deref().is_none_or(|s| e.site == s))
                .filter(|e| {
                    let (title_slot, desc_slot) = resolve_entry_seo_field_handles(&graph, e);
                    (title_slot.is_some() || desc_slot.is_some())
                        && (!missing_only || entry_is_missing_seo(&graph, e))
                })
                .cloned()
                .collect();
            entries.sort_by(|a, b| {
                a.collection
                    .cmp(&b.collection)
                    .then_with(|| a.site.cmp(&b.site))
                    .then_with(|| a.slug.cmp(&b.slug))
                    .then_with(|| a.id.cmp(&b.id))
            });
            entries.truncate(limit);
            entries
        }
    };

    // Isolate SQL staging for external `--path` workspaces so writes never pollute the host DB,
    // and probe `ai_proposals` upfront for BOTH same-workspace and external workspaces so
    // unmigrated databases fail fast (exit 1) BEFORE burning any LLM calls.
    let same_workspace = workspace_db::is_same_workspace(state.root()).await;
    let external_conn_guard: Option<ScopedDatabaseConnection> = if cmd.stage_review {
        if same_workspace {
            let manager = laravel::db::manager();
            let default_name = manager.default_connection_name();
            let base_path = laravel::config().app.base_path.clone();
            let source_ready = manager
                .configuration(&default_name)
                .ok()
                .is_some_and(|cfg| crate::app::connection_source_ready(&cfg.source, &base_path));
            if !source_ready {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
                    "No initialized operational database found for this workspace; run `stoke migrate --force` first.",
                    1,
                );
            }
            let conn = match manager.connection(&default_name) {
                Ok(c) => c,
                Err(err) => {
                    return emit_seo_fill_error(
                        console,
                        cmd.json,
                        mode,
                        dry_run,
                        collection_filter,
                        site_filter,
                        missing_only,
                        &format!("Failed to open operational database: {err}"),
                        1,
                    );
                }
            };
            if !workspace_db::has_all_tables(&conn, &["ai_proposals"]).await {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
                    "Operational database is missing required table `ai_proposals`; run `stoke migrate --force` first.",
                    1,
                );
            }
            None
        } else {
            let Some(conn_cfg) = workspace_db::build_external_workspace_db_config(state.root())
            else {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
                    &format!(
                        "No existing operational database found for external workspace '{}'; run `stoke migrate --force` in that workspace first.",
                        state.root().display()
                    ),
                    1,
                );
            };
            let conn_name =
                workspace_db::external_workspace_connection_name("stoke_ai_seo_fill", state.root());
            let guard = ScopedDatabaseConnection::register(conn_name, conn_cfg);
            let conn = match laravel::db::manager().connection(guard.name()) {
                Ok(c) => c,
                Err(err) => {
                    return emit_seo_fill_error(
                        console,
                        cmd.json,
                        mode,
                        dry_run,
                        collection_filter,
                        site_filter,
                        missing_only,
                        &format!(
                            "Failed to open operational database for external workspace '{}': {err}",
                            state.root().display()
                        ),
                        1,
                    );
                }
            };
            if !workspace_db::has_all_tables(&conn, &["ai_proposals"]).await {
                return emit_seo_fill_error(
                    console,
                    cmd.json,
                    mode,
                    dry_run,
                    collection_filter,
                    site_filter,
                    missing_only,
                    &format!(
                        "Operational database for external workspace '{}' is missing required table `ai_proposals`; run `stoke migrate --force` first.",
                        state.root().display()
                    ),
                    1,
                );
            }
            Some(guard)
        }
    } else {
        None
    };

    let draft_only_policy = state.config.ai.draft_only_policy;
    let mut items = Vec::with_capacity(targets.len());
    let mut written_paths: Vec<String> = Vec::new();
    let mut seen_written_paths: HashSet<String> = HashSet::new();
    let mut processed = 0usize;
    let mut applied = 0usize;
    let mut staged = 0usize;
    let mut failed = 0usize;

    for entry in &targets {
        if cmd.apply && draft_only_policy {
            let pre_graph = state.content_store.load();
            let pre_entry = pre_graph
                .entries_by_id
                .get(&entry.id)
                .map(AsRef::as_ref)
                .unwrap_or(entry.as_ref());
            if entry_requires_publish_permission(&pre_graph, pre_entry) {
                failed += 1;
                items.push(AiSeoFillCliItem {
                    entry_id: entry.id.clone(),
                    collection: entry.collection.clone(),
                    site: entry.site.clone(),
                    slug: entry.slug.clone(),
                    status: status_slug(pre_entry.status).to_owned(),
                    seo_title: None,
                    seo_description: None,
                    excerpt: None,
                    proposal_id: None,
                    applied: false,
                    staged: false,
                    error: Some(
                        "Refused to write SEO metadata directly to a live Published/Scheduled entry (or an origin with a live localized translation) while ai.draft_only_policy is enabled; pass --stage-review instead.".to_owned(),
                    ),
                });
                continue;
            }
        }

        if let Err(err) = ensure_daily_budget_available(&state.config.ai).await {
            failed += 1;
            items.push(failed_seo_item(entry, &err.to_string()));
            if matches!(err, AiServiceError::BudgetExhausted) {
                break;
            }
            continue;
        }

        let gen_res = if let Some(ref guard) = external_conn_guard {
            laravel::db::manager()
                .using_connection(
                    guard.name(),
                    generate_seo_meta_for_entry(&state, entry, ai_cfg),
                )
                .await
        } else {
            generate_seo_meta_for_entry(&state, entry, ai_cfg).await
        };
        match gen_res {
            Ok(result) => {
                if dry_run {
                    processed += 1;
                    items.push(AiSeoFillCliItem {
                        entry_id: entry.id.clone(),
                        collection: entry.collection.clone(),
                        site: entry.site.clone(),
                        slug: entry.slug.clone(),
                        status: status_slug(entry.status).to_owned(),
                        seo_title: Some(result.meta.seo_title),
                        seo_description: Some(result.meta.seo_description),
                        excerpt: Some(result.meta.excerpt),
                        proposal_id: None,
                        applied: false,
                        staged: false,
                        error: None,
                    });
                } else if cmd.stage_review {
                    let payload_val = json!({
                        "expectedEtag": entry.content_hash,
                        "seoTitle": result.meta.seo_title,
                        "seoDescription": result.meta.seo_description,
                        "excerpt": result.meta.excerpt,
                        "suggestedKeywords": result.meta.suggested_keywords,
                        "provider": result.provider,
                        "model": result.model,
                        "totalTokens": result.usage.total_tokens(),
                    });
                    let payload_str =
                        serde_json::to_string(&payload_val).unwrap_or_else(|_| "{}".to_owned());
                    let stage_res = if let Some(ref guard) = external_conn_guard {
                        laravel::db::manager()
                            .using_connection(
                                guard.name(),
                                stage_ai_proposal(
                                    "seo_metadata",
                                    entry.id.clone(),
                                    Some(entry.collection.clone()),
                                    Some(entry.site.clone()),
                                    payload_str,
                                    None,
                                ),
                            )
                            .await
                    } else {
                        stage_ai_proposal(
                            "seo_metadata",
                            entry.id.clone(),
                            Some(entry.collection.clone()),
                            Some(entry.site.clone()),
                            payload_str,
                            None,
                        )
                        .await
                    };

                    match stage_res {
                        Ok(created) => {
                            if same_workspace {
                                let _ = laravel::event::dispatch(McpActionLogged {
                                    actor_type: "ai_sdk".to_owned(),
                                    actor_id: Some("Stoke CLI".to_owned()),
                                    transport: Some("laravel_ai".to_owned()),
                                    action: "ai.seo.proposed".to_owned(),
                                    target_path: Some(
                                        entry.source_path.to_string_lossy().replace('\\', "/"),
                                    ),
                                    outcome: "awaiting_approval".to_owned(),
                                    duration_ms: None,
                                    created_at: Utc::now().to_rfc3339(),
                                })
                                .await;
                            }
                            processed += 1;
                            staged += 1;
                            items.push(AiSeoFillCliItem {
                                entry_id: entry.id.clone(),
                                collection: entry.collection.clone(),
                                site: entry.site.clone(),
                                slug: entry.slug.clone(),
                                status: status_slug(entry.status).to_owned(),
                                seo_title: Some(result.meta.seo_title),
                                seo_description: Some(result.meta.seo_description),
                                excerpt: Some(result.meta.excerpt),
                                proposal_id: Some(created.id),
                                applied: false,
                                staged: true,
                                error: None,
                            });
                        }
                        Err(err) => {
                            failed += 1;
                            items.push(failed_seo_item(entry, &err.to_string()));
                        }
                    }
                } else {
                    // `--apply`: re-check draft-only policy against a fresh graph snapshot right
                    // before writing, and persist only declared/missing SEO slots with ETag guard.
                    let fresh_graph = state.content_store.load();
                    let Some(fresh_entry) = fresh_graph.entries_by_id.get(&entry.id).cloned()
                    else {
                        failed += 1;
                        items.push(failed_seo_item(
                            entry,
                            &format!("Entry '{}' no longer exists on disk.", entry.id),
                        ));
                        continue;
                    };
                    if draft_only_policy
                        && entry_requires_publish_permission(&fresh_graph, &fresh_entry)
                    {
                        failed += 1;
                        items.push(AiSeoFillCliItem {
                            entry_id: entry.id.clone(),
                            collection: entry.collection.clone(),
                            site: entry.site.clone(),
                            slug: entry.slug.clone(),
                            status: status_slug(fresh_entry.status).to_owned(),
                            seo_title: None,
                            seo_description: None,
                            excerpt: None,
                            proposal_id: None,
                            applied: false,
                            staged: false,
                            error: Some(
                                "Refused to write SEO metadata directly to a live Published/Scheduled entry (or an origin with a live localized translation) while ai.draft_only_policy is enabled; pass --stage-review instead.".to_owned(),
                            ),
                        });
                        continue;
                    }
                    if fresh_entry.content_hash != entry.content_hash {
                        failed += 1;
                        items.push(failed_seo_item(
                            &fresh_entry,
                            &format!(
                                "Entry '{}' was modified concurrently on disk (ETag mismatch); re-run to retry.",
                                fresh_entry.id
                            ),
                        ));
                        continue;
                    }
                    let (title_target, desc_target) =
                        resolve_entry_seo_field_handles(&fresh_graph, &fresh_entry);
                    drop(fresh_graph);

                    if title_target.is_none() && desc_target.is_none() {
                        failed += 1;
                        items.push(failed_seo_item(
                            &fresh_entry,
                            "Blueprint declares no SEO fields.",
                        ));
                        continue;
                    }

                    let mut next_data = fresh_entry.data.clone();
                    let mut written_title: Option<String> = None;
                    let mut written_description: Option<String> = None;
                    if let Some(target) = title_target {
                        let should_write =
                            !missing_only || read_seo_field_target(&next_data, &target).is_none();
                        if should_write {
                            apply_seo_field_target(
                                &mut next_data,
                                target,
                                result.meta.seo_title.clone(),
                            );
                            written_title = Some(result.meta.seo_title.clone());
                        }
                    }
                    if let Some(target) = desc_target {
                        let should_write =
                            !missing_only || read_seo_field_target(&next_data, &target).is_none();
                        if should_write {
                            apply_seo_field_target(
                                &mut next_data,
                                target,
                                result.meta.seo_description.clone(),
                            );
                            written_description = Some(result.meta.seo_description.clone());
                        }
                    }

                    match state
                        .content_store
                        .upsert_entry(UpsertEntryInput {
                            id: Some(fresh_entry.id.clone()),
                            collection: fresh_entry.collection.clone(),
                            blueprint: Some(fresh_entry.blueprint.clone()),
                            site: Some(fresh_entry.site.clone()),
                            origin_id: fresh_entry.origin_id.clone(),
                            slug: fresh_entry.slug.clone(),
                            status: fresh_entry.status,
                            published_at: fresh_entry.published_at,
                            updated_at: None,
                            updated_by: Some("Stoke CLI".to_owned()),
                            data: next_data,
                            body_markdown: fresh_entry.body_markdown.clone(),
                            expected_etag: Some(fresh_entry.content_hash.clone()),
                            coercion_options: CoercionOptions::default(),
                        })
                        .await
                    {
                        Ok(saved) => {
                            let rel = saved.source_path.to_string_lossy().replace('\\', "/");
                            if seen_written_paths.insert(rel.clone()) {
                                written_paths.push(rel);
                            }
                            processed += 1;
                            applied += 1;
                            items.push(AiSeoFillCliItem {
                                entry_id: fresh_entry.id.clone(),
                                collection: fresh_entry.collection.clone(),
                                site: fresh_entry.site.clone(),
                                slug: fresh_entry.slug.clone(),
                                status: status_slug(fresh_entry.status).to_owned(),
                                seo_title: written_title,
                                seo_description: written_description,
                                excerpt: Some(result.meta.excerpt),
                                proposal_id: None,
                                applied: true,
                                staged: false,
                                error: None,
                            });
                        }
                        Err(err) => {
                            failed += 1;
                            items.push(failed_seo_item(&fresh_entry, &err.to_string()));
                        }
                    }
                }
            }
            Err(err) => {
                let is_budget = matches!(err, AiServiceError::BudgetExhausted);
                failed += 1;
                items.push(failed_seo_item(entry, &err.to_string()));
                if is_budget {
                    break;
                }
            }
        }
    }

    if cmd.apply && !written_paths.is_empty() {
        let collection_label = collection_filter.as_deref().unwrap_or("entries");
        let slug_label = format!("{applied} {}", if applied == 1 { "entry" } else { "entries" });
        let author = stoke_git::GitAuthor::new("Stoke CLI", "cli@stoke.local");
        if same_workspace {
            state
                .auto_commit_if_enabled(
                    &written_paths,
                    collection_label,
                    "seo-fill",
                    &slug_label,
                    &author,
                )
                .await;
        } else {
            let git_cfg = state.content_store.config().git.clone();
            if git_cfg.enabled && git_cfg.auto_commit {
                let _ = state
                    .git_service
                    .auto_commit_paths(
                        &git_cfg,
                        &written_paths,
                        collection_label,
                        "seo-fill",
                        &slug_label,
                        &author,
                    )
                    .await;
            }
        }
    }

    let report = AiSeoFillCliReport {
        ok: failed == 0,
        mode: mode.to_owned(),
        dry_run,
        collection: collection_filter,
        site: site_filter,
        missing_only,
        targeted: targets.len(),
        processed,
        applied,
        staged,
        failed,
        error: None,
        items,
    };

    if cmd.json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize ai:seo-fill report: {err}"))
        })?;
        console.line(payload);
    } else {
        console.info(format!(
            "AI SEO fill ({}): targeted {}, processed {}, applied {}, staged {}, failed {}.",
            report.mode,
            report.targeted,
            report.processed,
            report.applied,
            report.staged,
            report.failed
        ));
        for item in &report.items {
            if let Some(ref err) = item.error {
                console.error(format!(
                    "  [FAIL] {}/{} ({}): {err}",
                    item.collection, item.slug, item.entry_id
                ));
            } else {
                let tag = if item.applied {
                    "APPLIED"
                } else if item.staged {
                    "STAGED"
                } else {
                    "DRY-RUN"
                };
                let title_preview = item.seo_title.as_deref().unwrap_or("");
                console.line(format!(
                    "  [{tag}] {}/{} ({}): \"{title_preview}\"",
                    item.collection, item.slug, item.entry_id
                ));
            }
        }
    }

    Ok(if failed == 0 { 0 } else { 1 })
}

fn failed_seo_item(entry: &Entry, raw_error: &str) -> AiSeoFillCliItem {
    AiSeoFillCliItem {
        entry_id: entry.id.clone(),
        collection: entry.collection.clone(),
        site: entry.site.clone(),
        slug: entry.slug.clone(),
        status: status_slug(entry.status).to_owned(),
        seo_title: None,
        seo_description: None,
        excerpt: None,
        proposal_id: None,
        applied: false,
        staged: false,
        error: Some(crate::services::ai_audit::redact_secrets(raw_error)),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_seo_fill_error(
    console: &mut Console,
    as_json: bool,
    mode: &str,
    dry_run: bool,
    collection: Option<String>,
    site: Option<String>,
    missing_only: bool,
    message: &str,
    code: u8,
) -> laravel::Result<u8> {
    let safe_message = crate::services::ai_audit::redact_secrets(message);
    if as_json {
        let report = AiSeoFillCliReport {
            ok: false,
            mode: mode.to_owned(),
            dry_run,
            collection,
            site,
            missing_only,
            targeted: 0,
            processed: 0,
            applied: 0,
            staged: 0,
            failed: 0,
            error: Some(safe_message),
            items: Vec::new(),
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize ai:seo-fill error: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(safe_message);
    }
    Ok(code)
}

fn sanitize_lock_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}
