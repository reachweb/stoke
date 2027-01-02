//! `stoke ai:alt-text [--folder ...] [--missing] [--apply] [--json]` bulk CLI command
//! (`R8.1` Wave 3).
//!
//! Scans raster assets on the configured media disk, generates accessible alt text & optional
//! captions using [`crate::ai::media::generate_asset_alt_text`] with bounded in-task
//! concurrency (preserving `laravel::context::Context` for fakes, caches, and S3 storage),
//! and updates `.meta/<file>.yaml` sidecars cleanly ONLY when `--apply` is explicitly supplied
//! (dry-run by default).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::task::Poll;

use laravel::config::ai::Ai;
use laravel::console::{Console, clap};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};

use crate::ai::media::{
    generate_asset_alt_text, is_alt_text_raster_mime, sanitize_destination_folder,
};
use crate::compat::ai::{build_ai_config_for_workspace, ensure_ai_alt_text_enabled};
use crate::console::{load_cli_workspace_state_async, normalized_lock_id};
use crate::state::AppState;

const DEFAULT_BULK_CONCURRENCY: usize = 4;
const MAX_BULK_CONCURRENCY: usize = 8;

/// Per-asset outcome emitted by `stoke ai:alt-text --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAltTextCliItem {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_caption: Option<String>,
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Structured report emitted by `stoke ai:alt-text --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAltTextCliReport {
    pub ok: bool,
    pub dry_run: bool,
    pub folder: String,
    pub missing_only: bool,
    pub scanned_raster: usize,
    pub targeted: usize,
    pub processed: usize,
    pub updated: usize,
    pub skipped: usize,
    pub failed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub items: Vec<AiAltTextCliItem>,
}

/// Bulk multimodal alt-text generator CLI command (dry-run by default unless `--apply` is passed).
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "ai:alt-text",
    alias = "stoke:ai:alt-text",
    about = "Generate accessible alt text for raster assets (dry-run by default; pass --apply to write .meta/*.yaml)"
)]
pub struct AiAltTextCommand {
    /// Optional asset folder relative to asset root (default: entire asset library).
    #[arg(long, default_value = "")]
    pub folder: String,

    /// Only process raster assets whose sidecar `alt` text is currently empty or missing.
    #[arg(long)]
    pub missing: bool,

    /// Write generated alt text & captions atomically to `.meta/*.yaml` sidecars (without `--apply`, runs in dry-run preview mode).
    #[arg(long)]
    pub apply: bool,

    /// Maximum concurrent vision generation calls (1..=8, default 4).
    #[arg(long, default_value_t = DEFAULT_BULK_CONCURRENCY)]
    pub concurrency: usize,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Emit structured JSON report to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl AiAltTextCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let as_json = self.json;
        let dry_run = !self.apply;
        let missing_only = self.missing;

        let folder = match sanitize_destination_folder(&self.folder) {
            Ok(f) => f,
            Err(err) => {
                return emit_alt_text_error(
                    console,
                    as_json,
                    dry_run,
                    &self.folder,
                    missing_only,
                    &err.to_string(),
                    2,
                );
            }
        };

        let lock_root = match &self.path {
            Some(dir) => dir.clone(),
            None => match laravel::resolve::<AppState>().await {
                Ok(state) => state.root().to_path_buf(),
                Err(_) => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            },
        };
        let lock_id = normalized_lock_id(&lock_root);
        let lock_key = format!(
            "framework/command:ai:alt-text:{lock_id}:{}",
            if folder.is_empty() {
                "root".to_owned()
            } else {
                folder.replace('/', "_")
            }
        );

        let lock = match laravel::cache::lock(&lock_key, 15.minutes()) {
            Ok(lock) => lock,
            Err(err) => {
                return emit_alt_text_error(
                    console,
                    as_json,
                    dry_run,
                    &folder,
                    missing_only,
                    &format!("Failed to initialize command lock: {err}"),
                    1,
                );
            }
        };
        match lock
            .get(|| execute_ai_alt_text(self, folder.clone(), console))
            .await
        {
            Ok(Some(code)) => Ok(code),
            Ok(None) => emit_alt_text_error(
                console,
                as_json,
                dry_run,
                &folder,
                missing_only,
                "The [ai:alt-text] command is already running for this asset folder.",
                1,
            ),
            Err(err) => emit_alt_text_error(
                console,
                as_json,
                dry_run,
                &folder,
                missing_only,
                &format!("Failed to execute [ai:alt-text]: {err}"),
                1,
            ),
        }
    }
}

async fn execute_ai_alt_text(
    cmd: AiAltTextCommand,
    folder: String,
    console: &mut Console,
) -> laravel::Result<u8> {
    let dry_run = !cmd.apply;
    let (state, workspace_override) = match &cmd.path {
        Some(dir) => match load_cli_workspace_state_async(dir).await {
            Ok(s) => (s, true),
            Err(err) => {
                return emit_alt_text_error(
                    console,
                    cmd.json,
                    dry_run,
                    &folder,
                    cmd.missing,
                    &format!("Failed to load Stoke workspace: {err}"),
                    1,
                );
            }
        },
        None => match laravel::resolve::<AppState>().await {
            Ok(s) => ((*s).clone(), false),
            Err(err) => {
                return emit_alt_text_error(
                    console,
                    cmd.json,
                    dry_run,
                    &folder,
                    cmd.missing,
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
                return emit_alt_text_error(
                    console,
                    cmd.json,
                    dry_run,
                    &folder,
                    cmd.missing,
                    &err,
                    1,
                );
            }
        }
    } else {
        None
    };
    let ai_cfg = workspace_ai_cfg.as_ref().unwrap_or(base_ai_cfg);
    if let Err(err) = ensure_ai_alt_text_enabled(&state.config, ai_cfg) {
        return emit_alt_text_error(
            console,
            cmd.json,
            dry_run,
            &folder,
            cmd.missing,
            &err.to_string(),
            1,
        );
    }

    let assets = match state.media_service.list_folder(&folder, true).await {
        Ok(items) => items,
        Err(err) => {
            return emit_alt_text_error(
                console,
                cmd.json,
                dry_run,
                &folder,
                cmd.missing,
                &format!("Failed to list assets in '{folder}': {err}"),
                1,
            );
        }
    };

    let mut scanned_raster = 0usize;
    let mut skipped = 0usize;
    let mut targets: Vec<(String, Option<String>)> = Vec::new();

    for item in assets {
        let inferred_mime = item
            .meta
            .as_ref()
            .map(|m| m.mime.as_str())
            .filter(|m| !m.trim().is_empty())
            .or_else(|| guess_raster_mime_from_ext(&item.path));

        let Some(mime) = inferred_mime.filter(|m| is_alt_text_raster_mime(m)) else {
            continue;
        };
        let _ = mime;
        scanned_raster += 1;

        let existing_alt = item
            .meta
            .as_ref()
            .and_then(|m| m.alt_text())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if cmd.missing && existing_alt.is_some() {
            skipped += 1;
            continue;
        }

        targets.push((item.path, existing_alt));
    }

    let concurrency = cmd.concurrency.clamp(1, MAX_BULK_CONCURRENCY);
    let results = run_bounded_alt_text(&state, ai_cfg, &targets, cmd.apply, concurrency).await;

    let mut processed = 0usize;
    let mut updated = 0usize;
    let mut failed = 0usize;
    for res in &results {
        if res.error.is_some() {
            failed += 1;
        } else {
            processed += 1;
            if res.applied {
                updated += 1;
            }
        }
    }

    let report = AiAltTextCliReport {
        ok: failed == 0,
        dry_run,
        folder,
        missing_only: cmd.missing,
        scanned_raster,
        targeted: targets.len(),
        processed,
        updated,
        skipped,
        failed,
        error: None,
        items: results,
    };

    if cmd.json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize ai:alt-text report: {err}"))
        })?;
        console.line(payload);
    } else {
        let mode = if report.dry_run { "dry-run" } else { "apply" };
        console.info(format!(
            "AI alt-text ({mode}): scanned {} raster asset(s), targeted {}, processed {}, updated {}, skipped {}, failed {}.",
            report.scanned_raster,
            report.targeted,
            report.processed,
            report.updated,
            report.skipped,
            report.failed
        ));
        for item in &report.items {
            if let Some(ref err) = item.error {
                console.error(format!("  [FAIL] {}: {err}", item.path));
            } else {
                let alt_preview = item.generated_alt.as_deref().unwrap_or("");
                let tag = if item.applied { "UPDATED" } else { "DRY-RUN" };
                console.line(format!("  [{tag}] {}: \"{alt_preview}\"", item.path));
            }
        }
    }

    Ok(if failed == 0 { 0 } else { 1 })
}

/// Polls up to `concurrency` alt-text generation futures concurrently inside the calling task
/// (never `tokio::spawn`) so `laravel::context::Context` task-locals (`ai::fake()`, cache,
/// S3 disk) stay active throughout execution.
async fn run_bounded_alt_text(
    state: &AppState,
    ai_cfg: &Ai,
    targets: &[(String, Option<String>)],
    apply: bool,
    concurrency: usize,
) -> Vec<AiAltTextCliItem> {
    if targets.is_empty() {
        return Vec::new();
    }

    type ItemFut<'a> = Pin<Box<dyn Future<Output = (usize, AiAltTextCliItem)> + Send + 'a>>;

    let mut in_flight: Vec<ItemFut<'_>> = Vec::with_capacity(concurrency);
    let mut ordered: Vec<Option<AiAltTextCliItem>> = vec![None; targets.len()];
    let mut next_idx = 0usize;

    while next_idx < targets.len() || !in_flight.is_empty() {
        while next_idx < targets.len() && in_flight.len() < concurrency {
            let idx = next_idx;
            let (path, existing_alt) = targets[idx].clone();
            in_flight.push(Box::pin(async move {
                let item = match generate_asset_alt_text(state, &path, apply, ai_cfg).await {
                    Ok(res) => AiAltTextCliItem {
                        path: res.path,
                        existing_alt,
                        generated_alt: Some(res.alt),
                        generated_caption: res.caption,
                        applied: res.applied,
                        error: None,
                    },
                    Err(err) => AiAltTextCliItem {
                        path,
                        existing_alt,
                        generated_alt: None,
                        generated_caption: None,
                        applied: false,
                        error: Some(crate::services::ai_audit::redact_secrets(&err.to_string())),
                    },
                };
                (idx, item)
            }));
            next_idx += 1;
        }

        let (idx, item) = std::future::poll_fn(|cx| {
            for i in 0..in_flight.len() {
                if let Poll::Ready(res) = in_flight[i].as_mut().poll(cx) {
                    drop(in_flight.swap_remove(i));
                    return Poll::Ready(res);
                }
            }
            Poll::Pending
        })
        .await;
        ordered[idx] = Some(item);
    }

    ordered.into_iter().flatten().collect()
}

fn guess_raster_mime_from_ext(path: &str) -> Option<&'static str> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => Some("image/jpeg"),
        "png" => Some("image/png"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_alt_text_error(
    console: &mut Console,
    as_json: bool,
    dry_run: bool,
    folder: &str,
    missing_only: bool,
    message: &str,
    code: u8,
) -> laravel::Result<u8> {
    let safe_message = crate::services::ai_audit::redact_secrets(message);
    if as_json {
        let report = AiAltTextCliReport {
            ok: false,
            dry_run,
            folder: folder.to_owned(),
            missing_only,
            scanned_raster: 0,
            targeted: 0,
            processed: 0,
            updated: 0,
            skipped: 0,
            failed: 0,
            error: Some(safe_message),
            items: Vec::new(),
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize ai:alt-text error: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(safe_message);
    }
    Ok(code)
}
