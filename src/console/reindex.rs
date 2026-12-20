//! `stoke search:reindex [--path <DIR>] [--json]` isolated console command (`R7.1` Wave 4).
//!
//! Reloads the flat-file `ContentStore`, rebuilds the in-memory SQLite FTS5 search index, and
//! atomically synchronizes the operational SQL `content_fts` table when migrated.

use std::path::PathBuf;
use std::time::Instant;

use laravel::console::{Console, clap};
use laravel::db;
use laravel::time::{Span, ToSpan};
use serde::{Deserialize, Serialize};
use stoke_core::search::{SearchIndex, extract_searchable_entry_fields_in_graph};

use crate::state::AppState;

/// Structured report emitted by `stoke search:reindex --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchReindexReport {
    /// `true` when the search index rebuilt cleanly.
    pub ok: bool,
    /// Number of entries indexed into full-text search.
    pub indexed_entries: usize,
    /// Number of taxonomy terms present in the loaded content graph.
    pub indexed_terms: usize,
    /// `true` when the operational SQL `content_fts` table was also rebuilt atomically.
    pub sql_fts_synced: bool,
    /// Wall-clock rebuild duration in milliseconds.
    pub duration_ms: u64,
}

/// Isolated CLI command rebuilding Stoke's full-text search index.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "search:reindex",
    alias = "stoke:search:reindex",
    about = "Rebuild Stoke's full-text search index from flat-file content"
)]
pub struct SearchReindexCommand {
    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Emit structured JSON summary to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command(isolated, isolated_exit_code = 1)]
impl SearchReindexCommand {
    fn isolatable_id(&self) -> String {
        let target = self
            .path
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let digest = blake3::hash(target.to_string_lossy().as_bytes()).to_hex();
        digest[..16].to_owned()
    }

    fn isolation_lock_expires_at(&self) -> Span {
        10.minutes()
    }

    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let started = Instant::now();

        let state = match &self.path {
            Some(dir) => match AppState::load_from_root(dir) {
                Ok(state) => state,
                Err(err) => {
                    console.error(format!("Failed to load Stoke workspace: {err}"));
                    return Ok(1);
                }
            },
            None => match laravel::resolve::<AppState>().await {
                Ok(state) => (*state).clone(),
                Err(err) => {
                    console.error(format!("Failed to resolve AppState: {err}"));
                    return Ok(1);
                }
            },
        };

        if let Err(err) = state.content_store.reload_full().await {
            console.error(format!("Failed to reload ContentStore: {err}"));
            return Ok(1);
        }

        let index = match state.search_index().await {
            Ok(idx) => idx,
            Err(err) => {
                console.error(format!("Failed to initialize FTS5 search index: {err}"));
                return Ok(1);
            }
        };

        let graph = state.content_store.load();
        if let Err(err) = index.rebuild_all(&graph).await {
            console.error(format!("Failed to rebuild FTS5 search index: {err}"));
            return Ok(1);
        }

        let sql_fts_synced = sync_operational_content_fts(&graph).await?;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
        let report = SearchReindexReport {
            ok: true,
            indexed_entries: graph.entries_by_id.len(),
            indexed_terms: graph.terms_by_id.len(),
            sql_fts_synced,
            duration_ms,
        };

        if self.json {
            let payload = serde_json::to_string_pretty(&report).map_err(|err| {
                std::io::Error::other(format!("failed to serialize reindex report: {err}"))
            })?;
            console.line(payload);
        } else {
            console.info(format!(
                "Rebuilt search index ({} entries, {} terms, sql_fts_synced={}) in {}ms.",
                report.indexed_entries,
                report.indexed_terms,
                report.sql_fts_synced,
                report.duration_ms,
            ));
        }

        Ok(0)
    }
}

async fn sync_operational_content_fts(
    graph: &stoke_core::store::ContentGraph,
) -> laravel::Result<bool> {
    let Ok(conn) = db::default_connection() else {
        return Ok(false);
    };
    if !conn.schema().has_table("content_fts").await.unwrap_or(false) {
        return Ok(false);
    }

    let mut entries: Vec<_> = graph.entries_by_id.values().collect();
    entries.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.site.cmp(&b.site)));

    let rows: Vec<(String, String, String, String, String, String)> = entries
        .into_iter()
        .map(|entry| {
            let (title, body_text) = extract_searchable_entry_fields_in_graph(entry, graph);
            (
                entry.id.clone(),
                entry.collection.clone(),
                entry.site.clone(),
                title,
                entry.slug.clone(),
                body_text,
            )
        })
        .collect();

    db::transaction(async move |_tx| {
        db::query!("DELETE FROM content_fts").delete().await?;
        for (entry_id, collection, site, title, slug, body_text) in rows {
            db::query!(
                "INSERT INTO content_fts (entry_id, collection, site, title, slug, body_text) VALUES ({entry_id}, {collection}, {site}, {title}, {slug}, {body_text})"
            )
            .insert()
            .await?;
        }
        Ok::<_, laravel::Error>(())
    })
    .await?;

    Ok(true)
}
