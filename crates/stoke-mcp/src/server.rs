//! Dual-transport (`stdio` + Streamable HTTP) Stoke CMS MCP server (`rmcp v3.15.0`).
//!
//! Registers all 16 canonical Stoke MCP tools with explicit 4-flag [`rmcp::model::ToolAnnotations`],
//! advertises static & templated `stoke://` resources, resolves per-request caller identity across
//! both transports as a pure-Rust crate, and exposes ergonomic transport runners.

use std::fmt;
use std::sync::{Arc, OnceLock};

use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, Implementation, ListResourceTemplatesResult, ListResourcesResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, Resource,
    ResourceTemplate, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, ServerInitializeError};
use rmcp::transport::IntoTransport;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use stoke_core::search::SearchIndex;
use stoke_core::store::ContentStore;
use stoke_media::MediaService;
use stoke_templates::TemplateEngine;

use crate::auth::{
    EditorialReviewSink, McpAuditSink, McpCallerContext, McpPolicy, McpScope, NoopAuditSink,
    NoopEditorialReviewSink,
};
use crate::error::{McpErrorEnvelope, McpToolError};

/// Generic object-rooted parameter wrapper used by `T3.1` tool stubs before `T3.2`–`T3.4`
/// attach strongly typed per-tool schemas.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ToolStubParams {
    /// Raw JSON object arguments passed to the tool.
    #[serde(flatten)]
    pub arguments: serde_json::Map<String, serde_json::Value>,
}

/// Core Stoke CMS MCP server implementing [`rmcp::ServerHandler`].
///
/// Cloning [`StokeMcpServer`] is cheap (`Arc` handles + cloned [`ToolRouter`]), making it ready
/// for both single-session `stdio` and multi-session [`StreamableHttpService`].
#[derive(Clone)]
pub struct StokeMcpServer {
    content_store: Arc<ContentStore>,
    templates: Arc<TemplateEngine>,
    media_service: Arc<MediaService>,
    search_index: Arc<dyn SearchIndex>,
    policy: McpPolicy,
    default_caller: McpCallerContext,
    audit_sink: Arc<dyn McpAuditSink>,
    review_sink: Arc<dyn EditorialReviewSink>,
    tool_router: ToolRouter<Self>,
}

impl fmt::Debug for StokeMcpServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StokeMcpServer")
            .field("policy", &self.policy)
            .field("default_caller", &self.default_caller)
            .field("tool_router", &self.tool_router)
            .finish_non_exhaustive()
    }
}

impl StokeMcpServer {
    /// Creates a new [`StokeMcpServer`] wired to the Stoke content store, template engine,
    /// media service, search index, and active [`McpPolicy`].
    #[must_use]
    pub fn new(
        content_store: Arc<ContentStore>,
        templates: Arc<TemplateEngine>,
        media_service: Arc<MediaService>,
        search_index: Arc<dyn SearchIndex>,
        policy: McpPolicy,
    ) -> Self {
        let default_caller = McpCallerContext::local_stdio(&policy);
        Self {
            content_store,
            templates,
            media_service,
            search_index,
            policy,
            default_caller,
            audit_sink: Arc::new(NoopAuditSink),
            review_sink: Arc::new(NoopEditorialReviewSink),
            tool_router: Self::core_tool_router(),
        }
    }

    /// Overrides the fallback caller context used when no HTTP request extension is present.
    #[must_use]
    pub fn with_default_caller(mut self, caller: McpCallerContext) -> Self {
        self.default_caller = caller;
        self
    }

    /// Installs a custom [`McpAuditSink`] (e.g., SQLite/Postgres `audit_logs` writer).
    #[must_use]
    pub fn with_audit_sink(mut self, sink: Arc<dyn McpAuditSink>) -> Self {
        self.audit_sink = sink;
        self
    }

    /// Installs a custom [`EditorialReviewSink`] (e.g., `editorial_reviews` table writer).
    #[must_use]
    pub fn with_review_sink(mut self, sink: Arc<dyn EditorialReviewSink>) -> Self {
        self.review_sink = sink;
        self
    }

    /// Returns a reference to the [`ContentStore`].
    #[must_use]
    pub const fn content_store(&self) -> &Arc<ContentStore> {
        &self.content_store
    }

    /// Returns a reference to the [`TemplateEngine`].
    #[must_use]
    pub const fn templates(&self) -> &Arc<TemplateEngine> {
        &self.templates
    }

    /// Returns a reference to the [`MediaService`].
    #[must_use]
    pub const fn media_service(&self) -> &Arc<MediaService> {
        &self.media_service
    }

    /// Returns a reference to the [`SearchIndex`].
    #[must_use]
    pub const fn search_index(&self) -> &Arc<dyn SearchIndex> {
        &self.search_index
    }

    /// Returns the active server-wide [`McpPolicy`].
    #[must_use]
    pub const fn policy(&self) -> McpPolicy {
        self.policy
    }

    /// Returns the default (`stdio`) [`McpCallerContext`].
    #[must_use]
    pub const fn default_caller(&self) -> &McpCallerContext {
        &self.default_caller
    }

    /// Returns a reference to the active [`McpAuditSink`].
    #[must_use]
    pub const fn audit_sink(&self) -> &Arc<dyn McpAuditSink> {
        &self.audit_sink
    }

    /// Returns a reference to the active [`EditorialReviewSink`].
    #[must_use]
    pub const fn review_sink(&self) -> &Arc<dyn EditorialReviewSink> {
        &self.review_sink
    }

    /// Returns a reference to the compiled [`ToolRouter`].
    #[must_use]
    pub const fn tool_router(&self) -> &ToolRouter<Self> {
        &self.tool_router
    }

    /// Resolves the active [`McpCallerContext`] for a request.
    ///
    /// Over Streamable HTTP, `rmcp` injects `http::request::Parts` into `context.extensions`,
    /// carrying the [`McpCallerContext`] inserted by Bearer PAT authentication middleware.
    /// If `http::request::Parts` is present without an authenticated [`McpCallerContext`],
    /// this **fails closed** to [`McpCallerContext::unauthenticated_http`] (never falling back
    /// to ambient `stdio` privileges). Over `stdio`, no HTTP `Parts` exist and this cleanly
    /// falls back to `self.default_caller`.
    #[must_use]
    pub fn resolve_caller<'a>(
        &'a self,
        context: &'a RequestContext<RoleServer>,
    ) -> &'a McpCallerContext {
        static UNAUTHENTICATED_HTTP: OnceLock<McpCallerContext> = OnceLock::new();

        if let Some(parts) = context.extensions.get::<http::request::Parts>() {
            parts
                .extensions
                .get::<McpCallerContext>()
                .unwrap_or_else(|| {
                    UNAUTHENTICATED_HTTP.get_or_init(McpCallerContext::unauthenticated_http)
                })
        } else {
            &self.default_caller
        }
    }

    /// Enforces `mcp:read` for MCP resource discovery and read operations.
    fn require_resource_read(&self, context: &RequestContext<RoleServer>) -> Result<(), ErrorData> {
        if let Err(err) = self
            .resolve_caller(context)
            .require_scope(&self.policy, McpScope::Read)
        {
            let message = err.body().message.clone();
            let data = serde_json::to_value(McpErrorEnvelope {
                error: err.into_body(),
            })
            .ok();
            return Err(ErrorData::invalid_request(message, data));
        }
        Ok(())
    }

    /// Serves this MCP server over `stdin`/`stdout` using `rmcp::transport::stdio_pipes()`.
    #[allow(clippy::result_large_err)]
    pub async fn serve_stdio(self) -> Result<(), ServerInitializeError> {
        let running = ServiceExt::serve(self, rmcp::transport::stdio_pipes()).await?;
        let _quit_reason = running.waiting().await;
        Ok(())
    }

    /// Serves this MCP server over any `rmcp`-compatible transport (such as `tokio::io::DuplexStream`).
    #[allow(clippy::result_large_err)]
    pub async fn serve_transport<T, E, A>(self, transport: T) -> Result<(), ServerInitializeError>
    where
        T: IntoTransport<RoleServer, E, A>,
        E: std::error::Error + Send + Sync + 'static,
        A: 'static,
    {
        let running = ServiceExt::serve(self, transport).await?;
        let _quit_reason = running.waiting().await;
        Ok(())
    }

    /// Wraps this server in a [`StreamableHttpService`] backed by [`LocalSessionManager`].
    ///
    /// Automatically replaces `default_caller` with [`McpCallerContext::unauthenticated_http`]
    /// so Streamable HTTP requests fail closed if authentication middleware is ever bypassed.
    #[must_use]
    pub fn into_streamable_http_service(
        mut self,
        config: StreamableHttpServerConfig,
    ) -> StreamableHttpService<Self, LocalSessionManager> {
        self.default_caller = McpCallerContext::unauthenticated_http();
        StreamableHttpService::new(
            move || Ok(self.clone()),
            Arc::new(LocalSessionManager::default()),
            config,
        )
    }

    fn execute_stub(
        &self,
        context: &RequestContext<RoleServer>,
        required_scope: McpScope,
        tool_name: &str,
    ) -> Result<CallToolResult, McpToolError> {
        self.resolve_caller(context)
            .require_scope(&self.policy, required_scope)?;
        Err(McpToolError::not_implemented(tool_name))
    }
}

#[tool_router(router = core_tool_router, vis = "pub(crate)")]
impl StokeMcpServer {
    // -------------------------------------------------------------------------
    // Introspection tools (mcp:read)
    // -------------------------------------------------------------------------

    #[tool(
        name = "get_site_map",
        description = "Return the complete Stoke CMS topology: sites, collections, taxonomies, globals, navigations, and active route counts.",
        annotations(
            title = "Get Site Map",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn get_site_map(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "get_site_map")
    }

    #[tool(
        name = "list_blueprints",
        description = "List all registered Blueprints, Fieldsets, and reusable global Blocks with their canonical keys and namespaces.",
        annotations(
            title = "List Blueprints",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn list_blueprints(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "list_blueprints")
    }

    #[tool(
        name = "get_blueprint_json_schema",
        description = "Return the Draft 2020-12 JSON Schema for a Blueprint so agents can author valid payloads on the first try.",
        annotations(
            title = "Get Blueprint JSON Schema",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn get_blueprint_json_schema(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "get_blueprint_json_schema")
    }

    #[tool(
        name = "query_entries",
        description = "Query and filter collection entries by site, status, taxonomy terms, full-text search, sorting, and pagination.",
        annotations(
            title = "Query Entries",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn query_entries(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "query_entries")
    }

    #[tool(
        name = "get_entry",
        description = "Fetch a single entry by collection and ID or slug, including its current BLAKE3 ETag, raw data, and metadata.",
        annotations(
            title = "Get Entry",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn get_entry(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "get_entry")
    }

    #[tool(
        name = "list_assets",
        description = "List media assets in a folder with public URLs, MIME metadata, dimensions, alt text, and focal points.",
        annotations(
            title = "List Assets",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn list_assets(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "list_assets")
    }

    // -------------------------------------------------------------------------
    // Schema & template authoring tools (mcp:schema)
    // -------------------------------------------------------------------------

    #[tool(
        name = "create_collection",
        description = "Create or update a Stoke collection definition YAML and ensure its content and blueprint directories exist.",
        annotations(
            title = "Create Collection",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn create_collection(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Schema, "create_collection")
    }

    #[tool(
        name = "create_blueprint",
        description = "Validate and write a Blueprint, Fieldset, or global Block YAML schema under blueprints/, fieldsets/, or blocks/.",
        annotations(
            title = "Create Blueprint",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub async fn create_blueprint(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Schema, "create_blueprint")
    }

    #[tool(
        name = "scaffold_template",
        description = "Generate and compile-check a MiniJinja template for a collection or block schema under templates/.",
        annotations(
            title = "Scaffold Template",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub async fn scaffold_template(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Schema, "scaffold_template")
    }

    // -------------------------------------------------------------------------
    // Content authoring tools (mcp:write)
    // -------------------------------------------------------------------------

    #[tool(
        name = "upsert_entry",
        description = "Validate and atomically create or update a collection entry with ETag concurrency control and draft-policy enforcement.",
        annotations(
            title = "Upsert Entry",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn upsert_entry(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Write, "upsert_entry")
    }

    #[tool(
        name = "delete_entry",
        description = "Safely delete an entry; blocks if referenced by backlinks unless force is true, and respects draft-only policy.",
        annotations(
            title = "Delete Entry",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub async fn delete_entry(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Write, "delete_entry")
    }

    #[tool(
        name = "upsert_global",
        description = "Validate and atomically update a site-scoped global set YAML file.",
        annotations(
            title = "Upsert Global",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn upsert_global(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Write, "upsert_global")
    }

    #[tool(
        name = "upsert_navigation",
        description = "Validate and atomically update a navigation tree YAML file, verifying referenced entry targets.",
        annotations(
            title = "Upsert Navigation",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn upsert_navigation(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Write, "upsert_navigation")
    }

    // -------------------------------------------------------------------------
    // Verification tools (mcp:read)
    // -------------------------------------------------------------------------

    #[tool(
        name = "validate_project",
        description = "Run full Stoke CMS validation across blueprints, entries, globals, navigations, references, and templates.",
        annotations(
            title = "Validate Project",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn validate_project(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "validate_project")
    }

    #[tool(
        name = "render_route_preview",
        description = "Render a frontend route through the Data Cascade and MiniJinja engine and return rendered HTML and diagnostics.",
        annotations(
            title = "Render Route Preview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn render_route_preview(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "render_route_preview")
    }

    #[tool(
        name = "check_broken_links",
        description = "Crawl rendered routes to detect broken internal links, broken images, and images missing alt text.",
        annotations(
            title = "Check Broken Links",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn check_broken_links(
        &self,
        Parameters(_params): Parameters<ToolStubParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_stub(&context, McpScope::Read, "check_broken_links")
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for StokeMcpServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(
            Implementation::new("stoke", crate::VERSION)
                .with_title("Stoke CMS MCP Server")
                .with_description("Embedded flat-file & Blueprint-driven CMS MCP server"),
        )
        .with_instructions(
            "Prefer Stoke MCP tools for schema/content mutations. \
             Call get_site_map first, fetch Blueprint JSON Schemas via \
             get_blueprint_json_schema before authoring, and finish with \
             validate_project and render_route_preview.",
        )
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.require_resource_read(&context)?;
        reject_cursor(request.as_ref())?;
        Ok(ListResourcesResult::with_all_items(vec![
            Resource::new("stoke://site/map", "site-map")
                .with_title("Site Topology Map")
                .with_description(
                    "JSON overview of configured sites, collections, taxonomies, globals, and navigations.",
                )
                .with_mime_type("application/json"),
            Resource::new("stoke://validation/report", "validation-report")
                .with_title("Project Validation Report")
                .with_description(
                    "Structured Stoke CMS validation report across blueprints, content, references, and templates.",
                )
                .with_mime_type("application/json"),
        ]))
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        self.require_resource_read(&context)?;
        reject_cursor(request.as_ref())?;
        Ok(ListResourceTemplatesResult::with_all_items(vec![
            ResourceTemplate::new("stoke://blueprints/{namespace}/{handle}", "blueprint-yaml")
                .with_title("Blueprint YAML Definition")
                .with_mime_type("application/yaml"),
            ResourceTemplate::new(
                "stoke://blueprints/{namespace}/{handle}/schema.json",
                "blueprint-json-schema",
            )
            .with_title("Blueprint JSON Schema")
            .with_mime_type("application/schema+json"),
            ResourceTemplate::new("stoke://content/{collection}/{slug}", "content-entry")
                .with_title("Collection Content Entry")
                .with_mime_type("text/markdown"),
            ResourceTemplate::new("stoke://templates/{path}", "minijinja-template")
                .with_title("MiniJinja Template Source")
                .with_mime_type("text/html"),
        ]))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        self.require_resource_read(&context)?;

        Err(ErrorData::resource_not_found(
            format!("Resource '{}' is not yet implemented.", request.uri),
            None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::{Value, json};
    use stoke_core::config::{MediaConfig, StokeConfig};
    use stoke_core::models::Entry;
    use stoke_core::search::{BoxFuture as SearchBoxFuture, SearchError, SearchHit, SearchIndex};
    use stoke_core::store::ContentGraph;
    use stoke_media::LocalMediaDisk;
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::auth::McpTransport;
    use crate::error::{McpErrorEnvelope, NOT_IMPLEMENTED, UNAUTHORIZED_SCOPE};

    struct NoopSearchIndex;

    impl SearchIndex for NoopSearchIndex {
        fn index_entry<'a>(&'a self, _entry: &'a Entry) -> SearchBoxFuture<'a, Result<(), SearchError>> {
            Box::pin(async { Ok(()) })
        }

        fn remove_entry<'a>(
            &'a self,
            _entry_id: &'a str,
            _site: Option<&'a str>,
        ) -> SearchBoxFuture<'a, Result<(), SearchError>> {
            Box::pin(async { Ok(()) })
        }

        fn rebuild_all<'a>(
            &'a self,
            _graph: &'a ContentGraph,
        ) -> SearchBoxFuture<'a, Result<(), SearchError>> {
            Box::pin(async { Ok(()) })
        }

        fn search<'a>(
            &'a self,
            _query: &'a str,
            _collection: Option<&'a str>,
            _site: Option<&'a str>,
            _limit: usize,
        ) -> SearchBoxFuture<'a, Result<Vec<SearchHit>, SearchError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    async fn build_test_server(policy: McpPolicy) -> (TempDir, StokeMcpServer) {
        let dir = TempDir::new().expect("create temp workspace");
        let templates_dir = dir.path().join("templates");
        let assets_dir = dir.path().join("assets");
        std::fs::create_dir_all(&templates_dir).expect("create templates dir");
        std::fs::create_dir_all(&assets_dir).expect("create assets dir");

        let store = Arc::new(
            ContentStore::open(dir.path(), StokeConfig::default())
                .await
                .expect("open content store"),
        );
        let templates = Arc::new(TemplateEngine::new(&templates_dir).expect("open template engine"));
        let disk = Arc::new(LocalMediaDisk::new(&assets_dir));
        let media = Arc::new(MediaService::new("public", disk, MediaConfig::default()));
        let search: Arc<dyn SearchIndex> = Arc::new(NoopSearchIndex);

        let server = StokeMcpServer::new(store, templates, media, search, policy);
        (dir, server)
    }

    async fn send_jsonrpc(
        writer: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        payload: &Value,
    ) {
        writer
            .write_all(format!("{payload}\n").as_bytes())
            .await
            .expect("write jsonrpc frame");
        writer.flush().await.expect("flush jsonrpc frame");
    }

    async fn read_strict_jsonrpc_line(
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        captured_raw: &mut Vec<u8>,
    ) -> Value {
        let mut raw_line = Vec::new();
        let bytes = reader
            .read_until(b'\n', &mut raw_line)
            .await
            .expect("read jsonrpc response line");
        assert!(bytes > 0, "unexpected EOF while reading JSON-RPC frame");
        captured_raw.extend_from_slice(&raw_line);

        let line = std::str::from_utf8(&raw_line).expect("response line must be valid UTF-8");
        assert!(
            line.ends_with('\n'),
            "every JSON-RPC frame must be newline-delimited"
        );
        let trimmed = line.trim_end_matches(['\r', '\n']);
        assert!(
            trimmed.starts_with('{') && trimmed.ends_with('}'),
            "no stray non-JSON bytes allowed on stdout: {trimmed:?}"
        );

        let value: Value =
            serde_json::from_str(trimmed).expect("every stdout line must be valid JSON");
        assert_eq!(
            value["jsonrpc"], "2.0",
            "every stdout line must be valid JSON-RPC 2.0"
        );
        value
    }

    async fn handshake(
        writer: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        reader: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
        captured_raw: &mut Vec<u8>,
    ) -> Value {
        send_jsonrpc(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "stoke-test-client", "version": "0.1.0" }
                }
            }),
        )
        .await;

        let init_resp = read_strict_jsonrpc_line(reader, captured_raw).await;
        assert_eq!(init_resp["id"], 1);

        send_jsonrpc(
            writer,
            &json!({
                "jsonrpc": "2.0",
                "method": "notifications/initialized"
            }),
        )
        .await;

        init_resp
    }

    #[tokio::test]
    async fn duplex_initialize_and_tools_list_emits_pure_jsonrpc_and_exact_annotations() {
        let (_dir, server) = build_test_server(McpPolicy::default()).await;
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server_task = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve duplex transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);
        let mut captured_raw = Vec::new();

        let init_resp = handshake(&mut client_write, &mut reader, &mut captured_raw).await;
        assert_eq!(init_resp["result"]["serverInfo"]["name"], "stoke");
        assert_eq!(init_resp["result"]["serverInfo"]["version"], crate::VERSION);
        assert!(init_resp["result"]["capabilities"]["tools"].is_object());
        assert!(init_resp["result"]["capabilities"]["resources"].is_object());

        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/list",
                "params": {}
            }),
        )
        .await;

        let list_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(list_resp["id"], 2);

        let tools = list_resp["result"]["tools"]
            .as_array()
            .expect("tools array");
        assert_eq!(tools.len(), 16, "expected exactly 16 canonical Stoke tools");

        let tools_by_name: HashMap<&str, &Value> = tools
            .iter()
            .map(|tool| (tool["name"].as_str().expect("tool name"), tool))
            .collect();

        // Exact R3.1 §3 matrix: (name, readOnlyHint, destructiveHint, idempotentHint, openWorldHint)
        let expected_matrix: [(&str, bool, bool, bool, bool); 16] = [
            ("get_site_map", true, false, true, false),
            ("list_blueprints", true, false, true, false),
            ("get_blueprint_json_schema", true, false, true, false),
            ("query_entries", true, false, true, false),
            ("get_entry", true, false, true, false),
            ("list_assets", true, false, true, false),
            ("create_collection", false, false, true, false),
            ("create_blueprint", false, false, false, false),
            ("upsert_entry", false, false, true, false),
            ("delete_entry", false, true, false, false),
            ("upsert_global", false, false, true, false),
            ("upsert_navigation", false, false, true, false),
            ("scaffold_template", false, false, false, false),
            ("validate_project", true, false, true, false),
            ("render_route_preview", true, false, true, false),
            ("check_broken_links", true, false, true, false),
        ];

        for (name, read_only, destructive, idempotent, open_world) in expected_matrix {
            let tool = tools_by_name
                .get(name)
                .unwrap_or_else(|| panic!("missing expected tool '{name}'"));
            assert_eq!(
                tool["inputSchema"]["type"], "object",
                "tool '{name}' inputSchema root must be type object"
            );
            let ann = &tool["annotations"];
            assert!(
                ann["title"].as_str().is_some_and(|t| !t.is_empty()),
                "tool '{name}' must include non-empty annotation title"
            );
            assert_eq!(
                ann["readOnlyHint"], read_only,
                "tool '{name}' readOnlyHint mismatch"
            );
            assert_eq!(
                ann["destructiveHint"], destructive,
                "tool '{name}' destructiveHint mismatch"
            );
            assert_eq!(
                ann["idempotentHint"], idempotent,
                "tool '{name}' idempotentHint mismatch"
            );
            assert_eq!(
                ann["openWorldHint"], open_world,
                "tool '{name}' openWorldHint mismatch"
            );
        }

        // Verify zero stray bytes across the entire captured server output stream.
        let full_output = std::str::from_utf8(&captured_raw).expect("valid utf-8 stream");
        let lines: Vec<&str> = full_output.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in lines {
            let parsed: Value = serde_json::from_str(line).expect("strict json line");
            assert_eq!(parsed["jsonrpc"], "2.0");
        }

        drop(client_write);
        drop(reader);
        server_task.await.expect("clean server shutdown");
    }

    #[tokio::test]
    async fn duplex_resources_list_and_templates_list_match_spec() {
        let (_dir, server) = build_test_server(McpPolicy::default()).await;
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server_task = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve duplex transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);
        let mut captured_raw = Vec::new();

        let _ = handshake(&mut client_write, &mut reader, &mut captured_raw).await;

        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resources/list",
                "params": {}
            }),
        )
        .await;
        let res_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(res_resp["id"], 2);
        let resources = res_resp["result"]["resources"]
            .as_array()
            .expect("resources array");
        assert_eq!(resources.len(), 2);
        let uris: Vec<&str> = resources
            .iter()
            .map(|r| r["uri"].as_str().expect("uri"))
            .collect();
        assert_eq!(uris, vec!["stoke://site/map", "stoke://validation/report"]);

        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "resources/templates/list",
                "params": {}
            }),
        )
        .await;
        let tpl_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(tpl_resp["id"], 3);
        let templates = tpl_resp["result"]["resourceTemplates"]
            .as_array()
            .expect("resourceTemplates array");
        assert_eq!(templates.len(), 4);
        let tpl_uris: Vec<&str> = templates
            .iter()
            .map(|t| t["uriTemplate"].as_str().expect("uriTemplate"))
            .collect();
        assert_eq!(
            tpl_uris,
            vec![
                "stoke://blueprints/{namespace}/{handle}",
                "stoke://blueprints/{namespace}/{handle}/schema.json",
                "stoke://content/{collection}/{slug}",
                "stoke://templates/{path}",
            ]
        );

        drop(client_write);
        drop(reader);
        server_task.await.expect("clean server shutdown");
    }

    #[tokio::test]
    async fn duplex_tools_call_enforces_read_only_policy_and_returns_structured_errors() {
        let policy = McpPolicy {
            read_only: true,
            draft_only_policy: false,
        };
        let (_dir, server) = build_test_server(policy).await;
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);

        let server_task = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve duplex transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);
        let mut captured_raw = Vec::new();

        let _ = handshake(&mut client_write, &mut reader, &mut captured_raw).await;

        // Mutation tool must be rejected with tool-level UNAUTHORIZED_SCOPE.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "upsert_entry",
                    "arguments": {}
                }
            }),
        )
        .await;
        let write_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(write_resp["id"], 2);
        assert!(write_resp.get("error").is_none());
        assert_eq!(write_resp["result"]["isError"], true);
        let write_text = write_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("error json text");
        let write_env: McpErrorEnvelope =
            serde_json::from_str(write_text).expect("structured error json");
        assert_eq!(write_env.error.code, UNAUTHORIZED_SCOPE);

        // Read-only tool must pass scope check and reach the T3.1 NOT_IMPLEMENTED stub.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "get_site_map",
                    "arguments": {}
                }
            }),
        )
        .await;
        let read_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(read_resp["id"], 3);
        assert!(read_resp.get("error").is_none());
        assert_eq!(read_resp["result"]["isError"], true);
        let read_text = read_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("error json text");
        let read_env: McpErrorEnvelope =
            serde_json::from_str(read_text).expect("structured error json");
        assert_eq!(read_env.error.code, NOT_IMPLEMENTED);

        drop(client_write);
        drop(reader);
        server_task.await.expect("clean server shutdown");
    }

    #[tokio::test]
    async fn resolve_caller_prefers_http_parts_extension_and_falls_back_to_default() {
        let (_dir, server) = build_test_server(McpPolicy::default()).await;

        let http_caller = McpCallerContext::from_token(
            42,
            Some(7),
            "mcp_token:42",
            vec!["mcp:read".to_owned()],
            true,
        );

        let mut req = http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .body(())
            .expect("build http request");
        req.extensions_mut().insert(http_caller.clone());
        let (parts, ()) = req.into_parts();

        // Build a minimal RequestContext via a live Peer<RoleServer> pair.
        let (client_io, server_io) = tokio::io::duplex(4096);
        let server_clone = server.clone();
        let handle = tokio::spawn(async move {
            let running = ServiceExt::serve(server_clone, server_io)
                .await
                .expect("serve");
            let peer = running.peer().clone();
            (running, peer)
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);
        let mut captured_raw = Vec::new();
        let _ = handshake(&mut client_write, &mut reader, &mut captured_raw).await;

        let (running, peer) = handle.await.expect("join init");

        // 1. No HTTP Parts in extensions -> falls back to default_caller (stdio)
        let stdio_ctx =
            RequestContext::new(rmcp::model::NumberOrString::Number(1), peer.clone());
        let resolved_default = server.resolve_caller(&stdio_ctx);
        assert_eq!(resolved_default, server.default_caller());
        assert_eq!(resolved_default.transport, McpTransport::Stdio);

        // 2. HTTP Parts containing McpCallerContext -> returns HTTP token caller
        let mut http_ctx =
            RequestContext::new(rmcp::model::NumberOrString::Number(2), peer.clone());
        http_ctx.extensions.insert(parts);
        let resolved_http = server.resolve_caller(&http_ctx);
        assert_eq!(resolved_http, &http_caller);
        assert_eq!(resolved_http.transport, McpTransport::StreamableHttp);
        assert_eq!(resolved_http.token_id, Some(42));

        // 3. HTTP Parts WITHOUT McpCallerContext -> fails closed to unauthenticated HTTP caller
        let unauth_req = http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .body(())
            .expect("build unauthenticated http request");
        let (unauth_parts, ()) = unauth_req.into_parts();
        let mut unauth_ctx = RequestContext::new(rmcp::model::NumberOrString::Number(3), peer);
        unauth_ctx.extensions.insert(unauth_parts);
        let resolved_unauth = server.resolve_caller(&unauth_ctx);
        assert_eq!(resolved_unauth.transport, McpTransport::StreamableHttp);
        assert!(resolved_unauth.scopes.is_empty());
        assert!(resolved_unauth.draft_only);
        assert_eq!(
            resolved_unauth
                .require_scope(&server.policy(), McpScope::Read)
                .unwrap_err()
                .code(),
            UNAUTHORIZED_SCOPE
        );
        // Resource listing must also reject unauthenticated HTTP callers.
        assert!(server.list_resources(None, unauth_ctx.clone()).await.is_err());
        assert!(
            server
                .list_resource_templates(None, unauth_ctx)
                .await
                .is_err()
        );

        drop(client_write);
        drop(reader);
        let _ = running.waiting().await;
    }

    #[tokio::test]
    async fn streamable_http_service_builder_and_accessors_work() {
        let (_dir, server) = build_test_server(McpPolicy::default()).await;
        assert_eq!(server.tool_router().list_all().len(), 16);
        assert!(!server.policy().read_only);
        assert!(!server.policy().draft_only_policy);
        let _ = server.content_store();
        let _ = server.templates();
        let _ = server.media_service();
        let _ = server.search_index();
        let _ = server.audit_sink();
        let _ = server.review_sink();

        let _http_service = server.into_streamable_http_service(
            StreamableHttpServerConfig::default()
                .with_allowed_origins(["http://127.0.0.1:8000", "http://localhost:8000"])
                .enforce_origin_validation(),
        );
    }
}
