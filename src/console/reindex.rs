//! `stoke search:reindex [--path <DIR>] [--json]` isolated console command (`R7.1` Wave 4).
//!
//! Reloads the flat-file `ContentStore`, rebuilds the in-memory SQLite FTS5 search index, and
//! atomically synchronizes the target workspace's operational SQL `content_fts` table when
//! migrated (never mutating the host workspace's database when `--path` targets an external root).

use std::path::{Path, PathBuf};
use std::time::Instant;

use laravel::config::ai::Ai;
use laravel::console::{Console, clap};
use laravel::context::Context;
use laravel::db;
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use stoke_core::config::StokeConfig;
use stoke_core::search::{
    SearchIndex, SemanticSearchIndex, extract_searchable_entry_fields_in_graph,
};

use crate::app::connection_source_ready;
use crate::compat::ai::build_ai_config_for_workspace;
use crate::console::workspace_db::{
    ScopedDatabaseConnection, build_external_workspace_db_config,
    external_workspace_connection_name, is_same_workspace, parse_dotenv_file,
    resolve_workspace_signing_key,
};
use crate::services::semantic_search::LaravelSemanticSearch;
use crate::state::AppState;

const REINDEX_ISOLATION_LOCK_KEY: &str = "framework/command:14:search:reindex";

/// Semantic vector reindex summary included in [`SearchReindexReport`] when `--semantic` is passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticReindexSummary {
    /// Number of entries freshly embedded and persisted.
    pub indexed: usize,
    /// Number of unchanged entries skipped via BLAKE3 `content_hash` + provider/model/dimensions match.
    pub skipped: usize,
    /// Number of stale embedding rows removed for deleted entries.
    pub removed: usize,
}

/// Structured report emitted by `stoke search:reindex --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchReindexReport {
    /// `true` when the search index rebuilt cleanly.
    pub ok: bool,
    /// Optional top-level error message when reindexing failed or was blocked by an isolation lock.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Number of entries indexed into full-text search.
    pub indexed_entries: usize,
    /// Number of taxonomy terms present in the loaded content graph.
    pub indexed_terms: usize,
    /// `true` when the target workspace's operational SQL `content_fts` table was also rebuilt atomically.
    pub sql_fts_synced: bool,
    /// Optional semantic vector embedding rebuild counts (populated when `--semantic` is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic: Option<SemanticReindexSummary>,
    /// Wall-clock rebuild duration in milliseconds.
    pub duration_ms: u64,
}

/// Isolated CLI command rebuilding Stoke's full-text (and optional semantic vector) search index.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "search:reindex",
    alias = "stoke:search:reindex",
    about = "Rebuild Stoke's full-text (and optional semantic vector) search index from flat-file content"
)]
pub struct SearchReindexCommand {
    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// Also rebuild semantic vector embeddings in `entry_embeddings` (skips unchanged hashes).
    #[arg(long)]
    pub semantic: bool,

    /// Emit structured JSON summary to stdout.
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl SearchReindexCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let as_json = self.json;
        let lock = match laravel::cache::lock(REINDEX_ISOLATION_LOCK_KEY, 10.minutes()) {
            Ok(lock) => lock,
            Err(err) => {
                return emit_reindex_error(
                    console,
                    as_json,
                    &format!("Failed to initialize search:reindex lock: {err}"),
                );
            }
        };
        let lock_res = match lock.get(|| execute_reindex(self, console)).await {
            Ok(res) => res,
            Err(err) => {
                return emit_reindex_error(
                    console,
                    as_json,
                    &format!("Failed while running search:reindex: {err}"),
                );
            }
        };
        if let Some(code) = lock_res {
            return Ok(code);
        }

        let msg = "The [search:reindex] command is already running.";
        if as_json {
            emit_reindex_error(console, true, msg)
        } else {
            console.line(msg);
            Ok(1)
        }
    }
}

async fn execute_reindex(cmd: SearchReindexCommand, console: &mut Console) -> laravel::Result<u8> {
    let started = Instant::now();

    let state = match &cmd.path {
        Some(dir) => match load_workspace_state_fallible(dir) {
            Ok(state) => state,
            Err(err) => {
                return emit_reindex_error(
                    console,
                    cmd.json,
                    &format!("Failed to load Stoke workspace: {err}"),
                );
            }
        },
        None => match laravel::resolve::<AppState>().await {
            Ok(state) => (*state).clone(),
            Err(err) => {
                return emit_reindex_error(
                    console,
                    cmd.json,
                    &format!("Failed to resolve AppState: {err}"),
                );
            }
        },
    };

    if let Err(err) = state.content_store.reload_full().await {
        return emit_reindex_error(
            console,
            cmd.json,
            &format!("Failed to reload ContentStore: {err}"),
        );
    }

    let index = match state.search_index().await {
        Ok(idx) => idx,
        Err(err) => {
            return emit_reindex_error(
                console,
                cmd.json,
                &format!("Failed to initialize FTS5 search index: {err}"),
            );
        }
    };

    let graph = state.content_store.load();
    if let Err(err) = index.rebuild_all(&graph).await {
        return emit_reindex_error(
            console,
            cmd.json,
            &format!("Failed to rebuild FTS5 search index: {err}"),
        );
    }

    let sql_fts_synced =
        match sync_operational_content_fts(&graph, state.root(), cmd.json, console).await {
            Ok(synced) => synced,
            Err(err) => {
                return emit_reindex_error(
                    console,
                    cmd.json,
                    &format!("Failed to sync operational SQL FTS table: {err}"),
                );
            }
        };

    let semantic = if cmd.semantic {
        match rebuild_semantic_embeddings(&state, &graph).await {
            Ok(summary) => Some(summary),
            Err(err) => {
                return emit_reindex_error(
                    console,
                    cmd.json,
                    &format!("Failed to rebuild semantic search embeddings: {err}"),
                );
            }
        }
    } else {
        None
    };

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(0);
    let report = SearchReindexReport {
        ok: true,
        error: None,
        indexed_entries: graph.entries_by_id.len(),
        indexed_terms: graph.terms_by_id.len(),
        sql_fts_synced,
        semantic,
        duration_ms,
    };

    if cmd.json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize reindex report: {err}"))
        })?;
        console.line(payload);
    } else if let Some(ref sem) = report.semantic {
        console.info(format!(
            "Rebuilt search index ({} entries, {} terms, sql_fts_synced={}, semantic: indexed={}, skipped={}, removed={}) in {}ms.",
            report.indexed_entries,
            report.indexed_terms,
            report.sql_fts_synced,
            sem.indexed,
            sem.skipped,
            sem.removed,
            report.duration_ms,
        ));
    } else {
        console.info(format!(
            "Rebuilt search index ({} entries, {} terms, sql_fts_synced={}) in {}ms.",
            report.indexed_entries, report.indexed_terms, report.sql_fts_synced, report.duration_ms,
        ));
    }

    Ok(0)
}

fn emit_reindex_error(console: &mut Console, as_json: bool, message: &str) -> laravel::Result<u8> {
    let safe_message = crate::services::ai_audit::redact_secrets(message);
    if as_json {
        let report = SearchReindexReport {
            ok: false,
            error: Some(safe_message),
            indexed_entries: 0,
            indexed_terms: 0,
            sql_fts_synced: false,
            semantic: None,
            duration_ms: 0,
        };
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize reindex error report: {err}"))
        })?;
        console.line(payload);
    } else {
        console.error(safe_message);
    }
    Ok(1)
}

fn load_workspace_state_fallible(root: &Path) -> Result<AppState, String> {
    if !root.is_dir() {
        return Err(format!(
            "workspace directory '{}' does not exist or is not a directory",
            root.display()
        ));
    }
    let dotenv = parse_dotenv_file(&root.join(".env"));
    let config_path = root.join("config/stoke.yaml");
    let config = StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
        std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
    })
    .map_err(|err| {
        format!(
            "failed to load configuration at '{}': {err}",
            root.display()
        )
    })?;
    let signing_key = resolve_workspace_signing_key(&dotenv);
    let state =
        AppState::try_from_config_with_signing_key(root.to_path_buf(), config, signing_key)?;
    let dotenv_for_reload = std::sync::Arc::new(dotenv);
    state
        .content_store
        .set_config_env_lookup(std::sync::Arc::new(move |key| {
            std::env::var(key)
                .ok()
                .or_else(|| dotenv_for_reload.get(key).cloned())
        }));
    Ok(state)
}

pub(crate) async fn sync_operational_content_fts(
    graph: &stoke_core::store::ContentGraph,
    target_root: &Path,
    as_json: bool,
    console: &mut Console,
) -> laravel::Result<bool> {
    let base_path = laravel::config().app.base_path.clone();
    if is_same_workspace(target_root).await {
        let manager = db::manager();
        let default_name = manager.default_connection_name();
        if let Ok(cfg) = manager.configuration(&default_name) {
            if !connection_source_ready(&cfg.source, &base_path) {
                return Ok(false);
            }
            let Ok(conn) = manager.connection(&default_name) else {
                return Ok(false);
            };
            return sync_content_fts_on_connection(&conn, graph).await;
        }
        // If no default DB connection is configured (e.g., workspace has `storage/stoke.sqlite`
        // on disk without a `.env` file, leaving `DB_CONNECTION` at Laravel's unconfigured
        // `postgres` default), fall through to local SQLite inspection below.
    }

    // Explicit `--path <OTHER_DIR>` targeting a different workspace: inspect `<root>/.env` and
    // `<root>/storage/stoke.sqlite` without creating missing DB files, and NEVER touch the host
    // workspace's default database connection.
    let Some(conn_cfg) = build_external_workspace_db_config(target_root) else {
        tracing::warn!(
            target: "stoke::search",
            root = %target_root.display(),
            "skipping SQL content_fts sync for external workspace because no existing database file was found"
        );
        if !as_json {
            console.warn(format!(
                "Skipping SQL content_fts sync for external workspace '{}': no existing operational database found.",
                target_root.display()
            ));
        }
        return Ok(false);
    };

    let conn = db::manager().connect(conn_cfg)?;
    let synced = sync_content_fts_on_connection(&conn, graph).await;
    conn.close().await;
    synced
}

pub(crate) async fn rebuild_semantic_embeddings(
    state: &AppState,
    graph: &stoke_core::store::ContentGraph,
) -> Result<SemanticReindexSummary, String> {
    let ctx = Context::current()
        .ok_or_else(|| "cannot run semantic reindex outside a booted Laravel context".to_owned())?;

    let base_path = laravel::config().app.base_path.clone();
    let target_root = state.root();
    let mut semantic = LaravelSemanticSearch::from_state(state, ctx);
    let _ephemeral_conn_guard: Option<ScopedDatabaseConnection>;

    if is_same_workspace(target_root).await {
        _ephemeral_conn_guard = None;
        let manager = db::manager();
        let default_name = manager.default_connection_name();
        let cfg = manager
            .configuration(&default_name)
            .map_err(|err| format!("database configuration unavailable: {err}"))?;
        if !connection_source_ready(&cfg.source, &base_path) {
            return Err(
                "operational database is not ready yet; run `stoke migrate --force` first."
                    .to_owned(),
            );
        }
    } else {
        let conn_cfg = build_external_workspace_db_config(target_root).ok_or_else(|| {
            format!(
                "no existing operational database found for external workspace '{}'",
                target_root.display()
            )
        })?;
        let host_ai = laravel::config().section::<Ai>().clone();
        let ws_ai = build_ai_config_for_workspace(&host_ai, &state.config)?;
        let conn_name = external_workspace_connection_name("stoke_reindex_semantic", target_root);
        let guard = ScopedDatabaseConnection::register(conn_name, conn_cfg);
        semantic = semantic
            .with_connection(guard.name().to_owned())
            .with_ai_config(ws_ai);
        _ephemeral_conn_guard = Some(guard);
    }

    let report = semantic
        .rebuild_all(graph)
        .await
        .map_err(|err| crate::services::ai_audit::sanitize_error(&err.to_string()))?;
    Ok(SemanticReindexSummary {
        indexed: report.indexed,
        skipped: report.skipped,
        removed: report.removed,
    })
}

async fn sync_content_fts_on_connection(
    conn: &db::Connection,
    graph: &stoke_core::store::ContentGraph,
) -> laravel::Result<bool> {
    if !conn
        .schema()
        .has_table("content_fts")
        .await
        .unwrap_or(false)
    {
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

    conn.transaction(async move |tx| {
        db::query!(tx, "DELETE FROM content_fts").delete().await?;
        for (entry_id, collection, site, title, slug, body_text) in rows {
            db::query!(
                tx,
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

#[cfg(test)]
mod tests {
    use std::fs;

    use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};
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

    fn seed_workspace_entry(root: &Path, id: &str, slug: &str, title: &str) {
        write_file(
            root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ntemplate: pages/show.html\n",
        );
        write_file(
            root,
            &format!("content/collections/pages/{slug}.md"),
            &format!(
                "---\nid: {id}\nblueprint: collections/pages/page\nslug: {slug}\nstatus: published\ntitle: {title}\n---\n\nBody for {title}.\n"
            ),
        );
        write_file(
            root,
            "templates/pages/show.html",
            "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
        );
    }

    #[tokio::test]
    async fn reindex_external_path_never_corrupts_host_fts_updates_external_db_and_handles_broken_workspace()
     {
        let host_dir = TempDir::new().expect("host dir");
        seed_workspace_entry(host_dir.path(), "host_entry_1", "host-home", "Host Home");

        let app = crate::app::configure_with_root(host_dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1yZWluZGV4LXRlc3Qta2V5LTMyYnk=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        // 1. Reindex host workspace -> host `content_fts` contains `host_entry_1`.
        let host_res = app.command("search:reindex --json").await;
        host_res.assert_successful();
        let host_report: SearchReindexReport =
            serde_json::from_str(host_res.output()).expect("host reindex json");
        assert!(host_report.ok);
        assert!(host_report.sql_fts_synced);
        assert_eq!(host_report.indexed_entries, 1);

        // 2. External workspace WITHOUT an operational SQLite file -> skips SQL sync and leaves
        //    host `content_fts` completely untouched (and never creates a stray sqlite file).
        let ext_no_db = TempDir::new().expect("external no db dir");
        seed_workspace_entry(ext_no_db.path(), "ext_only_1", "ext-page", "External Only");

        let ext_no_db_res = app
            .command(&format!(
                "search:reindex --path {} --json",
                ext_no_db.path().display()
            ))
            .await;
        ext_no_db_res.assert_successful();
        let ext_no_db_report: SearchReindexReport =
            serde_json::from_str(ext_no_db_res.output()).expect("ext no db json");
        assert!(ext_no_db_report.ok);
        assert!(!ext_no_db_report.sql_fts_synced);
        assert_eq!(ext_no_db_report.indexed_entries, 1);
        assert!(!ext_no_db.path().join("storage/stoke.sqlite").exists());

        app.scope(async || {
            let host_ids: Vec<String> = db::query!("SELECT entry_id FROM content_fts")
                .select_as::<(String,)>()
                .await
                .expect("query host content_fts")
                .into_iter()
                .map(|(id,)| id)
                .collect();
            assert_eq!(
                host_ids,
                vec!["host_entry_1".to_owned()],
                "external reindex must NEVER touch host workspace content_fts"
            );
        })
        .await;

        // 3. External workspace WITH its own migrated SQLite database -> updates ONLY the
        //    external workspace's `content_fts` and leaves host `content_fts` untouched!
        let ext_with_db = TempDir::new().expect("external with db dir");
        seed_workspace_entry(
            ext_with_db.path(),
            "ext_db_entry_1",
            "ext-db-page",
            "External DB Entry",
        );
        let ext_db_path = ext_with_db.path().join("storage/stoke.sqlite");
        fs::create_dir_all(ext_db_path.parent().unwrap()).expect("create storage dir");
        app.scope(async || {
            let ext_conn = db::manager()
                .connect(DbConnectionConfig::sqlite(
                    SqliteOptions::new()
                        .filename(&ext_db_path)
                        .create_if_missing(true),
                ))
                .expect("create external sqlite");
            db::query!(
                &ext_conn,
                "CREATE TABLE content_fts (entry_id TEXT, collection TEXT, site TEXT, title TEXT, slug TEXT, body_text TEXT)"
            )
            .statement()
            .await
            .expect("create external content_fts table");
            ext_conn.close().await;
        })
        .await;

        let ext_db_res = app
            .command(&format!(
                "search:reindex --path {} --json",
                ext_with_db.path().display()
            ))
            .await;
        ext_db_res.assert_successful();
        let ext_db_report: SearchReindexReport =
            serde_json::from_str(ext_db_res.output()).expect("ext with db json");
        assert!(ext_db_report.ok);
        assert!(ext_db_report.sql_fts_synced);
        assert_eq!(ext_db_report.indexed_entries, 1);

        // External SQLite DB has `ext_db_entry_1`; host SQL DB STILL has ONLY `host_entry_1`.
        app.scope(async || {
            let ext_conn = db::manager()
                .connect(DbConnectionConfig::sqlite(
                    SqliteOptions::new()
                        .filename(&ext_db_path)
                        .create_if_missing(false),
                ))
                .expect("open external sqlite");
            let ext_ids: Vec<String> = db::query!(&ext_conn, "SELECT entry_id FROM content_fts")
                .select_as::<(String,)>()
                .await
                .expect("query external content_fts")
                .into_iter()
                .map(|(id,)| id)
                .collect();
            ext_conn.close().await;
            assert_eq!(ext_ids, vec!["ext_db_entry_1".to_owned()]);

            let host_ids: Vec<String> = db::query!("SELECT entry_id FROM content_fts")
                .select_as::<(String,)>()
                .await
                .expect("query host content_fts")
                .into_iter()
                .map(|(id,)| id)
                .collect();
            assert_eq!(host_ids, vec!["host_entry_1".to_owned()]);
        })
        .await;

        // 4. Broken workspace (malformed YAML) fails cleanly with exit 1 & valid JSON (no panic!).
        let broken_dir = TempDir::new().expect("broken dir");
        write_file(broken_dir.path(), "config/stoke.yaml", "brand: [unclosed\n");
        let broken_res = app
            .command(&format!(
                "search:reindex --path {} --json",
                broken_dir.path().display()
            ))
            .await;
        broken_res.assert_exit_code(1);
        let broken_report: SearchReindexReport =
            serde_json::from_str(broken_res.output()).expect("valid json on broken workspace");
        assert!(!broken_report.ok);
        assert!(broken_report.error.is_some());
    }

    #[tokio::test]
    async fn reindex_lock_contention_preserves_json_stdout_contract() {
        let host_dir = TempDir::new().expect("host dir");
        let app = crate::app::configure_with_root(host_dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1yZWluZGV4LWxvY2sta2V5LTMyYnk=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        let (owner_tx, owner_rx) = tokio::sync::oneshot::channel::<()>();
        let (acquired_tx, acquired_rx) = tokio::sync::oneshot::channel::<()>();
        let app_for_lock = app.clone();
        let holder = tokio::spawn(async move {
            app_for_lock
                .scope(async move || {
                    let lock = laravel::cache::lock(REINDEX_ISOLATION_LOCK_KEY, 5.minutes())
                        .expect("create reindex lock");
                    assert!(lock.acquire().await.expect("acquire reindex lock"));
                    let _ = acquired_tx.send(());
                    let _ = owner_rx.await;
                    let _ = lock.release().await;
                })
                .await;
        });

        acquired_rx.await.expect("lock acquired");

        let blocked_json = app.command("search:reindex --json").await;
        blocked_json.assert_exit_code(1);
        assert!(
            blocked_json.error_output().is_empty(),
            "expected empty stderr in --json mode, got: {:?}",
            blocked_json.error_output()
        );
        let report: SearchReindexReport = serde_json::from_str(blocked_json.output())
            .expect("contended search:reindex --json must emit valid JSON");
        assert!(!report.ok);
        assert!(
            report
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("already running")
        );

        let _ = owner_tx.send(());
        holder.await.expect("lock holder finished");
    }
}
