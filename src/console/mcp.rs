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

use laravel::config::ai::Ai;
use laravel::console::{Console, clap};
use stoke_core::search::{SearchIndex, SemanticSearchIndex, SqliteFts5Search};
use stoke_core::store::ContentWatcher;
use stoke_mcp::{
    AssetMetaReviewSink, CompositeAuditSink, EditorialReviewSink, FormSubmissionMcpSink,
    McpAuditSink, McpPolicy, StokeMcpServer,
};
use tracing_subscriber::EnvFilter;

use crate::compat::ai::build_ai_config_for_workspace;
use crate::console::workspace_db::{
    is_same_workspace, parse_dotenv_file, probe_workspace_sql_connection,
    resolve_workspace_asset_url, resolve_workspace_signing_key,
};
use crate::services::mcp_sinks::{
    ReverbMcpEventHook, SqlAssetMetaReviewSink, SqlAuditSink, SqlEditorialReviewSink,
    SqlFormSubmissionMcpSink,
};
use crate::services::semantic_search::LaravelSemanticSearch;
use crate::state::{AppState, AppStateOptions};

const STDIO_CONN_PREFIX: &str = "stoke_mcp_stdio";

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
/// Respects `RUST_LOG`, falling back to `LOG_LEVEL`, then a level derived from the CLI
/// `-v`/`-vv`/`-vvv` verbosity (`warn` by default, `info` for `-v`, `debug` for `-vv`, `trace`
/// for `-vvv`).
/// Idempotent via `try_init()` so repeated calls (from `main.rs`, `McpCommand`, or tests)
/// never panic if a subscriber is already installed.
pub fn init_stderr_tracing() {
    let default_level = match crate::console::cli_process_verbosity() {
        laravel::console::Verbosity::Quiet | laravel::console::Verbosity::Normal => "warn",
        laravel::console::Verbosity::Verbose => "info",
        laravel::console::Verbosity::VeryVerbose => "debug",
        laravel::console::Verbosity::Debug => "trace",
    };
    let filter = EnvFilter::try_from_default_env()
        .or_else(|_| EnvFilter::try_from_env("LOG_LEVEL"))
        .unwrap_or_else(|_| EnvFilter::new(default_level));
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

    /// Opt-in flag granting `mcp:submissions` (read/triage visitor form submissions containing PII).
    #[arg(long)]
    pub allow_submissions: bool,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,
}

#[laravel::console::command]
impl McpCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        // Defense-in-depth: ensure tracing writes strictly to stderr even when invoked
        // outside `src/main.rs`. Never write anything to stdout via `console.line` or `println!`.
        init_stderr_tracing();

        let server_res = match &self.path {
            Some(explicit_root) => {
                build_mcp_server_for_workspace_with_options(
                    explicit_root,
                    self.read_only,
                    self.draft_only,
                    self.allow_submissions,
                )
                .await
            }
            None => {
                if let Ok(state) = laravel::resolve::<AppState>().await {
                    build_mcp_server_from_state_with_options(
                        &state,
                        self.read_only,
                        self.draft_only,
                        self.allow_submissions,
                    )
                    .await
                } else {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    build_mcp_server_for_workspace_with_options(
                        &cwd,
                        self.read_only,
                        self.draft_only,
                        self.allow_submissions,
                    )
                    .await
                }
            }
        };

        let server = match server_res {
            Ok(server) => server,
            Err(err) => {
                // `console.error` writes strictly to stderr, keeping stdout pure for JSON-RPC.
                console.error(err);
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
    build_mcp_server_from_state_with_options(state, read_only, draft_only, false).await
}

/// Builds a [`StokeMcpServer`] from [`AppState`] with explicit `allow_submissions` opt-in control.
pub async fn build_mcp_server_from_state_with_options(
    state: &AppState,
    read_only: bool,
    draft_only: bool,
    allow_submissions: bool,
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
    let policy = McpPolicy::from_config_with_submissions(
        &state.config.mcp,
        read_only,
        draft_only,
        allow_submissions,
    );

    let mut server = StokeMcpServer::new(
        Arc::clone(&state.content_store),
        Arc::clone(&state.templates),
        Arc::clone(&state.media_service),
        search_index,
        policy,
    );

    // Attach read-only semantic vector search and operational SQL audit/editorial review sinks
    // using a SINGLE workspace DB probe so external `--path` pools never collide or get torn down
    // while in use, and invalid external AI configs never open or leak a DB pool.
    if let Some(ctx) = laravel::context::Context::current() {
        let same_workspace = is_same_workspace(state.root()).await;

        let mut want_semantic = state.config.ai.enabled && state.config.ai.embeddings.enabled;
        let mut external_ws_ai: Option<Ai> = None;
        if want_semantic && !same_workspace {
            let host_ai = laravel::config().section::<Ai>().clone();
            match build_ai_config_for_workspace(&host_ai, &state.config) {
                Ok(ws_ai) => {
                    external_ws_ai = Some(ws_ai);
                }
                Err(err) => {
                    // Fail closed before touching any database pool: never inherit the host
                    // workspace's AI provider when an external `--path` workspace has invalid AI config.
                    tracing::warn!(
                        target: "stoke::mcp",
                        root = %state.root().display(),
                        error = %err,
                        "disabling semantic search for external MCP workspace due to invalid AI configuration"
                    );
                    want_semantic = false;
                }
            }
        }

        let want_ops = !policy.read_only;
        let want_submissions = policy.allow_submissions;

        let mut table_sets: Vec<&[&str]> = Vec::new();
        let semantic_idx = if want_semantic {
            let idx = table_sets.len();
            table_sets.push(&["entry_embeddings"]);
            Some(idx)
        } else {
            None
        };
        let ops_idx = if want_ops {
            let idx = table_sets.len();
            table_sets.push(&["editorial_reviews", "audit_logs"]);
            Some(idx)
        } else {
            None
        };
        let proposals_idx = if want_ops {
            let idx = table_sets.len();
            table_sets.push(&["ai_proposals"]);
            Some(idx)
        } else {
            None
        };
        let submissions_idx = if want_submissions {
            let idx = table_sets.len();
            table_sets.push(&[
                "form_submissions",
                "form_submission_files",
                "form_deliveries",
                "form_submission_notes",
            ]);
            Some(idx)
        } else {
            None
        };

        if !table_sets.is_empty() {
            if let Some((connection_opt, probes)) =
                probe_workspace_sql_connection(state.root(), STDIO_CONN_PREFIX, &table_sets).await
            {
                if semantic_idx.is_some_and(|i| probes[i]) {
                    let mut semantic = LaravelSemanticSearch::from_state(state, ctx.clone());
                    if let Some(ref conn_name) = connection_opt {
                        semantic = semantic.with_connection(conn_name.clone());
                    }
                    if let Some(ws_ai) = external_ws_ai {
                        semantic = semantic.with_ai_config(ws_ai);
                    }
                    let semantic_arc: Arc<dyn SemanticSearchIndex> = Arc::new(semantic);
                    server = server.with_semantic_search(semantic_arc);
                }

                if ops_idx.is_some_and(|i| probes[i]) {
                    let mut sql_audit = SqlAuditSink::new(ctx.clone());
                    let mut sql_review = SqlEditorialReviewSink::new(ctx.clone());
                    if let Some(ref conn_name) = connection_opt {
                        sql_audit = sql_audit.with_connection(conn_name.clone());
                        sql_review = sql_review.with_connection(conn_name.clone());
                    }
                    let audit_sink: Arc<dyn McpAuditSink> = Arc::new(CompositeAuditSink::new(
                        Arc::new(sql_audit),
                        Arc::new(ReverbMcpEventHook::new(ctx.clone())),
                    ));
                    let review_sink: Arc<dyn EditorialReviewSink> = Arc::new(sql_review);
                    server = server
                        .with_audit_sink(audit_sink)
                        .with_review_sink(review_sink);
                } else if want_ops && policy.draft_only_policy {
                    tracing::warn!(
                        target: "stoke::mcp",
                        root = %state.root().display(),
                        "draft-only stdio session has no migrated operational database; downgraded drafts will not appear in /cp/ai-inbox until `stoke migrate --force` is run"
                    );
                }

                if proposals_idx.is_some_and(|i| probes[i]) {
                    let mut sql_asset_meta = SqlAssetMetaReviewSink::new(ctx.clone());
                    if let Some(ref conn_name) = connection_opt {
                        sql_asset_meta = sql_asset_meta.with_connection(conn_name.clone());
                    }
                    let asset_meta_sink: Arc<dyn AssetMetaReviewSink> = Arc::new(sql_asset_meta);
                    server = server.with_asset_meta_review_sink(asset_meta_sink);
                }

                if submissions_idx.is_some_and(|i| probes[i]) {
                    let mut sql_subs = SqlFormSubmissionMcpSink::new(
                        ctx,
                        Arc::clone(&state.content_store),
                        Arc::clone(&state.form_uploads),
                    );
                    if let Some(ref conn_name) = connection_opt {
                        sql_subs = sql_subs.with_connection(conn_name.clone());
                    }
                    let subs_sink: Arc<dyn FormSubmissionMcpSink> = Arc::new(sql_subs);
                    server = server.with_form_submission_sink(subs_sink);
                }
            } else if want_ops && policy.draft_only_policy {
                tracing::warn!(
                    target: "stoke::mcp",
                    root = %state.root().display(),
                    "draft-only stdio session has no migrated operational database; downgraded drafts will not appear in /cp/ai-inbox until `stoke migrate --force` is run"
                );
            }
        }
    }

    Ok(server)
}

/// Loads a Stoke workspace from `root` and constructs a ready-to-serve [`StokeMcpServer`].
pub async fn build_mcp_server_for_workspace(
    root: &Path,
    read_only: bool,
    draft_only: bool,
) -> Result<StokeMcpServer, String> {
    build_mcp_server_for_workspace_with_options(root, read_only, draft_only, false).await
}

/// Loads a Stoke workspace from `root` with explicit `allow_submissions` opt-in control.
pub async fn build_mcp_server_for_workspace_with_options(
    root: &Path,
    read_only: bool,
    draft_only: bool,
    allow_submissions: bool,
) -> Result<StokeMcpServer, String> {
    let dotenv = parse_dotenv_file(&root.join(".env"));
    let config_path = root.join("config/stoke.yaml");
    let config = stoke_core::config::StokeConfig::load_from_file_or_default_with_env(
        &config_path,
        |key| std::env::var(key).ok().or_else(|| dotenv.get(key).cloned()),
    )
    .map_err(|err| format!("failed to load Stoke workspace at '{}': {err}", root.display()))?;
    let signing_key = resolve_workspace_signing_key(&dotenv);
    let asset_url = resolve_workspace_asset_url(&dotenv);
    let topology = crate::compat::cloud::resolve_storage_topology_for_workspace(&dotenv, &config)
        .map_err(|err| {
            format!(
                "failed to resolve storage topology at '{}': {err}",
                root.display()
            )
        })?;
    let state = AppState::try_from_config_with_options(
        root.to_path_buf(),
        config,
        signing_key,
        AppStateOptions::default()
            .with_asset_url(asset_url)
            .with_storage_topology(topology),
    )
    .map_err(|err| {
            format!(
                "failed to initialize Stoke workspace at '{}': {err}",
                root.display()
            )
        })?;
    if let Some(ctx) = laravel::context::Context::current() {
        state.attach_storage_context(ctx);
    }
    build_mcp_server_from_state_with_options(&state, read_only, draft_only, allow_submissions).await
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
        assert_eq!(list_resp["result"]["tools"].as_array().unwrap().len(), 33);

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
            .assert_output_contains("--allow-submissions")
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
        use crate::console::workspace_db::{
            build_external_workspace_db_config, external_workspace_connection_name,
        };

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
            external_workspace_connection_name(STDIO_CONN_PREFIX, dir_a.path()),
            external_workspace_connection_name(STDIO_CONN_PREFIX, dir_b.path())
        );
    }

    #[tokio::test]
    async fn external_mcp_workspace_probing_does_not_teardown_semantic_pool_or_leak_on_bad_ai_config()
    {
        use crate::console::workspace_db::external_workspace_connection_name;
        use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};

        let host_dir = build_mcp_fixture(false);
        let app = crate::app::configure_with_root(host_dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1tY3AtcG9vbC10ZXN0LWtleS0zMmI=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
                ("OPENAI_API_KEY", "sk-test-mcp-stdio-key"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        // 1. External workspace WITH `entry_embeddings` ONLY (missing `editorial_reviews`/`audit_logs`):
        //    probing ops tables must NOT tear down the connection needed by semantic search!
        let ext_semantic_only = build_mcp_fixture(false);
        write_file(
            ext_semantic_only.path(),
            "config/stoke.yaml",
            "brand:\n  name: Ext Semantic\nai:\n  enabled: true\n  provider: openai\n  embeddings:\n    enabled: true\nsites:\n  - handle: default\n    name: Default\n    locale: en\n    url_prefix: /\n    url: https://example.com\n    default: true\n",
        );
        let ext_db_path = ext_semantic_only.path().join("storage/stoke.sqlite");
        fs::create_dir_all(ext_db_path.parent().unwrap()).expect("create storage dir");

        app.scope(async || {
            let conn = laravel::db::manager()
                .connect(DbConnectionConfig::sqlite(
                    SqliteOptions::new()
                        .filename(&ext_db_path)
                        .create_if_missing(true),
                ))
                .expect("create ext sqlite");
            laravel::db::query!(&conn, "CREATE TABLE entry_embeddings (id INTEGER PRIMARY KEY)")
                .statement()
                .await
                .expect("create entry_embeddings");
            conn.close().await;

            let _srv = build_mcp_server_for_workspace(ext_semantic_only.path(), false, false)
                .await
                .expect("build mcp server for semantic-only external workspace");

            let expected_conn =
                external_workspace_connection_name(STDIO_CONN_PREFIX, ext_semantic_only.path());
            assert!(
                laravel::db::manager().connection(&expected_conn).is_ok(),
                "semantic connection must remain registered when ops tables are absent"
            );
            laravel::db::manager().remove_connection(&expected_conn);
        })
        .await;

        // 2. External read-only workspace with invalid AI provider must NOT leak any DB connection.
        let ext_bad_ai = build_mcp_fixture(false);
        write_file(
            ext_bad_ai.path(),
            "config/stoke.yaml",
            "brand:\n  name: Ext Bad AI\nai:\n  enabled: true\n  provider: nonexistent_provider\n  embeddings:\n    enabled: true\nsites:\n  - handle: default\n    name: Default\n    locale: en\n    url_prefix: /\n    url: https://example.com\n    default: true\n",
        );
        let bad_db_path = ext_bad_ai.path().join("storage/stoke.sqlite");
        fs::create_dir_all(bad_db_path.parent().unwrap()).expect("create storage dir");

        app.scope(async || {
            let conn = laravel::db::manager()
                .connect(DbConnectionConfig::sqlite(
                    SqliteOptions::new()
                        .filename(&bad_db_path)
                        .create_if_missing(true),
                ))
                .expect("create bad ai sqlite");
            laravel::db::query!(&conn, "CREATE TABLE entry_embeddings (id INTEGER PRIMARY KEY)")
                .statement()
                .await
                .expect("create entry_embeddings");
            conn.close().await;

            let _srv = build_mcp_server_for_workspace(ext_bad_ai.path(), true, false)
                .await
                .expect("build read-only mcp server with invalid external ai config");

            let leaked_conn =
                external_workspace_connection_name(STDIO_CONN_PREFIX, ext_bad_ai.path());
            assert!(
                laravel::db::manager().connection(&leaked_conn).is_err(),
                "invalid external AI config must not open or leak a database connection"
            );
        })
        .await;
    }
}
