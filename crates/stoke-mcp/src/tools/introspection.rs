//! Read-only MCP introspection tools (`T3.2`, scope `mcp:read`).
//!
//! - `get_site_map`
//! - `list_blueprints`
//! - `get_blueprint_json_schema`
//! - `query_entries`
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
use stoke_core::models::{Entry, SortDirection};
use stoke_core::query::EntryQuery;
use stoke_core::schema::{
    EntryStatus, FieldValue, ValidationRule, compile_blueprint_to_json_schema,
    generate_example_frontmatter_yaml,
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
    /// Whether collection entry counts include unpublished drafts (default: `true`).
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
    Blocks,
    Fieldsets,
}

/// Input parameters for `list_blueprints`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ListBlueprintsParams {
    /// Filter results to a specific schema namespace (default: `"all"`).
    #[serde(default)]
    pub namespace: BlueprintNamespaceFilter,
}

/// Input parameters for `get_blueprint_json_schema`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetBlueprintJsonSchemaParams {
    /// Full canonical blueprint key (e.g. `"collections/articles/article"`, `"globals/site"`, `"blocks/hero"`).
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
    /// Field handle (or system key such as `"slug"`, `"blueprint"`, `"status"`).
    pub field: String,
    /// Comparison operator.
    pub op: WhereOperatorParam,
    /// Right-hand comparison value.
    pub value: Value,
}

/// Taxonomy term filter predicate for `query_entries`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct TaxonomyFilterParam {
    /// Taxonomy handle (e.g. `"tags"`).
    pub taxonomy: String,
    /// Term slug or ID (e.g. `"rust"`).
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
    /// Target collection handle (must exist).
    pub collection: String,
    /// Optional site handle filter (defaults to all sites unless specified).
    #[serde(default)]
    pub site: Option<String>,
    /// Lifecycle status filter (default: `"any"`).
    #[serde(default)]
    pub status: EntryStatusFilterParam,
    /// Optional full-text search query executed via SQLite FTS5.
    #[serde(default)]
    pub search: Option<String>,
    /// Optional structured field filter clauses (AND-combined).
    #[serde(rename = "where", default)]
    pub where_clauses: Vec<WhereClauseParam>,
    /// Optional taxonomy term intersection filters (AND-combined).
    #[serde(default)]
    pub taxonomy: Vec<TaxonomyFilterParam>,
    /// Optional field to sort by (default: `"updated_at"`, or FTS5 relevance when `search` is set and `sort_by` is omitted).
    #[serde(default)]
    pub sort_by: Option<String>,
    /// Sort direction (default: `"desc"`).
    #[serde(default)]
    pub sort_dir: Option<SortDirectionParam>,
    /// Maximum number of entries to return (`1..=100`, default: `25`).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Zero-based pagination offset (default: `0`).
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Input parameters for `get_entry`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct GetEntryParams {
    /// Unique entry ID (takes precedence when provided).
    #[serde(default)]
    pub id: Option<String>,
    /// Collection handle (used together with `slug` when `id` is omitted).
    #[serde(default)]
    pub collection: Option<String>,
    /// Entry slug (used together with `collection` when `id` is omitted).
    #[serde(default)]
    pub slug: Option<String>,
    /// Optional site handle (defaults to the configured default site when resolving by slug).
    #[serde(default)]
    pub site: Option<String>,
    /// When `true`, includes hydrated augmented preview data (`body_html`, TOC, resolved relations).
    #[serde(default)]
    pub augmented: bool,
}

/// Input parameters for `list_assets`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ListAssetsParams {
    /// Storage disk handle (defaults to active media service disk, e.g. `"public"`).
    #[serde(default)]
    pub disk: Option<String>,
    /// Optional relative folder prefix under the disk root (e.g. `"heroes"`).
    #[serde(default)]
    pub folder: Option<String>,
    /// Optional case-insensitive substring filter applied to path, alt text, caption, and MIME type.
    #[serde(default)]
    pub query: Option<String>,
    /// Maximum number of assets to return (`1..=200`, default: `50`).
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

    let template_list = templates.list_templates().unwrap_or_default();

    let mut blocks: Vec<String> = graph.blocks.keys().cloned().collect();
    blocks.sort();

    let mut fieldsets: Vec<String> = graph.fieldsets.keys().cloned().collect();
    fieldsets.sort();

    json!({
        "brand": graph.config.brand.name,
        "sites": sites,
        "collections": collections,
        "taxonomies": taxonomies,
        "globals": globals,
        "navigations": navigations,
        "templates": template_list,
        "blocks": blocks,
        "fieldsets": fieldsets,
    })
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
        description = "Return the complete Stoke CMS topology: brand, sites, collections, taxonomies, globals, navigations, templates, blocks, and fieldsets.",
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
                diff_summary: None,
                before_hash: None,
                after_hash: None,
            })
        })
        .await
    }

    #[tool(
        name = "list_blueprints",
        description = "List all registered Blueprints, Fieldsets, and global reusable Blocks with field counts, required fields, and schema resource URIs.",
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
        description = "Compile a YAML Blueprint, Global Block, or Fieldset into a strict JSON Schema Draft 2020-12 document plus deterministic example frontmatter YAML.",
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
        description = "Query and filter collection entries by site, status, field predicates, taxonomy terms, full-text search (FTS5), sorting, and pagination.",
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
        name = "get_entry",
        description = "Retrieve a single entry by ID or (collection, slug) with raw data, Markdown body, current BLAKE3 ETag, backlinks, and optional augmented preview fields.",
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
                diff_summary: None,
                before_hash: None,
                after_hash: None,
            })
        })
        .await
    }

    #[tool(
        name = "list_assets",
        description = "List media assets on configured disks with dimensions, MIME types, alt text, focal points, and configured image transform presets.",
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
                                    .as_deref()
                                    .is_some_and(|a| a.to_ascii_lowercase().contains(q))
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
}
