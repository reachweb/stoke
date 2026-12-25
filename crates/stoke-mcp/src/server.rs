//! Dual-transport (`stdio` + Streamable HTTP) Stoke CMS MCP server (`rmcp v3.15.0`).
//!
//! Registers all 24 canonical Stoke MCP tools with explicit 4-flag [`rmcp::model::ToolAnnotations`],
//! advertises static & templated `stoke://` resources, resolves per-request caller identity across
//! both transports as a pure-Rust crate, and exposes ergonomic transport runners.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;

use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{
    Implementation, ListResourceTemplatesResult, ListResourcesResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, ServerInitializeError};
use rmcp::transport::IntoTransport;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::tower::{
    StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt, tool_handler};
use serde_json::Value;
use stoke_core::search::{NoopSemanticSearch, SearchIndex, SemanticSearchIndex};
use stoke_core::store::ContentStore;
use stoke_media::MediaService;
use stoke_templates::TemplateEngine;

use crate::auth::{
    EditorialReviewSink, McpAuditRecord, McpAuditSink, McpCallerContext, McpPolicy, McpScope,
    NoopAuditSink, NoopEditorialReviewSink,
};
use crate::error::McpErrorEnvelope;
use crate::resources;

/// Cached `validate_project(scope = "all")` report keyed by `(graph_generation, template_epoch)`.
#[derive(Debug, Clone)]
struct CachedValidationReport {
    graph_generation: u64,
    template_epoch: u64,
    payload: Value,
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
    semantic_search: Arc<dyn SemanticSearchIndex>,
    policy: McpPolicy,
    dynamic_draft_only: Option<Arc<AtomicBool>>,
    default_caller: McpCallerContext,
    pub(crate) audit_sink: Arc<dyn McpAuditSink>,
    review_sink: Arc<dyn EditorialReviewSink>,
    template_epoch: Arc<AtomicU64>,
    validation_cache: Arc<RwLock<Option<CachedValidationReport>>>,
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

/// Drops keywords that say nothing from a tool's input schema. Agents load every schema into context,
/// so these add up across the catalog.
///
/// - MCP reads a schema without `$schema` as Draft 2020-12.
/// - Root `description` duplicates `Tool.description`, and `title` on root/sub-schemas only
///   exposes internal Rust parameter struct/enum names.
/// - Optional parameters are absent from `required`, so `"default": null` adds no information.
/// - `schemars` emits Rust-specific numeric `format` hints (`uint`, `int64`, `double`, …) that are
///   not JSON Schema Draft 2020-12 formats, and `"additionalProperties": true` which is already
///   the JSON Schema default.
/// - Single-use leaf `$defs` entries (with no nested `$ref`) are inlined transitively at their
///   sole reference site, keeping recursive `$defs` (such as navigation trees) untouched.
/// - Nullable `anyOf: [{type: T, ...}, {type: "null"}]` wrappers (without type-agnostic keywords
///   like `enum`/`const`/`not`/`$ref`) are collapsed to `type: [T, "null"]`.
fn slim_input_schema(schema: &mut serde_json::Map<String, Value>) {
    const RUST_NUMERIC_FORMATS: &[&str] = &[
        "uint", "uint8", "uint16", "uint32", "uint64", "int8", "int16", "int32", "int64", "float",
        "double",
    ];
    const TYPE_AGNOSTIC_KEYWORDS: &[&str] = &[
        "enum", "const", "not", "anyOf", "oneOf", "allOf", "if", "then", "else", "$ref",
    ];

    fn is_null_only_schema(value: &Value) -> bool {
        matches!(
            value,
            Value::Object(m) if m.len() == 1 && m.get("type") == Some(&Value::String("null".to_owned()))
        )
    }

    fn collapse_nullable_any_of(map: &mut serde_json::Map<String, Value>) {
        // Recurse into children first.
        for (key, value) in map.iter_mut() {
            if matches!(key.as_str(), "properties" | "$defs") {
                for sub in value.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
                    if let Value::Object(sub_map) = sub {
                        collapse_nullable_any_of(sub_map);
                    }
                }
            } else {
                collapse_nullable_any_of_val(value);
            }
        }

        let Some(Value::Array(branches)) = map.get("anyOf") else {
            return;
        };
        if branches.len() != 2 {
            return;
        }
        let non_null_idx = if is_null_only_schema(&branches[0]) {
            1
        } else if is_null_only_schema(&branches[1]) {
            0
        } else {
            return;
        };
        let Some(Value::Object(inner)) = branches.get(non_null_idx) else {
            return;
        };
        let Some(Value::String(ty)) = inner.get("type") else {
            return;
        };
        if ty == "null"
            || inner
                .keys()
                .any(|k| TYPE_AGNOSTIC_KEYWORDS.contains(&k.as_str()))
        {
            return;
        }
        // Only collapse if parent has no conflicting keywords (other than optional `description`).
        if inner
            .keys()
            .any(|k| k != "description" && map.contains_key(k))
        {
            return;
        }

        let Some(Value::Array(mut owned_branches)) = map.remove("anyOf") else {
            return;
        };
        let Value::Object(mut inner_owned) = owned_branches.swap_remove(non_null_idx) else {
            return;
        };
        if map.contains_key("description") {
            inner_owned.remove("description");
        }
        let Value::String(ty_owned) = inner_owned.remove("type").expect("checked above") else {
            return;
        };
        map.insert(
            "type".to_owned(),
            Value::Array(vec![Value::String(ty_owned), Value::String("null".to_owned())]),
        );
        for (k, v) in inner_owned {
            map.insert(k, v);
        }
    }

    fn collapse_nullable_any_of_val(value: &mut Value) {
        match value {
            Value::Object(map) => collapse_nullable_any_of(map),
            Value::Array(items) => items.iter_mut().for_each(collapse_nullable_any_of_val),
            _ => {}
        }
    }

    fn has_any_ref(value: &Value) -> bool {
        match value {
            Value::Object(map) => map.contains_key("$ref") || map.values().any(has_any_ref),
            Value::Array(items) => items.iter().any(has_any_ref),
            _ => false,
        }
    }

    fn count_refs_map(
        map: &serde_json::Map<String, Value>,
        counts: &mut std::collections::HashMap<String, usize>,
    ) {
        if let Some(name) = map
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|s| s.strip_prefix("#/$defs/"))
        {
            *counts.entry(name.to_owned()).or_insert(0) += 1;
        }
        for (key, child) in map {
            if matches!(key.as_str(), "properties" | "$defs") {
                for sub in child.as_object().into_iter().flat_map(|m| m.values()) {
                    count_refs(sub, counts);
                }
            } else {
                count_refs(child, counts);
            }
        }
    }

    fn count_refs(value: &Value, counts: &mut std::collections::HashMap<String, usize>) {
        match value {
            Value::Object(map) => count_refs_map(map, counts),
            Value::Array(items) => items.iter().for_each(|v| count_refs(v, counts)),
            _ => {}
        }
    }

    fn inline_refs_map(
        map: &mut serde_json::Map<String, Value>,
        inlined: &mut std::collections::HashMap<String, Value>,
    ) {
        let ref_name = map
            .get("$ref")
            .and_then(Value::as_str)
            .and_then(|s| s.strip_prefix("#/$defs/"))
            .map(str::to_owned);
        if let Some(name) = ref_name
            && let Some(Value::Object(mut target)) = inlined.remove(&name)
        {
            map.remove("$ref");
            if map.contains_key("description") {
                target.remove("description");
            }
            // Keep referencing node's own keywords (`description`, `default`, etc.) on top.
            for (k, v) in std::mem::take(map) {
                target.insert(k, v);
            }
            *map = target;
        }
        for (key, child) in map.iter_mut() {
            if matches!(key.as_str(), "properties" | "$defs") {
                for sub in child.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
                    inline_refs(sub, inlined);
                }
            } else {
                inline_refs(child, inlined);
            }
        }
    }

    fn inline_refs(value: &mut Value, inlined: &mut std::collections::HashMap<String, Value>) {
        match value {
            Value::Object(map) => inline_refs_map(map, inlined),
            Value::Array(items) => items.iter_mut().for_each(|v| inline_refs(v, inlined)),
            _ => {}
        }
    }

    fn strip_noise(map: &mut serde_json::Map<String, Value>) {
        map.remove("title");
        if map.get("default") == Some(&Value::Null) {
            map.remove("default");
        }
        if map.get("additionalProperties") == Some(&Value::Bool(true)) {
            map.remove("additionalProperties");
        }
        if map
            .get("format")
            .and_then(Value::as_str)
            .is_some_and(|fmt| RUST_NUMERIC_FORMATS.contains(&fmt))
        {
            map.remove("format");
        }
        for (key, value) in map.iter_mut() {
            // The values of these two are maps from names to schemas, not schemas.
            if matches!(key.as_str(), "properties" | "$defs") {
                for child in value.as_object_mut().into_iter().flat_map(|m| m.values_mut()) {
                    visit(child);
                }
            } else {
                visit(value);
            }
        }
    }

    fn visit(value: &mut Value) {
        match value {
            Value::Object(map) => strip_noise(map),
            Value::Array(items) => items.iter_mut().for_each(visit),
            _ => {}
        }
    }

    schema.remove("$schema");
    schema.remove("description");
    strip_noise(schema);

    // Transitively inline single-use leaf `$defs` entries (without nested `$ref`s) to cut
    // boilerplate while keeping recursive `$defs` intact.
    loop {
        let mut ref_counts = std::collections::HashMap::new();
        count_refs_map(schema, &mut ref_counts);

        let mut to_inline = std::collections::HashMap::new();
        let remove_empty_defs = if let Some(Value::Object(defs)) = schema.get_mut("$defs") {
            let candidates: Vec<String> = defs
                .iter()
                .filter(|(name, def)| {
                    ref_counts.get(name.as_str()).copied().unwrap_or(0) == 1
                        && def.is_object()
                        && !has_any_ref(def)
                })
                .map(|(name, _)| name.clone())
                .collect();
            for name in candidates {
                if let Some(def) = defs.remove(&name) {
                    to_inline.insert(name, def);
                }
            }
            defs.is_empty()
        } else {
            false
        };

        if remove_empty_defs {
            schema.remove("$defs");
        }
        if to_inline.is_empty() {
            break;
        }
        inline_refs_map(schema, &mut to_inline);
    }

    collapse_nullable_any_of(schema);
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
        let mut tool_router = Self::introspection_router()
            + Self::authoring_router()
            + Self::taxonomies_router()
            + Self::scaffold_router()
            + Self::verification_router();
        for route in tool_router.map.values_mut() {
            slim_input_schema(Arc::make_mut(&mut route.attr.input_schema));
        }
        Self {
            content_store,
            templates,
            media_service,
            search_index,
            semantic_search: Arc::new(NoopSemanticSearch),
            policy,
            dynamic_draft_only: None,
            default_caller,
            audit_sink: Arc::new(NoopAuditSink),
            review_sink: Arc::new(NoopEditorialReviewSink),
            template_epoch: Arc::new(AtomicU64::new(0)),
            validation_cache: Arc::new(RwLock::new(None)),
            tool_router,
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

    /// Attaches a live atomic `draft_only_policy` flag toggled from CP Settings (`T5.7`).
    #[must_use]
    pub fn with_dynamic_draft_policy(mut self, flag: Arc<AtomicBool>) -> Self {
        self.dynamic_draft_only = Some(flag);
        self
    }

    /// Attaches a [`SemanticSearchIndex`] backend powering `semantic_search` and
    /// `search_content(mode = "semantic" | "hybrid")`.
    #[must_use]
    pub fn with_semantic_search(mut self, semantic_search: Arc<dyn SemanticSearchIndex>) -> Self {
        self.semantic_search = semantic_search;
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

    /// Returns a reference to the [`SemanticSearchIndex`].
    #[must_use]
    pub const fn semantic_search_index(&self) -> &Arc<dyn SemanticSearchIndex> {
        &self.semantic_search
    }

    /// Returns the active server-wide [`McpPolicy`].
    #[must_use]
    pub fn policy(&self) -> McpPolicy {
        let mut policy = self.policy;
        if let Some(ref flag) = self.dynamic_draft_only {
            policy.draft_only_policy = flag.load(Ordering::Acquire);
        }
        policy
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

    /// Returns the current template mutation epoch (incremented on `scaffold_template`).
    #[must_use]
    pub(crate) fn template_epoch(&self) -> u64 {
        self.template_epoch.load(Ordering::Acquire)
    }

    /// Bumps the template mutation epoch and clears any cached validation report.
    pub(crate) fn bump_template_epoch(&self) {
        self.template_epoch.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut guard) = self.validation_cache.write() {
            *guard = None;
        }
    }

    /// Returns the cached `validate_project(scope = "all")` JSON payload if both `graph_generation`
    /// and `template_epoch` still match the current workspace state.
    #[must_use]
    pub(crate) fn cached_validation_report(
        &self,
        graph_generation: u64,
        template_epoch: u64,
    ) -> Option<Value> {
        let guard = self.validation_cache.read().ok()?;
        guard
            .as_ref()
            .filter(|c| {
                c.graph_generation == graph_generation && c.template_epoch == template_epoch
            })
            .map(|c| c.payload.clone())
    }

    /// Caches a `validate_project(scope = "all")` JSON payload for `(graph_generation, template_epoch)`.
    pub(crate) fn store_validation_report_cache(
        &self,
        graph_generation: u64,
        template_epoch: u64,
        payload: Value,
    ) {
        if let Ok(mut guard) = self.validation_cache.write() {
            *guard = Some(CachedValidationReport {
                graph_generation,
                template_epoch,
                payload,
            });
        }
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
        Ok(ListResourcesResult::with_all_items(
            resources::static_resources(),
        ))
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, ErrorData> {
        self.require_resource_read(&context)?;
        reject_cursor(request.as_ref())?;
        Ok(ListResourceTemplatesResult::with_all_items(
            resources::resource_templates(),
        ))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let start = Instant::now();
        let caller = self.resolve_caller(&context).clone();
        if let Err(err) = self.require_resource_read(&context) {
            let mut rec = McpAuditRecord::for_caller(&caller, "mcp.resource.read", "denied");
            rec.target_path = Some(request.uri.clone());
            rec.diff_summary = Some(err.message.to_string());
            rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
            if let Err(audit_err) = self.audit_sink.record(rec).await {
                tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP resource audit record");
            }
            return Err(err);
        }

        match resources::read_resource(self, &request.uri).await {
            Ok(result) => {
                let mut rec = McpAuditRecord::for_caller(&caller, "mcp.resource.read", "ok");
                rec.target_path = Some(request.uri);
                rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
                if let Err(audit_err) = self.audit_sink.record(rec).await {
                    tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP resource audit record");
                }
                Ok(result.into())
            }
            Err(err) => {
                let mut rec = McpAuditRecord::for_caller(&caller, "mcp.resource.read", "error");
                rec.target_path = Some(request.uri);
                rec.diff_summary = Some(err.message.to_string());
                rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
                if let Err(audit_err) = self.audit_sink.record(rec).await {
                    tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP resource audit record");
                }
                Err(err)
            }
        }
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
    use crate::error::{McpErrorEnvelope, UNAUTHORIZED_SCOPE};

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
        assert_eq!(tools.len(), 24, "expected exactly 24 canonical Stoke tools");

        let tools_by_name: HashMap<&str, &Value> = tools
            .iter()
            .map(|tool| (tool["name"].as_str().expect("tool name"), tool))
            .collect();

        // Exact R3.1 §3 + R8.1 Wave 4 matrix: (name, readOnlyHint, destructiveHint, idempotentHint, openWorldHint)
        let expected_matrix: [(&str, bool, bool, bool, bool); 24] = [
            ("get_site_map", true, false, true, false),
            ("list_blueprints", true, false, true, false),
            ("get_blueprint_json_schema", true, false, true, false),
            ("query_entries", true, false, true, false),
            ("search_content", true, false, true, false),
            ("semantic_search", true, false, true, false),
            ("get_entry", true, false, true, false),
            ("list_assets", true, false, true, false),
            ("create_collection", false, false, true, false),
            ("create_blueprint", false, false, false, false),
            ("upsert_entry", false, false, true, false),
            ("delete_entry", false, true, false, false),
            ("upsert_global", false, false, true, false),
            ("upsert_navigation", false, false, true, false),
            ("query_terms", true, false, true, false),
            ("get_term", true, false, true, false),
            ("create_taxonomy", false, false, true, false),
            ("delete_taxonomy", false, true, false, false),
            ("upsert_term", false, false, true, false),
            ("delete_term", false, true, false, false),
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
            let schema_text = tool["inputSchema"].to_string();
            assert!(
                !schema_text.contains("\"$schema\"") && !schema_text.contains("\"default\":null"),
                "tool '{name}' inputSchema carries redundant keywords: {schema_text}"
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
                    "arguments": {
                        "collection": "pages",
                        "slug": "home",
                        "data": {}
                    }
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

        // Read-only tool must pass scope check and succeed with real site topology JSON.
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
        assert_ne!(read_resp["result"]["isError"], true);
        let read_text = read_resp["result"]["content"][0]["text"]
            .as_str()
            .expect("site map json text");
        let site_map: Value =
            serde_json::from_str(read_text).expect("valid site map json");
        assert!(site_map["brand"].is_string());
        assert!(site_map["sites"].is_array());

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
        assert_eq!(server.tool_router().list_all().len(), 24);
        assert!(!server.policy().read_only);
        assert!(!server.policy().draft_only_policy);
        let _ = server.content_store();
        let _ = server.templates();
        let _ = server.media_service();
        let _ = server.search_index();
        let _ = server.semantic_search_index();
        let _ = server.audit_sink();
        let _ = server.review_sink();

        let _http_service = server.into_streamable_http_service(
            StreamableHttpServerConfig::default()
                .with_allowed_origins(["http://127.0.0.1:8000", "http://localhost:8000"])
                .enforce_origin_validation(),
        );
    }

    #[tokio::test]
    async fn slim_input_schema_inlines_leaf_defs_and_preserves_recursive_defs() {
        let (_dir, server) = build_test_server(McpPolicy::default()).await;
        let tools = server.tool_router().list_all();

        for tool in &tools {
            let schema = tool.input_schema.as_ref();
            assert!(
                !schema.contains_key("$schema")
                    && !schema.contains_key("title")
                    && !schema.contains_key("description"),
                "tool '{}' should not include redundant root schema metadata",
                tool.name
            );
        }

        let search_tool = tools
            .iter()
            .find(|t| t.name == "search_content")
            .expect("search_content tool");
        assert!(
            !search_tool.input_schema.contains_key("$defs"),
            "search_content should inline SearchModeParam"
        );
        let mode_prop = &search_tool.input_schema["properties"]["mode"];
        assert_eq!(mode_prop["enum"], json!(["keyword", "semantic", "hybrid"]));

        let query_tool = tools
            .iter()
            .find(|t| t.name == "query_entries")
            .expect("query_entries tool");
        assert!(
            !query_tool.input_schema.contains_key("$defs"),
            "query_entries should transitively inline single-use WhereClauseParam/WhereOperatorParam"
        );
        assert!(
            query_tool.input_schema["properties"]["where"]["items"]["properties"]["op"]["enum"]
                .is_array()
        );

        let nav_tool = tools
            .iter()
            .find(|t| t.name == "upsert_navigation")
            .expect("upsert_navigation tool");
        assert!(
            nav_tool.input_schema.contains_key("$defs"),
            "upsert_navigation must retain its recursive navigation node $defs"
        );
    }
}
