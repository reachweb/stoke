//! `stoke mcp [--read-only] [--draft-only] [--path <DIR>]` console command (`T3.1`).
//!
//! Launches Stoke's embedded [`StokeMcpServer`] over `stdin`/`stdout` (`rmcp` `stdio_pipes`).
//!
//! **Critical `stdout` purity invariant:** `stdout` MUST carry exclusively newline-delimited
//! JSON-RPC 2.0 frames. All `tracing` logs are routed strictly to `std::io::stderr` (and
//! installed before `Application::run()` in `src/main.rs` so `.env` `LOG_CHANNEL=stdout` can
//! never attach a `stdout` writer).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use laravel::console::{Console, clap};
use stoke_core::search::{SearchIndex, SqliteFts5Search};
use stoke_mcp::{McpPolicy, StokeMcpServer};
use tracing_subscriber::EnvFilter;

use crate::state::AppState;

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

    let fts = Arc::new(
        SqliteFts5Search::in_memory()
            .await
            .map_err(|err| format!("failed to initialize in-memory FTS5 search index: {err}"))?,
    );
    let _sync_task = Arc::clone(&fts).spawn_sync_listener(Arc::clone(&state.content_store));
    let graph = state.content_store.load();
    fts.rebuild_all(&graph)
        .await
        .map_err(|err| format!("failed to hydrate FTS5 search index from content graph: {err}"))?;

    let search_index: Arc<dyn SearchIndex> = fts;
    let policy = McpPolicy::from_config(&state.config.mcp, read_only, draft_only);

    Ok(StokeMcpServer::new(
        Arc::clone(&state.content_store),
        Arc::clone(&state.templates),
        Arc::clone(&state.media_service),
        search_index,
        policy,
    ))
}

/// Loads a Stoke workspace from `root` and constructs a ready-to-serve [`StokeMcpServer`].
pub async fn build_mcp_server_for_workspace(
    root: &Path,
    read_only: bool,
    draft_only: bool,
) -> Result<StokeMcpServer, String> {
    let state = AppState::load_from_root(root)
        .map_err(|err| format!("failed to load Stoke workspace at '{}': {err}", root.display()))?;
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
        assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 16);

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
}
