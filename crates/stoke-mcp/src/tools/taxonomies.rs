//! Taxonomy and term MCP tools.
//!
//! - `query_terms`, `get_term` (`mcp:read`)
//! - `create_taxonomy` (`mcp:schema`), `delete_taxonomy` (`mcp:schema` + publish guard)
//! - `upsert_term`, `delete_term` (`mcp:write` + publish guard)
//!
//! The rules (slugs, routes, links to collections, usage guards) live in `stoke_core::store`, shared
//! with the Control Panel. These tools add scopes, policy, audit records and structured errors.

use std::cmp::Ordering;
use std::collections::BTreeSet;

use indexmap::IndexMap;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::models::{TaxonomyConfig, Term};
use stoke_core::schema::{CoercionOptions, FieldValue};
use stoke_core::store::{
    ContentGraph, CreateTermInput, DeleteTermsInput, GlobalTermRef, SaveTaxonomyInput, SavedTerm,
    StoreError, TermHolderKind, UpdateTermInput,
};

use crate::auth::McpScope;
use crate::error::{McpErrorDetail, McpToolError};
use crate::server::StokeMcpServer;
use crate::tools::introspection::SortDirectionParam;
use crate::tools::{
    ChangedEntry, ToolOutcome, map_store_error, posix_path, reject_unsafe_path_segment,
    resolve_site_handle, summary_with_files,
};

/// Most references listed one by one in a `BROKEN_REFERENCE` error.
const MAX_REFERENCE_DETAILS: usize = 25;

/// The conveniences `upsert_entry` offers: Markdown for `aesop` fields and generated block IDs.
const AGENT_COERCION: CoercionOptions = CoercionOptions {
    generate_missing_block_ids: true,
    parse_markdown_aesop: true,
};

// =============================================================================
// Tool Parameter Types
// =============================================================================

/// Usage filter for `query_terms`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TermUsageParam {
    #[default]
    All,
    Used,
    Unused,
}

/// Sort column for `query_terms`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TermSortParam {
    #[default]
    Title,
    Slug,
    EntryCount,
    UpdatedAt,
}

/// Input parameters for `query_terms`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct QueryTermsParams {
    /// Taxonomy handle (e.g. `"tags"`).
    pub taxonomy: String,
    /// Site handle (default: the default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Text to find in term titles and slugs.
    #[serde(default)]
    pub search: Option<String>,
    /// Whether entries use the term (default: `"all"`).
    #[serde(default)]
    pub usage: TermUsageParam,
    /// Sort column (default: `"title"`).
    #[serde(default)]
    pub sort_by: TermSortParam,
    /// Default: `"asc"` for title and slug, `"desc"` for the others.
    #[serde(default)]
    pub sort_dir: Option<SortDirectionParam>,
    /// Page size (`1..=100`, default: `25`).
    #[serde(default)]
    pub limit: Option<usize>,
    /// Zero-based offset.
    #[serde(default)]
    pub offset: Option<usize>,
}

/// Input parameters for `get_term`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct GetTermParams {
    /// Taxonomy handle (e.g. `"tags"`).
    pub taxonomy: String,
    /// Term slug (e.g. `"rust"`).
    pub slug: String,
    /// Site handle (default: the default site).
    #[serde(default)]
    pub site: Option<String>,
}

/// Input parameters for `create_taxonomy`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CreateTaxonomyParams {
    /// Handle (`^[a-z0-9_]+$`, e.g. `"industries"`). Can't be changed later.
    pub handle: String,
    /// Display title. Required for a new taxonomy.
    #[serde(default)]
    pub title: Option<String>,
    /// Route of term pages (tokens `{slug}`, `{taxonomy}`, `{site}`, `{id}`). An empty string resets it to `/{handle}/{slug}`.
    #[serde(default)]
    pub route: Option<String>,
    /// All collections that use this taxonomy. Others are unlinked, but keep their field and content.
    #[serde(default)]
    pub collections: Option<Vec<String>>,
    /// ETag the taxonomy must still have.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

/// Input parameters for `delete_taxonomy`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DeleteTaxonomyParams {
    /// Taxonomy handle.
    pub handle: String,
    /// ETag the taxonomy must still have.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

/// Input parameters for `upsert_term`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct UpsertTermParams {
    /// Taxonomy handle (e.g. `"tags"`).
    pub taxonomy: String,
    /// Term slug (lowercase, hyphenated). Updates the term with this slug, or creates it.
    pub slug: String,
    /// Site handle (default: the default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Display title. Required for a new term.
    #[serde(default)]
    pub title: Option<String>,
    /// Other Blueprint fields. `null` removes one.
    #[serde(default)]
    pub data: IndexMap<String, Value>,
    /// Renames the slug. Refused while entries use the term.
    #[serde(default)]
    pub new_slug: Option<String>,
    /// ETag the term must still have.
    #[serde(default)]
    pub expected_etag: Option<String>,
}

/// Input parameters for `delete_term`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct DeleteTermParams {
    /// Taxonomy handle (e.g. `"tags"`).
    pub taxonomy: String,
    /// Slug of the term to delete.
    pub slug: String,
    /// Site handle (default: the default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Delete even when entries use the term.
    #[serde(default)]
    pub force: bool,
    /// With `force`, also take the term out of those entries. Otherwise they keep a broken reference.
    #[serde(default)]
    pub remove_links: bool,
}

// =============================================================================
// Tool Router Implementation
// =============================================================================

#[tool_router(router = taxonomies_router, vis = "pub(crate)")]
impl StokeMcpServer {
    #[tool(
        name = "query_terms",
        description = "List and search a taxonomy's terms on one site, with the number of entries using each.",
        annotations(
            title = "Query Terms",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn query_terms(
        &self,
        Parameters(params): Parameters<QueryTermsParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(&context, "query_terms", McpScope::Read, move |_| async move {
            let graph = self.content_store().load();
            let handle = params.taxonomy.trim();
            find_taxonomy(&graph, handle)?;
            let site = resolve_site_handle(&graph, params.site.as_deref())?;
            let usage = graph.term_usage(handle);
            let needle = params
                .search
                .as_deref()
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty());

            let mut terms: Vec<(&Term, usize)> = graph
                .terms_by_id
                .values()
                .filter(|term| term.taxonomy == handle && term.site == site)
                .map(|term| (&**term, usage.get(&term.id).map_or(0, BTreeSet::len)))
                .filter(|(term, count)| {
                    let wanted = match params.usage {
                        TermUsageParam::All => true,
                        TermUsageParam::Used => *count > 0,
                        TermUsageParam::Unused => *count == 0,
                    };
                    wanted
                        && needle.as_ref().is_none_or(|text| {
                            term.title.to_lowercase().contains(text)
                                || term.slug.to_lowercase().contains(text)
                        })
                })
                .collect();

            let descending = match params.sort_dir {
                Some(dir) => dir == SortDirectionParam::Desc,
                None => matches!(
                    params.sort_by,
                    TermSortParam::EntryCount | TermSortParam::UpdatedAt
                ),
            };
            terms.sort_by(|(a, a_count), (b, b_count)| {
                let order = match params.sort_by {
                    TermSortParam::Title => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                    TermSortParam::Slug => Ordering::Equal,
                    TermSortParam::EntryCount => a_count.cmp(b_count),
                    TermSortParam::UpdatedAt => a.updated_at.cmp(&b.updated_at),
                };
                let by_slug = a.slug.cmp(&b.slug);
                if params.sort_by == TermSortParam::Slug {
                    return if descending { by_slug.reverse() } else { by_slug };
                }
                let order = if descending { order.reverse() } else { order };
                order.then(by_slug)
            });

            let total = terms.len();
            let limit = params.limit.unwrap_or(25).clamp(1, 100);
            let rows: Vec<Value> = terms
                .into_iter()
                .skip(params.offset.unwrap_or(0))
                .take(limit)
                .map(|(term, count)| term_summary(&graph, term, count))
                .collect();

            ToolOutcome::json(&json!({
                "taxonomy": handle,
                "taxonomy_etag": self.content_store().taxonomy_etag(handle),
                "site": site,
                "total": total,
                "terms": rows,
            }))
            .map(|o| o.with_target_path(format!("content/taxonomies/{handle}")))
        })
        .await
    }

    #[tool(
        name = "get_term",
        description = "Read a term's raw data, public URI, ETag, and the IDs of the entries that use it.",
        annotations(
            title = "Get Term",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn get_term(
        &self,
        Parameters(params): Parameters<GetTermParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(&context, "get_term", McpScope::Read, move |_| async move {
            let graph = self.content_store().load();
            let handle = params.taxonomy.trim();
            find_taxonomy(&graph, handle)?;
            let site = resolve_site_handle(&graph, params.site.as_deref())?;
            let term = find_term(&graph, handle, &site, params.slug.trim())?;
            let backlinks = entries_using(&graph, term);
            let other_uses = graph.globals_using_terms(std::slice::from_ref(&term.id));

            let data: serde_json::Map<String, Value> = term
                .data
                .iter()
                // Already in `slug`, and refused in the `data` of upsert_term.
                .filter(|(k, _)| *k != "slug")
                .map(|(k, v)| (k.clone(), serde_json::to_value(v).unwrap_or(Value::Null)))
                .collect();
            let mut term_json = term_summary(&graph, term, backlinks.len());
            term_json["taxonomy"] = json!(term.taxonomy);
            term_json["data"] = Value::Object(data);

            ToolOutcome::json(&json!({
                "term": term_json,
                "backlinks": backlinks,
                "other_uses": other_uses.iter().map(holder_name).collect::<Vec<_>>(),
                "slug_locked": !backlinks.is_empty() || !other_uses.is_empty(),
                "schema_resource": graph
                    .blueprint_for_term(term)
                    .map(|bp| format!("stoke://blueprints/{}/schema.json", bp.key())),
            }))
            .map(|o| o.with_target_path(posix_path(&term.source_path)))
        })
        .await
    }

    #[tool(
        name = "create_taxonomy",
        description = "Create or update a taxonomy and choose which collections use it. Linking one adds a terms field to its default Blueprint if needed. When updating, anything left out is kept.",
        annotations(
            title = "Create Taxonomy",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn create_taxonomy(
        &self,
        Parameters(params): Parameters<CreateTaxonomyParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "create_taxonomy",
            McpScope::Schema,
            move |_| async move {
                let handle = params.handle.trim().to_owned();
                reject_unsafe_path_segment("taxonomy handle", &handle)?;

                let create = !self
                    .content_store()
                    .load()
                    .taxonomies
                    .contains_key(&handle);
                if create && params.expected_etag.is_some() {
                    return Err(McpToolError::not_found(format!(
                        "Taxonomy '{handle}' doesn't exist, so there is no version matching expected_etag. Leave expected_etag out to create it."
                    )));
                }

                let config_rel = format!("content/taxonomies/{handle}/taxonomy.yaml");
                let before_hash = self.content_store().taxonomy_etag(&handle);
                let saved = self
                    .content_store()
                    .save_taxonomy(SaveTaxonomyInput {
                        handle: handle.clone(),
                        title: params.title.map(|title| title.trim().to_owned()),
                        route: params.route.map(|route| {
                            Some(route.trim().to_owned()).filter(|route| !route.is_empty())
                        }),
                        create,
                        ensure_fields: params.collections.is_some(),
                        // mcp:schema covers collections and Blueprints too.
                        may_edit_collections: true,
                        collections: params.collections.map(|handles| {
                            handles.iter().map(|h| h.trim().to_owned()).collect()
                        }),
                        expected_etag: params.expected_etag,
                    })
                    .await
                    .map_err(|err| {
                        let graph = self.content_store().load();
                        input_or_store_error(
                            err,
                            &format!("Taxonomy '{handle}' wasn't saved"),
                            None,
                            |detail| hint_unknown_collection(detail, &graph),
                        )
                    })?;

                let graph = self.content_store().load();
                let mut collections: Vec<&str> = graph
                    .collections
                    .values()
                    .filter(|col| col.taxonomies.contains(&handle))
                    .map(|col| col.handle.as_str())
                    .collect();
                collections.sort_unstable();

                let summary = match (create, saved.changed_files.is_empty()) {
                    (true, _) => format!("Created taxonomy '{handle}'"),
                    (false, true) => format!("Checked taxonomy '{handle}'"),
                    (false, false) => format!("Updated taxonomy '{handle}'"),
                };
                let summary = summary_with_files(&summary, &saved.changed_files);
                ToolOutcome::json(&json!({
                    "handle": handle,
                    "title": saved.config.title,
                    "route": saved.config.route,
                    "effective_route": saved
                        .config
                        .route
                        .clone()
                        .unwrap_or_else(|| format!("/{handle}/{{slug}}")),
                    "created": create,
                    "collections": collections,
                    "blueprint_fields_added": saved.fields_added,
                    "changed_files": saved.changed_files,
                    "config_path": config_rel,
                    "etag": saved.etag,
                }))
                .map(|o| {
                    o.with_target_path(config_rel)
                        .with_diff_summary(summary)
                        .with_changed_files(saved.changed_files)
                        .with_before_hash(before_hash)
                        .with_after_hash(Some(saved.etag.clone()))
                })
            },
        )
        .await
    }

    #[tool(
        name = "delete_taxonomy",
        description = "Delete a taxonomy and all its terms. Refused while entries use its terms or a Blueprint field targets it. Needs mcp:publish.",
        annotations(
            title = "Delete Taxonomy",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub async fn delete_taxonomy(
        &self,
        Parameters(params): Parameters<DeleteTaxonomyParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "delete_taxonomy",
            McpScope::Schema,
            move |caller| async move {
                if !caller.can_publish(&self.policy()) {
                    return Err(live_terms_error("delete taxonomies"));
                }
                let handle = params.handle.trim();
                let graph = self.content_store().load();
                find_taxonomy(&graph, handle)?;
                let deleted_terms = graph
                    .terms_by_id
                    .values()
                    .filter(|term| term.taxonomy == handle)
                    .count();
                let config_rel = format!("content/taxonomies/{handle}/taxonomy.yaml");
                let before_hash = self.content_store().taxonomy_etag(handle);

                let changed_files = self
                    .content_store()
                    .delete_taxonomy(handle, params.expected_etag.as_deref(), true)
                    .await
                    .map_err(|err| match err {
                        StoreError::InUse { .. } => {
                            taxonomy_in_use_error(&self.content_store().load(), handle)
                        }
                        other => map_store_error(other, None),
                    })?;

                ToolOutcome::json(&json!({
                    "deleted_handle": handle,
                    "deleted_terms": deleted_terms,
                    "changed_files": changed_files,
                }))
                .map(|o| {
                    o.with_target_path(config_rel)
                        .with_diff_summary(summary_with_files(
                            &format!("Deleted taxonomy '{handle}' and {deleted_terms} term(s)"),
                            &changed_files,
                        ))
                        .with_changed_files(changed_files)
                        .with_before_hash(before_hash)
                })
            },
        )
        .await
    }

    #[tool(
        name = "upsert_term",
        description = "Create or update a taxonomy term. When updating, fields left out are kept. Live at once, so it needs mcp:publish.",
        annotations(
            title = "Upsert Term",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn upsert_term(
        &self,
        Parameters(params): Parameters<UpsertTermParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "upsert_term",
            McpScope::Write,
            move |caller| async move {
                if !caller.can_publish(&self.policy()) {
                    return Err(live_terms_error("change terms"));
                }
                let taxonomy = params.taxonomy.trim();
                let slug = params.slug.trim();
                let graph = self.content_store().load();
                let config = find_taxonomy(&graph, taxonomy)?;
                let site = resolve_site_handle(&graph, params.site.as_deref())?;
                reject_unsafe_path_segment("term slug", slug)?;
                let new_slug = params
                    .new_slug
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != slug);
                if let Some(new_slug) = new_slug {
                    reject_unsafe_path_segment("term slug", new_slug)?;
                }

                let existing = graph.term_by_slug(taxonomy, &site, slug);
                let blueprint_key = match existing {
                    Some(term) => graph.blueprint_for_term(term),
                    None => graph.default_blueprint_for_taxonomy(config),
                }
                .map(|bp| bp.key());
                let mut data = term_data_from_json(params.data, blueprint_key.as_deref())?;
                let title = params.title.map(|title| title.trim().to_owned());
                let has_title = title.is_some();

                let result = match existing {
                    Some(_) => {
                        if let Some(title) = title {
                            data.insert("title".to_owned(), FieldValue::String(title));
                        }
                        self.content_store()
                            .update_term(UpdateTermInput {
                                taxonomy: taxonomy.to_owned(),
                                site: site.clone(),
                                current_slug: slug.to_owned(),
                                slug: new_slug.unwrap_or(slug).to_owned(),
                                data,
                                partial: true,
                                coercion_options: AGENT_COERCION,
                                expected_etag: params.expected_etag,
                            })
                            .await
                    }
                    None if new_slug.is_some() || params.expected_etag.is_some() => {
                        return Err(McpToolError::not_found(format!(
                            "Term '{slug}' doesn't exist in '{taxonomy}' (site '{site}'), so new_slug and expected_etag don't apply. Leave them out to create it, or find the term with query_terms."
                        )));
                    }
                    None => {
                        let title = title
                            .or_else(|| match data.get("title") {
                                Some(FieldValue::String(title)) => Some(title.trim().to_owned()),
                                _ => None,
                            })
                            .unwrap_or_default();
                        self.content_store()
                            .create_term(CreateTermInput {
                                taxonomy: taxonomy.to_owned(),
                                site: site.clone(),
                                slug: slug.to_owned(),
                                title,
                                data: Some(data),
                                coercion_options: AGENT_COERCION,
                            })
                            .await
                    }
                };
                let saved = result.map_err(|err| match err {
                    StoreError::AlreadyExists { id, .. } => {
                        let param = if new_slug.is_some() { "new_slug" } else { "slug" };
                        McpToolError::conflict_etag_mismatch(format!(
                            "Term '{id}' already exists. Choose another {param}, or update that term."
                        ))
                    }
                    other => input_or_store_error(
                        other,
                        &format!("Term '{slug}' in '{taxonomy}' wasn't saved"),
                        blueprint_key.as_deref(),
                        |detail| {
                            hint_missing_blueprint(detail, taxonomy, blueprint_key.is_some());
                            if new_slug.is_some() {
                                hint_new_slug(detail, slug);
                            }
                            if has_title && detail.field_path == "data.title" {
                                detail.field_path = "title".to_owned();
                            }
                        },
                    ),
                })?;

                let SavedTerm {
                    term: saved,
                    changed_files,
                } = saved;
                let before_hash = existing.map(|term| term.content_hash.clone());
                let changed = !changed_files.is_empty();
                let source_path = posix_path(&saved.source_path);
                let verb = match (existing.is_some(), changed) {
                    (false, _) => "Created",
                    (true, true) => "Updated",
                    (true, false) => "Checked",
                };
                ToolOutcome::json(&json!({
                    "id": saved.id,
                    "taxonomy": saved.taxonomy,
                    "site": saved.site,
                    "slug": saved.slug,
                    "title": saved.title,
                    "uri": self.content_store().load().public_term_uri(&saved),
                    "source_path": source_path,
                    "etag": saved.content_hash,
                    "created": existing.is_none(),
                    "changed": changed,
                }))
                .map(|o| {
                    o.with_target_path(source_path)
                        .with_diff_summary(summary_with_files(
                            &format!("{verb} term '{}' in '{taxonomy}' ({site})", saved.slug),
                            &changed_files,
                        ))
                        .with_changed_files(changed_files)
                        .with_before_hash(before_hash)
                        .with_after_hash(Some(saved.content_hash.clone()))
                })
            },
        )
        .await
    }

    #[tool(
        name = "delete_term",
        description = "Delete a taxonomy term. Refused while entries use it, unless force is true. Needs mcp:publish.",
        annotations(
            title = "Delete Term",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false,
            open_world_hint = false
        )
    )]
    pub async fn delete_term(
        &self,
        Parameters(params): Parameters<DeleteTermParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "delete_term",
            McpScope::Write,
            move |caller| async move {
                if !caller.can_publish(&self.policy()) {
                    return Err(live_terms_error("delete terms"));
                }
                let taxonomy = params.taxonomy.trim();
                let graph = self.content_store().load();
                find_taxonomy(&graph, taxonomy)?;
                let site = resolve_site_handle(&graph, params.site.as_deref())?;
                let term = find_term(&graph, taxonomy, &site, params.slug.trim())?;

                let deleted = self
                    .content_store()
                    .delete_terms(
                        DeleteTermsInput {
                            taxonomy: taxonomy.to_owned(),
                            term_ids: vec![term.id.clone()],
                            force: params.force,
                            remove_links: params.remove_links,
                            updated_by: Some(caller.actor_id.clone()),
                            expected_usage: None,
                        },
                        // Publish rights, checked above, are all upsert_entry asks for to edit any entry.
                        |_| true,
                    )
                    .await
                    .map_err(|err| match err {
                        StoreError::InUse { .. } => {
                            term_in_use_error(&self.content_store().load(), term)
                        }
                        StoreError::LinksNotRemovable { ref entry_id, .. } => {
                            let key = graph.entry(entry_id).map(|entry| entry.blueprint.clone());
                            map_store_error(err, key.as_deref())
                        }
                        other => map_store_error(other, None),
                    })?;

                for entry in &deleted.unlinked_entries {
                    if let Err(err) = self.search_index().index_entry(entry).await {
                        tracing::warn!(
                            target: "stoke::mcp::search",
                            entry_id = %entry.id,
                            error = %err,
                            "failed to update search index after delete_term"
                        );
                    }
                }

                let unlinked: Vec<&str> = deleted
                    .unlinked_entries
                    .iter()
                    .map(|entry| entry.id.as_str())
                    .collect();
                // With remove_links every use is gone, including those inherited from another entry.
                let broken = if params.remove_links {
                    Vec::new()
                } else {
                    entries_using(&graph, term)
                };
                let removed_path = posix_path(&term.source_path);
                let entries: Vec<ChangedEntry> = deleted
                    .unlinked_entries
                    .iter()
                    .map(|entry| ChangedEntry {
                        path: posix_path(&entry.source_path),
                        summary: format!(
                            "Removed deleted term '{}' ({taxonomy}) from entry '{}'",
                            term.slug, entry.id
                        ),
                        before_hash: graph.entry(&entry.id).map(|e| e.content_hash.clone()),
                        after_hash: entry.content_hash.clone(),
                    })
                    .collect();
                ToolOutcome::json(&json!({
                    "deleted_id": term.id,
                    "removed_path": removed_path,
                    "unlinked_entries": unlinked,
                    "broken_backlinks": broken,
                }))
                .map(|o| {
                    o.with_target_path(removed_path)
                        .with_diff_summary(summary_with_files(
                            &format!("Deleted term '{}' from '{taxonomy}' ({site})", term.slug),
                            &deleted.changed_files,
                        ))
                        .with_changed_files(deleted.changed_files)
                        .with_changed_entries(entries)
                        .with_before_hash(Some(term.content_hash.clone()))
                })
            },
        )
        .await
    }
}

// =============================================================================
// Helpers
// =============================================================================

fn find_taxonomy<'a>(
    graph: &'a ContentGraph,
    handle: &str,
) -> Result<&'a TaxonomyConfig, McpToolError> {
    reject_unsafe_path_segment("taxonomy handle", handle)?;
    graph.taxonomies.get(handle).map(|cfg| &**cfg).ok_or_else(|| {
        let mut known: Vec<&str> = graph.taxonomies.keys().map(String::as_str).collect();
        known.sort_unstable();
        McpToolError::not_found(format!(
            "Taxonomy '{handle}' doesn't exist (available taxonomies: [{}]). Create it with create_taxonomy.",
            known.join(", ")
        ))
    })
}

fn find_term<'a>(
    graph: &'a ContentGraph,
    taxonomy: &str,
    site: &str,
    slug: &str,
) -> Result<&'a Term, McpToolError> {
    reject_unsafe_path_segment("term slug", slug)?;
    graph
        .term_by_slug(taxonomy, site, slug)
        .map(|term| &**term)
        .ok_or_else(|| {
            McpToolError::not_found(format!(
                "Term '{slug}' doesn't exist in '{taxonomy}' (site '{site}'). Use query_terms to list the terms."
            ))
        })
}

fn entries_using(graph: &ContentGraph, term: &Term) -> Vec<String> {
    graph
        .term_backlinks(&term.taxonomy, std::slice::from_ref(&term.id))
        .into_keys()
        .collect()
}

fn term_summary(graph: &ContentGraph, term: &Term, entry_count: usize) -> Value {
    json!({
        "id": term.id,
        "slug": term.slug,
        "title": term.title,
        "site": term.site,
        "uri": graph.public_term_uri(term),
        "blueprint": graph.blueprint_for_term(term).map(|bp| bp.key()),
        "entry_count": entry_count,
        "updated_at": term.updated_at.to_rfc3339(),
        "source_path": posix_path(&term.source_path),
        "etag": term.content_hash,
    })
}

fn term_data_from_json(
    data: IndexMap<String, Value>,
    blueprint_key: Option<&str>,
) -> Result<IndexMap<String, FieldValue>, McpToolError> {
    let reserved: Vec<McpErrorDetail> = data
        .iter()
        .filter_map(|(key, value)| {
            let fix_hint = match key.as_str() {
                "slug" => "Use the slug parameter, or new_slug to rename an existing term.",
                "blueprint" => "Leave it out: the taxonomy decides which Blueprint its terms use.",
                "id" | "updated_at" => "Leave it out: Stoke sets it.",
                _ => return None,
            };
            Some(McpErrorDetail {
                field_path: format!("data.{key}"),
                rule: "reserved_key".to_owned(),
                expected: "Only fields from the term Blueprint".to_owned(),
                actual: value.to_string(),
                fix_hint: fix_hint.to_owned(),
            })
        })
        .collect();
    if !reserved.is_empty() {
        return Err(McpToolError::blueprint_validation_failed(
            "'data' has keys that aren't term fields.",
            reserved,
            blueprint_key.map(|key| format!("stoke://blueprints/{key}/schema.json")),
        ));
    }

    data.into_iter()
        .map(|(key, value)| match FieldValue::from_json_value(&value) {
            Ok(field) => Ok((key, field)),
            Err(err) => Err(McpToolError::blueprint_validation_failed(
                format!("Invalid JSON value for field '{key}': {err}"),
                vec![McpErrorDetail {
                    field_path: format!("data.{key}"),
                    rule: "type".to_owned(),
                    expected: "Valid finite JSON value".to_owned(),
                    actual: value.to_string(),
                    fix_hint: format!("Provide a valid finite JSON value for '{key}'."),
                }],
                blueprint_key.map(|key| format!("stoke://blueprints/{key}/schema.json")),
            )),
        })
        .collect()
}

fn live_terms_error(action: &str) -> McpToolError {
    McpToolError::draft_policy_enforced(format!(
        "Cannot {action} while draft-only policy is active or caller lacks 'mcp:publish' scope (terms have no draft state, so changes are live immediately)."
    ))
}

/// Names what uses a term besides entries, prefixed with its kind like the `navigation:` backlinks.
fn holder_name(holder: &GlobalTermRef) -> String {
    let GlobalTermRef { handle, site, .. } = holder;
    let container = holder.container.as_deref().unwrap_or_default();
    match holder.kind {
        TermHolderKind::Global => format!("global:{site}/{handle}"),
        TermHolderKind::Term => format!("term:{site}/{container}/{handle}"),
        TermHolderKind::Default => format!("default:{container}:{handle}"),
    }
}

/// Says how to declare fields for a taxonomy that has no term Blueprint yet.
fn hint_missing_blueprint(detail: &mut McpErrorDetail, taxonomy: &str, has_blueprint: bool) {
    if detail.rule == "unknown_field" && !has_blueprint {
        detail.fix_hint = format!(
            "Terms in '{taxonomy}' have no Blueprint, so they only have a title. Declare the field first with create_blueprint (namespace 'taxonomies/{taxonomy}', handle 'term')."
        );
    }
}

/// Points a refused rename at `new_slug`, the parameter that asked for it.
fn hint_new_slug(detail: &mut McpErrorDetail, slug: &str) {
    if detail.field_path != "slug" {
        return;
    }
    detail.field_path = "new_slug".to_owned();
    detail.fix_hint = if detail.rule == "slug_locked" {
        format!(
            "Leave new_slug out to keep '{slug}', or first take the term out of everything that uses it (see backlinks and other_uses in get_term)."
        )
    } else {
        "Use lowercase letters, digits, and single hyphens for new_slug (e.g. 'rust-lang'), or leave it out.".to_owned()
    };
}

fn hint_unknown_collection(detail: &mut McpErrorDetail, graph: &ContentGraph) {
    if detail.field_path == "collections" {
        let mut known: Vec<&str> = graph.collections.keys().map(String::as_str).collect();
        known.sort_unstable();
        detail.expected = "Existing collection handles".to_owned();
        detail.fix_hint = format!(
            "Use handles from [{}], or create the collection with create_collection first.",
            known.join(", ")
        );
    }
}

/// Maps a store error, wording refused input after what the caller tried to do. `adjust` can make
/// each detail fit the tool's own parameters.
fn input_or_store_error(
    err: StoreError,
    outcome: &str,
    blueprint_key: Option<&str>,
    adjust: impl Fn(&mut McpErrorDetail),
) -> McpToolError {
    let StoreError::ValidationFailed { diagnostics } = err else {
        return map_store_error(err, blueprint_key);
    };
    let reasons: Vec<&str> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    let mut details: Vec<McpErrorDetail> = diagnostics.iter().map(McpErrorDetail::from).collect();
    details.iter_mut().for_each(adjust);
    McpToolError::blueprint_validation_failed(
        format!("{outcome}: {}", reasons.join(" ")),
        details,
        blueprint_key.map(|key| format!("stoke://blueprints/{key}/schema.json")),
    )
}

fn reference_detail(field_path: &str, actual: String, fix_hint: String) -> McpErrorDetail {
    McpErrorDetail {
        field_path: field_path.to_owned(),
        rule: "referenced_by".to_owned(),
        expected: "Zero active references before deletion".to_owned(),
        actual,
        fix_hint,
    }
}

/// Describes something other than an entry that uses a term; shared with [`map_store_error`].
pub(crate) fn holder_reference_detail(holder: &GlobalTermRef) -> McpErrorDetail {
    let GlobalTermRef { handle, site, .. } = holder;
    let container = holder.container.as_deref().unwrap_or_default();
    let slugs = holder.term_slugs.join(", ");
    let fix_hint = match holder.kind {
        TermHolderKind::Global => {
            format!("Take [{slugs}] out of global '{handle}' (site '{site}') with upsert_global first.")
        }
        TermHolderKind::Term => format!(
            "Take [{slugs}] out of term '{handle}' in '{container}' (site '{site}') with upsert_term first."
        ),
        TermHolderKind::Default => format!(
            "Take [{slugs}] out of the default of field '{handle}' in '{container}' with create_blueprint (overwrite: true) first."
        ),
    };
    reference_detail("other_uses", holder_name(holder), fix_hint)
}

fn term_in_use_error(graph: &ContentGraph, term: &Term) -> McpToolError {
    let entries = entries_using(graph, term);
    let details = entries
        .iter()
        .take(MAX_REFERENCE_DETAILS)
        .map(|id| {
            reference_detail(
                "backlinks",
                id.clone(),
                format!("Take '{}' out of entry '{id}' first.", term.slug),
            )
        })
        .collect();
    McpToolError::broken_reference(format!(
        "Cannot delete term '{}' because {} entries use it. Pass force: true with remove_links: true to take it out of them too, or force: true alone to leave broken references.",
        term.slug,
        entries.len()
    ))
    .with_details(details)
}

fn taxonomy_in_use_error(graph: &ContentGraph, handle: &str) -> McpToolError {
    let blockers = graph.taxonomy_delete_blockers(handle);
    let mut details: Vec<McpErrorDetail> = blockers
        .fields
        .iter()
        .map(|field| {
            let target = format!("{}:{}", field.blueprint_key, field.field_handle);
            let hint = format!(
                "Remove field '{}' from '{}', or point it at another taxonomy, with create_blueprint (overwrite: true).",
                field.field_handle, field.blueprint_key
            );
            reference_detail("blueprint_fields", target, hint)
        })
        .collect();
    details.extend(blockers.globals.iter().map(holder_reference_detail));
    details.extend(blockers.entry_ids.iter().take(MAX_REFERENCE_DETAILS).map(|id| {
        let hint = format!("Take the '{handle}' terms out of entry '{id}' with upsert_entry.");
        reference_detail("backlinks", id.clone(), hint)
    }));
    McpToolError::broken_reference(format!(
        "Cannot delete taxonomy '{handle}': {} entries and {} global(s), other term(s) or field default(s) use its terms, and {} Blueprint field(s) target it.",
        blockers.entry_ids.len(),
        blockers.globals.len(),
        blockers.fields.len()
    ))
    .with_details(details)
}

#[cfg(test)]
mod tests;
