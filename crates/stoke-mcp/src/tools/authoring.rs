//! Schema and content authoring MCP tools (`T3.3`, scopes `mcp:schema`, `mcp:write`, `mcp:publish`).
//!
//! - `create_collection` (`mcp:schema`)
//! - `create_blueprint` (`mcp:schema`)
//! - `upsert_entry` (`mcp:write` + `mcp:publish` / draft-only downgrade + `EditorialReviewSink`)
//! - `delete_entry` (`mcp:write`, backlink guard, draft-only guard on published and scheduled entries)
//! - `upsert_global` (`mcp:write` + publish guard)
//! - `upsert_navigation` (`mcp:write` + publish guard + reference validation)

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::fs::SafePath;
use stoke_core::models::{
    CollectionConfig, CollectionTree, Entry, GlobalSet, NavNode, NavTree, SortDirection,
};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, CoercionOptions, EntryStatus, FieldDefinition,
    FieldType, FieldValue, Fieldset, SectionPlacement, compile_blueprint_to_json_schema,
};
use stoke_core::store::{ContentGraph, MAX_LINEAGE_HOPS, UpsertEntryInput};
use stoke_templates::validate_template_name;

use crate::auth::{EditorialReviewRequest, McpScope};
use crate::error::{McpErrorDetail, McpToolError};
use crate::server::StokeMcpServer;
use crate::tools::introspection::SortDirectionParam;
use crate::tools::{
    ToolOutcome, build_graph_schema_hints, collect_entry_backlinks, default_site_handle,
    fieldset_as_blueprint, map_blueprint_error, map_store_error, posix_path, resolve_site_handle,
    summary_with_files, validate_safe_slug_param, validate_safe_snake_handle, written_files,
};

/// Maximum navigation tree nesting depth accepted by `upsert_navigation`.
const MAX_NAV_DEPTH: usize = 64;

// =============================================================================
// Tool Parameter Types
// =============================================================================

/// Input parameters for `create_collection`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CreateCollectionParams {
    /// Collection handle (`^[a-z0-9_]+$`, e.g. `"articles"`).
    pub handle: String,
    /// Human-readable display title.
    pub title: String,
    /// Optional URI route pattern (e.g. `"/blog/{slug}"` or `"/{parent_uri}/{slug}"`).
    #[serde(default)]
    pub route: Option<String>,
    /// Optional default MiniJinja template path (default: `"{handle}/show.html"`).
    #[serde(default)]
    pub template: Option<String>,
    /// Optional default MiniJinja layout path (default: `"layouts/base.html"`).
    #[serde(default)]
    pub layout: Option<String>,
    /// Whether entries use dated filenames (`YYYY-MM-DD.<slug>.md`).
    #[serde(default)]
    pub dated: bool,
    /// Whether the collection maintains a hierarchical page tree (`content/trees/collections/{handle}.yaml`).
    #[serde(default)]
    pub structured: bool,
    /// Default sort field handle (default: `"title"`).
    #[serde(default)]
    pub sort_field: Option<String>,
    /// Default sort direction (`"asc"` or `"desc"`, default: `"asc"`).
    #[serde(default)]
    pub sort_dir: Option<SortDirectionParam>,
    /// Associated taxonomy handles.
    #[serde(default)]
    pub taxonomies: Vec<String>,
    /// Optional list of enabled site handles (empty means all configured sites).
    #[serde(default)]
    pub sites: Vec<String>,
    /// Optional default Blueprint key override.
    #[serde(default)]
    pub default_blueprint: Option<String>,
    /// Whether editorial revisions are tracked for entries in this collection.
    #[serde(default)]
    pub revisions: bool,
}

/// Input parameters for `create_blueprint`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CreateBlueprintParams {
    /// Target namespace (e.g. `"collections/articles"`, `"globals"`, `"taxonomies/tags"`, `"blocks"`, `"fieldsets"`).
    pub namespace: String,
    /// Schema handle (`^[a-z0-9_]+$`).
    pub handle: String,
    /// Human-readable title.
    pub title: String,
    /// Optional description for editors and AI agents.
    #[serde(default)]
    pub description: Option<String>,
    /// Optional Control Panel icon identifier.
    #[serde(default)]
    pub icon: Option<String>,
    /// Optional hex accent color.
    #[serde(default)]
    pub color: Option<String>,
    /// Ordered Blueprint sections mapping section handle -> `{ display, placement?, fields: [...] }`.
    #[serde(default)]
    pub sections: Option<IndexMap<String, Value>>,
    /// Direct field list when `namespace == "fieldsets"` (if omitted for fieldsets, fields from `sections` are flattened).
    #[serde(default)]
    pub fields: Option<Vec<Value>>,
    /// Allow overwriting an existing schema file (default: `false`).
    #[serde(default)]
    pub overwrite: bool,
    /// Optional BLAKE3 ETag of an existing schema file for optimistic concurrency updates.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

/// Publication status accepted by `upsert_entry`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UpsertEntryStatusParam {
    #[default]
    Draft,
    InReview,
    Scheduled,
    Published,
    Archived,
}

impl From<UpsertEntryStatusParam> for EntryStatus {
    fn from(value: UpsertEntryStatusParam) -> Self {
        match value {
            UpsertEntryStatusParam::Draft => Self::Draft,
            UpsertEntryStatusParam::InReview => Self::InReview,
            UpsertEntryStatusParam::Scheduled => Self::Scheduled,
            UpsertEntryStatusParam::Published => Self::Published,
            UpsertEntryStatusParam::Archived => Self::Archived,
        }
    }
}

/// Input parameters for `upsert_entry`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct UpsertEntryParams {
    /// Optional existing entry ID. When omitted, reuses any existing entry matching `(collection, site, slug)` or generates a new ULID.
    #[serde(default)]
    pub id: Option<String>,
    /// Owning collection handle (must exist).
    pub collection: String,
    /// Optional blueprint key override (e.g. `"collections/articles/article"`).
    #[serde(default)]
    pub blueprint: Option<String>,
    /// Optional site handle (defaults to existing entry's site or the configured default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Optional multi-site translation lineage origin entry ID.
    #[serde(default)]
    pub origin_id: Option<String>,
    /// URL slug (`^[a-z0-9]+(?:-[a-z0-9]+)*$`).
    pub slug: String,
    /// Lifecycle status (default: `"draft"`). `"published"` and `"scheduled"` become `"in_review"` under draft-only policy or without `mcp:publish`.
    #[serde(default)]
    pub status: UpsertEntryStatusParam,
    /// Optional publication timestamp (RFC 3339).
    #[serde(default)]
    pub published_at: Option<DateTime<Utc>>,
    /// Blueprint-governed content fields (plain Markdown strings on `aesop` fields automatically convert to `Vec<AesopNode>`).
    #[serde(default)]
    pub data: IndexMap<String, Value>,
    /// Optional trailing Markdown body after frontmatter.
    #[serde(default)]
    pub body_markdown: Option<String>,
    /// Optional BLAKE3 ETag for optimistic concurrency control.
    #[serde(default)]
    pub expected_etag: Option<String>,
    /// Optional human-readable commit/audit summary note.
    #[serde(default)]
    pub commit_message: Option<String>,
}

/// Input parameters for `delete_entry`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DeleteEntryParams {
    /// Unique ID of the entry to delete.
    pub id: String,
    /// Force deletion even when other entries or navigations reference this entry (default: `false`).
    #[serde(default)]
    pub force: bool,
    /// Optional BLAKE3 ETag for optimistic concurrency control.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

/// Input parameters for `upsert_global`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct UpsertGlobalParams {
    /// Global set handle (`^[a-z0-9_]+$`, e.g. `"site"`).
    pub handle: String,
    /// Optional site handle (defaults to configured default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Optional display title for the global set.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional blueprint key override (default: `"globals/{handle}"`).
    #[serde(default)]
    pub blueprint: Option<String>,
    /// Global field values validated against the global Blueprint (when present).
    pub data: IndexMap<String, Value>,
    /// Optional BLAKE3 ETag for optimistic concurrency control.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

/// Single node in a navigation tree passed to `upsert_navigation`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct NavNodeInput {
    /// Optional stable node identifier.
    #[serde(default)]
    pub id: Option<String>,
    /// Display label shown in menus.
    pub title: String,
    /// Optional referenced entry ID (must exist in the content graph).
    #[serde(default)]
    pub entry_id: Option<String>,
    /// Optional explicit URL (`https://...`, `http://...`, `/path`, `#anchor`, `mailto:...`, `tel:...`).
    #[serde(default)]
    pub url: Option<String>,
    /// Optional link target attribute (e.g. `"_blank"`).
    #[serde(default)]
    pub target: Option<String>,
    /// Optional custom metadata fields.
    #[serde(default)]
    pub data: IndexMap<String, Value>,
    /// Nested child navigation items.
    #[serde(default)]
    pub children: Vec<NavNodeInput>,
}

/// Input parameters for `upsert_navigation`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct UpsertNavigationParams {
    /// Navigation handle (`^[a-z0-9_]+$`, e.g. `"main"`).
    pub handle: String,
    /// Optional site handle (defaults to configured default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Optional display title for the navigation menu.
    #[serde(default)]
    pub title: Option<String>,
    /// Optional maximum nesting depth enforced on `tree`.
    #[serde(default)]
    pub max_depth: Option<usize>,
    /// Top-level navigation items.
    pub tree: Vec<NavNodeInput>,
    /// Optional BLAKE3 ETag for optimistic concurrency control.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

// =============================================================================
// Tool Router Implementation
// =============================================================================

#[tool_router(router = authoring_router, vis = "pub(crate)")]
impl StokeMcpServer {
    #[tool(
        name = "create_collection",
        description = "Create or update a Stoke collection definition YAML, optional structured tree file, and default starter Blueprint if none exists.",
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
        Parameters(params): Parameters<CreateCollectionParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "create_collection",
            McpScope::Schema,
            move |_| async move {
                let handle = params.handle.trim();
                validate_safe_snake_handle("collection", "handle", handle)?;

                let title = params.title.trim();
                if title.is_empty() {
                    return Err(McpToolError::blueprint_validation_failed(
                        "Collection 'title' must not be empty.",
                        vec![McpErrorDetail {
                            field_path: "title".to_owned(),
                            rule: "required".to_owned(),
                            expected: "Non-empty collection title".to_owned(),
                            actual: "<empty>".to_owned(),
                            fix_hint: "Provide a descriptive title such as 'Articles'.".to_owned(),
                        }],
                        None,
                    ));
                }

                for tax in &params.taxonomies {
                    validate_safe_snake_handle("taxonomy", "taxonomies", tax)?;
                }

                let graph = self.content_store().load();
                for site in &params.sites {
                    let _ = resolve_site_handle(&graph, Some(site))?;
                }

                let existing_col = graph.collections.get(handle).cloned();
                let default_blueprint = params
                    .default_blueprint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| existing_col.as_ref().and_then(|c| c.default_blueprint.clone()))
                    .unwrap_or_else(|| format!("collections/{handle}/{handle}"));

                let template = normalize_template_path_hint(
                    params
                        .template
                        .as_deref()
                        .unwrap_or(&format!("{handle}/show.html")),
                );
                if let Err(reason) = validate_template_name(&template) {
                    return Err(McpToolError::path_traversal_blocked(format!(
                        "Unsafe collection template '{template}': {reason}"
                    )));
                }
                let layout = normalize_template_path_hint(
                    params.layout.as_deref().unwrap_or("layouts/base.html"),
                );
                if let Err(reason) = validate_template_name(&layout) {
                    return Err(McpToolError::path_traversal_blocked(format!(
                        "Unsafe collection layout '{layout}': {reason}"
                    )));
                }

                // Pre-validate `default_blueprint` before writing `collection.yaml` so malformed
                // or path-traversal blueprint keys can never leave partial state on disk.
                let (bp_namespace_raw, bp_handle_raw) =
                    split_blueprint_key(&default_blueprint, handle);
                let validated_bp_namespace =
                    normalize_and_validate_namespace(&bp_namespace_raw)?;
                validate_safe_snake_handle("blueprint", "default_blueprint", &bp_handle_raw)?;
                let default_blueprint = format!("{validated_bp_namespace}/{bp_handle_raw}");

                let sort_field = params
                    .sort_field
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| Some("title".to_owned()));
                let sort_dir: SortDirection = params
                    .sort_dir
                    .map(Into::into)
                    .unwrap_or(SortDirection::Asc);

                let config = CollectionConfig {
                    handle: handle.to_owned(),
                    title: title.to_owned(),
                    route: params
                        .route
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned),
                    template: Some(template),
                    layout: Some(layout),
                    dated: params.dated,
                    structured: params.structured,
                    sort_field,
                    sort_dir,
                    default_blueprint: Some(default_blueprint.clone()),
                    taxonomies: params.taxonomies.clone(),
                    sites: params.sites.clone(),
                    revisions: params.revisions,
                };

                let config_rel = format!("content/collections/{handle}/collection.yaml");
                let before_hash = read_file_blake3(self.content_store().root(), &config_rel).await;

                self.content_store()
                    .save_collection(config, None)
                    .await
                    .map_err(|err| map_store_error(err, None))?;

                let after_hash = read_file_blake3(self.content_store().root(), &config_rel).await;
                let mut changed_files = Vec::new();
                if before_hash != after_hash {
                    changed_files.push(config_rel.clone());
                }

                // Ensure optional structured tree file exists when `structured: true`.
                let mut tree_path: Option<String> = None;
                if params.structured {
                    let current = self.content_store().load();
                    let site = default_site_handle(&current);
                    if let Some(existing_tree) = current.tree_for(handle, &site) {
                        tree_path = Some(posix_path(&existing_tree.source_path));
                    } else {
                        let saved_tree = self
                            .content_store()
                            .save_tree(
                                CollectionTree {
                                    collection: handle.to_owned(),
                                    site,
                                    tree: Vec::new(),
                                    source_path: Default::default(),
                                    content_hash: String::new(),
                                },
                                None,
                            )
                            .await
                            .map_err(|err| map_store_error(err, None))?;
                        let path = posix_path(&saved_tree.source_path);
                        changed_files.push(path.clone());
                        tree_path = Some(path);
                    }
                }

                // Register a starter default blueprint if none exists for this collection yet.
                let updated_graph = self.content_store().load();
                let bp_prefix = format!("collections/{handle}/");
                let has_any_bp = updated_graph.blueprints.contains_key(&default_blueprint)
                    || updated_graph
                        .blueprints
                        .keys()
                        .any(|k| k.starts_with(&bp_prefix));
                if !has_any_bp {
                    let (bp_namespace, bp_handle) =
                        split_blueprint_key(&default_blueprint, handle);
                    let starter_bp = build_starter_collection_blueprint(
                        &bp_namespace,
                        &bp_handle,
                        title,
                    );
                    self.content_store()
                        .save_blueprint(starter_bp, None)
                        .await
                        .map_err(|err| map_store_error(err, Some(&default_blueprint)))?;
                    changed_files.push(format!("blueprints/{default_blueprint}.yaml"));
                }

                ToolOutcome::json(&json!({
                    "handle": handle,
                    "config_path": config_rel,
                    "tree_path": tree_path,
                    "default_blueprint": default_blueprint,
                }))
                .map(|o| {
                    o.with_target_path(config_rel)
                        .with_diff_summary(summary_with_files(
                            &format!("Saved collection '{handle}'"),
                            &changed_files,
                        ))
                        .with_changed_files(changed_files)
                        .with_before_hash(before_hash)
                        .with_after_hash(after_hash)
                })
            },
        )
        .await
    }

    #[tool(
        name = "create_blueprint",
        description = "Validate and atomically write a Blueprint, Fieldset, or Global Block YAML schema, reload ContentStore, and return its compiled Draft 2020-12 JSON Schema.",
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
        Parameters(params): Parameters<CreateBlueprintParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "create_blueprint",
            McpScope::Schema,
            move |_| async move {
                let namespace = normalize_and_validate_namespace(&params.namespace)?;
                let handle = params.handle.trim();
                validate_safe_snake_handle("blueprint", "handle", handle)?;

                let title = params.title.trim();
                if title.is_empty() {
                    return Err(McpToolError::blueprint_validation_failed(
                        "Blueprint 'title' must not be empty.",
                        vec![McpErrorDetail {
                            field_path: "title".to_owned(),
                            rule: "required".to_owned(),
                            expected: "Non-empty title".to_owned(),
                            actual: "<empty>".to_owned(),
                            fix_hint: "Provide a human-readable title for the schema.".to_owned(),
                        }],
                        None,
                    ));
                }

                let (rel_path, schema_key) = if namespace == "fieldsets" {
                    (format!("fieldsets/{handle}.yaml"), format!("fieldsets/{handle}"))
                } else if namespace == "blocks" {
                    (format!("blocks/{handle}.yaml"), format!("blocks/{handle}"))
                } else {
                    (
                        format!("blueprints/{namespace}/{handle}.yaml"),
                        format!("{namespace}/{handle}"),
                    )
                };

                let safe_path = SafePath::resolve(self.content_store().root(), &rel_path)
                    .map_err(|err| {
                        McpToolError::path_traversal_blocked(format!(
                            "Unsafe blueprint path '{rel_path}': {err}"
                        ))
                    })?;

                let before_hash = read_file_blake3(self.content_store().root(), &rel_path).await;
                if !params.overwrite
                    && params.expected_etag.is_none()
                    && safe_path.as_path().exists()
                {
                    return Err(McpToolError::conflict_etag_mismatch(format!(
                        "Schema '{schema_key}' already exists at '{rel_path}'. Pass overwrite: true or expected_etag to update it."
                    )));
                }

                if namespace == "fieldsets" {
                    let fields = parse_fieldset_fields(&params)?;
                    let fieldset = Fieldset {
                        handle: handle.to_owned(),
                        title: title.to_owned(),
                        description: params.description.clone(),
                        icon: params.icon.clone(),
                        fields,
                    };
                    let saved = self
                        .content_store()
                        .save_fieldset(fieldset, params.expected_etag.as_deref())
                        .await
                        .map_err(|err| map_store_error(err, Some(&schema_key)))?;

                    let graph = self.content_store().load();
                    let hints = build_graph_schema_hints(&graph);
                    let synthetic = fieldset_as_blueprint(&saved);
                    let compiled = compile_blueprint_to_json_schema(
                        &synthetic,
                        &graph.fieldsets,
                        &graph.blocks,
                        &hints,
                    )
                    .map_err(|err| map_blueprint_error(err, Some(&schema_key)))?;

                    let after_hash =
                        read_file_blake3(self.content_store().root(), &rel_path).await;
                    return ToolOutcome::json(&json!({
                        "key": schema_key,
                        "path": rel_path,
                        "compiled_json_schema": compiled,
                    }))
                    .map(|o| {
                        let changed = if before_hash == after_hash {
                            Vec::new()
                        } else {
                            vec![rel_path.clone()]
                        };
                        o.with_target_path(rel_path)
                            .with_diff_summary(format!("Saved fieldset '{schema_key}'"))
                            .with_changed_files(changed)
                            .with_before_hash(before_hash)
                            .with_after_hash(after_hash)
                    });
                }

                let sections = parse_blueprint_sections(&params)?;
                let blueprint = Blueprint {
                    handle: handle.to_owned(),
                    namespace: namespace.clone(),
                    title: title.to_owned(),
                    description: params.description.clone(),
                    icon: params.icon.clone(),
                    color: params.color.clone(),
                    sections,
                };

                let saved = self
                    .content_store()
                    .save_blueprint(blueprint, params.expected_etag.as_deref())
                    .await
                    .map_err(|err| map_store_error(err, Some(&schema_key)))?;

                let graph = self.content_store().load();
                let hints = build_graph_schema_hints(&graph);
                let compiled = compile_blueprint_to_json_schema(
                    &saved,
                    &graph.fieldsets,
                    &graph.blocks,
                    &hints,
                )
                .map_err(|err| map_blueprint_error(err, Some(&schema_key)))?;

                let after_hash = read_file_blake3(self.content_store().root(), &rel_path).await;
                ToolOutcome::json(&json!({
                    "key": schema_key,
                    "path": rel_path,
                    "compiled_json_schema": compiled,
                }))
                .map(|o| {
                    let changed = if before_hash == after_hash {
                        Vec::new()
                    } else {
                        vec![rel_path.clone()]
                    };
                    o.with_target_path(rel_path)
                        .with_diff_summary(format!("Saved blueprint '{schema_key}'"))
                        .with_changed_files(changed)
                        .with_before_hash(before_hash)
                        .with_after_hash(after_hash)
                })
            },
        )
        .await
    }

    #[tool(
        name = "upsert_entry",
        description = "Validate and atomically create or update a flat-file collection entry with ETag concurrency control, Markdown-to-Aesop conversion, and automatic draft-policy enforcement.",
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
        Parameters(params): Parameters<UpsertEntryParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "upsert_entry",
            McpScope::Write,
            move |caller| async move {
                let collection = params.collection.trim();
                let slug = params.slug.trim();
                validate_safe_slug_param(slug)?;

                let graph = self.content_store().load();
                let col_cfg = graph.collections.get(collection).ok_or_else(|| {
                    McpToolError::not_found(format!(
                        "Collection '{collection}' does not exist. Create it first with create_collection."
                    ))
                })?;

                let site = match params.site.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    Some(s) => resolve_site_handle(&graph, Some(s))?,
                    None => {
                        if let Some(ref explicit_id) = params.id
                            && let Some(existing) = graph.entry(explicit_id)
                        {
                            existing.site.clone()
                        } else {
                            default_site_handle(&graph)
                        }
                    }
                };

                // Idempotent upsert: if `id` is omitted and `(collection, site, slug)` exists, update it.
                let resolved_id = match params.id.as_deref().map(str::trim).filter(|s| !s.is_empty())
                {
                    Some(explicit) => Some(explicit.to_owned()),
                    None => graph
                        .entry_by_slug(collection, &site, slug)
                        .map(|e| e.id.clone()),
                };

                let existing_entry = resolved_id.as_deref().and_then(|id| graph.entry(id));
                let before_hash = existing_entry.map(|e| e.content_hash.clone());
                let before_snapshot = existing_entry
                    .and_then(|e| self.content_store().serialize_entry_snapshot(e).ok());

                let resolved_blueprint_key = params
                    .blueprint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| existing_entry.map(|e| e.blueprint.clone()))
                    .or_else(|| col_cfg.default_blueprint.clone())
                    .unwrap_or_else(|| format!("collections/{collection}/{collection}"));

                // Callers operating under draft-only policy or lacking `mcp:publish` can't change
                // what is live or will go live on schedule.
                let can_publish = caller.can_publish(&self.policy());
                if !can_publish && let Some(id) = resolved_id.as_deref() {
                    require_unpublished(&graph, id, "change")?;
                }

                let requested_status: EntryStatus = params.status.into();
                let mut warnings: Vec<String> = Vec::new();
                let (effective_status, policy_downgraded_to_draft) =
                    if is_or_goes_live(requested_status) && !can_publish {
                        // `scheduled` counts too: it would revive a schedule left on this entry.
                        warnings.push(format!(
                            "Requested status '{requested_status}' was downgraded to 'in_review' because draft-only policy is active or caller lacks 'mcp:publish' scope."
                        ));
                        (EntryStatus::InReview, true)
                    } else {
                        (requested_status, false)
                    };
                let mut data = IndexMap::with_capacity(params.data.len());
                for (key, val) in params.data {
                    let fv = FieldValue::from_json_value(&val).map_err(|err| {
                        McpToolError::blueprint_validation_failed(
                            format!("Invalid JSON value for field '{key}': {err}"),
                            vec![McpErrorDetail {
                                field_path: format!("data.{key}"),
                                rule: "type".to_owned(),
                                expected: "Valid finite JSON value".to_owned(),
                                actual: val.to_string(),
                                fix_hint: format!("Provide a valid finite JSON value for '{key}'."),
                            }],
                            Some(format!(
                                "stoke://blueprints/{resolved_blueprint_key}/schema.json"
                            )),
                        )
                    })?;
                    data.insert(key, fv);
                }

                let input = UpsertEntryInput {
                    id: resolved_id,
                    collection: collection.to_owned(),
                    blueprint: params.blueprint.clone(),
                    site: Some(site.clone()),
                    origin_id: params.origin_id.clone(),
                    slug: slug.to_owned(),
                    status: effective_status,
                    published_at: params.published_at,
                    updated_at: None,
                    updated_by: Some(caller.actor_id.clone()),
                    data,
                    body_markdown: params.body_markdown.clone(),
                    // Pin the version checked above, in case someone schedules it in the meantime.
                    expected_etag: params
                        .expected_etag
                        .clone()
                        .or_else(|| before_hash.clone().filter(|_| !can_publish)),
                    coercion_options: CoercionOptions {
                        generate_missing_block_ids: true,
                        parse_markdown_aesop: true,
                    },
                };

                let saved = self
                    .content_store()
                    .upsert_entry(input)
                    .await
                    .map_err(|err| map_store_error(err, Some(&resolved_blueprint_key)))?;

                // Keep FTS5 search index immediately synchronized.
                if let Err(err) = self.search_index().index_entry(&saved).await {
                    tracing::warn!(
                        target: "stoke::mcp::search",
                        entry_id = %saved.id,
                        error = %err,
                        "failed to update search index after upsert_entry"
                    );
                }

                let mut review_id: Option<i64> = None;
                if policy_downgraded_to_draft {
                    let notes = params.commit_message.clone().unwrap_or_else(|| {
                        format!(
                            "Auto-downgraded from '{requested_status}' to 'in_review' by MCP draft policy (actor: {}).",
                            caller.actor_id
                        )
                    });
                    match self
                        .review_sink()
                        .submit_for_review(EditorialReviewRequest {
                            entry_id: saved.id.clone(),
                            collection: saved.collection.clone(),
                            site: saved.site.clone(),
                            author_id: caller.user_id,
                            notes: Some(notes),
                            before_etag: before_hash.clone(),
                            before_snapshot,
                        })
                        .await
                    {
                        Ok(receipt) => {
                            review_id = receipt.review_id;
                        }
                        Err(err) => {
                            tracing::warn!(
                                target: "stoke::mcp::review",
                                entry_id = %saved.id,
                                error = %err,
                                "failed to record editorial review for downgraded MCP entry"
                            );
                            warnings.push(format!(
                                "Entry was saved as 'in_review', but recording the editorial review failed: {err}"
                            ));
                        }
                    }
                }

                let source_path = posix_path(&saved.source_path);
                let mut payload = json!({
                    "id": saved.id,
                    "uri": saved.uri,
                    "status": saved.status,
                    "policy_downgraded_to_draft": policy_downgraded_to_draft,
                    "source_path": source_path,
                    "etag": saved.content_hash,
                    "warnings": warnings,
                });
                if let Some(rid) = review_id {
                    payload["editorial_review_id"] = json!(rid);
                }

                let diff_summary = params.commit_message.unwrap_or_else(|| {
                    format!(
                        "Upserted entry '{}' ({}/{}) status={:?}",
                        saved.id, saved.collection, saved.slug, saved.status
                    )
                });

                let changed_files = written_files(
                    existing_entry.map(|e| (posix_path(&e.source_path), e.content_hash.as_str())),
                    &source_path,
                    Some(&saved.content_hash),
                );
                Ok(ToolOutcome {
                    payload,
                    target_path: Some(source_path),
                    diff_summary: Some(diff_summary),
                    before_hash,
                    after_hash: Some(saved.content_hash.clone()),
                    changed_files,
                    ..ToolOutcome::default()
                })
            },
        )
        .await
    }

    #[tool(
        name = "delete_entry",
        description = "Safely delete an entry; blocks by default if referenced by other entries or navigations unless force is true, and blocks deleting published or scheduled entries under draft-only policy.",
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
        Parameters(params): Parameters<DeleteEntryParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "delete_entry",
            McpScope::Write,
            move |caller| async move {
                let id = params.id.trim();
                if id.is_empty() {
                    return Err(McpToolError::not_found("Entry 'id' must not be empty."));
                }

                let graph = self.content_store().load();
                let entry = graph
                    .entry(id)
                    .ok_or_else(|| McpToolError::not_found(format!("Entry '{id}' was not found.")))?;

                let can_publish = caller.can_publish(&self.policy());
                if !can_publish {
                    require_unpublished(&graph, id, "delete")?;
                }

                let backlinks = collect_entry_backlinks(&graph, id);
                if !backlinks.is_empty() && !params.force {
                    let details: Vec<McpErrorDetail> = backlinks
                        .iter()
                        .map(|ref_id| McpErrorDetail {
                            field_path: "backlinks".to_owned(),
                            rule: "referenced_by".to_owned(),
                            expected: "Zero active references before deletion".to_owned(),
                            actual: ref_id.clone(),
                            fix_hint: format!(
                                "Remove references to '{id}' from '{ref_id}' first, or pass force: true."
                            ),
                        })
                        .collect();
                    return Err(McpToolError::broken_reference(format!(
                        "Cannot delete entry '{id}' because it is referenced by {} item(s): [{}]. Pass force: true to delete anyway.",
                        backlinks.len(),
                        backlinks.join(", ")
                    ))
                    .with_details(details));
                }

                let before_hash = Some(entry.content_hash.clone());
                // Pin the version checked above, in case someone schedules it in the meantime.
                let expected_etag = params
                    .expected_etag
                    .or_else(|| before_hash.clone().filter(|_| !can_publish));
                let deleted = self
                    .content_store()
                    .delete_entry(id, expected_etag.as_deref())
                    .await
                    .map_err(|err| map_store_error(err, None))?;

                if let Err(err) = self
                    .search_index()
                    .remove_entry(&deleted.id, Some(&deleted.site))
                    .await
                {
                    tracing::warn!(
                        target: "stoke::mcp::search",
                        entry_id = %deleted.id,
                        error = %err,
                        "failed to remove deleted entry from search index"
                    );
                }

                let removed_path = posix_path(&deleted.source_path);
                ToolOutcome::json(&json!({
                    "deleted_id": deleted.id,
                    "removed_path": removed_path,
                    "broken_backlinks": backlinks,
                }))
                .map(|o| {
                    o.with_changed_files(vec![removed_path.clone()])
                        .with_target_path(removed_path)
                        .with_diff_summary(format!("Deleted entry '{}'", deleted.id))
                        .with_before_hash(before_hash)
                })
            },
        )
        .await
    }

    #[tool(
        name = "upsert_global",
        description = "Validate and atomically update a site-scoped Global Set YAML file (requires publish capability since globals render live immediately).",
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
        Parameters(params): Parameters<UpsertGlobalParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "upsert_global",
            McpScope::Write,
            move |caller| async move {
                if !caller.can_publish(&self.policy()) {
                    return Err(McpToolError::draft_policy_enforced(
                        "Cannot mutate globals while draft-only policy is active or caller lacks 'mcp:publish' scope (globals render live immediately).",
                    ));
                }

                let handle = params.handle.trim();
                validate_safe_snake_handle("global", "handle", handle)?;

                let graph = self.content_store().load();
                let site = resolve_site_handle(&graph, params.site.as_deref())?;
                let existing = graph.globals.get(&(site.clone(), handle.to_owned()));
                let before_hash = existing.map(|g| g.content_hash.clone());

                let blueprint_key = params
                    .blueprint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| existing.map(|g| g.blueprint.clone()))
                    .unwrap_or_else(|| format!("globals/{handle}"));

                let mut data = IndexMap::with_capacity(params.data.len());
                for (k, v) in params.data {
                    let fv = FieldValue::from_json_value(&v).map_err(|err| {
                        McpToolError::blueprint_validation_failed(
                            format!("Invalid JSON value for global field '{k}': {err}"),
                            vec![],
                            Some(format!("stoke://blueprints/{blueprint_key}/schema.json")),
                        )
                    })?;
                    data.insert(k, fv);
                }

                let global = GlobalSet {
                    handle: handle.to_owned(),
                    site: site.clone(),
                    title: params
                        .title
                        .clone()
                        .or_else(|| existing.and_then(|g| g.title.clone())),
                    blueprint: blueprint_key.clone(),
                    updated_at: Utc::now(),
                    data,
                    source_path: Default::default(),
                    content_hash: String::new(),
                };

                let saved = self
                    .content_store()
                    .save_global(global, params.expected_etag.as_deref())
                    .await
                    .map_err(|err| map_store_error(err, Some(&blueprint_key)))?;

                let source_path = posix_path(&saved.source_path);
                ToolOutcome::json(&json!({
                    "handle": saved.handle,
                    "site": saved.site,
                    "source_path": source_path,
                    "etag": saved.content_hash,
                }))
                .map(|o| {
                    let changed = written_files(
                        existing.map(|g| (posix_path(&g.source_path), g.content_hash.as_str())),
                        &source_path,
                        Some(&saved.content_hash),
                    );
                    o.with_changed_files(changed)
                        .with_target_path(source_path)
                        .with_diff_summary(format!("Updated global '{handle}' ({site})"))
                        .with_before_hash(before_hash)
                        .with_after_hash(Some(saved.content_hash.clone()))
                })
            },
        )
        .await
    }

    #[tool(
        name = "upsert_navigation",
        description = "Validate and atomically update a hierarchical navigation tree YAML file, verifying every referenced entry ID and URL safety.",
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
        Parameters(params): Parameters<UpsertNavigationParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "upsert_navigation",
            McpScope::Write,
            move |caller| async move {
                if !caller.can_publish(&self.policy()) {
                    return Err(McpToolError::draft_policy_enforced(
                        "Cannot mutate navigations while draft-only policy is active or caller lacks 'mcp:publish' scope (navigations render live immediately).",
                    ));
                }

                let handle = params.handle.trim();
                validate_safe_snake_handle("navigation", "handle", handle)?;

                let graph = self.content_store().load();
                let site = resolve_site_handle(&graph, params.site.as_deref())?;
                let existing = graph.navigations.get(&(site.clone(), handle.to_owned()));
                let before_hash = existing.map(|n| n.content_hash.clone());

                let max_depth = params
                    .max_depth
                    .or_else(|| existing.and_then(|n| n.max_depth))
                    .map(|d| d.min(MAX_NAV_DEPTH));

                let mut nodes = Vec::with_capacity(params.tree.len());
                for (idx, raw_node) in params.tree.into_iter().enumerate() {
                    let path = format!("tree[{idx}]");
                    nodes.push(validate_and_convert_nav_node(
                        raw_node,
                        &graph,
                        &path,
                        1,
                        max_depth.unwrap_or(MAX_NAV_DEPTH),
                    )?);
                }

                let nav = NavTree {
                    handle: handle.to_owned(),
                    site: site.clone(),
                    title: params
                        .title
                        .clone()
                        .or_else(|| existing.and_then(|n| n.title.clone())),
                    max_depth,
                    tree: nodes,
                    source_path: Default::default(),
                    content_hash: String::new(),
                };

                let saved = self
                    .content_store()
                    .save_navigation(nav, params.expected_etag.as_deref())
                    .await
                    .map_err(|err| map_store_error(err, None))?;

                let source_path = posix_path(&saved.source_path);
                let node_count = saved.node_count();
                ToolOutcome::json(&json!({
                    "handle": saved.handle,
                    "site": saved.site,
                    "node_count": node_count,
                    "source_path": source_path,
                    "etag": saved.content_hash,
                }))
                .map(|o| {
                    let changed = written_files(
                        existing.map(|n| (posix_path(&n.source_path), n.content_hash.as_str())),
                        &source_path,
                        Some(&saved.content_hash),
                    );
                    o.with_changed_files(changed)
                        .with_target_path(source_path)
                        .with_diff_summary(format!(
                            "Updated navigation '{handle}' ({site}, {node_count} nodes)"
                        ))
                        .with_before_hash(before_hash)
                        .with_after_hash(Some(saved.content_hash.clone()))
                })
            },
        )
        .await
    }
}

// =============================================================================
// Helpers
// =============================================================================

/// Statuses that put an entry on the site, now or at its scheduled time.
const fn is_or_goes_live(status: EntryStatus) -> bool {
    matches!(status, EntryStatus::Published | EntryStatus::Scheduled)
}

/// Refuses to `action` an entry that is published or scheduled, or that such an entry inherits from.
///
/// A schedule publishes whatever the entry holds at that time, and translations read the fields they
/// leave out from their origin, so either would put the caller's text live without anyone's approval.
fn require_unpublished(
    graph: &ContentGraph,
    entry_id: &str,
    action: &str,
) -> Result<(), McpToolError> {
    let (affected, reason) = if let Some(entry) = graph.entry(entry_id)
        && is_or_goes_live(entry.status)
    {
        (entry, "it")
    } else if let Some(translation) = graph
        .entries_by_id
        .values()
        .filter(|entry| is_or_goes_live(entry.status) && inherits_from(graph, entry, entry_id))
        .min_by(|a, b| a.id.cmp(&b.id))
    {
        (translation, "a translation that inherits from it")
    } else {
        return Ok(());
    };

    let state = if affected.status == EntryStatus::Scheduled {
        "scheduled to be published"
    } else {
        "published"
    };
    Err(McpToolError::draft_policy_enforced(format!(
        "Cannot {action} entry '{entry_id}': {reason} is {state}, and draft-only policy is active or caller lacks 'mcp:publish' scope. Nothing was changed."
    ))
    .with_details(vec![McpErrorDetail {
        field_path: "status".to_owned(),
        rule: "publish_required".to_owned(),
        expected: "An entry that isn't published or scheduled".to_owned(),
        actual: format!("{} is {state}", affected.id),
        fix_hint: format!(
            "Ask someone who can publish to make this change or to move '{}' back to draft first. To propose new text, save it as a draft under another slug.",
            affected.id
        ),
    }]))
}

fn inherits_from(graph: &ContentGraph, entry: &Entry, ancestor_id: &str) -> bool {
    let mut origin = entry.origin_id.as_deref();
    for _ in 0..MAX_LINEAGE_HOPS {
        match origin {
            Some(id) if id == ancestor_id => return true,
            Some(id) => origin = graph.entry(id).and_then(|parent| parent.origin_id.as_deref()),
            None => return false,
        }
    }
    false
}

fn normalize_template_path_hint(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches('/');
    let last_seg = trimmed.rsplit('/').next().unwrap_or(trimmed);
    if !trimmed.is_empty() && !last_seg.contains('.') {
        format!("{trimmed}.html")
    } else {
        trimmed.to_owned()
    }
}

fn split_blueprint_key(key: &str, collection_handle: &str) -> (String, String) {
    let normalized = key.trim().trim_matches('/');
    if let Some((ns, handle)) = normalized.rsplit_once('/') {
        (ns.to_owned(), handle.to_owned())
    } else if !normalized.is_empty() {
        (format!("collections/{collection_handle}"), normalized.to_owned())
    } else {
        (
            format!("collections/{collection_handle}"),
            collection_handle.to_owned(),
        )
    }
}

fn build_starter_collection_blueprint(namespace: &str, handle: &str, title: &str) -> Blueprint {
    let mut sections = IndexMap::new();
    sections.insert(
        "main".to_owned(),
        BlueprintSection {
            display: "Main".to_owned(),
            placement: SectionPlacement::Main,
            fields: vec![BlueprintFieldEntry::Inline(FieldDefinition {
                handle: "title".to_owned(),
                display: "Title".to_owned(),
                field_type: FieldType::Text,
                instructions: None,
                required: true,
                localizable: true,
                width: 100,
                default: None,
                validate: Vec::new(),
                show_when: None,
                hide_when: None,
                config: IndexMap::new(),
            })],
        },
    );

    Blueprint {
        handle: handle.to_owned(),
        namespace: namespace.to_owned(),
        title: title.to_owned(),
        description: None,
        icon: None,
        color: None,
        sections,
    }
}

fn normalize_and_validate_namespace(raw: &str) -> Result<String, McpToolError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || trimmed.contains('\0')
        || trimmed.contains(':')
    {
        return Err(McpToolError::path_traversal_blocked(format!(
            "Unsafe blueprint namespace '{trimmed}': must be a clean relative namespace without leading/trailing slashes or traversal segments."
        )));
    }

    let segments: Vec<&str> = trimmed.split('/').collect();
    for seg in &segments {
        validate_safe_snake_handle("namespace segment", "namespace", seg)?;
    }

    let valid_root = matches!(
        segments.as_slice(),
        ["blocks"]
            | ["fieldsets"]
            | ["globals"]
            | ["assets"]
            | ["collections", _]
            | ["taxonomies", _]
    );

    if !valid_root {
        return Err(McpToolError::blueprint_validation_failed(
            format!(
                "Unsupported blueprint namespace '{trimmed}'. Expected one of: 'collections/<handle>', 'taxonomies/<handle>', 'globals', 'assets', 'blocks', or 'fieldsets'."
            ),
            vec![McpErrorDetail {
                field_path: "namespace".to_owned(),
                rule: "namespace".to_owned(),
                expected: "collections/<handle> | taxonomies/<handle> | globals | assets | blocks | fieldsets"
                    .to_owned(),
                actual: trimmed.to_owned(),
                fix_hint: "Use e.g. 'collections/articles', 'globals', 'blocks', or 'fieldsets'."
                    .to_owned(),
            }],
            None,
        ));
    }

    Ok(segments.join("/"))
}

fn parse_blueprint_sections(
    params: &CreateBlueprintParams,
) -> Result<IndexMap<String, BlueprintSection>, McpToolError> {
    let raw_sections = params.sections.as_ref().ok_or_else(|| {
        McpToolError::blueprint_validation_failed(
            "Blueprint 'sections' object is required for non-fieldset schemas.",
            vec![McpErrorDetail {
                field_path: "sections".to_owned(),
                rule: "required".to_owned(),
                expected: "Mapping of section handle -> { display, placement?, fields: [...] }"
                    .to_owned(),
                actual: "null".to_owned(),
                fix_hint: "Provide at least one section, e.g. { \"main\": { \"display\": \"Main\", \"fields\": [...] } }."
                    .to_owned(),
            }],
            None,
        )
    })?;

    if raw_sections.is_empty() {
        return Err(McpToolError::blueprint_validation_failed(
            "Blueprint 'sections' must contain at least one section.",
            vec![],
            None,
        ));
    }

    let mut sections = IndexMap::with_capacity(raw_sections.len());
    for (sec_handle, sec_val) in raw_sections {
        validate_safe_snake_handle("section", &format!("sections.{sec_handle}"), sec_handle)?;
        let section: BlueprintSection = serde_json::from_value(sec_val.clone()).map_err(|err| {
            McpToolError::blueprint_validation_failed(
                format!("Invalid section definition for '{sec_handle}': {err}"),
                vec![McpErrorDetail {
                    field_path: format!("sections.{sec_handle}"),
                    rule: "blueprint_schema".to_owned(),
                    expected: "{ display: string, placement?: 'main'|'sidebar', fields: [...] }"
                        .to_owned(),
                    actual: sec_val.to_string(),
                    fix_hint: "Check field keys ('handle', 'display', 'type') or fieldset '{ \"import\": \"...\" }' syntax."
                        .to_owned(),
                }],
                None,
            )
        })?;
        sections.insert(sec_handle.clone(), section);
    }

    Ok(sections)
}

fn parse_fieldset_fields(
    params: &CreateBlueprintParams,
) -> Result<Vec<BlueprintFieldEntry>, McpToolError> {
    if let Some(raw_fields) = &params.fields {
        let mut out = Vec::with_capacity(raw_fields.len());
        for (idx, val) in raw_fields.iter().enumerate() {
            let entry: BlueprintFieldEntry = serde_json::from_value(val.clone()).map_err(|err| {
                McpToolError::blueprint_validation_failed(
                    format!("Invalid fieldset field at index {idx}: {err}"),
                    vec![McpErrorDetail {
                        field_path: format!("fields[{idx}]"),
                        rule: "blueprint_schema".to_owned(),
                        expected: "Inline field definition or { import, prefix? }".to_owned(),
                        actual: val.to_string(),
                        fix_hint: "Check field definition keys ('handle', 'display', 'type')."
                            .to_owned(),
                    }],
                    None,
                )
            })?;
            out.push(entry);
        }
        return Ok(out);
    }

    if params.sections.is_some() {
        let sections = parse_blueprint_sections(params)?;
        let flattened = sections
            .into_values()
            .flat_map(|s| s.fields.into_iter())
            .collect();
        return Ok(flattened);
    }

    Err(McpToolError::blueprint_validation_failed(
        "Fieldset creation requires either 'fields' or 'sections'.",
        vec![],
        None,
    ))
}

fn validate_and_convert_nav_node(
    node: NavNodeInput,
    graph: &ContentGraph,
    path: &str,
    depth: usize,
    max_depth: usize,
) -> Result<NavNode, McpToolError> {
    if depth > max_depth {
        return Err(McpToolError::blueprint_validation_failed(
            format!("Navigation node at '{path}' exceeds maximum nesting depth ({max_depth})."),
            vec![McpErrorDetail {
                field_path: path.to_owned(),
                rule: "max_depth".to_owned(),
                expected: format!("Nesting depth <= {max_depth}"),
                actual: depth.to_string(),
                fix_hint: "Flatten nested navigation children or raise 'max_depth'.".to_owned(),
            }],
            None,
        ));
    }

    let title = node.title.trim().to_owned();
    if title.is_empty() {
        return Err(McpToolError::blueprint_validation_failed(
            format!("Navigation node at '{path}' has an empty title."),
            vec![McpErrorDetail {
                field_path: format!("{path}.title"),
                rule: "required".to_owned(),
                expected: "Non-empty string label".to_owned(),
                actual: "<empty>".to_owned(),
                fix_hint: "Provide a non-empty 'title' for every navigation item.".to_owned(),
            }],
            None,
        ));
    }

    let entry_id = node
        .entry_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref eid) = entry_id
        && graph.entry(eid).is_none()
    {
        return Err(McpToolError::broken_reference(format!(
            "Navigation node '{title}' ({path}) references missing entry_id '{eid}'."
        ))
        .with_details(vec![McpErrorDetail {
            field_path: format!("{path}.entry_id"),
            rule: "broken_reference".to_owned(),
            expected: "Existing entry ID in content graph".to_owned(),
            actual: eid.clone(),
            fix_hint: "Use query_entries to find a valid entry ID or specify a 'url' instead."
                .to_owned(),
        }]));
    }

    let url = node
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref u) = url
        && !is_safe_nav_url(u)
    {
        return Err(McpToolError::blueprint_validation_failed(
            format!("Navigation node '{title}' ({path}) contains an invalid or unsafe URL '{u}'."),
            vec![McpErrorDetail {
                field_path: format!("{path}.url"),
                rule: "url".to_owned(),
                expected: "Safe relative '/path', '#anchor', 'https://', 'http://', 'mailto:', or 'tel:' URL".to_owned(),
                actual: u.clone(),
                fix_hint: "Use a relative '/path' or an 'https://' URL.".to_owned(),
            }],
            None,
        ));
    }

    let mut data = IndexMap::with_capacity(node.data.len());
    for (k, v) in node.data {
        let fv = FieldValue::from_json_value(&v).map_err(|err| {
            McpToolError::blueprint_validation_failed(
                format!("Invalid metadata value on '{path}.data.{k}': {err}"),
                vec![],
                None,
            )
        })?;
        data.insert(k, fv);
    }

    let mut children = Vec::with_capacity(node.children.len());
    for (idx, child) in node.children.into_iter().enumerate() {
        let child_path = format!("{path}.children[{idx}]");
        children.push(validate_and_convert_nav_node(
            child,
            graph,
            &child_path,
            depth + 1,
            max_depth,
        )?);
    }

    Ok(NavNode {
        id: node.id,
        title,
        entry_id,
        url,
        target: node.target,
        data,
        children,
    })
}

fn is_safe_nav_url(url: &str) -> bool {
    if url.chars().any(char::is_control) {
        return false;
    }
    if url.starts_with('/') && !url.starts_with("//") {
        return true;
    }
    if url.starts_with('#') {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://")
        || lower.starts_with("http://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
}

async fn read_file_blake3(root: &std::path::Path, rel: &str) -> Option<String> {
    const MAX_HASH_BYTES: u64 = 4 * 1024 * 1024;
    let safe = SafePath::resolve(root, rel).ok()?;
    let path = safe.as_path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let meta = std::fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_HASH_BYTES {
            return None;
        }
        let bytes = std::fs::read(&path).ok()?;
        Some(blake3::hash(&bytes).to_hex().to_string())
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use stoke_core::schema::{AesopNode, FieldValue};

    use crate::auth::{McpCallerContext, McpPolicy};
    use crate::error::{
        BLUEPRINT_VALIDATION_FAILED, BROKEN_REFERENCE, CONFLICT_ETAG_MISMATCH,
        DRAFT_POLICY_ENFORCED, PATH_TRAVERSAL_BLOCKED, UNAUTHORIZED_SCOPE,
    };
    use crate::tools::test_support::{
        FixtureWorkspace, build_rich_fixture, call_tool_via_mcp, write_fixture_file,
    };

    #[tokio::test]
    async fn create_collection_and_create_blueprint_persist_and_reload_store() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, col) = call_tool_via_mcp(
            fx.server.clone(),
            "create_collection",
            json!({
                "handle": "case_studies",
                "title": "Case Studies",
                "route": "/work/{slug}",
                "structured": true
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {col}");
        assert_eq!(col["handle"], "case_studies");
        assert_eq!(
            col["config_path"],
            "content/collections/case_studies/collection.yaml"
        );
        assert_eq!(
            col["tree_path"],
            "content/trees/collections/case_studies.yaml"
        );
        assert!(fx.server.content_store().load().collections.contains_key("case_studies"));

        // Create a custom blueprint (blocks overwrite when overwrite=false).
        let bp_args = json!({
            "namespace": "collections/case_studies",
            "handle": "case_study",
            "title": "Case Study",
            "sections": {
                "main": {
                    "display": "Main",
                    "fields": [
                        { "handle": "title", "display": "Title", "type": "text", "required": true },
                        { "handle": "client", "display": "Client", "type": "text", "required": true }
                    ]
                }
            }
        });
        let (is_err, bp) =
            call_tool_via_mcp(fx.server.clone(), "create_blueprint", bp_args.clone()).await;
        assert!(!is_err, "unexpected error: {bp}");
        assert_eq!(bp["key"], "collections/case_studies/case_study");
        assert_eq!(
            bp["compiled_json_schema"]["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );

        // Second call without overwrite=true returns CONFLICT_ETAG_MISMATCH.
        let (is_err, dup) =
            call_tool_via_mcp(fx.server.clone(), "create_blueprint", bp_args).await;
        assert!(is_err);
        assert_eq!(dup["error"]["code"], CONFLICT_ETAG_MISMATCH);

        // Traversal attempt in namespace is blocked.
        let (is_err, trav) = call_tool_via_mcp(
            fx.server.clone(),
            "create_blueprint",
            json!({
                "namespace": "../escape",
                "handle": "bad",
                "title": "Bad",
                "sections": {}
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(trav["error"]["code"], PATH_TRAVERSAL_BLOCKED);

        // Fieldset creation works seamlessly.
        let (is_err, fs_resp) = call_tool_via_mcp(
            fx.server.clone(),
            "create_blueprint",
            json!({
                "namespace": "fieldsets",
                "handle": "cta",
                "title": "CTA",
                "icon": "megaphone",
                "fields": [
                    { "handle": "label", "display": "Label", "type": "text", "required": true }
                ]
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {fs_resp}");
        assert_eq!(fs_resp["key"], "fieldsets/cta");
        let graph = fx.server.content_store().load();
        assert_eq!(graph.fieldsets["cta"].icon.as_deref(), Some("megaphone"));
    }

    #[tokio::test]
    async fn upsert_entry_converts_markdown_aesop_returns_self_healing_errors_and_enforces_etag() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Invalid URL triggers structured BLUEPRINT_VALIDATION_FAILED with schema_resource.
        let (is_err, bad) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "bad-url-post",
                "status": "draft",
                "data": {
                    "title": "Bad URL",
                    "featured_url": "not-a-valid-url"
                }
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(bad["error"]["code"], BLUEPRINT_VALIDATION_FAILED);
        assert_eq!(
            bad["error"]["schema_resource"],
            "stoke://blueprints/collections/articles/article/schema.json"
        );
        assert!(!bad["error"]["details"].as_array().unwrap().is_empty());

        // Valid entry with convenience Markdown on `rich_body` (Aesop field) converts into Vec<AesopNode>.
        let (is_err, created) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "markdown-aesop-post",
                "status": "published",
                "data": {
                    "title": "Markdown Aesop Post",
                    "featured_url": "https://example.com/post",
                    "rich_body": "## Overview\n\nHello **Stoke** Aesop!\n\n```rust\nfn main() {}\n```"
                },
                "body_markdown": "Trailing body."
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {created}");
        assert_eq!(created["status"], "published");
        assert_eq!(created["policy_downgraded_to_draft"], false);
        let id = created["id"].as_str().unwrap().to_owned();
        let etag = created["etag"].as_str().unwrap().to_owned();

        // Confirm stored Aesop field is genuinely Vec<AesopNode::Prose>.
        let graph = fx.server.content_store().load();
        let stored = graph.entry(&id).expect("stored entry");
        match stored.data.get("rich_body") {
            Some(FieldValue::Aesop(nodes)) => {
                assert_eq!(nodes.len(), 3, "expected heading + paragraph + codeBlock");
                assert!(matches!(&nodes[0], AesopNode::Prose { node } if node["type"] == "heading"));
                assert!(matches!(&nodes[1], AesopNode::Prose { node } if node["type"] == "paragraph"));
                assert!(matches!(&nodes[2], AesopNode::Prose { node } if node["type"] == "codeBlock"));
            }
            other => panic!("expected FieldValue::Aesop, got {other:?}"),
        }

        // Stale ETag is rejected with CONFLICT_ETAG_MISMATCH.
        let (is_err, stale) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "id": id,
                "collection": "articles",
                "slug": "markdown-aesop-post",
                "status": "published",
                "expected_etag": "0000000000000000",
                "data": { "title": "Stale Update" }
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(stale["error"]["code"], CONFLICT_ETAG_MISMATCH);

        // Matching ETag succeeds cleanly.
        let (is_err, updated) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "id": id,
                "collection": "articles",
                "slug": "markdown-aesop-post",
                "status": "published",
                "expected_etag": etag,
                "data": { "title": "Updated Title" }
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {updated}");
        assert_ne!(updated["etag"], etag);

        let audit_records = fx.audit_sink.snapshot();
        assert_eq!(audit_records.len(), 4);
        assert_eq!(audit_records[0].outcome, "error");
        assert_eq!(audit_records[1].outcome, "ok");
        assert_eq!(audit_records[2].outcome, "error");
        assert_eq!(audit_records[3].outcome, "ok");
        assert_eq!(audit_records[3].before_hash.as_deref(), Some(etag.as_str()));
        assert_eq!(
            audit_records[3].after_hash.as_deref(),
            updated["etag"].as_str()
        );
    }

    #[tokio::test]
    async fn draft_only_policy_downgrades_publish_records_review_and_guards_live_writes() {
        let fx = build_rich_fixture(McpPolicy {
            read_only: false,
            draft_only_policy: true,
        })
        .await;

        let (is_err, created) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "ai-draft-post",
                "status": "published",
                "data": { "title": "AI Post" }
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {created}");
        assert_eq!(created["status"], "in_review");
        assert_eq!(created["policy_downgraded_to_draft"], true);
        assert_eq!(created["editorial_review_id"], 1);

        let reviews = fx.review_sink.snapshot();
        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].collection, "articles");
        assert_eq!(reviews[0].entry_id, created["id"].as_str().unwrap());

        // Updating or unpublishing an existing live published entry is blocked under draft-only policy.
        let (is_err, upd_pub) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "id": "art_hello",
                "collection": "articles",
                "slug": "hello-stoke",
                "status": "draft",
                "data": { "title": "Attempted Unpublish" }
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(upd_pub["error"]["code"], DRAFT_POLICY_ENFORCED);
        assert_eq!(
            fx.server
                .content_store()
                .load()
                .entry("art_hello")
                .unwrap()
                .status,
            stoke_core::schema::EntryStatus::Published
        );

        // Deleting a published entry is blocked under draft-only policy.
        let (is_err, del_pub) = call_tool_via_mcp(
            fx.server.clone(),
            "delete_entry",
            json!({ "id": "art_hello" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(del_pub["error"]["code"], DRAFT_POLICY_ENFORCED);

        // Deleting a draft entry IS allowed under draft-only policy.
        let (is_err, del_draft) = call_tool_via_mcp(
            fx.server.clone(),
            "delete_entry",
            json!({ "id": "art_draft" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {del_draft}");
        assert_eq!(del_draft["deleted_id"], "art_draft");

        // Globals & navigation mutations are blocked under draft-only policy.
        let (is_err, g_err) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_global",
            json!({ "handle": "site", "data": { "site_name": "Blocked" } }),
        )
        .await;
        assert!(is_err);
        assert_eq!(g_err["error"]["code"], DRAFT_POLICY_ENFORCED);

        let (is_err, nav_err) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_navigation",
            json!({ "handle": "main", "tree": [{ "title": "Home", "url": "/" }] }),
        )
        .await;
        assert!(is_err);
        assert_eq!(nav_err["error"]["code"], DRAFT_POLICY_ENFORCED);
    }

    #[tokio::test]
    async fn delete_entry_enforces_backlink_guard_unless_force_is_true() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // `page_about` is referenced by both `art_hello` and `navigation:default/main`.
        let (is_err, blocked) = call_tool_via_mcp(
            fx.server.clone(),
            "delete_entry",
            json!({ "id": "page_about" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(blocked["error"]["code"], BROKEN_REFERENCE);
        assert!(blocked["error"]["message"].as_str().unwrap().contains("art_hello"));

        // `force: true` deletes it and returns the broken_backlinks list.
        let (is_err, forced) = call_tool_via_mcp(
            fx.server.clone(),
            "delete_entry",
            json!({ "id": "page_about", "force": true }),
        )
        .await;
        assert!(!is_err, "unexpected error: {forced}");
        assert_eq!(forced["deleted_id"], "page_about");
        assert!(
            forced["broken_backlinks"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b == "art_hello")
        );
        assert!(fx.server.content_store().load().entry("page_about").is_none());
    }

    #[tokio::test]
    async fn upsert_entry_unchanged_round_trip_produces_zero_byte_diff() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let entry_path = fx.dir.path().join("content/collections/articles/hello-stoke.md");
        let bytes_before = std::fs::read(&entry_path).expect("read original article");

        let (is_err, fetched) = call_tool_via_mcp(
            fx.server.clone(),
            "get_entry",
            json!({ "id": "art_hello" }),
        )
        .await;
        assert!(!is_err, "get_entry failed: {fetched}");
        let entry = &fetched["entry"];

        let (is_err, saved) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_entry",
            json!({
                "id": entry["id"],
                "collection": entry["collection"],
                "blueprint": entry["blueprint"],
                "site": entry["site"],
                "slug": entry["slug"],
                "status": entry["status"],
                "published_at": entry["published_at"],
                "data": entry["data"],
                "body_markdown": entry["body_markdown"],
                "expected_etag": entry["etag"],
            }),
        )
        .await;
        assert!(!is_err, "upsert_entry failed: {saved}");
        assert_eq!(
            saved["etag"], entry["etag"],
            "no-op upsert_entry must preserve exact ETag"
        );

        let bytes_after = std::fs::read(&entry_path).expect("read article after no-op upsert");
        assert_eq!(
            String::from_utf8_lossy(&bytes_after),
            String::from_utf8_lossy(&bytes_before),
            "unchanged MCP upsert_entry must produce a zero-byte diff (no added updated_by or date re-quoting)"
        );
    }

    #[tokio::test]
    async fn content_the_loader_could_not_read_back_is_refused() {
        let fx = build_rich_fixture(McpPolicy::default()).await;
        let generation = fx.server.content_store().load().generation;
        let text = "a".repeat(1024 * 1024 + 1);
        for (tool, arguments, field) in [
            (
                "upsert_global",
                json!({ "handle": "site", "data": { "site_name": "Studio", "tagline": text } }),
                "data.tagline",
            ),
            (
                "upsert_navigation",
                json!({ "handle": "main", "tree": [{ "title": text, "url": "/" }] }),
                "tree",
            ),
        ] {
            let (is_err, reply) = call_tool_via_mcp(fx.server.clone(), tool, arguments).await;
            assert!(is_err, "{tool}");
            let error = &reply["error"];
            assert_eq!(error["code"], BLUEPRINT_VALIDATION_FAILED);
            assert_eq!(
                error["message"],
                "Nothing was saved. This is larger than the 1 MB a content file can hold."
            );
            assert_eq!(error["details"][0]["field_path"], field);
        }
        assert_eq!(fx.server.content_store().load().generation, generation);
        fx.server.content_store().reload_full().await.expect("the project still loads");
    }

    #[tokio::test]
    async fn upsert_global_and_navigation_validate_and_persist() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, global) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_global",
            json!({
                "handle": "site",
                "data": {
                    "site_name": "Updated Studio",
                    "tagline": "Built with MCP"
                }
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {global}");
        assert_eq!(global["handle"], "site");
        assert!(global["etag"].as_str().is_some());

        // Broken nav entry_id returns BROKEN_REFERENCE.
        let (is_err, bad_nav) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_navigation",
            json!({
                "handle": "main",
                "tree": [{ "title": "Ghost", "entry_id": "missing_entry" }]
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(bad_nav["error"]["code"], BROKEN_REFERENCE);

        // Unsafe javascript: URL is rejected.
        let (is_err, xss_nav) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_navigation",
            json!({
                "handle": "main",
                "tree": [{ "title": "XSS", "url": "javascript:alert(1)" }]
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(xss_nav["error"]["code"], BLUEPRINT_VALIDATION_FAILED);

        // Valid navigation persists and reloads.
        let (is_err, ok_nav) = call_tool_via_mcp(
            fx.server.clone(),
            "upsert_navigation",
            json!({
                "handle": "main",
                "title": "Primary Nav",
                "tree": [
                    { "title": "About", "entry_id": "page_about" },
                    { "title": "Docs", "url": "https://example.com/docs" }
                ]
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {ok_nav}");
        assert_eq!(ok_nav["node_count"], 2);
    }

    #[tokio::test]
    async fn missing_mcp_publish_scope_without_global_draft_policy_still_downgrades() {
        let fx = build_rich_fixture(McpPolicy::default()).await;
        let writer_only = McpCallerContext::from_token(
            7,
            Some(3),
            "mcp_token:7",
            vec!["mcp:read".to_owned(), "mcp:write".to_owned()],
            false,
        );
        let server = fx.server.clone().with_default_caller(writer_only);

        let (is_err, resp) = call_tool_via_mcp(
            server.clone(),
            "upsert_entry",
            json!({
                "collection": "articles",
                "slug": "token-writer-post",
                "status": "published",
                "data": { "title": "Writer Only" }
            }),
        )
        .await;
        assert!(!is_err, "unexpected error: {resp}");
        assert_eq!(resp["status"], "in_review");
        assert_eq!(resp["policy_downgraded_to_draft"], true);
        assert_eq!(fx.review_sink.snapshot()[0].author_id, Some(3));

        // Path traversal in collection template / default_blueprint must fail before touching disk.
        let (is_err, bad_tpl) = call_tool_via_mcp(
            fx.server.clone(),
            "create_collection",
            json!({
                "handle": "evil_tpl",
                "title": "Evil Template",
                "template": "../outside.html"
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(bad_tpl["error"]["code"], PATH_TRAVERSAL_BLOCKED);
        assert!(
            !fx.dir
                .path()
                .join("content/collections/evil_tpl/collection.yaml")
                .exists()
        );

        let (is_err, bad_bp) = call_tool_via_mcp(
            fx.server.clone(),
            "create_collection",
            json!({
                "handle": "evil_bp",
                "title": "Evil Blueprint",
                "default_blueprint": "../../etc/passwd"
            }),
        )
        .await;
        assert!(is_err);
        assert_eq!(bad_bp["error"]["code"], PATH_TRAVERSAL_BLOCKED);
        assert!(
            !fx.dir
                .path()
                .join("content/collections/evil_bp/collection.yaml")
                .exists()
        );

        // Schema tool blocked for writer-only caller lacking `mcp:schema`.
        let (is_err, denied) = call_tool_via_mcp(
            server,
            "create_collection",
            json!({ "handle": "denied_col", "title": "Denied" }),
        )
        .await;
        assert!(is_err);
        assert_eq!(denied["error"]["code"], UNAUTHORIZED_SCOPE);
    }

    /// The rich fixture with a scheduled article and, on a second site, translations of a draft and
    /// of the scheduled article.
    async fn scheduled_fixture(
        policy: McpPolicy,
        translation_status: &str,
    ) -> FixtureWorkspace {
        let fx = build_rich_fixture(policy).await;
        let write = |rel: &str, text: &str| write_fixture_file(fx.dir.path(), rel, text);
        let config = std::fs::read_to_string(fx.dir.path().join("config/stoke.yaml")).unwrap();
        write(
            "config/stoke.yaml",
            &config.replace(
                "    default: true\n",
                "    default: true\n  - handle: fr\n    name: French\n    locale: fr\n    url_prefix: /fr\n    url: https://example.com\n",
            ),
        );
        write(
            "content/collections/articles/launch.md",
            "---\nid: art_launch\nblueprint: collections/articles/article\nslug: launch\nstatus: scheduled\npublished_at: 2099-01-01T10:00:00Z\ntitle: Launch\nsummary: Approved\n---\n\nLaunch day.\n",
        );
        write(
            "content/collections/articles/fr/feuille.md",
            &format!(
                "---\nid: art_fr\nblueprint: collections/articles/article\nslug: feuille\nstatus: {translation_status}\norigin_id: art_draft\ntitle: Feuille de route\n---\n"
            ),
        );
        fx.server.content_store().reload_full().await.expect("reload fixture");
        fx
    }

    fn article_files(fx: &FixtureWorkspace) -> Vec<String> {
        ["launch.md", "draft-roadmap.md", "fr/feuille.md"]
            .iter()
            .map(|name| {
                let path = fx.dir.path().join("content/collections/articles").join(name);
                std::fs::read_to_string(path).expect("read article")
            })
            .collect()
    }

    #[tokio::test]
    async fn callers_without_publish_rights_cannot_change_scheduled_entries() {
        let draft_only = McpPolicy {
            read_only: false,
            draft_only_policy: true,
        };
        let writer = McpCallerContext::from_token(
            7,
            None,
            "mcp_token:7",
            vec!["mcp:read".to_owned(), "mcp:write".to_owned()],
            false,
        );
        for (policy, caller, translation) in [
            (draft_only, None, "scheduled"),
            (McpPolicy::default(), Some(writer), "scheduled"),
            (draft_only, None, "published"),
        ] {
            let fx = scheduled_fixture(policy, translation).await;
            let server = match caller {
                Some(caller) => fx.server.clone().with_default_caller(caller),
                None => fx.server.clone(),
            };
            let before = article_files(&fx);
            let edit = json!({
                "collection": "articles", "slug": "launch", "status": "scheduled",
                "data": { "title": "Hijacked" }
            });
            let with = |key: &str, value: &str| {
                let mut args = edit.clone();
                args[key] = json!(value);
                args
            };
            let mut renamed = with("id", "art_launch");
            renamed["slug"] = json!("moved");
            // `art_fr` is live or scheduled and reads its missing fields from the draft `art_draft`.
            let origin = json!({
                "id": "art_draft", "collection": "articles", "slug": "draft-roadmap",
                "data": { "title": "Draft Roadmap", "summary": "Hijacked" }
            });
            for (tool, args) in [
                ("upsert_entry", edit.clone()),
                ("upsert_entry", with("id", "art_launch")),
                ("upsert_entry", with("status", "draft")),
                ("upsert_entry", with("origin_id", "art_hello")),
                ("upsert_entry", renamed),
                ("upsert_entry", origin),
                ("delete_entry", json!({ "id": "art_launch", "force": true })),
                ("delete_entry", json!({ "id": "art_draft", "force": true })),
            ] {
                let (is_err, resp) = call_tool_via_mcp(server.clone(), tool, args.clone()).await;
                assert!(is_err, "{tool} {args} went through: {resp}");
                assert_eq!(resp["error"]["code"], DRAFT_POLICY_ENFORCED, "{resp}");
                let hint = resp["error"]["details"][0]["fix_hint"].as_str().unwrap();
                assert!(hint.contains("back to draft"), "{resp}");
            }
            assert_eq!(article_files(&fx), before);
        }
    }

    #[tokio::test]
    async fn publish_rights_and_plain_drafts_are_unaffected_by_the_schedule_guard() {
        // With publish rights, scheduled entries and origins of scheduled translations stay editable.
        let fx = scheduled_fixture(McpPolicy::default(), "scheduled").await;
        for (id, slug, status) in [
            ("art_launch", "launch", "scheduled"),
            ("art_draft", "draft-roadmap", "draft"),
        ] {
            let args = json!({
                "id": id, "collection": "articles", "slug": slug, "status": status,
                "data": { "title": "Edited" }
            });
            let (is_err, resp) = call_tool_via_mcp(fx.server.clone(), "upsert_entry", args).await;
            assert!(!is_err, "unexpected error: {resp}");
            let args = json!({ "id": id, "force": true });
            let (is_err, resp) = call_tool_via_mcp(fx.server.clone(), "delete_entry", args).await;
            assert!(!is_err, "unexpected error: {resp}");
        }

        // Without them, a draft whose translation is a draft too can still be edited and deleted.
        let policy = McpPolicy {
            read_only: false,
            draft_only_policy: true,
        };
        let fx = scheduled_fixture(policy, "draft").await;
        let args = json!({
            "id": "art_draft", "collection": "articles", "slug": "draft-roadmap",
            "data": { "title": "Edited" }
        });
        let (is_err, resp) = call_tool_via_mcp(fx.server.clone(), "upsert_entry", args).await;
        assert!(!is_err, "unexpected error: {resp}");
        let args = json!({ "id": "art_draft", "force": true });
        let (is_err, resp) = call_tool_via_mcp(fx.server.clone(), "delete_entry", args).await;
        assert!(!is_err, "unexpected error: {resp}");
    }

    #[tokio::test]
    async fn scheduled_requests_without_publish_rights_go_to_review() {
        let policy = McpPolicy {
            read_only: false,
            draft_only_policy: true,
        };
        let fx = scheduled_fixture(policy, "draft").await;
        for (n, slug) in ["brand-new", "draft-roadmap"].into_iter().enumerate() {
            let args = json!({
                "collection": "articles", "slug": slug, "status": "scheduled",
                "published_at": "2099-01-01T10:00:00Z", "data": { "title": "Agent text" }
            });
            let (is_err, resp) = call_tool_via_mcp(fx.server.clone(), "upsert_entry", args).await;
            assert!(!is_err, "unexpected error: {resp}");
            assert_eq!(resp["status"], "in_review");
            assert_eq!(resp["policy_downgraded_to_draft"], true);
            assert!(resp["warnings"][0].as_str().unwrap().contains("'scheduled'"), "{resp}");
            let reviews = fx.review_sink.snapshot();
            assert_eq!(reviews.len(), n + 1);
            assert_eq!(reviews[n].entry_id, resp["id"].as_str().unwrap());
            assert!(reviews[n].notes.as_deref().unwrap().contains("'scheduled'"));
        }

        let fx = scheduled_fixture(McpPolicy::default(), "draft").await;
        let args = json!({
            "collection": "articles", "slug": "brand-new", "status": "scheduled",
            "published_at": "2099-01-01T10:00:00Z", "data": { "title": "Planned" }
        });
        let (is_err, resp) = call_tool_via_mcp(fx.server.clone(), "upsert_entry", args).await;
        assert!(!is_err, "unexpected error: {resp}");
        assert_eq!(resp["status"], "scheduled");
        assert_eq!(resp["policy_downgraded_to_draft"], false);
    }
}
