//! Read-only MCP introspection tools (`T3.2`, `R8.1` Wave 4, scope `mcp:read`).
//!
//! - `get_site_map`
//! - `list_blueprints`
//! - `get_blueprint_json_schema`
//! - `query_entries`
//! - `search_content`
//! - `semantic_search`
//! - `get_entry`
//! - `list_assets`

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::augment::Augmenter;
use stoke_core::lockfile::StokeLockfile;
use stoke_core::models::{Entry, SortDirection};
use stoke_core::query::EntryQuery;
use stoke_core::schema::{
    EntryStatus, FieldValue, ValidationRule, compile_blueprint_to_json_schema,
    generate_example_frontmatter_yaml,
};
use stoke_core::search::{
    MAX_SEARCH_QUERY_CHARS, SearchError, SearchHit, SemanticHit, hybrid_rrf_merge,
};
use stoke_core::store::{ContentGraph, ContentStore};
use stoke_media::MediaError;
use stoke_templates::TemplateEngine;

use crate::auth::McpScope;
use crate::error::McpToolError;
use crate::server::StokeMcpServer;
use crate::tools::{
    ToolOutcome, build_graph_schema_hints, collect_entry_backlinks, map_blueprint_error,
    posix_path, resolve_blueprint_for_schema, resolve_site_handle,
};

// =============================================================================
// Tool Parameter Types
// =============================================================================

/// Input parameters for `get_site_map`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetSiteMapParams {
    /// Include unpublished drafts in counts.
    #[serde(default = "default_true")]
    pub include_drafts: bool,
}

impl Default for GetSiteMapParams {
    fn default() -> Self {
        Self {
            include_drafts: true,
        }
    }
}

/// Namespace filter accepted by `list_blueprints`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BlueprintNamespaceFilter {
    #[default]
    All,
    Collections,
    Taxonomies,
    Globals,
    Forms,
    Blocks,
    Fieldsets,
}

/// Input parameters for `list_blueprints`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ListBlueprintsParams {
    /// Namespace filter.
    #[serde(default)]
    pub namespace: BlueprintNamespaceFilter,
}

/// Input parameters for `get_blueprint_json_schema`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetBlueprintJsonSchemaParams {
    /// Blueprint key (e.g. `"collections/articles/article"`, `"globals/site"`, `"blocks/hero"`).
    pub blueprint: String,
}

/// Status filter accepted by `query_entries`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatusFilterParam {
    #[default]
    Any,
    Draft,
    InReview,
    Scheduled,
    Published,
    Archived,
}

/// Comparison operator for `query_entries` `where` filters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WhereOperatorParam {
    Eq,
    Neq,
    Contains,
    In,
    Gt,
    Gte,
    Lt,
    Lte,
}

/// Single field filter predicate for `query_entries`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct WhereClauseParam {
    /// Field handle or system key.
    pub field: String,
    /// Operator.
    pub op: WhereOperatorParam,
    /// Comparison value.
    pub value: Value,
}

/// Taxonomy term filter predicate for `query_entries`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaxonomyFilterParam {
    /// Taxonomy handle.
    pub taxonomy: String,
    /// Term slug or ID.
    pub term: String,
}

/// Sort direction parameter for `query_entries`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortDirectionParam {
    Asc,
    #[default]
    Desc,
}

impl From<SortDirectionParam> for SortDirection {
    fn from(value: SortDirectionParam) -> Self {
        match value {
            SortDirectionParam::Asc => Self::Asc,
            SortDirectionParam::Desc => Self::Desc,
        }
    }
}

/// Input parameters for `query_entries`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct QueryEntriesParams {
    /// Collection handle.
    pub collection: String,
    /// Site handle.
    #[serde(default)]
    pub site: Option<String>,
    /// Status filter.
    #[serde(default)]
    pub status: EntryStatusFilterParam,
    /// FTS5 query.
    #[serde(default)]
    pub search: Option<String>,
    /// Field predicates (AND).
    #[serde(rename = "where", default)]
    pub where_clauses: Vec<WhereClauseParam>,
    /// Taxonomy filters (AND).
    #[serde(default)]
    pub taxonomy: Vec<TaxonomyFilterParam>,
    /// Sort field (default: `"updated_at"`).
    #[serde(default)]
    pub sort_by: Option<String>,
    /// Sort direction.
    #[serde(default)]
    pub sort_dir: Option<SortDirectionParam>,
    /// Max results (`1..=100`, default `25`).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Offset.
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Search mode for `search_content`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SearchModeParam {
    #[default]
    Keyword,
    Semantic,
    Hybrid,
}

impl SearchModeParam {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Keyword => "keyword",
            Self::Semantic => "semantic",
            Self::Hybrid => "hybrid",
        }
    }
}

/// Input parameters for `search_content`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct SearchContentParams {
    /// Query.
    pub query: String,
    /// Mode.
    #[serde(default)]
    pub mode: SearchModeParam,
    /// Collection filter.
    #[serde(default)]
    pub collection: Option<String>,
    /// Site filter.
    #[serde(default)]
    pub site: Option<String>,
    /// Include drafts.
    #[serde(default)]
    pub include_drafts: bool,
    /// Min cosine similarity (`-1..=1`, default `0.2`).
    #[serde(default)]
    pub min_similarity: Option<f64>,
    /// Max results (`1..=50`, default `10`).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Input parameters for `semantic_search`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct SemanticSearchParams {
    /// Query.
    pub query: String,
    /// Collection filter.
    #[serde(default)]
    pub collection: Option<String>,
    /// Site filter.
    #[serde(default)]
    pub site: Option<String>,
    /// Include drafts.
    #[serde(default)]
    pub include_drafts: bool,
    /// Min cosine similarity (`-1..=1`, default `0.2`).
    #[serde(default)]
    pub min_similarity: Option<f64>,
    /// Max results (`1..=50`, default `10`).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Input parameters for `get_entry`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct GetEntryParams {
    /// Entry ID.
    #[serde(default)]
    pub id: Option<String>,
    /// Collection handle (with `slug`).
    #[serde(default)]
    pub collection: Option<String>,
    /// Entry slug (with `collection`).
    #[serde(default)]
    pub slug: Option<String>,
    /// Site handle.
    #[serde(default)]
    pub site: Option<String>,
    /// Include augmented fields.
    #[serde(default)]
    pub augmented: bool,
}

/// Input parameters for `list_assets`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ListAssetsParams {
    /// Disk handle.
    #[serde(default)]
    pub disk: Option<String>,
    /// Folder prefix.
    #[serde(default)]
    pub folder: Option<String>,
    /// Substring filter.
    #[serde(default)]
    pub query: Option<String>,
    /// Max assets (`1..=200`, default `50`).
    #[serde(default)]
    pub limit: Option<usize>,
}

const fn default_true() -> bool {
    true
}

// =============================================================================
// Shared Snapshot Builder (reused by T3.5 `stoke://site/map`)
// =============================================================================

/// Builds the canonical `get_site_map` / `stoke://site/map` JSON topology payload.
#[must_use]
pub(crate) fn build_site_map_json(
    store: &ContentStore,
    templates: &TemplateEngine,
    include_drafts: bool,
) -> Value {
    let graph = store.load();
    let now = Utc::now();

    let sites: Vec<Value> = graph
        .config
        .sites
        .iter()
        .map(|s| {
            json!({
                "handle": s.handle,
                "name": s.name,
                "locale": s.locale,
                "url_prefix": s.url_prefix,
                "url": s.url,
                "default": s.default,
            })
        })
        .collect();

    let mut col_handles: Vec<&String> = graph.collections.keys().collect();
    col_handles.sort();
    let collections: Vec<Value> = col_handles
        .into_iter()
        .map(|handle| {
            let col = &graph.collections[handle];
            let entry_count = graph
                .entries_by_collection
                .get(handle)
                .map(|ids| {
                    ids.iter()
                        .filter_map(|id| graph.entries_by_id.get(id))
                        .filter(|entry| {
                            include_drafts
                                || (entry.status == EntryStatus::Published
                                    && entry.published_at.is_none_or(|ts| ts <= now))
                        })
                        .count()
                })
                .unwrap_or(0);

            let prefix = format!("collections/{handle}/");
            let mut blueprints: Vec<String> = graph
                .blueprints
                .keys()
                .filter(|k| k.starts_with(&prefix))
                .cloned()
                .collect();
            blueprints.sort();

            json!({
                "handle": col.handle,
                "title": col.title,
                "route": col.route,
                "template": col.template,
                "layout": col.layout,
                "dated": col.dated,
                "structured": col.structured,
                "entry_count": entry_count,
                "blueprints": blueprints,
            })
        })
        .collect();

    let mut tax_handles: Vec<&String> = graph.taxonomies.keys().collect();
    tax_handles.sort();
    let taxonomies: Vec<Value> = tax_handles
        .into_iter()
        .map(|handle| {
            let tax = &graph.taxonomies[handle];
            let term_count = graph
                .terms_by_id
                .values()
                .filter(|t| t.taxonomy == *handle)
                .count();
            let prefix = format!("taxonomies/{handle}/");
            let mut blueprints: Vec<String> = graph
                .blueprints
                .keys()
                .filter(|k| k.starts_with(&prefix))
                .cloned()
                .collect();
            blueprints.sort();

            json!({
                "handle": tax.handle,
                "title": tax.title,
                "route": tax.route,
                "term_count": term_count,
                "blueprints": blueprints,
            })
        })
        .collect();

    let mut global_keys: Vec<&(String, String)> = graph.globals.keys().collect();
    global_keys.sort();
    let globals: Vec<Value> = global_keys
        .into_iter()
        .map(|key| {
            let g = &graph.globals[key];
            json!({
                "handle": g.handle,
                "site": g.site,
                "title": g.title,
                "blueprint": g.blueprint,
            })
        })
        .collect();

    let mut nav_keys: Vec<&(String, String)> = graph.navigations.keys().collect();
    nav_keys.sort();
    let navigations: Vec<Value> = nav_keys
        .into_iter()
        .map(|key| {
            let n = &graph.navigations[key];
            json!({
                "handle": n.handle,
                "site": n.site,
                "title": n.title,
                "node_count": n.node_count(),
            })
        })
        .collect();

    let mut form_handles: Vec<&String> = graph.forms.keys().collect();
    form_handles.sort();
    let forms: Vec<Value> = form_handles
        .into_iter()
        .map(|handle| {
            let f = &graph.forms[handle];
            json!({
                "handle": f.handle,
                "title": f.title,
                "blueprint": f.resolved_blueprint_key(),
                "store": f.store,
                "entry_scoped": f.entry_scoped,
                "automagic_enabled": f.automagic.enabled,
                "automagic_url": f.automagic.enabled.then(|| format!("/f/{handle}")),
            })
        })
        .collect();

    let template_list = templates.list_templates().unwrap_or_default();

    let mut blocks: Vec<String> = graph.blocks.keys().cloned().collect();
    blocks.sort();

    let mut fieldsets: Vec<String> = graph.fieldsets.keys().cloned().collect();
    fieldsets.sort();

    let mut payload = serde_json::Map::new();
    payload.insert("brand".to_owned(), json!(graph.config.brand.name));
    payload.insert("stoke_version".to_owned(), json!(stoke_core::VERSION));

    if store.root().is_dir() {
        match StokeLockfile::load_from_workspace(store.root()) {
            Ok(Some(lock)) => {
                payload.insert("site_version".to_owned(), json!(lock.stoke.version));
                if let Some(constraint) = lock.stoke.constraint {
                    payload.insert("stoke_constraint".to_owned(), json!(constraint));
                }
                if !lock.addons.is_empty() {
                    let addons: Value = lock
                        .addons
                        .iter()
                        .map(|(handle, addon)| {
                            let mut entry = serde_json::Map::new();
                            entry.insert("version".to_owned(), json!(addon.version));
                            entry.insert("source_type".to_owned(), json!(addon.source.kind));
                            if let Some(ref req) = addon.stoke {
                                entry.insert("stoke".to_owned(), json!(req));
                            }
                            if !addon.enabled {
                                entry.insert("enabled".to_owned(), json!(false));
                            }
                            (handle.clone(), Value::Object(entry))
                        })
                        .collect::<serde_json::Map<String, Value>>()
                        .into();
                    payload.insert("addons".to_owned(), addons);
                }
            }
            Ok(None) => {}
            Err(err) => {
                payload.insert("lockfile_error".to_owned(), json!(err.safe_summary()));
            }
        }
    }

    payload.insert("sites".to_owned(), json!(sites));
    payload.insert("collections".to_owned(), json!(collections));
    payload.insert("taxonomies".to_owned(), json!(taxonomies));
    payload.insert("globals".to_owned(), json!(globals));
    payload.insert("navigations".to_owned(), json!(navigations));
    payload.insert("forms".to_owned(), json!(forms));
    payload.insert("templates".to_owned(), json!(template_list));
    payload.insert("blocks".to_owned(), json!(blocks));
    payload.insert("fieldsets".to_owned(), json!(fieldsets));

    Value::Object(payload)
}

fn entry_display_title(graph: &ContentGraph, entry: &Entry) -> String {
    match graph.resolve_entry_field(entry, "title") {
        FieldValue::String(s) if !s.trim().is_empty() => s,
        _ => entry.slug.clone(),
    }
}

// =============================================================================
// Tool Router Implementation
// =============================================================================

#[tool_router(router = introspection_router, vis = "pub(crate)")]
impl StokeMcpServer {
    #[tool(
        name = "get_site_map",
        description = "Return site topology: brand, sites, collections, taxonomies, globals, navs, forms, templates, blocks, fieldsets.",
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
        Parameters(params): Parameters<GetSiteMapParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(&context, "get_site_map", McpScope::Read, move |_| async move {
            let store = Arc::clone(self.content_store());
            let templates = Arc::clone(self.templates());
            let include_drafts = params.include_drafts;
            let payload = tokio::task::spawn_blocking(move || {
                build_site_map_json(&store, &templates, include_drafts)
            })
            .await
            .map_err(|err| {
                McpToolError::internal_error(format!("Site map task panicked: {err}"))
            })?;
            Ok(ToolOutcome {
                payload,
                target_path: Some("stoke://site/map".to_owned()),
                ..ToolOutcome::default()
            })
        })
        .await
    }

    #[tool(
        name = "list_blueprints",
        description = "List Blueprints, Fieldsets, and global Blocks with field counts and schema URIs.",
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
        Parameters(params): Parameters<ListBlueprintsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "list_blueprints",
            McpScope::Read,
            move |_| async move {
                let graph = self.content_store().load();
                let filter = params.namespace;
                let mut items: Vec<Value> = Vec::new();

                let include_blueprints = matches!(
                    filter,
                    BlueprintNamespaceFilter::All
                        | BlueprintNamespaceFilter::Collections
                        | BlueprintNamespaceFilter::Taxonomies
                        | BlueprintNamespaceFilter::Globals
                        | BlueprintNamespaceFilter::Forms
                );
                if include_blueprints {
                    let mut bp_keys: Vec<&String> = graph.blueprints.keys().collect();
                    bp_keys.sort();
                    for key in bp_keys {
                        let bp = &graph.blueprints[key];
                        let matches_filter = match filter {
                            BlueprintNamespaceFilter::All => true,
                            BlueprintNamespaceFilter::Collections => {
                                bp.namespace == "collections"
                                    || bp.namespace.starts_with("collections/")
                            }
                            BlueprintNamespaceFilter::Taxonomies => {
                                bp.namespace == "taxonomies"
                                    || bp.namespace.starts_with("taxonomies/")
                            }
                            BlueprintNamespaceFilter::Globals => {
                                bp.namespace == "globals" || bp.namespace.starts_with("globals/")
                            }
                            BlueprintNamespaceFilter::Forms => {
                                bp.namespace == "forms" || bp.namespace.starts_with("forms/")
                            }
                            BlueprintNamespaceFilter::Blocks
                            | BlueprintNamespaceFilter::Fieldsets => false,
                        };
                        if !matches_filter {
                            continue;
                        }

                        let (field_count, required_fields) =
                            summarize_blueprint_fields(bp, &graph);
                        items.push(json!({
                            "key": key,
                            "namespace": bp.namespace,
                            "handle": bp.handle,
                            "title": bp.title,
                            "field_count": field_count,
                            "required_fields": required_fields,
                            "schema_uri": format!("stoke://blueprints/{key}/schema.json"),
                        }));
                    }
                }

                if matches!(
                    filter,
                    BlueprintNamespaceFilter::All | BlueprintNamespaceFilter::Blocks
                ) {
                    let mut block_handles: Vec<&String> = graph.blocks.keys().collect();
                    block_handles.sort();
                    for handle in block_handles {
                        let blk = &graph.blocks[handle];
                        let key = format!("blocks/{handle}");
                        let (field_count, required_fields) =
                            summarize_blueprint_fields(blk, &graph);
                        items.push(json!({
                            "key": key,
                            "namespace": "blocks",
                            "handle": blk.handle,
                            "title": blk.title,
                            "field_count": field_count,
                            "required_fields": required_fields,
                            "schema_uri": format!("stoke://blueprints/blocks/{handle}/schema.json"),
                        }));
                    }
                }

                if matches!(
                    filter,
                    BlueprintNamespaceFilter::All | BlueprintNamespaceFilter::Fieldsets
                ) {
                    let mut fs_handles: Vec<&String> = graph.fieldsets.keys().collect();
                    fs_handles.sort();
                    for handle in fs_handles {
                        let fs = &graph.fieldsets[handle];
                        let synthetic = crate::tools::fieldset_as_blueprint(fs);
                        let key = format!("fieldsets/{handle}");
                        let (field_count, required_fields) =
                            summarize_blueprint_fields(&synthetic, &graph);
                        items.push(json!({
                            "key": key,
                            "namespace": "fieldsets",
                            "handle": fs.handle,
                            "title": fs.title,
                            "field_count": field_count,
                            "required_fields": required_fields,
                            "schema_uri": format!("stoke://blueprints/fieldsets/{handle}/schema.json"),
                        }));
                    }
                }

                items.sort_by(|a, b| {
                    a["key"]
                        .as_str()
                        .unwrap_or("")
                        .cmp(b["key"].as_str().unwrap_or(""))
                });

                ToolOutcome::json(&json!({ "items": items }))
            },
        )
        .await
    }

    #[tool(
        name = "get_blueprint_json_schema",
        description = "Compile a Blueprint, Block, or Fieldset to Draft 2020-12 JSON Schema and example YAML.",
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
        Parameters(params): Parameters<GetBlueprintJsonSchemaParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "get_blueprint_json_schema",
            McpScope::Read,
            move |_| async move {
                let graph = self.content_store().load();
                let (canonical_key, blueprint) =
                    resolve_blueprint_for_schema(&graph, &params.blueprint)?;
                let hints = build_graph_schema_hints(&graph);

                let json_schema = compile_blueprint_to_json_schema(
                    &blueprint,
                    &graph.fieldsets,
                    &graph.blocks,
                    &hints,
                )
                .map_err(|err| map_blueprint_error(err, Some(&canonical_key)))?;

                let example_frontmatter_yaml = generate_example_frontmatter_yaml(
                    &blueprint,
                    &graph.fieldsets,
                    &graph.blocks,
                )
                .map_err(|err| map_blueprint_error(err, Some(&canonical_key)))?;

                ToolOutcome::json(&json!({
                    "blueprint": canonical_key,
                    "json_schema": json_schema,
                    "example_frontmatter_yaml": example_frontmatter_yaml,
                }))
                .map(|o| {
                    o.with_target_path(format!(
                        "stoke://blueprints/{canonical_key}/schema.json"
                    ))
                })
            },
        )
        .await
    }

    #[tool(
        name = "query_entries",
        description = "Query collection entries by site, status, fields, taxonomy, FTS5 search, sort, and page.",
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
        Parameters(params): Parameters<QueryEntriesParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "query_entries",
            McpScope::Read,
            move |_| async move {
                let graph = self.content_store().load();
                let collection = params.collection.trim();
                if !graph.collections.contains_key(collection) {
                    let mut known: Vec<&str> =
                        graph.collections.keys().map(String::as_str).collect();
                    known.sort();
                    return Err(McpToolError::not_found(format!(
                        "Collection '{collection}' was not found (available collections: [{}]).",
                        known.join(", ")
                    )));
                }

                let site_filter = match params.site.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(site) => {
                        let resolved = resolve_site_handle(&graph, Some(site))?;
                        Some(resolved)
                    }
                    None => None,
                };

                let mut query = EntryQuery::new(&graph).collection(collection);
                if let Some(ref site) = site_filter {
                    query = query.site(site);
                }

                query = match params.status {
                    EntryStatusFilterParam::Any => query.include_drafts().include_future(),
                    EntryStatusFilterParam::Draft => query.status(EntryStatus::Draft),
                    EntryStatusFilterParam::InReview => query.status(EntryStatus::InReview),
                    EntryStatusFilterParam::Scheduled => {
                        query.status(EntryStatus::Scheduled).include_future()
                    }
                    EntryStatusFilterParam::Published => {
                        query.status(EntryStatus::Published).include_future()
                    }
                    EntryStatusFilterParam::Archived => query.status(EntryStatus::Archived),
                };

                for clause in &params.where_clauses {
                    query = apply_where_clause(query, clause)?;
                }

                for tax in &params.taxonomy {
                    query = query.where_taxonomy(&tax.taxonomy, &tax.term);
                }

                let search_query = params
                    .search
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let explicit_sort = params.sort_by.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let sort_dir: SortDirection = params.sort_dir.unwrap_or_default().into();
                if let Some(sort_field) = explicit_sort {
                    query = query.sort_by(sort_field, sort_dir);
                } else if search_query.is_none() {
                    query = query.sort_by("updated_at", sort_dir);
                }

                let limit = params.limit.unwrap_or(25).clamp(1, 100);
                let offset = params.offset.unwrap_or(0);

                let (total, page_entries, snippets): (usize, Vec<_>, HashMap<String, String>) =
                    if let Some(q) = search_query {
                        let hits = self
                            .search_index()
                            .search(q, Some(collection), site_filter.as_deref(), 500)
                            .await
                            .map_err(|err| {
                                McpToolError::internal_error(format!(
                                    "Full-text search failed: {err}"
                                ))
                            })?;

                        let mut rank_by_id: HashMap<String, usize> =
                            HashMap::with_capacity(hits.len());
                        let mut snippet_by_id: HashMap<String, String> =
                            HashMap::with_capacity(hits.len());
                        for (idx, hit) in hits.into_iter().enumerate() {
                            rank_by_id.entry(hit.entry_id.clone()).or_insert(idx);
                            snippet_by_id.entry(hit.entry_id).or_insert(hit.snippet);
                        }

                        let mut filtered: Vec<_> = query
                            .get()
                            .into_iter()
                            .filter(|e| rank_by_id.contains_key(&e.id))
                            .collect();

                        if explicit_sort.is_none() {
                            filtered.sort_by_key(|e| {
                                rank_by_id.get(&e.id).copied().unwrap_or(usize::MAX)
                            });
                        }

                        let total = filtered.len();
                        let sliced = filtered.into_iter().skip(offset).take(limit).collect();
                        (total, sliced, snippet_by_id)
                    } else {
                        let all = query.get();
                        let total = all.len();
                        let sliced = all.into_iter().skip(offset).take(limit).collect();
                        (total, sliced, HashMap::new())
                    };

                let entries_json: Vec<Value> = page_entries
                    .into_iter()
                    .map(|entry| {
                        let mut obj = serde_json::Map::new();
                        obj.insert("id".to_owned(), Value::String(entry.id.clone()));
                        obj.insert("slug".to_owned(), Value::String(entry.slug.clone()));
                        obj.insert(
                            "uri".to_owned(),
                            entry.uri.clone().map_or(Value::Null, Value::String),
                        );
                        obj.insert(
                            "title".to_owned(),
                            Value::String(entry_display_title(&graph, &entry)),
                        );
                        obj.insert(
                            "blueprint".to_owned(),
                            Value::String(entry.blueprint.clone()),
                        );
                        obj.insert("site".to_owned(), Value::String(entry.site.clone()));
                        obj.insert(
                            "status".to_owned(),
                            serde_json::to_value(entry.status).unwrap_or(Value::Null),
                        );
                        obj.insert(
                            "published_at".to_owned(),
                            entry
                                .published_at
                                .map(|dt| Value::String(dt.to_rfc3339()))
                                .unwrap_or(Value::Null),
                        );
                        obj.insert(
                            "updated_at".to_owned(),
                            Value::String(entry.updated_at.to_rfc3339()),
                        );
                        obj.insert(
                            "source_path".to_owned(),
                            Value::String(posix_path(&entry.source_path)),
                        );
                        obj.insert("etag".to_owned(), Value::String(entry.content_hash.clone()));
                        if let Some(snippet) = snippets.get(&entry.id) {
                            obj.insert("snippet".to_owned(), Value::String(snippet.clone()));
                        }
                        Value::Object(obj)
                    })
                    .collect();

                ToolOutcome::json(&json!({
                    "total": total,
                    "entries": entries_json,
                }))
                .map(|o| o.with_target_path(format!("content/collections/{collection}")))
            },
        )
        .await
    }

    #[tool(
        name = "search_content",
        description = "Search entries in keyword (FTS5), semantic, or hybrid (RRF) mode.",
        annotations(
            title = "Search Content",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn search_content(
        &self,
        Parameters(params): Parameters<SearchContentParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "search_content",
            McpScope::Read,
            move |_| async move {
                let graph = self.content_store().load();
                let now = Utc::now();
                let prepared = prepare_mcp_search(
                    &graph,
                    &params.query,
                    params.collection.as_deref(),
                    params.site.as_deref(),
                    params.include_drafts,
                    params.min_similarity,
                    params.limit,
                )?;

                if params.mode != SearchModeParam::Semantic && prepared.query.is_empty() {
                    return ToolOutcome::json(&json!({
                        "query": prepared.query,
                        "requested_mode": params.mode.as_str(),
                        "effective_mode": params.mode.as_str(),
                        "fallback": false,
                        "total": 0,
                        "results": [],
                    }));
                }

                let (effective_mode, fallback, final_hits): (&str, bool, Vec<SearchHit>) =
                    match params.mode {
                        SearchModeParam::Keyword => {
                            let raw_hits = self
                                .search_index()
                                .search(
                                    &prepared.query,
                                    prepared.collection_filter.as_deref(),
                                    prepared.site_filter.as_deref(),
                                    prepared.fetch_limit,
                                )
                                .await
                                .map_err(|err| {
                                    McpToolError::internal_error(format!(
                                        "Full-text search failed: {err}"
                                    ))
                                })?;
                            let visible = filter_visible_fts_hits(
                                raw_hits,
                                &graph,
                                prepared.published_only,
                                now,
                                prepared.limit,
                            );
                            ("keyword", false, visible)
                        }
                        SearchModeParam::Semantic => {
                            // Always delegate directly (even on empty queries) so disabled or
                            // unmigrated embeddings consistently return `AI_NOT_CONFIGURED`.
                            let raw_hits = self
                                .semantic_search_index()
                                .search_similar(
                                    &prepared.query,
                                    prepared.collection_filter.as_deref(),
                                    prepared.site_filter.as_deref(),
                                    prepared.published_only,
                                    prepared.min_similarity,
                                    prepared.fetch_limit,
                                )
                                .await
                                .map_err(map_semantic_search_error)?;
                            let visible: Vec<SearchHit> = filter_visible_semantic_hits(
                                raw_hits,
                                &graph,
                                prepared.published_only,
                                now,
                                prepared.limit,
                            )
                            .into_iter()
                            .map(semantic_hit_to_search_hit)
                            .collect();
                            ("semantic", false, visible)
                        }
                        SearchModeParam::Hybrid => {
                            let raw_fts = self
                                .search_index()
                                .search(
                                    &prepared.query,
                                    prepared.collection_filter.as_deref(),
                                    prepared.site_filter.as_deref(),
                                    prepared.fetch_limit,
                                )
                                .await
                                .map_err(|err| {
                                    McpToolError::internal_error(format!(
                                        "Full-text search failed: {err}"
                                    ))
                                })?;
                            let visible_fts = filter_visible_fts_hits(
                                raw_fts,
                                &graph,
                                prepared.published_only,
                                now,
                                prepared.fetch_limit,
                            );

                            match self
                                .semantic_search_index()
                                .search_similar(
                                    &prepared.query,
                                    prepared.collection_filter.as_deref(),
                                    prepared.site_filter.as_deref(),
                                    prepared.published_only,
                                    prepared.min_similarity,
                                    prepared.fetch_limit,
                                )
                                .await
                            {
                                Ok(raw_sem) => {
                                    let visible_sem = filter_visible_semantic_hits(
                                        raw_sem,
                                        &graph,
                                        prepared.published_only,
                                        now,
                                        prepared.fetch_limit,
                                    );
                                    let merged =
                                        hybrid_rrf_merge(&visible_fts, &visible_sem, prepared.limit);
                                    ("hybrid", false, merged)
                                }
                                Err(SearchError::NotConfigured(_)) => {
                                    let truncated =
                                        visible_fts.into_iter().take(prepared.limit).collect();
                                    ("keyword", true, truncated)
                                }
                                Err(SearchError::InvalidQuery(msg)) => {
                                    return Err(McpToolError::blueprint_validation_failed(
                                        msg,
                                        vec![],
                                        None,
                                    ));
                                }
                                Err(err) => {
                                    tracing::warn!(
                                        target: "stoke::mcp::search",
                                        error = %err,
                                        "semantic search failed during MCP hybrid query; falling back to FTS5"
                                    );
                                    let truncated =
                                        visible_fts.into_iter().take(prepared.limit).collect();
                                    ("keyword", true, truncated)
                                }
                            }
                        }
                    };

                let results_json = serialize_search_hits(&graph, &final_hits);
                let target_path = prepared
                    .collection_filter
                    .as_deref()
                    .map(|c| format!("content/collections/{c}"))
                    .unwrap_or_else(|| "content/collections".to_owned());

                ToolOutcome::json(&json!({
                    "query": prepared.query,
                    "requested_mode": params.mode.as_str(),
                    "effective_mode": effective_mode,
                    "fallback": fallback,
                    "total": results_json.len(),
                    "results": results_json,
                }))
                .map(|o| o.with_target_path(target_path))
            },
        )
        .await
    }

    #[tool(
        name = "semantic_search",
        description = "Vector similarity search over indexed entries.",
        annotations(
            title = "Semantic Search",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn semantic_search(
        &self,
        Parameters(params): Parameters<SemanticSearchParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "semantic_search",
            McpScope::Read,
            move |_| async move {
                let graph = self.content_store().load();
                let now = Utc::now();
                let prepared = prepare_mcp_search(
                    &graph,
                    &params.query,
                    params.collection.as_deref(),
                    params.site.as_deref(),
                    params.include_drafts,
                    params.min_similarity,
                    params.limit,
                )?;

                let raw_hits = self
                    .semantic_search_index()
                    .search_similar(
                        &prepared.query,
                        prepared.collection_filter.as_deref(),
                        prepared.site_filter.as_deref(),
                        prepared.published_only,
                        prepared.min_similarity,
                        prepared.fetch_limit,
                    )
                    .await
                    .map_err(map_semantic_search_error)?;

                let visible_hits: Vec<SearchHit> = filter_visible_semantic_hits(
                    raw_hits,
                    &graph,
                    prepared.published_only,
                    now,
                    prepared.limit,
                )
                .into_iter()
                .map(semantic_hit_to_search_hit)
                .collect();

                let results_json = serialize_search_hits(&graph, &visible_hits);
                let target_path = prepared
                    .collection_filter
                    .as_deref()
                    .map(|c| format!("content/collections/{c}"))
                    .unwrap_or_else(|| "content/collections".to_owned());

                ToolOutcome::json(&json!({
                    "query": prepared.query,
                    "mode": "semantic",
                    "total": results_json.len(),
                    "results": results_json,
                }))
                .map(|o| o.with_target_path(target_path))
            },
        )
        .await
    }

    #[tool(
        name = "get_entry",
        description = "Get an entry by ID or (collection, slug) with data, Markdown, ETag, and backlinks.",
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
        Parameters(params): Parameters<GetEntryParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(&context, "get_entry", McpScope::Read, move |_| async move {
            let graph = self.content_store().load();

            let entry = if let Some(id) = params.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
            {
                let found = graph
                    .entry(id)
                    .ok_or_else(|| McpToolError::not_found(format!("Entry '{id}' was not found.")))?;
                if let Some(col) = params.collection.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && found.collection != col
                {
                    return Err(McpToolError::not_found(format!(
                        "Entry '{id}' belongs to collection '{}', not '{col}'.",
                        found.collection
                    )));
                }
                if let Some(site) = params.site.as_deref().map(str::trim).filter(|s| !s.is_empty())
                    && found.site != site
                {
                    return Err(McpToolError::not_found(format!(
                        "Entry '{id}' belongs to site '{}', not '{site}'.",
                        found.site
                    )));
                }
                found
            } else if let (Some(col), Some(slug)) = (
                params.collection.as_deref().map(str::trim).filter(|s| !s.is_empty()),
                params.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()),
            ) {
                let site = resolve_site_handle(&graph, params.site.as_deref())?;
                graph.entry_by_slug(col, &site, slug).ok_or_else(|| {
                    McpToolError::not_found(format!(
                        "Entry with collection='{col}', slug='{slug}', site='{site}' was not found."
                    ))
                })?
            } else {
                return Err(McpToolError::not_found(
                    "Provide either 'id' or both 'collection' and 'slug' to fetch an entry.",
                ));
            };

            let backlinks = collect_entry_backlinks(&graph, &entry.id);

            let data_json: serde_json::Map<String, Value> = entry
                .data
                .iter()
                .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or(Value::Null)))
                .collect();

            let entry_json = json!({
                "id": entry.id,
                "collection": entry.collection,
                "blueprint": entry.blueprint,
                "site": entry.site,
                "origin_id": entry.origin_id,
                "slug": entry.slug,
                "uri": entry.uri,
                "status": entry.status,
                "published_at": entry.published_at.map(|dt| dt.to_rfc3339()),
                "updated_at": entry.updated_at.to_rfc3339(),
                "updated_by": entry.updated_by,
                "data": Value::Object(data_json),
                "body_markdown": entry.body_markdown,
                "etag": entry.content_hash,
                "source_path": posix_path(&entry.source_path),
            });

            let mut response = serde_json::Map::new();
            response.insert("entry".to_owned(), entry_json);
            response.insert("backlinks".to_owned(), json!(backlinks));

            if params.augmented {
                let augmented = Augmenter::new(&graph).augment(entry);
                response.insert(
                    "augmented".to_owned(),
                    serde_json::to_value(augmented).unwrap_or(Value::Null),
                );
            }

            let source_path = posix_path(&entry.source_path);
            Ok(ToolOutcome {
                payload: Value::Object(response),
                target_path: Some(source_path),
                ..ToolOutcome::default()
            })
        })
        .await
    }

    #[tool(
        name = "list_assets",
        description = "List media assets with dimensions, MIME, alt text, focal points, and presets.",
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
        Parameters(params): Parameters<ListAssetsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(&context, "list_assets", McpScope::Read, move |_| async move {
            let graph = self.content_store().load();
            let active_disk = self.media_service().disk_name();
            let requested_disk = params
                .disk
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(active_disk);

            if requested_disk != active_disk {
                return Err(McpToolError::not_found(format!(
                    "Asset disk '{requested_disk}' is not mounted (active disk: '{active_disk}')."
                )));
            }

            let folder = params.folder.as_deref().unwrap_or("").trim();
            let items = self
                .media_service()
                .list_folder(folder, true)
                .await
                .map_err(|err| match err {
                    MediaError::InvalidPath(msg) => McpToolError::path_traversal_blocked(msg),
                    MediaError::AssetNotFound(msg) => McpToolError::not_found(msg),
                    other => McpToolError::internal_error(format!(
                        "Failed to list assets in folder '{folder}': {other}"
                    )),
                })?;

            let query_lower = params
                .query
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_ascii_lowercase);
            let limit = params.limit.unwrap_or(50).clamp(1, 200);

            let assets: Vec<Value> = items
                .into_iter()
                .filter(|item| {
                    let Some(ref q) = query_lower else {
                        return true;
                    };
                    item.path.to_ascii_lowercase().contains(q)
                        || item.meta.as_ref().is_some_and(|m| {
                            m.mime.to_ascii_lowercase().contains(q)
                                || m.alt
                                    .as_ref()
                                    .is_some_and(|a| a.contains_ascii_case_insensitive(q))
                                || m.caption
                                    .as_deref()
                                    .is_some_and(|c| c.to_ascii_lowercase().contains(q))
                        })
                })
                .take(limit)
                .map(|item| {
                    let (mime, width, height, alt, focal_point) = match item.meta {
                        Some(m) => (m.mime, m.width, m.height, m.alt, m.focal_point),
                        None => (
                            "application/octet-stream".to_owned(),
                            None,
                            None,
                            None,
                            stoke_media::DEFAULT_FOCAL_POINT,
                        ),
                    };
                    json!({
                        "path": item.path,
                        "url": item.url,
                        "mime": mime,
                        "width": width,
                        "height": height,
                        "alt": alt,
                        "focal_point": focal_point,
                    })
                })
                .collect();

            let mut presets: Vec<String> = graph.config.media.presets.keys().cloned().collect();
            if presets.is_empty() {
                presets = self
                    .media_service()
                    .config()
                    .presets
                    .keys()
                    .cloned()
                    .collect();
            }

            ToolOutcome::json(&json!({
                "disk": active_disk,
                "presets": presets,
                "assets": assets,
            }))
            .map(|o| {
                let target = if folder.is_empty() {
                    format!("assets/{active_disk}")
                } else {
                    format!("assets/{active_disk}/{folder}")
                };
                o.with_target_path(target)
            })
        })
        .await
    }
}

struct PreparedMcpSearch {
    query: String,
    collection_filter: Option<String>,
    site_filter: Option<String>,
    published_only: bool,
    min_similarity: f64,
    limit: usize,
    fetch_limit: usize,
}

fn prepare_mcp_search(
    graph: &ContentGraph,
    raw_query: &str,
    raw_collection: Option<&str>,
    raw_site: Option<&str>,
    include_drafts: bool,
    raw_min_similarity: Option<f64>,
    raw_limit: Option<usize>,
) -> Result<PreparedMcpSearch, McpToolError> {
    let query: String = raw_query
        .trim()
        .chars()
        .take(MAX_SEARCH_QUERY_CHARS)
        .collect();
    let limit = raw_limit.unwrap_or(10).clamp(1, 50);
    let min_similarity = raw_min_similarity.unwrap_or(0.2);
    if !min_similarity.is_finite() {
        return Err(McpToolError::blueprint_validation_failed(
            "Parameter 'min_similarity' must be a finite number.",
            vec![],
            None,
        ));
    }
    let min_similarity = min_similarity.clamp(-1.0, 1.0);
    let collection_filter = validate_optional_collection(graph, raw_collection)?;
    let site_filter = match raw_site.map(str::trim).filter(|s| !s.is_empty()) {
        Some(site) => Some(resolve_site_handle(graph, Some(site))?),
        None => None,
    };
    let published_only = !include_drafts;
    let fetch_limit = if published_only {
        limit.saturating_mul(4).clamp(limit, 200)
    } else {
        limit.saturating_mul(2).clamp(limit, 200)
    };

    Ok(PreparedMcpSearch {
        query,
        collection_filter,
        site_filter,
        published_only,
        min_similarity,
        limit,
        fetch_limit,
    })
}

fn validate_optional_collection(
    graph: &ContentGraph,
    raw: Option<&str>,
) -> Result<Option<String>, McpToolError> {
    let Some(collection) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if !graph.collections.contains_key(collection) {
        let mut known: Vec<&str> = graph.collections.keys().map(String::as_str).collect();
        known.sort();
        return Err(McpToolError::not_found(format!(
            "Collection '{collection}' was not found (available collections: [{}]).",
            known.join(", ")
        )));
    }
    Ok(Some(collection.to_owned()))
}

fn map_semantic_search_error(err: SearchError) -> McpToolError {
    match err {
        SearchError::NotConfigured(msg) => McpToolError::ai_not_configured(msg),
        SearchError::InvalidQuery(msg) => {
            McpToolError::blueprint_validation_failed(msg, vec![], None)
        }
        other => {
            tracing::warn!(
                target: "stoke::mcp::search",
                error = %other,
                "semantic search backend error"
            );
            McpToolError::internal_error(
                "Semantic search failed due to an internal backend error.",
            )
        }
    }
}

fn is_entry_published_now(entry: &Entry, now: chrono::DateTime<Utc>) -> bool {
    entry.status == EntryStatus::Published && entry.published_at.is_none_or(|dt| dt <= now)
}

fn filter_visible_fts_hits(
    hits: Vec<SearchHit>,
    graph: &ContentGraph,
    published_only: bool,
    now: chrono::DateTime<Utc>,
    limit: usize,
) -> Vec<SearchHit> {
    hits.into_iter()
        .filter(|hit| {
            graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                entry.site == hit.site
                    && entry.collection == hit.collection
                    && (!published_only || is_entry_published_now(entry, now))
            })
        })
        .take(limit)
        .collect()
}

fn filter_visible_semantic_hits(
    hits: Vec<SemanticHit>,
    graph: &ContentGraph,
    published_only: bool,
    now: chrono::DateTime<Utc>,
    limit: usize,
) -> Vec<SemanticHit> {
    hits.into_iter()
        .filter(|hit| {
            graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                entry.site == hit.site
                    && entry.collection == hit.collection
                    && (!published_only || is_entry_published_now(entry, now))
            })
        })
        .take(limit)
        .collect()
}

fn semantic_hit_to_search_hit(hit: SemanticHit) -> SearchHit {
    SearchHit {
        entry_id: hit.entry_id,
        collection: hit.collection,
        site: hit.site,
        title: hit.title,
        slug: hit.slug,
        snippet: hit.snippet,
        score: hit.score,
    }
}

fn serialize_search_hits(graph: &ContentGraph, hits: &[SearchHit]) -> Vec<Value> {
    hits.iter()
        .filter_map(|hit| {
            let entry = graph.entries_by_id.get(&hit.entry_id)?;
            Some(json!({
                "id": entry.id,
                "collection": entry.collection,
                "site": entry.site,
                "slug": entry.slug,
                "uri": entry.uri,
                "title": entry_display_title(graph, entry),
                "status": entry.status,
                "snippet": hit.snippet,
                "score": hit.score,
                "etag": entry.content_hash,
                "source_path": posix_path(&entry.source_path),
            }))
        })
        .collect()
}

fn summarize_blueprint_fields(
    bp: &stoke_core::schema::Blueprint,
    graph: &ContentGraph,
) -> (usize, Vec<String>) {
    match bp.resolve_fields(&graph.fieldsets, &graph.blocks) {
        Ok(resolved) => {
            let mut required_seen = HashSet::new();
            let mut required = Vec::new();
            for rf in &resolved {
                let is_req = rf.field.required
                    || rf
                        .field
                        .validate
                        .iter()
                        .any(|r| matches!(r, ValidationRule::Required));
                if is_req && required_seen.insert(rf.field.handle.clone()) {
                    required.push(rf.field.handle.clone());
                }
            }
            (resolved.len(), required)
        }
        Err(_) => {
            let count: usize = bp.sections.values().map(|s| s.fields.len()).sum();
            (count, Vec::new())
        }
    }
}

fn apply_where_clause<'a>(
    query: EntryQuery<'a>,
    clause: &WhereClauseParam,
) -> Result<EntryQuery<'a>, McpToolError> {
    let field = clause.field.trim();
    if field.is_empty() {
        return Err(McpToolError::blueprint_validation_failed(
            "Filter clause 'field' must not be empty.",
            vec![],
            None,
        ));
    }

    match clause.op {
        WhereOperatorParam::In => {
            let arr = clause.value.as_array().ok_or_else(|| {
                McpToolError::blueprint_validation_failed(
                    format!("Operator 'in' on field '{field}' requires an array value."),
                    vec![],
                    None,
                )
            })?;
            let mut vals = Vec::with_capacity(arr.len());
            for item in arr {
                vals.push(FieldValue::from_json_value(item).map_err(|err| {
                    McpToolError::blueprint_validation_failed(
                        format!("Invalid filter value on '{field}': {err}"),
                        vec![],
                        None,
                    )
                })?);
            }
            Ok(query.where_in(field, vals))
        }
        other => {
            let fv = FieldValue::from_json_value(&clause.value).map_err(|err| {
                McpToolError::blueprint_validation_failed(
                    format!("Invalid filter value on '{field}': {err}"),
                    vec![],
                    None,
                )
            })?;
            Ok(match other {
                WhereOperatorParam::Eq => query.where_eq(field, fv),
                WhereOperatorParam::Neq => query.where_neq(field, fv),
                WhereOperatorParam::Contains => query.where_contains(field, fv),
                WhereOperatorParam::Gt => query.where_gt(field, fv),
                WhereOperatorParam::Gte => query.where_gte(field, fv),
                WhereOperatorParam::Lt => query.where_lt(field, fv),
                WhereOperatorParam::Lte => query.where_lte(field, fv),
                WhereOperatorParam::In => unreachable!(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::auth::McpPolicy;
    use crate::error::{NOT_FOUND, PATH_TRAVERSAL_BLOCKED};
    use crate::tools::test_support::{build_rich_fixture, call_tool_via_mcp};

    #[tokio::test]
    async fn get_site_map_returns_complete_topology_and_respects_include_drafts() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, map) =
            call_tool_via_mcp(fx.server.clone(), "get_site_map", json!({})).await;
        assert!(!is_err, "unexpected error: {map}");
        assert_eq!(map["brand"], "Stoke Test Studio");
        assert_eq!(map["sites"].as_array().unwrap().len(), 1);
        assert_eq!(map["blocks"], json!(["callout"]));
        assert_eq!(map["fieldsets"], json!(["seo"]));
        assert!(
            map["templates"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t == "articles/show.html")
        );

        let articles_all = map["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["handle"] == "articles")
            .expect("articles collection");
        assert_eq!(articles_all["entry_count"], 2);

        let (is_err, pub_map) = call_tool_via_mcp(
            fx.server.clone(),
            "get_site_map",
            json!({ "include_drafts": false }),
        )
        .await;
        assert!(!is_err);
        let articles_pub = pub_map["collections"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["handle"] == "articles")
            .expect("articles collection");
        assert_eq!(articles_pub["entry_count"], 1);
    }

    #[tokio::test]
    async fn list_blueprints_and_get_blueprint_json_schema_compile_draft_2020_12() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, all) =
            call_tool_via_mcp(fx.server.clone(), "list_blueprints", json!({})).await;
        assert!(!is_err, "unexpected error: {all}");
        let items = all["items"].as_array().unwrap();
        let keys: Vec<&str> = items.iter().map(|i| i["key"].as_str().unwrap()).collect();
        assert!(keys.contains(&"collections/articles/article"));
        assert!(keys.contains(&"collections/pages/page"));
        assert!(keys.contains(&"globals/site"));
        assert!(keys.contains(&"blocks/callout"));
        assert!(keys.contains(&"fieldsets/seo"));

        // Namespace filter works cleanly.
        let (is_err, blocks_only) = call_tool_via_mcp(
            fx.server.clone(),
            "list_blueprints",
            json!({ "namespace": "blocks" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(blocks_only["items"].as_array().unwrap().len(), 1);
        assert_eq!(blocks_only["items"][0]["key"], "blocks/callout");

        // JSON Schema compilation includes resolved Draft 2020-12 schema + example frontmatter.
        let (is_err, schema_resp) = call_tool_via_mcp(
            fx.server.clone(),
            "get_blueprint_json_schema",
            json!({ "blueprint": "collections/articles/article" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {schema_resp}");
        assert_eq!(schema_resp["blueprint"], "collections/articles/article");
        assert_eq!(
            schema_resp["json_schema"]["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert!(schema_resp["json_schema"]["properties"]["rich_body"].is_object());
        assert!(schema_resp["json_schema"]["properties"]["sections"].is_object());
        assert!(
            schema_resp["example_frontmatter_yaml"]
                .as_str()
                .unwrap()
                .contains("blueprint: collections/articles/article")
        );

        // Missing blueprint returns NOT_FOUND.
        let (is_err, missing) = call_tool_via_mcp(
            fx.server.clone(),
            "get_blueprint_json_schema",
            json!({ "blueprint": "collections/nope/nope" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(missing["error"]["code"], NOT_FOUND);
    }

    #[tokio::test]
    async fn query_entries_supports_status_where_taxonomy_and_fts5_search() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Default status="any" returns both published and draft articles (compact, no body_markdown).
        let (is_err, all) = call_tool_via_mcp(
            fx.server.clone(),
            "query_entries",
            json!({ "collection": "articles" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {all}");
        assert_eq!(all["total"], 2);
        assert!(all["entries"][0].get("body_markdown").is_none());
        assert!(all["entries"][0]["etag"].as_str().is_some());

        // Filter by status="published" + where + taxonomy.
        let (is_err, pub_only) = call_tool_via_mcp(
            fx.server.clone(),
            "query_entries",
            json!({
                "collection": "articles",
                "status": "published",
                "where": [{ "field": "title", "op": "contains", "value": "Stoke" }],
                "taxonomy": [{ "taxonomy": "tags", "term": "rust" }]
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {pub_only}");
        assert_eq!(pub_only["total"], 1);
        assert_eq!(pub_only["entries"][0]["slug"], "hello-stoke");

        // Full-text search via SQLite FTS5.
        let (is_err, searched) = call_tool_via_mcp(
            fx.server.clone(),
            "query_entries",
            json!({
                "collection": "articles",
                "search": "Blueprints"
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {searched}");
        assert_eq!(searched["total"], 1);
        assert_eq!(searched["entries"][0]["id"], "art_hello");
        assert!(searched["entries"][0]["snippet"].as_str().is_some());

        // Unknown collection returns NOT_FOUND.
        let (is_err, unknown) = call_tool_via_mcp(
            fx.server.clone(),
            "query_entries",
            json!({ "collection": "nonexistent" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(unknown["error"]["code"], NOT_FOUND);
    }

    #[tokio::test]
    async fn get_entry_returns_raw_data_backlinks_and_optional_augmented_view() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Fetch page_about by collection + slug and verify backlink from art_hello.
        let (is_err, about) = call_tool_via_mcp(
            fx.server.clone(),
            "get_entry",
            json!({
                "collection": "pages",
                "slug": "about",
                "augmented": true
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {about}");
        assert_eq!(about["entry"]["id"], "page_about");
        assert_eq!(
            about["backlinks"],
            json!(["art_hello", "navigation:default/main"])
        );
        assert!(about["augmented"]["body_html"].as_str().unwrap().contains("Welcome to Stoke CMS"));

        // Fetch by ID without augmented view omits `augmented`.
        let (is_err, hello) = call_tool_via_mcp(
            fx.server.clone(),
            "get_entry",
            json!({ "id": "art_hello" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(hello["entry"]["slug"], "hello-stoke");
        assert!(hello.get("augmented").is_none());
    }

    #[tokio::test]
    async fn get_entry_includes_navigation_backlinks_matching_delete_entry() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Create a page referenced ONLY from the main navigation (no entry-to-entry links).
        let (is_err, created) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "collection": "pages",
                "slug": "nav-only-page",
                "status": "published",
                "data": { "title": "Nav Only" }
            }),
        )
        .await;
        assert!(!is_err, "upsert_entry failed: {created}");
        let nav_page_id = created["id"].as_str().unwrap().to_owned();

        let (is_err, nav_res) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_navigation",
            json!({
                "handle": "main",
                "tree": [
                    { "title": "About", "entry_id": "page_about" },
                    { "title": "Nav Only", "entry_id": nav_page_id }
                ]
            }),
        )
        .await;
        assert!(!is_err, "upsert_navigation failed: {nav_res}");

        let (is_err, fetched) = call_tool_via_mcp(
            fx.server.clone(),
            "get_entry",
            json!({ "id": nav_page_id }),
        )
        .await;
        assert!(!is_err, "get_entry failed: {fetched}");
        assert_eq!(
            fetched["backlinks"],
            json!(["navigation:default/main"]),
            "get_entry must report navigation backlinks consistently with delete_entry"
        );

        let (is_err, del_err) = call_tool_via_mcp(
            fx.server.clone(),
            "delete_entry",
            json!({ "id": nav_page_id }),
        )
        .await;
        assert!(is_err);
        assert!(
            del_err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("navigation:default/main")
        );
    }

    #[tokio::test]
    async fn list_assets_returns_metadata_presets_and_blocks_traversal() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, resp) = call_tool_via_mcp(
            fx.server.clone(),
            "list_assets",
            json!({ "folder": "heroes", "query": "banner" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {resp}");
        assert!(resp["presets"].as_array().unwrap().iter().any(|p| p == "hero"));
        let assets = resp["assets"].as_array().unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["path"], "heroes/banner.png");
        assert_eq!(assets[0]["width"], 1);
        assert_eq!(assets[0]["height"], 1);
        assert_eq!(assets[0]["alt"], "Studio hero banner");
        assert_eq!(assets[0]["focal_point"], json!([0.25, 0.75]));

        // Path traversal folder must fail with PATH_TRAVERSAL_BLOCKED.
        let (is_err, bad) = call_tool_via_mcp(
            fx.server.clone(),
            "list_assets",
            json!({ "folder": "../secret" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(bad["error"]["code"], PATH_TRAVERSAL_BLOCKED);
    }

    #[tokio::test]
    async fn semantic_search_and_search_content_handle_disabled_ai_visibility_and_hybrid_rrf() {
        use std::sync::Arc;
        use stoke_core::models::Entry;
        use stoke_core::search::{
            BoxFuture as SearchBoxFuture, SearchError, SemanticHit, SemanticRebuildReport,
            SemanticSearchIndex,
        };
        use stoke_core::store::ContentGraph;
        use crate::error::AI_NOT_CONFIGURED;

        let fx = build_rich_fixture(McpPolicy::default()).await;

        // 1. Default server (NoopSemanticSearch): `semantic_search` returns clean AI_NOT_CONFIGURED.
        let (is_err, disabled_resp) = call_tool_via_mcp(
            fx.server.clone(),
            "semantic_search",
            json!({ "query": "blueprints architecture" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(disabled_resp["error"]["code"], AI_NOT_CONFIGURED);

        // `search_content(mode="semantic")` also returns AI_NOT_CONFIGURED.
        let (is_err, sem_mode_err) = call_tool_via_mcp(
            fx.server.clone(),
            "search_content",
            json!({ "query": "Blueprints", "mode": "semantic" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(sem_mode_err["error"]["code"], AI_NOT_CONFIGURED);

        // `search_content(mode="hybrid")` gracefully falls back to FTS5 keyword search.
        let (is_err, hybrid_fallback) = call_tool_via_mcp(
            fx.server.clone(),
            "search_content",
            json!({ "query": "Blueprints", "mode": "hybrid" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {hybrid_fallback}");
        assert_eq!(hybrid_fallback["requested_mode"], "hybrid");
        assert_eq!(hybrid_fallback["effective_mode"], "keyword");
        assert_eq!(hybrid_fallback["fallback"], true);
        assert_eq!(hybrid_fallback["total"], 1);
        assert_eq!(hybrid_fallback["results"][0]["id"], "art_hello");

        // 2. Attach a mock SemanticSearchIndex returning both a draft and published hit to verify
        //    strict visibility enforcement (`include_drafts` default false) and hybrid RRF merge.
        struct StubSemanticSearch;
        impl SemanticSearchIndex for StubSemanticSearch {
            fn is_enabled(&self) -> bool {
                true
            }
            fn upsert_entry<'a>(
                &'a self,
                _entry: &'a Entry,
                _graph: &'a ContentGraph,
            ) -> SearchBoxFuture<'a, Result<bool, SearchError>> {
                Box::pin(async { Ok(false) })
            }
            fn remove_entry<'a>(
                &'a self,
                _entry_id: &'a str,
                _site: Option<&'a str>,
            ) -> SearchBoxFuture<'a, Result<usize, SearchError>> {
                Box::pin(async { Ok(0) })
            }
            fn rebuild_all<'a>(
                &'a self,
                _graph: &'a ContentGraph,
            ) -> SearchBoxFuture<'a, Result<SemanticRebuildReport, SearchError>> {
                Box::pin(async { Ok(SemanticRebuildReport::default()) })
            }
            fn search_similar<'a>(
                &'a self,
                _query: &'a str,
                _collection: Option<&'a str>,
                _site: Option<&'a str>,
                _published_only: bool,
                _min_similarity: f64,
                _limit: usize,
            ) -> SearchBoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
                // Intentionally include draft `art_draft` even when `published_only = true` to prove
                // `StokeMcpServer` enforces live graph visibility as defense in depth!
                Box::pin(async {
                    Ok(vec![
                        SemanticHit {
                            entry_id: "art_draft".to_owned(),
                            collection: "articles".to_owned(),
                            site: "default".to_owned(),
                            title: "Draft Article".to_owned(),
                            slug: "draft-article".to_owned(),
                            snippet: "Secret draft snippet".to_owned(),
                            score: 0.99,
                        },
                        SemanticHit {
                            entry_id: "art_hello".to_owned(),
                            collection: "articles".to_owned(),
                            site: "default".to_owned(),
                            title: "Hello Stoke".to_owned(),
                            slug: "hello-stoke".to_owned(),
                            snippet: "Semantic hello snippet".to_owned(),
                            score: 0.91,
                        },
                        SemanticHit {
                            entry_id: "page_about".to_owned(),
                            collection: "pages".to_owned(),
                            site: "default".to_owned(),
                            title: "About Stoke".to_owned(),
                            slug: "about".to_owned(),
                            snippet: "Semantic about snippet".to_owned(),
                            score: 0.85,
                        },
                    ])
                })
            }
        }

        let server_with_sem = fx
            .server
            .clone()
            .with_semantic_search(Arc::new(StubSemanticSearch));

        // Published-only default excludes `art_draft`.
        let (is_err, sem_pub) = call_tool_via_mcp(
            server_with_sem.clone(),
            "semantic_search",
            json!({ "query": "blueprints" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {sem_pub}");
        let ids: Vec<&str> = sem_pub["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, vec!["art_hello", "page_about"]);

        // Explicit `include_drafts: true` allows `art_draft`.
        let (is_err, sem_drafts) = call_tool_via_mcp(
            server_with_sem.clone(),
            "semantic_search",
            json!({ "query": "blueprints", "include_drafts": true }),
        )
        .await;
        assert!(!is_err, "unexpected error: {sem_drafts}");
        assert_eq!(sem_drafts["results"][0]["id"], "art_draft");

        // Hybrid mode merges FTS5 + semantic via RRF (`art_hello` matches BOTH -> ranks #1).
        let (is_err, hybrid_ok) = call_tool_via_mcp(
            server_with_sem,
            "search_content",
            json!({ "query": "Blueprints", "mode": "hybrid" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {hybrid_ok}");
        assert_eq!(hybrid_ok["effective_mode"], "hybrid");
        assert_eq!(hybrid_ok["fallback"], false);
        assert_eq!(hybrid_ok["results"][0]["id"], "art_hello");
        assert!(
            hybrid_ok["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == "page_about"),
            "expected semantic-only hit `page_about` included in hybrid results: {hybrid_ok}"
        );
        assert!(
            !hybrid_ok["results"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == "art_draft"),
            "draft must never leak when include_drafts is false: {hybrid_ok}"
        );

        // Regression test (#9):
        // (a) When a backend reports `is_enabled() == true` but returns `NotConfigured` (e.g.
        //     unmigrated `entry_embeddings`), `search_content(mode="semantic", query="")` must
        //     match `semantic_search(query="")` and return `AI_NOT_CONFIGURED`.
        // (b) When a backend fails transiently (`SearchError::Backend`) during hybrid search,
        //     `search_content(mode="hybrid")` degrades gracefully to FTS5 (`fallback: true`).
        struct FailingSemanticSearch {
            unmigrated: bool,
        }
        impl SemanticSearchIndex for FailingSemanticSearch {
            fn is_enabled(&self) -> bool {
                true
            }
            fn upsert_entry<'a>(
                &'a self,
                _entry: &'a Entry,
                _graph: &'a ContentGraph,
            ) -> SearchBoxFuture<'a, Result<bool, SearchError>> {
                Box::pin(async { Ok(false) })
            }
            fn remove_entry<'a>(
                &'a self,
                _entry_id: &'a str,
                _site: Option<&'a str>,
            ) -> SearchBoxFuture<'a, Result<usize, SearchError>> {
                Box::pin(async { Ok(0) })
            }
            fn rebuild_all<'a>(
                &'a self,
                _graph: &'a ContentGraph,
            ) -> SearchBoxFuture<'a, Result<SemanticRebuildReport, SearchError>> {
                Box::pin(async { Ok(SemanticRebuildReport::default()) })
            }
            fn search_similar<'a>(
                &'a self,
                _query: &'a str,
                _collection: Option<&'a str>,
                _site: Option<&'a str>,
                _published_only: bool,
                _min_similarity: f64,
                _limit: usize,
            ) -> SearchBoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
                let unmigrated = self.unmigrated;
                Box::pin(async move {
                    if unmigrated {
                        Err(SearchError::NotConfigured(
                            "Table 'entry_embeddings' is not migrated yet.".to_owned(),
                        ))
                    } else {
                        Err(SearchError::Backend(
                            "upstream provider 429 rate limited".to_owned(),
                        ))
                    }
                })
            }
        }

        let unmigrated_srv = fx
            .server
            .clone()
            .with_semantic_search(Arc::new(FailingSemanticSearch { unmigrated: true }));
        let (is_err, empty_sem_err) = call_tool_via_mcp(
            unmigrated_srv,
            "search_content",
            json!({ "query": "   ", "mode": "semantic" }),
        )
        .await;
        assert!(is_err, "empty semantic query on unmigrated table must error");
        assert_eq!(empty_sem_err["error"]["code"], "AI_NOT_CONFIGURED");

        let transient_err_srv = fx
            .server
            .clone()
            .with_semantic_search(Arc::new(FailingSemanticSearch { unmigrated: false }));
        let (is_err, hybrid_degraded) = call_tool_via_mcp(
            transient_err_srv,
            "search_content",
            json!({ "query": "Blueprints", "mode": "hybrid" }),
        )
        .await;
        assert!(
            !is_err,
            "hybrid search should degrade gracefully to FTS5 on transient semantic backend errors: {hybrid_degraded}"
        );
        assert_eq!(hybrid_degraded["effective_mode"], "keyword");
        assert_eq!(hybrid_degraded["fallback"], true);
        assert_eq!(hybrid_degraded["results"][0]["id"], "art_hello");
    }
}
