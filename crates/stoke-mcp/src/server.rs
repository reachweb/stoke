//! Dual-transport (`stdio` + Streamable HTTP) Stoke CMS MCP server (`rmcp v3.15.0`).
//!
//! Registers all 33 canonical Stoke MCP tools with explicit 4-flag [`rmcp::model::ToolAnnotations`],
//! advertises static & templated `stoke://` resources, resolves per-request caller identity across
//! both transports as a pure-Rust crate, and exposes ergonomic transport runners.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Instant;

use rmcp::handler::server::common::reject_cursor;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::model::{
    CompleteRequestParams, CompleteResult, GetPromptRequestParams, GetPromptResponse,
    Implementation, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
    PaginatedRequestParams, ReadResourceRequestParams, ReadResourceResponse, Reference,
    ServerCapabilities, ServerConfig,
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
    AssetMetaReviewSink, EditorialReviewSink, FormSubmissionMcpSink, McpAuditRecord, McpAuditSink,
    McpCallerContext, McpPolicy, McpScope, NoopAuditSink, NoopEditorialReviewSink,
};
use crate::error::McpErrorEnvelope;
use crate::{prompts, resources};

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
    asset_meta_review_sink: Option<Arc<dyn AssetMetaReviewSink>>,
    form_submission_sink: Option<Arc<dyn FormSubmissionMcpSink>>,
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
/// - Optional parameters are absent from `required`, so zero-value defaults (`null`, `false`,
///   `[]`, `{}`) add no information (non-trivial defaults like page limits stay intact).
/// - `schemars` emits Rust-specific numeric `format` hints (`uint`, `int64`, `double`, …) that are
///   not JSON Schema Draft 2020-12 formats, and `"additionalProperties": true` which is already
///   the JSON Schema default.
/// - Single-use leaf `$defs` entries (with no nested `$ref`) are inlined transitively at their
///   sole reference site, keeping recursive `$defs` (such as navigation trees) untouched.
/// - Nullable `anyOf: [{type: T, ...}, {type: "null"}]` wrappers (including nullable `enum`s,
///   where `null` is appended to `enum`, and excluding `const`/`not`/`$ref`/combinators) are
///   collapsed to `type: [T, "null"]`.
fn slim_input_schema(schema: &mut serde_json::Map<String, Value>) {
    const RUST_NUMERIC_FORMATS: &[&str] = &[
        "uint", "uint8", "uint16", "uint32", "uint64", "int8", "int16", "int32", "int64", "float",
        "double",
    ];
    const TYPE_AGNOSTIC_KEYWORDS: &[&str] = &[
        "const", "not", "anyOf", "oneOf", "allOf", "if", "then", "else", "$ref",
    ];

    fn is_null_only_schema(value: &Value) -> bool {
        matches!(
            value,
            Value::Object(m) if m.len() == 1 && m.get("type") == Some(&Value::String("null".to_owned()))
        )
    }

    fn collapse_nullable_any_of(map: &mut serde_json::Map<String, Value>) {
        // Recurse into children first.
        if map.contains_key("description")
            && let Some(Value::Object(items_map)) = map.get_mut("items")
        {
            items_map.remove("description");
        }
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
        if let Some(Value::Array(variants)) = inner_owned.get_mut("enum")
            && !variants.contains(&Value::Null)
        {
            variants.push(Value::Null);
        }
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
        if matches!(
            map.get("default"),
            Some(Value::Null | Value::Bool(false))
        ) || matches!(map.get("default"), Some(Value::Array(a)) if a.is_empty())
            || matches!(map.get("default"), Some(Value::Object(o)) if o.is_empty())
        {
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
            + Self::forms_router()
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
            asset_meta_review_sink: None,
            form_submission_sink: None,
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

    /// Installs an [`AssetMetaReviewSink`] for staging draft-only `update_asset_meta` mutations.
    #[must_use]
    pub fn with_asset_meta_review_sink(mut self, sink: Arc<dyn AssetMetaReviewSink>) -> Self {
        self.asset_meta_review_sink = Some(sink);
        self
    }

    /// Installs a [`FormSubmissionMcpSink`] backing `query_submissions`, `get_submission`,
    /// `triage_submission`, and `summarize_form_submissions`.
    #[must_use]
    pub fn with_form_submission_sink(mut self, sink: Arc<dyn FormSubmissionMcpSink>) -> Self {
        self.form_submission_sink = Some(sink);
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

    /// Returns a reference to the optional [`AssetMetaReviewSink`].
    #[must_use]
    pub fn asset_meta_review_sink(&self) -> Option<&Arc<dyn AssetMetaReviewSink>> {
        self.asset_meta_review_sink.as_ref()
    }

    /// Returns a reference to the optional [`FormSubmissionMcpSink`].
    #[must_use]
    pub fn form_submission_sink(&self) -> Option<&Arc<dyn FormSubmissionMcpSink>> {
        self.form_submission_sink.as_ref()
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

    /// Enforces `mcp:read` for MCP resource, prompt, and completion operations.
    fn require_read_scope(&self, context: &RequestContext<RoleServer>) -> Result<(), ErrorData> {
        if let Err(err) = self
            .resolve_caller(context)
            .require_scope(&self.policy(), McpScope::Read)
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

/// Strips control characters, Unicode bidirectional override/isolate format characters (`Cf`),
/// and newlines, collapses whitespace runs, and clamps character length so user-configured
/// `config/stoke.yaml` values are always safe in MCP `initialize` metadata and prompt headers.
pub(crate) fn sanitize_identity_text(raw: &str, max_chars: usize) -> String {
    let cleaned: String = raw
        .chars()
        .filter_map(|ch| {
            if matches!(ch, '\n' | '\r' | '\t') {
                Some(' ')
            } else if ch.is_control()
                || matches!(
                    ch,
                    '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )
            {
                None
            } else {
                Some(ch)
            }
        })
        .collect();
    let mut out = String::new();
    let mut char_count = 0usize;
    for word in cleaned.split_whitespace() {
        if !out.is_empty() {
            if char_count + 1 >= max_chars {
                break;
            }
            out.push(' ');
            char_count += 1;
        }
        for ch in word.chars() {
            if char_count >= max_chars {
                break;
            }
            out.push(ch);
            char_count += 1;
        }
        if char_count >= max_chars {
            break;
        }
    }
    out.trim_end().to_owned()
}

/// Formats a site's display URL safely for MCP `initialize` metadata and prompt headers.
///
/// Parses with [`url::Url::parse`], strips credentials (`username`/`password`), query strings,
/// and fragments, joins normalized `site.url_prefix` when `!= "/"` without duplicating an
/// already-present prefix (e.g. `/fr/fr`), and sanitizes control characters and length.
pub(crate) fn format_site_display_url(
    site: &stoke_core::config::SiteConfig,
    max_chars: usize,
) -> String {
    let raw = site.url.trim();
    if raw.is_empty() {
        return String::new();
    }

    let normalized = if let Ok(mut parsed) = url::Url::parse(raw) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);

        let clean_prefix = site.url_prefix.trim().trim_matches('/');
        if !clean_prefix.is_empty() {
            let prefix = format!("/{clean_prefix}");
            let cur_path = parsed.path().trim_end_matches('/');
            let next_path = if cur_path.is_empty() {
                prefix
            } else if cur_path == prefix
                || cur_path.starts_with(&format!("{prefix}/"))
                || cur_path.ends_with(&prefix)
            {
                cur_path.to_owned()
            } else {
                format!("{cur_path}{prefix}")
            };
            parsed.set_path(&next_path);
        }

        parsed.as_str().trim_end_matches('/').to_owned()
    } else {
        // Fallback for non-URL / control-char strings: strip fragment, query, and userinfo.
        let without_frag = raw.split('#').next().unwrap_or(raw);
        let without_query = without_frag.split('?').next().unwrap_or(without_frag);
        if let Some((scheme, rest)) = without_query.split_once("://") {
            let authority_end = rest.find('/').unwrap_or(rest.len());
            let (authority, path_part) = rest.split_at(authority_end);
            let clean_auth = authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host);
            format!("{scheme}://{clean_auth}{path_part}")
        } else {
            without_query.to_owned()
        }
    };

    sanitize_identity_text(&normalized, max_chars)
}

/// Builds sanitized `(title, description, instructions)` strings from live [`StokeConfig`].
fn build_server_identity(cfg: &stoke_core::config::StokeConfig) -> (String, String, String) {
    const MAX_BRAND_CHARS: usize = 80;
    const MAX_SITE_URL_CHARS: usize = 128;
    const MAX_SITE_HANDLE_CHARS: usize = 48;
    const MAX_DISPLAY_SITES: usize = 6;

    let brand = sanitize_identity_text(&cfg.brand.name, MAX_BRAND_CHARS);
    let has_custom_brand = !brand.is_empty() && !brand.eq_ignore_ascii_case("stoke");

    let default_site_url = cfg
        .default_site()
        .or_else(|| cfg.sites.first())
        .map(|site| format_site_display_url(site, MAX_SITE_URL_CHARS))
        .filter(|url| !url.is_empty());

    let mut ordered_sites = Vec::with_capacity(cfg.sites.len());
    if let Some(default_site) = cfg.default_site() {
        ordered_sites.push(default_site);
    }
    for site in &cfg.sites {
        if !ordered_sites
            .iter()
            .any(|existing| existing.handle == site.handle)
        {
            ordered_sites.push(site);
        }
    }

    let mut site_urls: Vec<String> = Vec::new();
    let mut site_descriptors: Vec<String> = Vec::new();
    for site in ordered_sites.iter().take(MAX_DISPLAY_SITES) {
        let handle = sanitize_identity_text(&site.handle, MAX_SITE_HANDLE_CHARS);
        let url = format_site_display_url(site, MAX_SITE_URL_CHARS);
        if !url.is_empty() && !site_urls.iter().any(|u| u == &url) {
            site_urls.push(url.clone());
        }
        match (handle.is_empty(), url.is_empty()) {
            (false, false) => site_descriptors.push(format!("{handle}: {url}")),
            (false, true) => site_descriptors.push(handle),
            (true, false) => site_descriptors.push(url),
            (true, true) => {}
        }
    }
    if ordered_sites.len() > MAX_DISPLAY_SITES {
        let extra = ordered_sites.len() - MAX_DISPLAY_SITES;
        site_descriptors.push(format!("+{extra} more"));
        if !site_urls.is_empty() {
            site_urls.push(format!("+{extra} more"));
        }
    }

    let title = if has_custom_brand {
        format!("Stoke CMS — {brand}")
    } else if let Some(ref url) = default_site_url {
        format!("Stoke CMS ({url})")
    } else {
        "Stoke CMS MCP Server".to_owned()
    };

    let brand_label = if brand.is_empty() {
        "Stoke"
    } else {
        brand.as_str()
    };

    let description = if site_descriptors.is_empty() {
        format!("Embedded flat-file & Blueprint-driven CMS MCP server for {brand_label}.")
    } else {
        format!(
            "Embedded flat-file & Blueprint-driven CMS MCP server for {brand_label} ({}).",
            site_descriptors.join(", ")
        )
    };

    let workspace_prefix = if site_urls.is_empty() {
        format!("Workspace: {brand_label}. ")
    } else {
        format!("Workspace: {brand_label} ({}). ", site_urls.join(", "))
    };
    let instructions = format!(
        "{workspace_prefix}Prefer Stoke MCP tools for mutations, stoke:// resources for context, \
         and prompts/list for guided workflows. Call get_site_map first, \
         get_blueprint_json_schema before authoring, then validate_project and render_route_preview."
    );

    (title, description, instructions)
}

/// Builds a concise sanitized workspace grounding header (`"Workspace: <brand> (<site_urls>)."`),
/// plus the sanitized brand display label, for MCP prompt instructions.
pub(crate) fn workspace_grounding(cfg: &stoke_core::config::StokeConfig) -> (String, String) {
    const MAX_BRAND_CHARS: usize = 80;
    const MAX_SITE_URL_CHARS: usize = 128;
    const MAX_DISPLAY_SITES: usize = 6;

    let brand = sanitize_identity_text(&cfg.brand.name, MAX_BRAND_CHARS);
    let brand_label = if brand.is_empty() {
        "Stoke".to_owned()
    } else {
        brand
    };

    let mut ordered_sites = Vec::with_capacity(cfg.sites.len());
    if let Some(default_site) = cfg.default_site() {
        ordered_sites.push(default_site);
    }
    for site in &cfg.sites {
        if !ordered_sites
            .iter()
            .any(|existing| existing.handle == site.handle)
        {
            ordered_sites.push(site);
        }
    }

    let mut site_urls: Vec<String> = Vec::new();
    for site in ordered_sites.iter().take(MAX_DISPLAY_SITES) {
        let url = format_site_display_url(site, MAX_SITE_URL_CHARS);
        if !url.is_empty() && !site_urls.iter().any(|u| u == &url) {
            site_urls.push(url);
        }
    }
    if ordered_sites.len() > MAX_DISPLAY_SITES && !site_urls.is_empty() {
        site_urls.push(format!("+{} more", ordered_sites.len() - MAX_DISPLAY_SITES));
    }

    let header = if site_urls.is_empty() {
        format!("Workspace: {brand_label}.")
    } else {
        format!("Workspace: {brand_label} ({}).", site_urls.join(", "))
    };
    (brand_label, header)
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for StokeMcpServer {
    fn get_info(&self) -> ServerConfig {
        let cfg = self.content_store.config();
        let (title, description, instructions) = build_server_identity(&cfg);

        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .enable_completions()
                .build(),
        )
        .with_server_info(
            Implementation::new("stoke", crate::VERSION)
                .with_title(title)
                .with_description(description),
        )
        .with_instructions(instructions)
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        self.require_read_scope(&context)?;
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
        self.require_read_scope(&context)?;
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
        if let Err(err) = self.require_read_scope(&context) {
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

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, ErrorData> {
        self.require_read_scope(&context)?;
        reject_cursor(request.as_ref())?;
        Ok(ListPromptsResult::with_all_items(prompts::list_prompts()))
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, ErrorData> {
        let start = Instant::now();
        let caller = self.resolve_caller(&context).clone();
        let target = format!("prompt:{}", request.name);

        if let Err(err) = self.require_read_scope(&context) {
            let mut rec = McpAuditRecord::for_caller(&caller, "mcp.prompt.get", "denied");
            rec.target_path = Some(target);
            rec.diff_summary = Some(err.message.to_string());
            rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
            if let Err(audit_err) = self.audit_sink.record(rec).await {
                tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP prompt audit record");
            }
            return Err(err);
        }

        match prompts::get_prompt(self, &request).await {
            Ok(result) => {
                let mut rec = McpAuditRecord::for_caller(&caller, "mcp.prompt.get", "ok");
                rec.target_path = Some(target);
                rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
                if let Err(audit_err) = self.audit_sink.record(rec).await {
                    tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP prompt audit record");
                }
                Ok(result.into())
            }
            Err(err) => {
                let mut rec = McpAuditRecord::for_caller(&caller, "mcp.prompt.get", "error");
                rec.target_path = Some(target);
                rec.diff_summary = Some(err.message.to_string());
                rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
                if let Err(audit_err) = self.audit_sink.record(rec).await {
                    tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP prompt audit record");
                }
                Err(err)
            }
        }
    }

    async fn complete(
        &self,
        request: CompleteRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CompleteResult, ErrorData> {
        let start = Instant::now();
        let caller = self.resolve_caller(&context).clone();
        if let Err(err) = self.require_read_scope(&context) {
            let target = match &request.r#ref {
                Reference::Prompt(p) => format!("prompt:{}:{}", p.name, request.argument.name),
                Reference::Resource(r) => format!("resource:{}:{}", r.uri, request.argument.name),
                _ => format!("completion:{}", request.argument.name),
            };
            let mut rec =
                McpAuditRecord::for_caller(&caller, "mcp.completion.complete", "denied");
            rec.target_path = Some(target);
            rec.diff_summary = Some(err.message.to_string());
            rec.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
            if let Err(audit_err) = self.audit_sink.record(rec).await {
                tracing::warn!(target: "stoke::mcp::audit", error = %audit_err, "failed to persist MCP completion audit record");
            }
            return Err(err);
        }

        prompts::complete_argument(self, &request).await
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
        assert!(init_resp["result"]["capabilities"]["prompts"].is_object());
        assert!(init_resp["result"]["capabilities"]["completions"].is_object());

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
        assert_eq!(tools.len(), 33, "expected exactly 33 canonical Stoke tools");

        let tools_by_name: HashMap<&str, &Value> = tools
            .iter()
            .map(|tool| (tool["name"].as_str().expect("tool name"), tool))
            .collect();

        // Exact R3.1 §3 + R8.1 Wave 4 + R10.1 + R11.1 matrix: (name, readOnlyHint, destructiveHint, idempotentHint, openWorldHint)
        let expected_matrix: [(&str, bool, bool, bool, bool); 33] = [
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
            ("update_asset_meta", false, false, true, false),
            ("query_terms", true, false, true, false),
            ("get_term", true, false, true, false),
            ("create_taxonomy", false, false, true, false),
            ("delete_taxonomy", false, true, false, false),
            ("upsert_term", false, false, true, false),
            ("delete_term", false, true, false, false),
            ("list_forms", true, false, true, false),
            ("get_form", true, false, true, false),
            ("upsert_form", false, false, true, false),
            ("delete_form", false, true, false, false),
            ("query_submissions", true, false, true, false),
            ("get_submission", true, false, true, false),
            ("triage_submission", false, false, false, false),
            ("summarize_form_submissions", true, false, true, false),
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
        assert_eq!(resources.len(), 3);
        let uris: Vec<&str> = resources
            .iter()
            .map(|r| r["uri"].as_str().expect("uri"))
            .collect();
        assert_eq!(
            uris,
            vec![
                "stoke://site/map",
                "stoke://validation/report",
                "stoke://assets/missing-alt",
            ]
        );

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
        assert_eq!(templates.len(), 7);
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
                "stoke://assets/{path}/meta",
                "stoke://forms/{handle}",
                "stoke://forms/{handle}/schema.json",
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
            allow_submissions: false,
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
        // Resource, prompt, and completion handlers must also reject unauthenticated HTTP callers.
        assert!(server.list_resources(None, unauth_ctx.clone()).await.is_err());
        assert!(
            server
                .list_resource_templates(None, unauth_ctx.clone())
                .await
                .is_err()
        );
        assert!(server.list_prompts(None, unauth_ctx.clone()).await.is_err());
        assert!(
            server
                .get_prompt(
                    GetPromptRequestParams::new(crate::prompts::PROMPT_EDITORIAL_AUDIT),
                    unauth_ctx.clone(),
                )
                .await
                .is_err()
        );
        assert!(
            server
                .complete(
                    CompleteRequestParams::new(
                        Reference::for_prompt(crate::prompts::PROMPT_GENERATE_ALT_TEXT),
                        rmcp::model::ArgumentInfo::new("style", "c"),
                    ),
                    unauth_ctx,
                )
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
        assert_eq!(server.tool_router().list_all().len(), 33);
        assert!(!server.policy().read_only);
        assert!(!server.policy().draft_only_policy);
        let _ = server.content_store();
        let _ = server.templates();
        let _ = server.media_service();
        let _ = server.search_index();
        let _ = server.semantic_search_index();
        let _ = server.audit_sink();
        let _ = server.review_sink();
        assert!(server.asset_meta_review_sink().is_none());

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

        let form_tool = tools
            .iter()
            .find(|t| t.name == "upsert_form")
            .expect("upsert_form tool");
        let starter_prop = &form_tool.input_schema["properties"]["starter"];
        assert!(
            starter_prop.get("anyOf").is_none(),
            "nullable enum 'starter' should collapse anyOf: {starter_prop}"
        );
        assert_eq!(starter_prop["type"], json!(["string", "null"]));
        assert_eq!(
            starter_prop["enum"],
            json!(["blank", "contact", "event_rsvp", "newsletter_signup", null])
        );
    }

    async fn build_test_server_with_config(config: StokeConfig) -> (TempDir, StokeMcpServer) {
        let dir = TempDir::new().expect("create temp workspace");
        let templates_dir = dir.path().join("templates");
        let assets_dir = dir.path().join("assets");
        std::fs::create_dir_all(&templates_dir).expect("create templates dir");
        std::fs::create_dir_all(&assets_dir).expect("create assets dir");

        let store = Arc::new(
            ContentStore::open(dir.path(), config)
                .await
                .expect("open content store"),
        );
        let templates = Arc::new(TemplateEngine::new(&templates_dir).expect("open template engine"));
        let disk = Arc::new(LocalMediaDisk::new(&assets_dir));
        let media = Arc::new(MediaService::new("public", disk, MediaConfig::default()));
        let search: Arc<dyn SearchIndex> = Arc::new(NoopSearchIndex);

        let server = StokeMcpServer::new(store, templates, media, search, McpPolicy::default());
        (dir, server)
    }

    #[tokio::test]
    async fn dynamic_get_info_reflects_brand_urls_and_sanitizes_control_chars() {
        // 1. Default brand ("Stoke") falls back to default site URL in title.
        let default_cfg = StokeConfig::default();
        let default_url = default_cfg.sites[0].url.clone();
        let (_dir1, default_server) = build_test_server_with_config(default_cfg).await;
        let default_info = default_server.get_info();
        assert_eq!(default_info.server_info.name, "stoke");
        assert_eq!(
            default_info.server_info.title.as_deref(),
            Some(format!("Stoke CMS ({default_url})").as_str())
        );
        let default_desc = default_info.server_info.description.as_deref().unwrap();
        assert!(default_desc.contains("Stoke"));
        assert!(default_desc.contains(&default_url));
        let default_instr = default_info.instructions.as_deref().unwrap();
        assert!(
            default_instr.starts_with(&format!("Workspace: Stoke ({default_url}). ")),
            "unexpected instructions: {default_instr}"
        );

        // 2. Custom brand name with multiple sites uses "Stoke CMS — <brand>", joins url_prefix
        //    without duplicating `/fr/fr`, and strips credentials/query/fragment.
        let mut custom_cfg = StokeConfig::default();
        custom_cfg.brand.name = "Fieldnotes Journal".to_owned();
        custom_cfg.sites[0].url = "https://editor:secret@fieldnotes.dev/?token=abc#top".to_owned();
        let mut fr_site = custom_cfg.sites[0].clone();
        fr_site.handle = "fr".to_owned();
        fr_site.name = "French".to_owned();
        fr_site.locale = "fr".to_owned();
        fr_site.url_prefix = "/fr".to_owned();
        fr_site.url = "https://fieldnotes.dev".to_owned();
        fr_site.default = false;
        custom_cfg.sites.push(fr_site);

        let (_dir2, custom_server) = build_test_server_with_config(custom_cfg).await;
        let custom_info = custom_server.get_info();
        assert_eq!(custom_info.server_info.name, "stoke");
        assert_eq!(
            custom_info.server_info.title.as_deref(),
            Some("Stoke CMS — Fieldnotes Journal")
        );
        let custom_desc = custom_info.server_info.description.as_deref().unwrap();
        assert!(custom_desc.contains("Fieldnotes Journal"));
        assert!(custom_desc.contains("default: https://fieldnotes.dev"));
        assert!(custom_desc.contains("fr: https://fieldnotes.dev/fr"));
        assert!(!custom_desc.contains("secret"));
        assert!(!custom_desc.contains("token=abc"));
        let custom_instr = custom_info.instructions.as_deref().unwrap();
        assert!(
            custom_instr.starts_with(
                "Workspace: Fieldnotes Journal (https://fieldnotes.dev, https://fieldnotes.dev/fr). "
            ),
            "unexpected instructions: {custom_instr}"
        );

        // 2b. format_site_display_url strips userinfo/query/fragment and avoids `/fr/fr` duplication.
        let mut dup_prefix_site = StokeConfig::default().sites[0].clone();
        dup_prefix_site.url = "https://admin:hunter2@fieldnotes.dev/fr/?utm=1#hero".to_owned();
        dup_prefix_site.url_prefix = "/fr".to_owned();
        assert_eq!(
            format_site_display_url(&dup_prefix_site, 128),
            "https://fieldnotes.dev/fr"
        );
        let mut shared_host_site = StokeConfig::default().sites[0].clone();
        shared_host_site.url = "https://user:pass@fieldnotes.dev".to_owned();
        shared_host_site.url_prefix = "/de/".to_owned();
        assert_eq!(
            format_site_display_url(&shared_host_site, 128),
            "https://fieldnotes.dev/de"
        );

        // 3. Control characters, Unicode bidi overrides, newlines, and excessive lengths are
        //    sanitized & clamped.
        let mut dirty_cfg = StokeConfig::default();
        dirty_cfg.brand.name = format!(
            "  Acme\u{202E}\u{2066}\n\r\tStudio\x00\x07\u{200F}  {}",
            "x".repeat(120)
        );
        dirty_cfg.sites[0].url = "https://acme.example\r\n\x1b\u{202E}/live".to_owned();
        let (dirty_title, dirty_desc, dirty_instr) = build_server_identity(&dirty_cfg);

        for text in [&dirty_title, &dirty_desc, &dirty_instr] {
            assert!(
                !text.chars().any(char::is_control),
                "control chars must be stripped from identity field: {text:?}"
            );
            assert!(
                !text.chars().any(|c| matches!(
                    c,
                    '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
                )),
                "bidi control chars must be stripped from identity field: {text:?}"
            );
        }
        assert!(dirty_title.starts_with("Stoke CMS — Acme Studio "));
        assert!(dirty_title.chars().count() <= "Stoke CMS — ".chars().count() + 80);

        // 4. Empty brand (or "Stoke") with empty site URL falls back to "Stoke CMS MCP Server".
        let mut empty_cfg = StokeConfig::default();
        empty_cfg.brand.name = "   \n\t  ".to_owned();
        empty_cfg.sites[0].url = "  ".to_owned();
        let (empty_title, _, _) = build_server_identity(&empty_cfg);
        assert_eq!(empty_title, "Stoke CMS MCP Server");

        let mut default_brand_no_url = StokeConfig::default();
        default_brand_no_url.brand.name = "stoke".to_owned();
        default_brand_no_url.sites[0].url = String::new();
        let (fallback_title, _, _) = build_server_identity(&default_brand_no_url);
        assert_eq!(fallback_title, "Stoke CMS MCP Server");
    }

    #[tokio::test]
    async fn duplex_stdio_prompts_list_get_complete_and_audit_emit_zero_stray_bytes() {
        let fx = crate::tools::test_support::build_rich_fixture(McpPolicy::default()).await;
        let audit_sink = Arc::clone(&fx.audit_sink);
        let server = fx.server.clone();

        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve duplex transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);
        let mut captured_raw = Vec::new();

        // 1. Initialize advertises prompts & completions capabilities.
        let init_resp = handshake(&mut client_write, &mut reader, &mut captured_raw).await;
        assert!(init_resp["result"]["capabilities"]["prompts"].is_object());
        assert!(init_resp["result"]["capabilities"]["completions"].is_object());
        assert!(
            init_resp["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("prompts/list")
        );

        // 2. prompts/list returns all 4 canonical prompts.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "prompts/list",
                "params": {}
            }),
        )
        .await;
        let list_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(list_resp["id"], 2);
        let prompts = list_resp["result"]["prompts"].as_array().expect("prompts array");
        assert_eq!(prompts.len(), 4);
        let prompt_names: Vec<&str> = prompts
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            prompt_names,
            vec![
                "generate_alt_text",
                "translate_missing_locales",
                "fill_seo_metadata",
                "editorial_audit",
            ]
        );

        // 3. prompts/list rejects unknown cursor.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "prompts/list",
                "params": { "cursor": "invalid-cursor" }
            }),
        )
        .await;
        let bad_cursor = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(bad_cursor["id"], 3);
        assert!(bad_cursor.get("error").is_some());

        // 4. prompts/get succeeds and records mcp.prompt.get audit event.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "prompts/get",
                "params": {
                    "name": "fill_seo_metadata",
                    "arguments": { "collection": "articles" }
                }
            }),
        )
        .await;
        let get_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(get_resp["id"], 4);
        assert!(get_resp.get("error").is_none());
        let prompt_text = get_resp["result"]["messages"][0]["content"]["text"]
            .as_str()
            .expect("prompt message text");
        assert!(prompt_text.contains("<workspace_data>"));
        assert!(prompt_text.contains("Stoke Test Studio"));

        // 5. prompts/get with unknown name returns INVALID_PARAMS (-32602) and audits error.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "prompts/get",
                "params": { "name": "nonexistent_prompt" }
            }),
        )
        .await;
        let err_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(err_resp["id"], 5);
        assert_eq!(err_resp["error"]["code"], -32602);

        // 6. completion/complete for prompt argument and resource template.
        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "completion/complete",
                "params": {
                    "ref": { "type": "ref/prompt", "name": "fill_seo_metadata" },
                    "argument": { "name": "collection", "value": "art" }
                }
            }),
        )
        .await;
        let comp_prompt_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(comp_prompt_resp["id"], 6);
        assert_eq!(
            comp_prompt_resp["result"]["completion"]["values"],
            json!(["articles"])
        );

        send_jsonrpc(
            &mut client_write,
            &json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "completion/complete",
                "params": {
                    "ref": { "type": "ref/resource", "uri": "stoke://assets/{path}/meta" },
                    "argument": { "name": "path", "value": "heroes/" }
                }
            }),
        )
        .await;
        let comp_res_resp = read_strict_jsonrpc_line(&mut reader, &mut captured_raw).await;
        assert_eq!(comp_res_resp["id"], 7);
        assert_eq!(
            comp_res_resp["result"]["completion"]["values"],
            json!(["heroes/banner.png"])
        );

        // Verify zero stray non-JSON bytes across all 7 stdout response frames.
        let full_output = std::str::from_utf8(&captured_raw).expect("valid utf-8 stdout");
        let lines: Vec<&str> = full_output.lines().collect();
        assert_eq!(lines.len(), 7);
        for line in lines {
            let parsed: Value = serde_json::from_str(line).expect("strict json line");
            assert_eq!(parsed["jsonrpc"], "2.0");
        }

        drop(client_write);
        drop(reader);
        server_task.await.expect("clean server shutdown");

        let audits = audit_sink.snapshot();
        assert!(
            audits.iter().any(|a| {
                a.action == "mcp.prompt.get"
                    && a.target_path.as_deref() == Some("prompt:fill_seo_metadata")
                    && a.outcome == "ok"
                    && a.duration_ms.is_some()
            }),
            "expected ok mcp.prompt.get audit record, got: {audits:?}"
        );
        assert!(
            audits.iter().any(|a| {
                a.action == "mcp.prompt.get"
                    && a.target_path.as_deref() == Some("prompt:nonexistent_prompt")
                    && a.outcome == "error"
            }),
            "expected error mcp.prompt.get audit record, got: {audits:?}"
        );
    }

    #[tokio::test]
    async fn unauthenticated_http_prompts_and_completion_emit_denied_audit_records() {
        let fx = crate::tools::test_support::build_rich_fixture(McpPolicy::default()).await;
        let server = fx.server.clone();
        let audit_sink = Arc::clone(&fx.audit_sink);

        let (client_io, server_io) = tokio::io::duplex(8192);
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

        let unauth_req = http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .body(())
            .expect("http req");
        let (unauth_parts, ()) = unauth_req.into_parts();
        let mut unauth_ctx = RequestContext::new(rmcp::model::NumberOrString::Number(9), peer);
        unauth_ctx.extensions.insert(unauth_parts);

        assert!(
            server
                .get_prompt(
                    GetPromptRequestParams::new("generate_alt_text"),
                    unauth_ctx.clone(),
                )
                .await
                .is_err()
        );
        assert!(
            server
                .complete(
                    CompleteRequestParams::new(
                        Reference::for_prompt("generate_alt_text"),
                        rmcp::model::ArgumentInfo::new("style", ""),
                    ),
                    unauth_ctx,
                )
                .await
                .is_err()
        );

        let audits = audit_sink.snapshot();
        assert!(
            audits.iter().any(|a| {
                a.action == "mcp.prompt.get"
                    && a.target_path.as_deref() == Some("prompt:generate_alt_text")
                    && a.outcome == "denied"
            }),
            "expected denied mcp.prompt.get audit record, got: {audits:?}"
        );
        assert!(
            audits.iter().any(|a| {
                a.action == "mcp.completion.complete"
                    && a.target_path.as_deref() == Some("prompt:generate_alt_text:style")
                    && a.outcome == "denied"
            }),
            "expected denied mcp.completion.complete audit record, got: {audits:?}"
        );

        drop(client_write);
        drop(reader);
        let _ = running.waiting().await;
    }
}
