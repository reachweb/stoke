//! `stoke mcp [--read-only] [--draft-only] [--path <DIR>]` console command (`T3.1`).
//!
//! Launches Stoke's embedded [`StokeMcpServer`] over `stdin`/`stdout` (`rmcp` `stdio_pipes`).
//!
//! **Critical `stdout` purity invariant:** `stdout` MUST carry exclusively newline-delimited
//! JSON-RPC 2.0 frames. All `tracing` logs are routed strictly to `std::io::stderr` (and
//! installed before `Application::run()` in `src/main.rs` so `.env` `LOG_CHANNEL=stdout` can
//! never attach a `stdout` writer).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};
use laravel::console::{Console, clap};
use stoke_core::search::{SearchIndex, SqliteFts5Search};
use stoke_core::store::ContentWatcher;
use stoke_mcp::{
    CompositeAuditSink, EditorialReviewSink, McpAuditSink, McpPolicy, StokeMcpServer,
};
use tracing_subscriber::EnvFilter;

use crate::app::connection_source_ready;
use crate::services::mcp_sinks::{ReverbMcpEventHook, SqlAuditSink, SqlEditorialReviewSink};
use crate::state::{AppState, generate_ephemeral_signing_key};

/// Returns `true` when process CLI arguments invoke the `mcp` (or `stoke:mcp`) command.
///
/// Used in `src/main.rs` before `laravel::Application::run()` so a `stderr`-only `tracing`
/// subscriber is installed ahead of `Application::init_logging()`.
#[must_use]
pub fn is_mcp_stdio_invocation<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    for arg in args.into_iter().skip(1) {
        let Some(text) = arg.as_ref().to_str() else {
            return false;
        };
        if text.starts_with('-') {
            continue;
        }
        return text == "mcp" || text == "stoke:mcp";
    }
    false
}

/// Initializes a process-global `tracing_subscriber` writing strictly to `std::io::stderr`
/// with ANSI escape codes disabled.
///
/// Respects `RUST_LOG`, falling back to `LOG_LEVEL`, then `"warn"`.
/// Idempotent via `try_init()` so repeated calls (from `main.rs`, `McpCommand`, or tests)
/// never panic if a subscriber is already installed.
pub fn init_stderr_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_from_env("LOG_LEVEL"))
        .unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

/// CLI command starting the embedded Stoke CMS MCP server over `stdio`.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "mcp",
    alias = "stoke:mcp",
    about = "Run the embedded Stoke CMS MCP server over stdio"
)]
pub struct McpCommand {
    /// Restrict the MCP session to read-only introspection and verification tools (`mcp:read`).
    #[arg(long)]
    pub read_only: bool,

    /// Enforce draft-only authoring policy (omits `mcp:publish` and routes writes to drafts/review).
    #[arg(long)]
    pub draft_only: bool,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,
}

#[laravel::console::command]
impl McpCommand {
    async fn handle(self, _console: &mut Console) -> laravel::Result<u8> {
        // Defense-in-depth: ensure tracing writes strictly to stderr even when invoked
        // outside `src/main.rs`. Never write anything to stdout via `console.line` or `println!`.
        init_stderr_tracing();

        let server_res = match &self.path {
            Some(explicit_root) => {
                build_mcp_server_for_workspace(explicit_root, self.read_only, self.draft_only).await
            }
            None => {
                if let Ok(state) = laravel::resolve::<AppState>().await {
                    build_mcp_server_from_state(&state, self.read_only, self.draft_only).await
                } else {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    build_mcp_server_for_workspace(&cwd, self.read_only, self.draft_only).await
                }
            }
        };

        let server = match server_res {
            Ok(server) => server,
            Err(err) => {
                tracing::error!(target: "stoke::mcp", error = %err, "failed to initialize Stoke MCP server");
                return Ok(1);
            }
        };

        let _content_watcher = match ContentWatcher::start(Arc::clone(server.content_store())) {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                tracing::warn!(
                    target: "stoke::mcp",
                    error = %err,
                    "failed to start flat-file ContentWatcher for stdio MCP session (disk ETag checks remain active)"
                );
                None
            }
        };
        let _template_watcher = match server.templates().watch() {
            Ok(watcher) => Some(watcher),
            Err(err) => {
                tracing::warn!(
                    target: "stoke::mcp",
                    error = %err,
                    "failed to start MiniJinja TemplateWatcher for stdio MCP session"
                );
                None
            }
        };

        let policy = server.policy();
        tracing::info!(
            target: "stoke::mcp",
            read_only = policy.read_only,
            draft_only = policy.draft_only_policy,
            "starting Stoke MCP server over stdio"
        );

        match server.serve_stdio().await {
            Ok(()) => {
                tracing::info!(target: "stoke::mcp", "Stoke MCP stdio session closed");
                Ok(0)
            }
            Err(err) => {
                tracing::error!(target: "stoke::mcp", error = %err, "Stoke MCP stdio server exited with error");
                Ok(1)
            }
        }
    }
}

/// Builds a [`StokeMcpServer`] backed by an already-initialized [`AppState`].
///
/// Enforces `config.mcp.enabled` and uses an in-memory [`SqliteFts5Search`] index hydrated from
/// the live [`stoke_core::store::ContentGraph`] snapshot (with a reactive `StoreEvent` sync
/// listener holding only a `Weak<ContentStore>`) so `stdio` sessions remain completely isolated
/// from `storage/stoke.sqlite` file locks, stay up to date across mutations, and perform zero
/// disk writes under `--read-only`.
pub async fn build_mcp_server_from_state(
    state: &AppState,
    read_only: bool,
    draft_only: bool,
) -> Result<StokeMcpServer, String> {
    if !state.config.mcp.enabled {
        return Err(
            "Stoke MCP server is disabled in configuration (mcp.enabled = false / STOKE_MCP_ENABLED=false)."
                .to_owned(),
        );
    }

    if let Some(ctx) = laravel::context::Context::current() {
        state.attach_storage_context(ctx);
    }

    let fts = Arc::new(
        SqliteFts5Search::in_memory()
            .await
            .map_err(|err| format!("failed to initialize in-memory FTS5 search index: {err}"))?,
    );
    let _sync_task = Arc::clone(&fts)
        .hydrate_and_spawn_sync_listener(Arc::clone(&state.content_store))
        .await
        .map_err(|err| format!("failed to hydrate FTS5 search index from content graph: {err}"))?;

    let search_index: Arc<dyn SearchIndex> = fts;
    let policy = McpPolicy::from_config(&state.config.mcp, read_only, draft_only);

    let mut server = StokeMcpServer::new(
        Arc::clone(&state.content_store),
        Arc::clone(&state.templates),
        Arc::clone(&state.media_service),
        search_index,
        policy,
    );

    // Connect operational SQL audit & editorial review sinks when running inside a booted
    // application context with a migrated database (skipped under `--read-only` so read-only
    // sessions perform zero disk writes).
    if !policy.read_only
        && let Some(ctx) = laravel::context::Context::current()
    {
        match resolve_stdio_sql_connection(state.root()).await {
            Some(connection_opt) => {
                let mut sql_audit = SqlAuditSink::new(ctx.clone());
                let mut sql_review = SqlEditorialReviewSink::new(ctx.clone());
                if let Some(ref conn_name) = connection_opt {
                    sql_audit = sql_audit.with_connection(conn_name.clone());
                    sql_review = sql_review.with_connection(conn_name.clone());
                }
                let audit_sink: Arc<dyn McpAuditSink> = Arc::new(CompositeAuditSink::new(
                    Arc::new(sql_audit),
                    Arc::new(ReverbMcpEventHook::new(ctx)),
                ));
                let review_sink: Arc<dyn EditorialReviewSink> = Arc::new(sql_review);
                server = server
                    .with_audit_sink(audit_sink)
                    .with_review_sink(review_sink);
            }
            None if policy.draft_only_policy => {
                tracing::warn!(
                    target: "stoke::mcp",
                    root = %state.root().display(),
                    "draft-only stdio session has no migrated operational database; downgraded drafts will not appear in /cp/ai-inbox until `stoke migrate --force` is run"
                );
            }
            None => {}
        }
    }

    Ok(server)
}

fn external_workspace_connection_name(root: &Path) -> String {
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let hex = blake3::hash(canonical.to_string_lossy().as_bytes()).to_hex();
    format!("stoke_mcp_stdio_{}", &hex[..16])
}

/// Probes whether `root` has a reachable, migrated operational database (`audit_logs` and
/// `editorial_reviews` tables) without creating stray empty SQLite files.
///
/// Returns:
/// - `Some(None)` to use the application's default database connection.
/// - `Some(Some(name))` to use a per-workspace named connection for an explicit `--path`.
/// - `None` when no migrated operational database is available.
async fn resolve_stdio_sql_connection(root: &Path) -> Option<Option<String>> {
    let base_path = laravel::config().app.base_path.clone();
    let matches_app_state = laravel::resolve::<AppState>()
        .await
        .is_ok_and(|app_state| paths_match(root, app_state.root()));
    let same_workspace = paths_match(root, &base_path) || matches_app_state;

    if same_workspace {
        let manager = laravel::db::manager();
        let default_name = manager.default_connection_name();
        let cfg = manager.configuration(&default_name).ok()?;
        if !connection_source_ready(&cfg.source, &base_path) {
            return None;
        }
        let conn = manager.connection(&default_name).ok()?;
        if has_mcp_tables(&conn).await {
            return Some(None);
        }
        return None;
    }

    // Explicit `--path <DIR>` targeting a different workspace: inspect `<root>/.env` and
    // `<root>/storage/stoke.sqlite` without creating missing database files, using a
    // per-workspace connection name so concurrent external workspaces never collide.
    let conn_cfg = build_external_workspace_db_config(root)?;
    let conn_name = external_workspace_connection_name(root);
    let manager = laravel::db::manager();
    manager.add_connection(conn_name.clone(), conn_cfg);
    let conn = manager.connection(&conn_name).ok()?;
    if has_mcp_tables(&conn).await {
        return Some(Some(conn_name));
    }
    None
}

async fn has_mcp_tables(conn: &laravel::db::Connection) -> bool {
    let has_reviews = conn
        .schema()
        .has_table("editorial_reviews")
        .await
        .unwrap_or(false);
    let has_audit = conn.schema().has_table("audit_logs").await.unwrap_or(false);
    has_reviews && has_audit
}

fn paths_match(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Resolves a SQLite path or `sqlite:` URL strictly relative to `root` (never `cwd`),
/// returning a read/write `ConnectionConfig` only when the database file already exists on disk.
fn resolve_existing_sqlite_db_config(raw: &str, root: &Path) -> Option<DbConnectionConfig> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return None;
    }

    let path_str = if let Some(rest) = trimmed.strip_prefix("sqlite:") {
        if rest.contains(":memory:") || rest.contains("mode=memory") {
            return None;
        }
        let path_part = rest.split('?').next().unwrap_or("");
        path_part.strip_prefix("//").unwrap_or(path_part)
    } else {
        trimmed
    };

    if path_str.is_empty() || path_str == ":memory:" {
        return None;
    }

    let candidate = Path::new(path_str);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    if !resolved.is_file() {
        return None;
    }
    let canonical = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    let opts = SqliteOptions::new()
        .filename(canonical)
        .create_if_missing(false);
    Some(DbConnectionConfig::sqlite(opts))
}

fn build_external_workspace_db_config(root: &Path) -> Option<DbConnectionConfig> {
    let dotenv = parse_dotenv_file(&root.join(".env"));
    let db_conn = dotenv
        .get("DB_CONNECTION")
        .map(String::as_str)
        .unwrap_or("sqlite");

    if let Some(url) = dotenv.get("DATABASE_URL").filter(|v| !v.is_empty()) {
        if url.starts_with("sqlite:") {
            return resolve_existing_sqlite_db_config(url, root);
        }
        return Some(DbConnectionConfig::new(url.clone()));
    }

    if db_conn != "sqlite" {
        return None;
    }

    let db_database = dotenv
        .get("DB_DATABASE")
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or("storage/stoke.sqlite");

    resolve_existing_sqlite_db_config(db_database, root)
}

fn parse_dotenv_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(first) = trimmed.chars().next()
        && (first == '"' || first == '\'')
    {
        let rest = &trimmed[first.len_utf8()..];
        let mut out = String::with_capacity(rest.len());
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            if first == '"' && ch == '\\' {
                if let Some(escaped) = chars.next() {
                    out.push(escaped);
                }
                continue;
            }
            if ch == first {
                return out;
            }
            out.push(ch);
        }
        return out;
    }

    // Strip inline `# ...` comments preceded by whitespace on unquoted values while preserving
    // `#` inside tokens like hex colors (`#1B1B1F`) or URL fragments.
    let mut prev_ws = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch == '#' && prev_ws {
            return trimmed[..idx].trim_end().to_owned();
        }
        prev_ws = ch.is_whitespace();
    }
    trimmed.to_owned()
}

fn parse_dotenv_file(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(contents) = std::fs::read_to_string(path) else {
        return map;
    };
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        map.insert(key.to_owned(), parse_dotenv_value(v));
    }
    map
}

fn resolve_workspace_signing_key(dotenv: &HashMap<String, String>) -> Arc<[u8]> {
    for key in ["STOKE_MEDIA_SIGNING_KEY", "APP_KEY"] {
        if let Some(val) = std::env::var(key)
            .ok()
            .or_else(|| dotenv.get(key).cloned())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            return Arc::from(val.as_bytes());
        }
    }
    generate_ephemeral_signing_key()
}

/// Loads a Stoke workspace from `root` and constructs a ready-to-serve [`StokeMcpServer`].
pub async fn build_mcp_server_for_workspace(
    root: &Path,
    read_only: bool,
    draft_only: bool,
) -> Result<StokeMcpServer, String> {
    let dotenv = parse_dotenv_file(&root.join(".env"));
    let config_path = root.join("config/stoke.yaml");
    let config = stoke_core::config::StokeConfig::load_from_file_or_default_with_env(
        &config_path,
        |key| std::env::var(key).ok().or_else(|| dotenv.get(key).cloned()),
    )
    .map_err(|err| format!("failed to load Stoke workspace at '{}': {err}", root.display()))?;
    let signing_key = resolve_workspace_signing_key(&dotenv);
    let state = AppState::try_from_config_with_signing_key(root.to_path_buf(), config, signing_key)
        .map_err(|err| {
            format!(
                "failed to initialize Stoke workspace at '{}': {err}",
                root.display()
            )
        })?;
    build_mcp_server_from_state(&state, read_only, draft_only).await
}

#[cfg(test)]
mod tests {
    use std::fs;

    use laravel::Application;
    use laravel::testing::prelude::*;
    use stoke_mcp::McpScope;
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    fn build_mcp_fixture(draft_only_in_config: bool) -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            &format!(
                "brand:\n  name: Stoke MCP CLI Test\nmcp:\n  draft_only_policy: {draft_only_in_config}\nsites:\n  - handle: default\n    name: Default\n    locale: en\n    url_prefix: /\n    url: https://example.com\n    default: true\n"
            ),
        );
        write_file(
            root,
            "blueprints/collections/pages/page.yaml",
            "handle: page\ntitle: Page\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n",
        );
        write_file(
            root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ntemplate: pages/show.html\ndefault_blueprint: collections/pages/page\n",
        );
        write_file(
            root,
            "content/collections/pages/home.md",
            "---\nid: page_home\nblueprint: collections/pages/page\nslug: home\nstatus: published\ntitle: Home\n---\n\nHello Stoke MCP.\n",
        );
        write_file(
            root,
            "templates/pages/show.html",
            "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
        );

        dir
    }

    #[test]
    fn detects_mcp_and_alias_cli_invocations() {
        assert!(is_mcp_stdio_invocation(["stoke", "mcp"]));
        assert!(is_mcp_stdio_invocation(["stoke", "mcp", "--read-only"]));
        assert!(is_mcp_stdio_invocation([
            "stoke",
            "stoke:mcp",
            "--draft-only"
        ]));
        assert!(!is_mcp_stdio_invocation(["stoke", "validate", "--json"]));
        assert!(!is_mcp_stdio_invocation(["stoke"]));
        assert!(!is_mcp_stdio_invocation(["stoke", "--help"]));
    }

    #[tokio::test]
    async fn builds_server_with_expected_policy_and_scopes() {
        let dir = build_mcp_fixture(false);

        let default_srv = build_mcp_server_for_workspace(dir.path(), false, false)
            .await
            .expect("default server");
        assert!(!default_srv.policy().read_only);
        assert!(!default_srv.policy().draft_only_policy);
        assert!(default_srv.default_caller().has_scope(McpScope::Publish.as_str()));

        let ro_srv = build_mcp_server_for_workspace(dir.path(), true, false)
            .await
            .expect("read-only server");
        assert!(ro_srv.policy().read_only);
        assert!(ro_srv.default_caller().has_scope(McpScope::Read.as_str()));
        assert!(!ro_srv.default_caller().has_scope(McpScope::Write.as_str()));

        let draft_srv = build_mcp_server_for_workspace(dir.path(), false, true)
            .await
            .expect("draft-only server");
        assert!(!draft_srv.policy().read_only);
        assert!(draft_srv.policy().draft_only_policy);
        assert!(draft_srv.default_caller().has_scope(McpScope::Write.as_str()));
        assert!(!draft_srv.default_caller().has_scope(McpScope::Publish.as_str()));

        // Config-level `mcp.draft_only_policy: true` is honored even without `--draft-only`.
        let cfg_draft_dir = build_mcp_fixture(true);
        let cfg_draft_srv = build_mcp_server_for_workspace(cfg_draft_dir.path(), false, false)
            .await
            .expect("config draft-only server");
        assert!(cfg_draft_srv.policy().draft_only_policy);
        assert!(
            !cfg_draft_srv
                .default_caller()
                .has_scope(McpScope::Publish.as_str())
        );

        // Config-level `mcp.enabled: false` must fail closed.
        let disabled_dir = build_mcp_fixture(false);
        write_file(
            disabled_dir.path(),
            "config/stoke.yaml",
            "brand:\n  name: Disabled MCP\nmcp:\n  enabled: false\nsites:\n  - handle: default\n    name: Default\n    locale: en\n    url_prefix: /\n    url: https://example.com\n    default: true\n",
        );
        let disabled_err = build_mcp_server_for_workspace(disabled_dir.path(), false, false)
            .await
            .expect_err("disabled MCP config must refuse to boot");
        assert!(disabled_err.contains("disabled"));
    }

    #[tokio::test]
    async fn workspace_built_server_completes_duplex_initialize_and_tools_list() {
        let dir = build_mcp_fixture(false);
        let server = build_mcp_server_for_workspace(dir.path(), true, false)
            .await
            .expect("build mcp server");

        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let handle = tokio::spawn(async move {
            server.serve_transport(server_io).await.expect("serve transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        let init = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "cli-test", "version": "0.1.0" }
            }
        });
        client_write
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let init_resp: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "stoke");

        client_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        let list = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {}
        });
        client_write
            .write_all(format!("{list}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let list_resp: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 22);

        drop(client_write);
        drop(reader);
        handle.await.unwrap();
    }

    #[laravel::test]
    async fn mcp_command_is_registered_with_expected_cli_flags() {
        let app = Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_commands(|commands, _| {
                crate::routes::console::register(commands);
            })
            .create();

        let help = app.command("mcp --help").await;
        help.assert_successful()
            .assert_output_contains("--read-only")
            .assert_output_contains("--draft-only")
            .assert_output_contains("--path");

        let parsed_root = <McpCommand as clap::Parser>::try_parse_from([
            "mcp",
            "--root",
            "/tmp/stoke-site",
        ])
        .expect("--root alias must parse into McpCommand::path");
        assert_eq!(parsed_root.path, Some(PathBuf::from("/tmp/stoke-site")));
    }

    #[test]
    fn parse_dotenv_strips_inline_comments_and_preserves_hex_and_quotes() {
        let dir = TempDir::new().expect("temp dir");
        write_file(
            dir.path(),
            ".env",
            concat!(
                "# Full-line comment\n",
                "APP_URL=https://fieldnotes.test # local herd\n",
                "STOKE_BRAND_ACCENT_HEX=#1B1B1F\n",
                "DB_DATABASE=\"storage/stoke.sqlite\" # quoted comment\n",
                "export GREETING='hello # world' # single quoted\n",
            ),
        );

        let parsed = parse_dotenv_file(&dir.path().join(".env"));
        assert_eq!(
            parsed.get("APP_URL").map(String::as_str),
            Some("https://fieldnotes.test")
        );
        assert_eq!(
            parsed.get("STOKE_BRAND_ACCENT_HEX").map(String::as_str),
            Some("#1B1B1F")
        );
        assert_eq!(
            parsed.get("DB_DATABASE").map(String::as_str),
            Some("storage/stoke.sqlite")
        );
        assert_eq!(
            parsed.get("GREETING").map(String::as_str),
            Some("hello # world")
        );
    }

    #[test]
    fn external_workspace_db_config_resolves_relative_sqlite_url_against_target_root() {
        let dir_a = TempDir::new().expect("temp dir a");
        let dir_b = TempDir::new().expect("temp dir b");

        // Missing DB file returns None and never creates it.
        write_file(
            dir_a.path(),
            ".env",
            "DATABASE_URL=sqlite:storage/stoke.sqlite?mode=rwc # relative url\n",
        );
        assert!(build_external_workspace_db_config(dir_a.path()).is_none());
        assert!(!dir_a.path().join("storage/stoke.sqlite").exists());

        // Existing DB file resolves to canonical absolute path inside target root (not cwd).
        write_file(dir_a.path(), "storage/stoke.sqlite", "");
        let cfg = build_external_workspace_db_config(dir_a.path()).expect("resolved sqlite config");
        match cfg.source {
            laravel::config::database::Source::Sqlite(opts) => {
                let expected = fs::canonicalize(dir_a.path().join("storage/stoke.sqlite")).unwrap();
                assert_eq!(opts.filename, expected);
            }
            other => panic!("expected typed SqliteOptions, got: {other:?}"),
        }

        // Distinct roots receive distinct connection names so concurrent workspaces never collide.
        assert_ne!(
            external_workspace_connection_name(dir_a.path()),
            external_workspace_connection_name(dir_b.path())
        );
    }
}
