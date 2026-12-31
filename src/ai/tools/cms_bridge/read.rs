//! Concurrent read tools exposed to [`StokeEditorialAgent`].

use std::sync::Arc;

use laravel::ai::{ToolContext, tool};
use serde_json::{Value, json};
use stoke_core::models::{Entry, SortDirection};
use stoke_core::query::EntryQuery;
use stoke_core::schema::{
    EntryStatus, compile_blueprint_to_json_schema, generate_example_frontmatter_yaml,
};
use stoke_core::search::{
    MAX_SEARCH_QUERY_CHARS, SearchError, SearchHit, SearchIndex, SemanticHit, hybrid_rrf_merge,
};
use stoke_templates::{LinkCheckOptions, LinkChecker, ValidationReport};

use crate::ai::agents::StokeEditorialAgent;
use crate::http::handlers::cp::entries::{entry_display_title, status_slug};
use crate::services::semantic_search::DEFAULT_SEMANTIC_MIN_SIMILARITY;

use super::invariants::{
    build_graph_schema_hints, build_scoped_validation_report, collect_entry_backlinks,
    effective_site_handle, filter_diagnostics_for_session, map_media_tool_error,
    parse_optional_status_filter, posix_path, resolve_blueprint_for_schema, tool_forbidden,
    tool_internal, tool_not_found, tool_unprocessable,
};

/// Maximum entries returned by `query_entries` or `search_content` in a single tool call.
const MAX_QUERY_LIMIT: usize = 50;
/// Default entries returned by `query_entries` / `search_content`.
const DEFAULT_QUERY_LIMIT: usize = 20;
/// Maximum assets returned by `list_assets` in a single tool call.
const MAX_ASSETS_LIMIT: usize = 100;
/// Default assets returned by `list_assets`.
const DEFAULT_ASSETS_LIMIT: usize = 50;

/// List CMS collections the current Control Panel user is authorized to view, including entry
/// counts for the active site and collection metadata.
#[tool]
pub async fn list_collections(
    agent: &StokeEditorialAgent,
    /// Whether entry counts include unpublished drafts and in-review entries (default: `true`).
    include_drafts: Option<bool>,
) -> laravel::Result<Value> {
    let graph = agent.state.content_store.load();
    let include_drafts = include_drafts.unwrap_or(true);
    let active_site = effective_site_handle(&graph, &agent.session, None)?;

    let mut collections = Vec::new();
    let mut handles: Vec<&String> = graph.collections.keys().collect();
    handles.sort();

    for handle in handles {
        if !agent.session.can_view_collection(handle) {
            continue;
        }
        let Some(cfg) = graph.collections.get(handle) else {
            continue;
        };
        let entry_count = graph
            .entries_by_id
            .values()
            .filter(|entry| {
                entry.collection == cfg.handle
                    && entry.site == active_site
                    && (include_drafts || entry.status == EntryStatus::Published)
            })
            .count();

        collections.push(json!({
            "handle": cfg.handle,
            "title": cfg.title,
            "route": cfg.route,
            "dated": cfg.dated,
            "structured": cfg.structured,
            "taxonomies": cfg.taxonomies,
            "sites": cfg.sites,
            "default_blueprint": cfg.default_blueprint,
            "entry_count": entry_count,
        }));
    }

    Ok(json!({
        "site": active_site,
        "count": collections.len(),
        "collections": collections,
    }))
}

/// Inspect a Blueprint, Fieldset, or Global Block schema (JSON Schema + example frontmatter YAML)
/// for a schema the current user is permitted to view.
#[tool]
pub async fn get_blueprint(
    agent: &StokeEditorialAgent,
    /// Canonical blueprint key (e.g., `"collections/articles/article"`, `"globals/site"`, `"blocks/callout"`, `"fieldsets/seo"`).
    key: String,
) -> laravel::Result<Value> {
    let graph = agent.state.content_store.load();
    let normalized = key.trim().trim_matches('/');
    let is_prefixed_key = normalized.starts_with("collections/")
        || normalized.starts_with("globals/")
        || normalized.starts_with("taxonomies/")
        || normalized.starts_with("blocks/")
        || normalized.starts_with("fieldsets/");
    if is_prefixed_key && !agent.session.can_view_blueprint(&graph, normalized) {
        return Err(tool_forbidden(format!(
            "Permission denied: you do not have access to blueprint '{normalized}'."
        )));
    }
    if !normalized.is_empty()
        && !normalized.contains('/')
        && !agent
            .session
            .can_view_blueprint(&graph, &format!("blocks/{normalized}"))
    {
        return Err(tool_forbidden(format!(
            "Permission denied: you do not have access to blueprint 'blocks/{normalized}'."
        )));
    }

    let (canonical_key, blueprint) = resolve_blueprint_for_schema(&graph, normalized)?;

    if !agent.session.can_view_blueprint(&graph, &canonical_key) {
        return Err(tool_forbidden(format!(
            "Permission denied: you do not have access to blueprint '{canonical_key}'."
        )));
    }

    let hints = build_graph_schema_hints(&graph);
    let json_schema =
        compile_blueprint_to_json_schema(&blueprint, &graph.fieldsets, &graph.blocks, &hints)
            .map_err(|err| tool_internal(format!("failed to compile blueprint schema: {err}")))?;
    let example_frontmatter =
        generate_example_frontmatter_yaml(&blueprint, &graph.fieldsets, &graph.blocks)
            .map_err(|err| tool_internal(format!("failed to generate example frontmatter: {err}")))?;

    Ok(json!({
        "key": canonical_key,
        "handle": blueprint.handle,
        "namespace": blueprint.namespace,
        "title": blueprint.title,
        "description": blueprint.description,
        "json_schema": json_schema,
        "example_frontmatter": example_frontmatter,
    }))
}

/// Query entries in one or more collections the current user is authorized to view, supporting
/// site, status, substring search, sorting, and pagination.
#[tool]
#[allow(clippy::too_many_arguments)]
pub async fn query_entries(
    agent: &StokeEditorialAgent,
    /// Optional collection handle to filter by (must be permitted for the current user).
    collection: Option<String>,
    /// Optional site handle (defaults to the active Control Panel site).
    site: Option<String>,
    /// Optional status filter: `"any"`, `"draft"`, `"in_review"`, `"scheduled"`, `"published"`, or `"archived"`.
    status: Option<String>,
    /// Optional case-insensitive substring match against title, slug, or body.
    search: Option<String>,
    /// Sort field (default: `"updated_at"`).
    sort_by: Option<String>,
    /// Sort direction: `"asc"` or `"desc"` (default: `"desc"`).
    sort_dir: Option<String>,
    /// Maximum entries to return (1..=50, default: 20).
    limit: Option<u32>,
    /// Pagination offset (default: 0).
    offset: Option<u32>,
) -> laravel::Result<Value> {
    let graph = agent.state.content_store.load();
    let effective_site = effective_site_handle(&graph, &agent.session, site.as_deref())?;

    let target_collections: Vec<String> = if let Some(raw_col) = collection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !agent.session.can_view_collection(raw_col) {
            return Err(tool_forbidden(format!(
                "Permission denied: you do not have permission to view collection '{raw_col}'."
            )));
        }
        if !graph.collections.contains_key(raw_col) {
            return Err(tool_not_found(format!(
                "Collection '{raw_col}' was not found."
            )));
        }
        vec![raw_col.to_owned()]
    } else {
        let mut allowed: Vec<String> = graph
            .collections
            .keys()
            .filter(|col| agent.session.can_view_collection(col))
            .cloned()
            .collect();
        allowed.sort();
        allowed
    };

    let status_filter = parse_optional_status_filter(status.as_deref())?;
    let sort_field = sort_by
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("updated_at");
    let sort_direction = match sort_dir
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("asc") => SortDirection::Asc,
        None | Some("") | Some("desc") => SortDirection::Desc,
        Some(other) => {
            return Err(tool_unprocessable(format!(
                "Invalid sort_dir '{other}': expected 'asc' or 'desc'."
            )));
        }
    };

    let search_needle = search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let effective_limit = limit
        .map(|l| usize::try_from(l).unwrap_or(DEFAULT_QUERY_LIMIT))
        .unwrap_or(DEFAULT_QUERY_LIMIT)
        .clamp(1, MAX_QUERY_LIMIT);
    let effective_offset = offset
        .map(|o| usize::try_from(o).unwrap_or(0))
        .unwrap_or(0);

    let mut matched: Vec<Arc<Entry>> = Vec::new();
    if !target_collections.is_empty() {
        let mut query = EntryQuery::new(&graph)
            .collections(target_collections)
            .site(&effective_site)
            .sort_by(sort_field, sort_direction);
        query = match status_filter {
            Some(st) => query.status(st).include_future(),
            None => query.include_drafts().include_future(),
        };
        for entry in query.get() {
            if let Some(ref needle) = search_needle {
                let title = entry_display_title(&entry).to_ascii_lowercase();
                let slug = entry.slug.to_ascii_lowercase();
                let body = entry
                    .body_markdown
                    .as_deref()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !title.contains(needle) && !slug.contains(needle) && !body.contains(needle) {
                    continue;
                }
            }
            matched.push(entry);
        }
    }

    let total = matched.len();
    let page_items: Vec<Value> = matched
        .into_iter()
        .skip(effective_offset)
        .take(effective_limit)
        .map(|entry| {
            json!({
                "id": entry.id,
                "collection": entry.collection,
                "site": entry.site,
                "blueprint": entry.blueprint,
                "slug": entry.slug,
                "uri": entry.uri,
                "title": entry_display_title(&entry),
                "status": status_slug(entry.status),
                "published_at": entry.published_at,
                "updated_at": entry.updated_at,
                "etag": entry.content_hash,
            })
        })
        .collect();

    Ok(json!({
        "collection": collection,
        "site": effective_site,
        "total": total,
        "limit": effective_limit,
        "offset": effective_offset,
        "entries": page_items,
    }))
}

/// Fetch a single CMS entry by `id` or by `(collection, slug, site)`, enforcing collection RBAC.
#[tool]
pub async fn get_entry(
    agent: &StokeEditorialAgent,
    /// Optional entry ULID/ID.
    id: Option<String>,
    /// Optional collection handle (required when looking up by `slug`).
    collection: Option<String>,
    /// Optional entry slug (used together with `collection`).
    slug: Option<String>,
    /// Optional site handle (defaults to active Control Panel site when looking up by `slug`).
    site: Option<String>,
) -> laravel::Result<Value> {
    let graph = agent.state.content_store.load();

    let entry = if let Some(raw_id) = id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let Some(found) = graph.entry(raw_id) else {
            return Err(tool_not_found(format!("Entry '{raw_id}' was not found.")));
        };
        if let Some(col) = collection.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && found.collection != col
        {
            return Err(tool_not_found(format!(
                "Entry '{raw_id}' was not found in collection '{col}'."
            )));
        }
        Arc::clone(found)
    } else if let (Some(col), Some(slug_str)) = (
        collection.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        slug.as_deref().map(str::trim).filter(|s| !s.is_empty()),
    ) {
        if !agent.session.can_view_collection(col) {
            return Err(tool_forbidden(format!(
                "Permission denied: you do not have permission to view collection '{col}'."
            )));
        }
        let effective_site = effective_site_handle(&graph, &agent.session, site.as_deref())?;
        let Some(found) = graph.entries_by_id.values().find(|entry| {
            entry.collection == col && entry.site == effective_site && entry.slug == slug_str
        }) else {
            return Err(tool_not_found(format!(
                "Entry '{col}/{slug_str}' in site '{effective_site}' was not found."
            )));
        };
        Arc::clone(found)
    } else {
        return Err(tool_unprocessable(
            "Provide either `id` or both `collection` and `slug`.",
        ));
    };

    if !agent.session.can_view_collection(&entry.collection) {
        return Err(tool_forbidden(
            "Permission denied: you do not have permission to view this entry.",
        ));
    }

    let all_backlinks = collect_entry_backlinks(&graph, &entry.id);
    let visible_backlinks: Vec<String> = all_backlinks
        .iter()
        .filter(|ref_id| {
            if let Some(rest) = ref_id.strip_prefix("navigation:") {
                let nav_handle = rest.rsplit('/').next().unwrap_or("");
                agent.session.can_view_navigation(nav_handle)
            } else {
                graph
                    .entry(ref_id)
                    .is_some_and(|e| agent.session.can_view_collection(&e.collection))
            }
        })
        .cloned()
        .collect();

    let mut data_json = serde_json::Map::new();
    for (k, v) in &entry.data {
        if let Ok(jv) = v.to_json_value() {
            data_json.insert(k.clone(), jv);
        }
    }

    Ok(json!({
        "id": entry.id,
        "collection": entry.collection,
        "site": entry.site,
        "origin_id": entry.origin_id,
        "blueprint": entry.blueprint,
        "slug": entry.slug,
        "uri": entry.uri,
        "title": entry_display_title(&entry),
        "status": status_slug(entry.status),
        "published_at": entry.published_at,
        "updated_at": entry.updated_at,
        "updated_by": entry.updated_by,
        "etag": entry.content_hash,
        "source_path": posix_path(&entry.source_path),
        "data": Value::Object(data_json),
        "body_markdown": entry.body_markdown,
        "backlink_count": all_backlinks.len(),
        "backlinks": visible_backlinks,
    }))
}

/// Search CMS entries using hybrid SQLite FTS5 keyword + semantic vector search (with Reciprocal
/// Rank Fusion), strictly filtered to collections the current user may view.
#[tool]
#[allow(clippy::too_many_arguments)]
pub async fn search_content(
    agent: &StokeEditorialAgent,
    ctx: ToolContext,
    /// Search query text.
    query: String,
    /// Search mode: `"hybrid"` (default, falls back to keyword when semantic search is off), `"keyword"`, or `"semantic"`.
    mode: Option<String>,
    /// Optional collection handle filter.
    collection: Option<String>,
    /// Optional site handle (defaults to active Control Panel site).
    site: Option<String>,
    /// Optional minimum cosine similarity threshold for semantic/hybrid results (default: `0.5`).
    min_similarity: Option<f64>,
    /// Maximum hits to return (1..=50, default: 10).
    limit: Option<u32>,
) -> laravel::Result<Value> {
    let trimmed_query: String = query.trim().chars().take(MAX_SEARCH_QUERY_CHARS).collect();
    if trimmed_query.is_empty() {
        return Err(tool_unprocessable("Search `query` must not be empty."));
    }

    let graph = agent.state.content_store.load();
    let effective_site = effective_site_handle(&graph, &agent.session, site.as_deref())?;

    let requested_col = collection
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(col) = requested_col {
        if !agent.session.can_view_collection(col) {
            return Err(tool_forbidden(format!(
                "Permission denied: you do not have permission to search collection '{col}'."
            )));
        }
        if !graph.collections.contains_key(col) {
            return Err(tool_not_found(format!("Collection '{col}' was not found.")));
        }
    }

    let allowed_collections: Option<Vec<&str>> = if let Some(col) = requested_col {
        Some(vec![col])
    } else if agent.session.is_super_admin {
        None
    } else {
        let mut allowed: Vec<&str> = graph
            .collections
            .keys()
            .map(String::as_str)
            .filter(|col| agent.session.can_view_collection(col))
            .collect();
        allowed.sort_unstable();
        if allowed.is_empty() {
            return Ok(json!({
                "query": trimmed_query,
                "mode": "keyword",
                "site": effective_site,
                "total": 0,
                "hits": [],
            }));
        }
        Some(allowed)
    };

    let requested_mode = match mode
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("") | Some("hybrid") => "hybrid",
        Some("keyword") => "keyword",
        Some("semantic") => "semantic",
        Some(other) => {
            return Err(tool_unprocessable(format!(
                "Invalid search mode '{other}': expected 'hybrid', 'keyword', or 'semantic'."
            )));
        }
    };

    let effective_limit = limit
        .map(|l| usize::try_from(l).unwrap_or(10))
        .unwrap_or(10)
        .clamp(1, MAX_QUERY_LIMIT);
    let fetch_limit = if agent.session.is_super_admin {
        (effective_limit * 2).min(100)
    } else {
        (effective_limit * 6).min(200)
    };
    let min_sim = min_similarity
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(-1.0, 1.0))
        .unwrap_or(DEFAULT_SEMANTIC_MIN_SIMILARITY);

    let run_fts = || async {
        let fts = agent
            .state
            .search_index()
            .await
            .map_err(|err| tool_internal(format!("FTS5 search index unavailable: {err}")))?;
        let raw_hits = fts
            .search_scoped(
                &trimmed_query,
                allowed_collections.as_deref(),
                Some(&effective_site),
                fetch_limit,
            )
            .await
            .map_err(|err| tool_internal(format!("FTS5 search query failed: {err}")))?;

        let authorized: Vec<SearchHit> = raw_hits
            .into_iter()
            .filter(|hit| {
                graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                    entry.site == effective_site
                        && requested_col.is_none_or(|c| entry.collection == c)
                        && agent.session.can_view_collection(&entry.collection)
                })
            })
            .collect();
        Ok::<_, laravel::Error>(authorized)
    };

    let run_semantic = || async {
        let semantic = agent.state.semantic_search();
        if !semantic.is_enabled() {
            return None;
        }
        ctx.progress(json!({
            "phase": "semantic_search",
            "message": "Running semantic vector similarity search..."
        }));
        let sites = [effective_site.as_str()];
        match semantic
            .search_similar_scoped(
                &trimmed_query,
                allowed_collections.as_deref(),
                Some(&sites),
                false,
                min_sim,
                fetch_limit,
            )
            .await
        {
            Ok(raw_sem) => Some(
                raw_sem
                    .into_iter()
                    .filter(|hit| {
                        graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                            entry.site == effective_site
                                && requested_col.is_none_or(|c| entry.collection == c)
                                && agent.session.can_view_collection(&entry.collection)
                        })
                    })
                    .collect::<Vec<SemanticHit>>(),
            ),
            Err(SearchError::NotConfigured(_)) => None,
            Err(err) => {
                let safe_err = crate::services::ai_audit::sanitize_error(&err.to_string());
                tracing::warn!(
                    target: "stoke::ai::tools",
                    error = %safe_err,
                    "semantic search failed inside editorial agent tool; falling back to FTS5"
                );
                None
            }
        }
    };

    let (effective_mode, hits): (&str, Vec<SearchHit>) = match requested_mode {
        "keyword" => (
            "keyword",
            run_fts().await?.into_iter().take(effective_limit).collect(),
        ),
        "semantic" => {
            if let Some(sem_hits) = run_semantic().await {
                let converted = sem_hits
                    .into_iter()
                    .take(effective_limit)
                    .map(|hit| SearchHit {
                        entry_id: hit.entry_id,
                        collection: hit.collection,
                        site: hit.site,
                        title: hit.title,
                        slug: hit.slug,
                        snippet: hit.snippet,
                        score: hit.score,
                    })
                    .collect();
                ("semantic", converted)
            } else {
                (
                    "keyword",
                    run_fts().await?.into_iter().take(effective_limit).collect(),
                )
            }
        }
        _ => {
            let fts_hits = run_fts().await?;
            if let Some(sem_hits) = run_semantic().await {
                (
                    "hybrid",
                    hybrid_rrf_merge(&fts_hits, &sem_hits, effective_limit),
                )
            } else {
                (
                    "keyword",
                    fts_hits.into_iter().take(effective_limit).collect(),
                )
            }
        }
    };

    let formatted: Vec<Value> = hits
        .into_iter()
        .map(|hit| {
            let status = graph
                .entry(&hit.entry_id)
                .map(|e| status_slug(e.status))
                .unwrap_or("unknown");
            json!({
                "entry_id": hit.entry_id,
                "collection": hit.collection,
                "site": hit.site,
                "title": hit.title,
                "slug": hit.slug,
                "status": status,
                "snippet": hit.snippet,
                "score": hit.score,
            })
        })
        .collect();

    Ok(json!({
        "query": trimmed_query,
        "mode": effective_mode,
        "site": effective_site,
        "total": formatted.len(),
        "hits": formatted,
    }))
}

/// Validate Stoke project integrity across YAML syntax, Blueprints, content entries, references,
/// templates, and links, emitting live progress updates while scanning.
#[tool]
pub async fn validate_project(
    agent: &StokeEditorialAgent,
    ctx: ToolContext,
    /// Scope of validation checks: `"all"` (default), `"blueprints"`, `"content"`, `"templates"`, or `"links"`.
    scope: Option<String>,
) -> laravel::Result<Value> {
    let graph = agent.state.content_store.load();
    if !agent.session.has_any_content_view_access(&graph) {
        return Err(tool_forbidden(
            "Permission denied: you do not have permission to run project validation.",
        ));
    }

    let scope_norm = match scope
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("") | Some("all") => "all",
        Some("blueprints") => "blueprints",
        Some("content") => "content",
        Some("templates") => "templates",
        Some("links") => "links",
        Some(other) => {
            return Err(tool_unprocessable(format!(
                "Invalid validation scope '{other}': expected 'all', 'blueprints', 'content', 'templates', or 'links'."
            )));
        }
    };

    ctx.progress(json!({
        "phase": "validating",
        "scope": scope_norm,
        "message": format!("Running Stoke project validation ({scope_norm})...")
    }));

    let store = Arc::clone(&agent.state.content_store);
    let templates = Arc::clone(&agent.state.templates);
    let scope_owned = scope_norm.to_owned();
    let session_clone = agent.session.clone();

    let report = tokio::task::spawn_blocking(move || {
        build_scoped_validation_report(&store, &templates, &scope_owned, &session_clone)
    })
    .await
    .map_err(|err| tool_internal(format!("project validation task panicked: {err}")))?;

    ctx.progress(json!({
        "phase": "complete",
        "scope": scope_norm,
        "error_count": report.error_count,
        "warning_count": report.warning_count,
        "message": format!(
            "Validation complete: {} error(s), {} warning(s).",
            report.error_count, report.warning_count
        )
    }));

    let diagnostics: Vec<Value> = report
        .diagnostics
        .into_iter()
        .map(|d| {
            json!({
                "severity": d.severity,
                "category": d.category,
                "file": d.file,
                "field_path": d.field_path,
                "rule": d.rule,
                "message": d.message,
                "fix_hint": d.fix_hint,
            })
        })
        .collect();

    Ok(json!({
        "scope": scope_norm,
        "valid": report.valid,
        "error_count": report.error_count,
        "warning_count": report.warning_count,
        "diagnostics": diagnostics,
    }))
}

/// Render public routes in memory and verify internal links, anchors, and local images, emitting
/// live progress updates while scanning.
#[tool]
pub async fn check_broken_links(
    agent: &StokeEditorialAgent,
    ctx: ToolContext,
    /// Whether to include draft/unpublished routes (only honored when user can view all collections; default: `false`).
    include_drafts: Option<bool>,
    /// Whether to verify local `<img>` sources and missing `alt` attributes (default: `true`).
    check_images: Option<bool>,
) -> laravel::Result<Value> {
    let graph = agent.state.content_store.load();
    if !agent.session.has_any_content_view_access(&graph) {
        return Err(tool_forbidden(
            "Permission denied: you do not have permission to run link checks.",
        ));
    }

    let requested_drafts = include_drafts.unwrap_or(false);
    let effective_drafts = requested_drafts && agent.session.can_view_all_collections(&graph);
    let effective_images = check_images.unwrap_or(true);

    ctx.progress(json!({
        "phase": "scanning_routes",
        "include_drafts": effective_drafts,
        "check_images": effective_images,
        "message": "Rendering routes and scanning internal links..."
    }));

    let store = Arc::clone(&agent.state.content_store);
    let templates = Arc::clone(&agent.state.templates);

    let link_report = tokio::task::spawn_blocking(move || {
        let options = LinkCheckOptions::default()
            .with_include_drafts(effective_drafts)
            .with_check_images(effective_images);
        LinkChecker::check_all_with_options(&store, &templates, None, None, &options)
    })
    .await
    .map_err(|err| tool_internal(format!("broken link check task panicked: {err}")))?;

    let checked_routes = link_report.checked_routes;
    let links_checked = link_report.links_checked;
    let mut raw_diagnostics = link_report.diagnostics;
    let fresh_graph = agent.state.content_store.load();
    filter_diagnostics_for_session(&mut raw_diagnostics, &fresh_graph, &agent.session);
    let report = ValidationReport::from_diagnostics(raw_diagnostics, false);

    ctx.progress(json!({
        "phase": "complete",
        "checked_routes": checked_routes,
        "links_checked": links_checked,
        "error_count": report.error_count,
        "warning_count": report.warning_count,
        "message": format!(
            "Link check finished: {} broken link error(s), {} warning(s).",
            report.error_count, report.warning_count
        )
    }));

    let diagnostics: Vec<Value> = report
        .diagnostics
        .into_iter()
        .map(|d| {
            json!({
                "severity": d.severity,
                "category": d.category,
                "file": d.file,
                "field_path": d.field_path,
                "rule": d.rule,
                "message": d.message,
                "fix_hint": d.fix_hint,
            })
        })
        .collect();

    Ok(json!({
        "valid": report.valid,
        "checked_routes": checked_routes,
        "links_checked": links_checked,
        "include_drafts": effective_drafts,
        "check_images": effective_images,
        "broken_link_count": report.error_count,
        "warning_count": report.warning_count,
        "diagnostics": diagnostics,
    }))
}

/// List stored media assets and their `.meta/*.yaml` sidecar metadata (requires asset view
/// permissions).
#[tool]
pub async fn list_assets(
    agent: &StokeEditorialAgent,
    /// Optional relative asset folder path (default: root `""`).
    folder: Option<String>,
    /// Whether to list subfolders recursively (default: `true`).
    recursive: Option<bool>,
    /// When `true`, return only assets with empty or missing `alt` text.
    missing_alt_only: Option<bool>,
    /// Maximum assets to return (1..=100, default: 50).
    limit: Option<u32>,
) -> laravel::Result<Value> {
    if !agent.session.can_view_assets() {
        return Err(tool_forbidden(
            "Permission denied: viewing media assets requires `assets.view` (or `assets.edit`/`assets.upload`/`assets.manage`).",
        ));
    }

    let folder_str = folder.as_deref().map(str::trim).unwrap_or("");
    let recursive = recursive.unwrap_or(true);
    let missing_alt_only = missing_alt_only.unwrap_or(false);
    let effective_limit = limit
        .map(|l| usize::try_from(l).unwrap_or(DEFAULT_ASSETS_LIMIT))
        .unwrap_or(DEFAULT_ASSETS_LIMIT)
        .clamp(1, MAX_ASSETS_LIMIT);

    let items = agent
        .state
        .media_service
        .list_folder(folder_str, recursive)
        .await
        .map_err(map_media_tool_error)?;

    let mut filtered = Vec::new();
    for item in items {
        let alt = item.meta.as_ref().and_then(|m| m.alt.clone());
        let has_alt = item.meta.as_ref().is_some_and(stoke_media::AssetMeta::has_alt);
        if missing_alt_only && has_alt {
            continue;
        }
        filtered.push(json!({
            "path": item.path,
            "url": item.url,
            "mime": item.meta.as_ref().map(|m| m.mime.as_str()),
            "width": item.meta.as_ref().and_then(|m| m.width),
            "height": item.meta.as_ref().and_then(|m| m.height),
            "bytes": item.meta.as_ref().map(|m| m.bytes),
            "alt": alt,
            "caption": item.meta.as_ref().and_then(|m| m.caption.clone()),
            "credit": item.meta.as_ref().and_then(|m| m.credit.clone()),
            "focal_point": item.meta.as_ref().map(|m| m.focal_point),
        }));
    }

    let total = filtered.len();
    filtered.truncate(effective_limit);

    Ok(json!({
        "folder": folder_str,
        "total": total,
        "returned": filtered.len(),
        "assets": filtered,
    }))
}
