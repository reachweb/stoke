//! Stateless read-only Public Content API (`/api/v1/content/*`) (`T2.9`).
//!
//! Exposes public headless JSON endpoints backed by lock-free `ContentStore::load()` snapshots:
//! - `GET /api/v1/content/collections/{handle}` — paginated, sortable, taxonomy-filterable listing
//! - `GET /api/v1/content/collections/{handle}/{slug}` — single augmented published entry
//! - `GET /api/v1/content/globals/{handle}` — public global set (blocks private globals with 404)
//! - `GET /api/v1/content/navs/{handle}` — hierarchical navigation tree (filters out unpublished entries)
//! - `GET /api/v1/content/search` — published-only search with XSS-safe `<mark>` snippets
//!
//! ## Security & Sanitization Invariants
//! - Strictly rejects drafts, archived, in-review, scheduled, and future-dated (`published_at > now`)
//!   entries across EVERY endpoint — including related entries hydrated inside `AugmentedValue`
//!   fields and entries referenced inside navigation trees.
//! - Never leaks `source_path`, `root_dir`, or any local filesystem paths anywhere in JSON responses.
//! - Rejects private globals (`_`-prefixed, `private`-prefixed, `private: true`, `public: false`,
//!   or private blueprint/section metadata) with `404 Not Found`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::container::Inject;
use laravel::http::header::{CACHE_CONTROL, ETAG, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::rate_limit::{self, Limit};
use laravel::routing::Params;
use serde::Serialize;
use serde_json::{Map, Value, json};
use stoke_core::augment::{
    AugmentedBlock, AugmentedEntry, AugmentedEntrySummary, AugmentedValue, Augmenter, TocHeading,
};
use stoke_core::models::{Entry, GlobalSet, NavNode, SortDirection, Term};
use stoke_core::query::EntryQuery;
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::search::{
    MAX_SEARCH_QUERY_CHARS, SearchError, SearchHit, SearchToken, SemanticHit,
    extract_searchable_entry_fields_in_graph, hybrid_rrf_merge, sanitize_search_tokens,
    sanitize_snippet_with_sentinels,
};
use stoke_core::store::ContentGraph;

use crate::http::errors::api_error_response;
use crate::http::handlers::http_utils::if_none_match_matches;
use crate::services::semantic_search::DEFAULT_SEMANTIC_MIN_SIMILARITY;
use crate::state::AppState;

/// Default `Cache-Control` directive for read-only public Content API responses.
const CONTENT_API_CACHE_CONTROL: &str = "public, max-age=0, must-revalidate";

/// Default page size for collection listings.
const DEFAULT_PER_PAGE: usize = 20;

/// Maximum page size for collection listings.
const MAX_PER_PAGE: usize = 100;

/// Default search hit limit.
const DEFAULT_SEARCH_LIMIT: usize = 20;

/// Maximum search hit limit.
const MAX_SEARCH_LIMIT: usize = 50;

/// Maximum character window for generated search snippets.
const SNIPPET_WINDOW_CHARS: usize = 180;

// =============================================================================
// Clean Public JSON Projection Types (Zero Filesystem Paths / Zero Draft Leaks)
// =============================================================================

/// Sanitized, public-safe representation of an augmented [`Entry`].
#[derive(Debug, Clone, Serialize)]
pub struct PublicEntry {
    /// Entry unique ID.
    pub id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Resolved blueprint key.
    pub blueprint: String,
    /// Site / locale handle.
    pub site: String,
    /// Optional multi-site translation origin ID.
    pub origin_id: Option<String>,
    /// URL slug.
    pub slug: String,
    /// Computed public URI, if routed.
    pub uri: Option<String>,
    /// Resolved display title.
    pub title: Option<String>,
    /// Publication status (always [`EntryStatus::Published`]).
    pub status: EntryStatus,
    /// Optional publication timestamp.
    pub published_at: Option<DateTime<Utc>>,
    /// Last updated timestamp.
    pub updated_at: DateTime<Utc>,
    /// Sanitized augmented Blueprint fields (draft relations and `source_path` stripped).
    pub fields: IndexMap<String, Value>,
    /// Sanitized HTML rendered from `body_markdown`, if present.
    pub body_html: Option<String>,
    /// Extracted Table of Contents headings.
    pub toc: Vec<TocHeading>,
    /// Total word count.
    pub word_count: usize,
    /// Estimated reading time in minutes.
    pub reading_time_minutes: usize,
    /// Plain-text excerpt.
    pub excerpt: String,
}

impl PublicEntry {
    /// Projects an [`AugmentedEntry`] into a sanitized [`PublicEntry`], stripping any
    /// unpublished/future-dated related entries and any filesystem path fields.
    #[must_use]
    pub fn from_augmented(
        augmented: &AugmentedEntry,
        graph: &ContentGraph,
        now: DateTime<Utc>,
    ) -> Self {
        let mut fields = IndexMap::with_capacity(augmented.fields.len());
        for (key, val) in &augmented.fields {
            let projected =
                sanitize_augmented_value(val, graph, now).unwrap_or(Value::Null);
            fields.insert(key.clone(), projected);
        }

        Self {
            id: augmented.id.clone(),
            collection: augmented.collection.clone(),
            blueprint: augmented.blueprint.clone(),
            site: augmented.site.clone(),
            origin_id: augmented.origin_id.clone(),
            slug: augmented.slug.clone(),
            uri: augmented.uri.clone(),
            title: augmented.title.clone(),
            status: augmented.status,
            published_at: augmented.published_at,
            updated_at: augmented.updated_at,
            fields,
            body_html: augmented.body_html.clone(),
            toc: augmented.toc.clone(),
            word_count: augmented.word_count,
            reading_time_minutes: augmented.reading_time_minutes,
            excerpt: augmented.excerpt.clone(),
        }
    }
}

/// Sanitized public representation of a taxonomy [`Term`] (omitting `source_path`).
#[derive(Debug, Clone, Serialize)]
pub struct PublicTerm {
    /// Term unique ID.
    pub id: String,
    /// Owning taxonomy handle.
    pub taxonomy: String,
    /// Site handle.
    pub site: String,
    /// Term URL slug.
    pub slug: String,
    /// Display title.
    pub title: String,
    /// Custom term data values.
    pub data: IndexMap<String, Value>,
}

impl PublicTerm {
    fn from_term(term: &Term) -> Self {
        let data = term
            .data
            .iter()
            .map(|(k, v)| (k.clone(), sanitize_field_value(v)))
            .collect();
        Self {
            id: term.id.clone(),
            taxonomy: term.taxonomy.clone(),
            site: term.site.clone(),
            slug: term.slug.clone(),
            title: term.title.clone(),
            data,
        }
    }
}

/// Sanitized public representation of a navigation item.
#[derive(Debug, Clone, Serialize)]
pub struct PublicNavItem {
    /// Optional navigation item ID.
    pub id: Option<String>,
    /// Display label.
    pub title: String,
    /// Resolved URL (explicit `url` or referenced published entry's URI).
    pub url: Option<String>,
    /// Optional link target attribute (e.g. `"_blank"`).
    pub target: Option<String>,
    /// Referenced published entry ID, if any.
    pub entry_id: Option<String>,
    /// Custom item metadata values.
    pub data: IndexMap<String, Value>,
    /// Filtered nested child items.
    pub children: Vec<PublicNavItem>,
}

/// Sanitized public representation of a search hit.
#[derive(Debug, Clone, Serialize)]
pub struct PublicSearchHit {
    /// Matching entry ID.
    pub id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Site handle.
    pub site: String,
    /// Entry slug.
    pub slug: String,
    /// Public entry URI, if routed.
    pub uri: Option<String>,
    /// Entry title.
    pub title: String,
    /// Optional publication timestamp.
    pub published_at: Option<DateTime<Utc>>,
    /// XSS-safe HTML snippet containing `<mark>...</mark>` highlights.
    pub snippet: String,
    /// Positive relevance score (higher is more relevant).
    pub score: f64,
}

/// Pagination metadata envelope for collection listings.
#[derive(Debug, Clone, Serialize)]
pub struct PaginationMeta {
    /// Total matching published entries across all pages.
    pub total: usize,
    /// Current 1-based page number.
    pub page: usize,
    /// Page size (`1..=100`).
    pub per_page: usize,
    /// Total number of pages (`0` when `total == 0`).
    pub total_pages: usize,
    /// Whether a previous page exists.
    pub has_prev: bool,
    /// Whether a next page exists.
    pub has_next: bool,
}

// =============================================================================
// Public Visibility & Privacy Guards
// =============================================================================

/// Returns `true` iff `entry` is published and its `published_at` timestamp (when present) is
/// at or before `now`.
#[must_use]
pub fn is_entry_publicly_visible(entry: &Entry, now: DateTime<Utc>) -> bool {
    entry.status == EntryStatus::Published
        && entry.published_at.is_none_or(|dt| dt <= now)
}

/// Returns `true` when `global` is marked private by handle convention, field flags, or
/// blueprint/section metadata and MUST NOT be exposed via the public Content API.
#[must_use]
pub fn is_global_private(global: &GlobalSet, graph: &ContentGraph) -> bool {
    let handle_lower = global.handle.to_ascii_lowercase();
    if global.handle.starts_with('_') || handle_lower.starts_with("private") {
        return true;
    }

    if matches!(global.data.get("private"), Some(FieldValue::Bool(true))) {
        return true;
    }
    if matches!(global.data.get("public"), Some(FieldValue::Bool(false))) {
        return true;
    }

    if let Some(bp) = graph.blueprint_for_global(global) {
        let bp_handle = bp.handle.to_ascii_lowercase();
        let bp_ns = bp.namespace.to_ascii_lowercase();
        if bp.handle.starts_with('_')
            || bp_handle.starts_with("private")
            || bp_ns.contains("private")
        {
            return true;
        }
        if let Some(desc) = bp.description.as_deref() {
            let desc_lower = desc.to_ascii_lowercase();
            if desc_lower.contains("@private") || desc_lower.contains("[private]") {
                return true;
            }
        }
        if bp.sections.iter().any(|(sec_key, sec)| {
            sec_key.eq_ignore_ascii_case("private")
                || sec_key.starts_with("_private")
                || sec.display.eq_ignore_ascii_case("private")
        }) {
            return true;
        }
    }

    false
}

// =============================================================================
// HTTP Handlers (`/api/v1/content/*`)
// =============================================================================

/// `GET /api/v1/content/collections/{handle}`
///
/// Lists published entries in `handle` with pagination, sorting, multi-site resolution, and
/// optional taxonomy filtering.
pub async fn list_collection_entries(
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let now = Utc::now();
    let graph = state.content_store.load();

    if !graph.collections.contains_key(&handle) {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "collection_not_found",
            format!("Collection '{handle}' does not exist."),
        );
    }

    let query_params = parse_query_params(&request);
    let site = match resolve_requested_site(&graph, query_params.get("site").map(String::as_str)) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let page = query_params
        .get("page")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = query_params
        .get("per_page")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(1, MAX_PER_PAGE);

    let taxonomy_filter = match (
        query_params.get("taxonomy").filter(|s| !s.trim().is_empty()),
        query_params.get("term").filter(|s| !s.trim().is_empty()),
    ) {
        (Some(t), Some(v)) => Some((t.trim().to_owned(), v.trim().to_owned())),
        _ => None,
    };
    let sort_spec = query_params
        .get("sort")
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            let dir = parse_sort_dir(query_params.get("dir").map(String::as_str))
                .unwrap_or(SortDirection::Asc);
            (s.trim().to_owned(), dir)
        });

    // Generation-keyed conditional ETag short-circuit when no scheduled entry has newly matured
    // and no asset sidecar metadata has been updated.
    let etag = compute_content_api_etag(
        &graph,
        state.assets_count_epoch(),
        now,
        &format!(
            "list:{handle}:{site}:{page}:{per_page}:{taxonomy_filter:?}:{sort_spec:?}"
        ),
    );
    if if_none_match_matches(&request, &etag) {
        return api_not_modified_response(&etag);
    }

    // Offload synchronous Markdown/Ammonia/sidecar augmentation off Tokio worker threads so
    // concurrent public API list requests scale cleanly across CPU cores.
    let handle_owned = handle.clone();
    let site_owned = site.clone();
    let graph_owned = Arc::clone(&graph);
    let computed = tokio::task::spawn_blocking(move || {
        let mut query = EntryQuery::new(&graph_owned)
            .collection(&handle_owned)
            .site(&site_owned)
            .with_site_fallback(true)
            .status(EntryStatus::Published)
            .as_of(now);

        if let Some((ref taxonomy, ref term)) = taxonomy_filter {
            query = query.where_taxonomy(taxonomy, term);
        }
        if let Some((ref sort_field, dir)) = sort_spec {
            query = query.sort_by(sort_field, dir);
        }

        let paginated = query.paginate(page, per_page);
        let augmenter = Augmenter::new(&graph_owned).with_published_as_of(now);
        let data: Vec<PublicEntry> = paginated
            .items
            .iter()
            .filter(|entry| is_entry_publicly_visible(entry, now))
            .map(|entry| {
                let augmented = augmenter.augment_for_site(entry, &site_owned);
                PublicEntry::from_augmented(&augmented, &graph_owned, now)
            })
            .collect();

        let meta = PaginationMeta {
            total: paginated.total,
            page: paginated.page,
            per_page: paginated.per_page,
            total_pages: paginated.total_pages,
            has_prev: paginated.has_prev,
            has_next: paginated.has_next,
        };
        (data, meta)
    })
    .await;

    let (data, meta) = match computed {
        Ok(res) => res,
        Err(err) => {
            tracing::error!(error = %err, "content API collection list worker failed");
            return api_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Failed to build collection response.",
            );
        }
    };

    api_json_response_with_etag(
        StatusCode::OK,
        json!({
            "collection": handle,
            "site": site,
            "data": data,
            "meta": meta,
        }),
        &etag,
    )
}

/// `GET /api/v1/content/collections/{handle}/{slug}`
///
/// Fetches a single published, augmented entry by collection handle and slug.
/// Strictly returns `404 Not Found` for missing, draft, or future-dated entries.
pub async fn show_collection_entry(
    Params((handle, slug)): Params<(String, String)>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let now = Utc::now();
    let graph = state.content_store.load();

    if !graph.collections.contains_key(&handle) {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "collection_not_found",
            format!("Collection '{handle}' does not exist."),
        );
    }

    let query_params = parse_query_params(&request);
    let site = match resolve_requested_site(&graph, query_params.get("site").map(String::as_str)) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let fallback_chain = graph.resolve_site_fallback_chain(&site);
    let matched = fallback_chain
        .iter()
        .find_map(|candidate_site| graph.entry_by_slug(&handle, candidate_site, &slug));

    let Some(entry) = matched else {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "entry_not_found",
            format!("Entry '{slug}' was not found in collection '{handle}'."),
        );
    };

    if !is_entry_publicly_visible(entry, now) {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "entry_not_found",
            format!("Entry '{slug}' was not found in collection '{handle}'."),
        );
    }

    let etag = compute_content_api_etag(
        &graph,
        state.assets_count_epoch(),
        now,
        &format!("show:{handle}:{site}:{}:{}", entry.id, entry.content_hash),
    );
    if if_none_match_matches(&request, &etag) {
        return api_not_modified_response(&etag);
    }

    let entry_owned = Arc::clone(entry);
    let graph_owned = Arc::clone(&graph);
    let site_owned = site.clone();
    let public_entry = match tokio::task::spawn_blocking(move || {
        let augmented = Augmenter::new(&graph_owned)
            .with_published_as_of(now)
            .augment_for_site(&entry_owned, &site_owned);
        PublicEntry::from_augmented(&augmented, &graph_owned, now)
    })
    .await
    {
        Ok(pe) => pe,
        Err(err) => {
            tracing::error!(error = %err, "content API single-entry worker failed");
            return api_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "Failed to build entry response.",
            );
        }
    };

    api_json_response_with_etag(
        StatusCode::OK,
        json!({
            "data": public_entry,
        }),
        &etag,
    )
}

/// `GET /api/v1/content/globals/{handle}`
///
/// Fetches a public global set with safely augmented values. Rejects missing or private globals
/// with `404 Not Found`.
pub async fn show_global(
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let now = Utc::now();
    let graph = state.content_store.load();

    // Fast-path handle privacy check before any lookup.
    let handle_lower = handle.to_ascii_lowercase();
    if handle.starts_with('_') || handle_lower.starts_with("private") {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "global_not_found",
            format!("Global set '{handle}' was not found."),
        );
    }

    let query_params = parse_query_params(&request);
    let site = match resolve_requested_site(&graph, query_params.get("site").map(String::as_str)) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let fallback_chain = graph.global_fallback_chain(&site);
    let matched = fallback_chain
        .iter()
        .find_map(|candidate_site| graph.globals.get(&(candidate_site.clone(), handle.clone())));

    let Some(global) = matched else {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "global_not_found",
            format!("Global set '{handle}' was not found."),
        );
    };

    // Fail closed if ANY global set in the fallback chain is marked private (e.g. default site
    // sets `private: true` / `public: false` and a secondary site overrides a benign label).
    let any_chain_private = fallback_chain
        .iter()
        .filter_map(|candidate_site| graph.globals.get(&(candidate_site.clone(), handle.clone())))
        .any(|g| is_global_private(g, &graph));
    if any_chain_private {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "global_not_found",
            format!("Global set '{handle}' was not found."),
        );
    }

    let mut effective_global = (**global).clone();
    if let Some(merged_data) = graph.merged_global_data(&site, &handle) {
        effective_global.data = merged_data;
    }
    if is_global_private(&effective_global, &graph) {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "global_not_found",
            format!("Global set '{handle}' was not found."),
        );
    }
    let values = augment_global_values(&effective_global, &site, &graph, now);

    api_json_response(
        StatusCode::OK,
        json!({
            "data": {
                "handle": global.handle,
                "site": global.site,
                "title": global.title,
                "values": values,
            }
        }),
    )
}

/// `GET /api/v1/content/navs/{handle}`
///
/// Fetches a navigation tree with all nodes referencing missing, draft, or future-dated entries
/// recursively filtered out.
pub async fn show_nav(
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> Response {
    let now = Utc::now();
    let graph = state.content_store.load();

    let query_params = parse_query_params(&request);
    let site = match resolve_requested_site(&graph, query_params.get("site").map(String::as_str)) {
        Ok(s) => s,
        Err(resp) => return resp,
    };

    let fallback_chain = graph.resolve_site_fallback_chain(&site);
    let matched = fallback_chain
        .iter()
        .find_map(|candidate_site| graph.navigations.get(&(candidate_site.clone(), handle.clone())));

    let Some(nav) = matched else {
        return api_error_response(
            StatusCode::NOT_FOUND,
            "nav_not_found",
            format!("Navigation '{handle}' was not found."),
        );
    };

    let items = filter_nav_nodes(&nav.tree, &site, &graph, now);

    api_json_response(
        StatusCode::OK,
        json!({
            "data": {
                "handle": nav.handle,
                "site": nav.site,
                "title": nav.title,
                "items": items,
            }
        }),
    )
}

/// `GET /api/v1/content/search`
///
/// Searches published entries with sanitized query tokens (`sanitize_search_tokens`), relevance
/// scoring, optional `mode=hybrid|semantic` vector search (gracefully falling back to keyword
/// search when embeddings are disabled), and XSS-safe `<mark>` snippets
/// (`sanitize_snippet_with_sentinels`).
/// Strictly excludes drafts, in-review, archived, and future-dated scheduled entries.
pub async fn search_content(state: Inject<AppState>, request: Request) -> Response {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PublicSearchMode {
        Keyword,
        Semantic,
        Hybrid,
    }

    let now = Utc::now();
    let graph = state.content_store.load();
    let query_params = parse_query_params(&request);

    let raw_query: String = query_params
        .get("q")
        .map(String::as_str)
        .unwrap_or("")
        .trim()
        .chars()
        .take(MAX_SEARCH_QUERY_CHARS)
        .collect();
    let limit = query_params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);

    let requested_mode = match query_params
        .get("mode")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("hybrid") => PublicSearchMode::Hybrid,
        Some("semantic") => PublicSearchMode::Semantic,
        _ => PublicSearchMode::Keyword,
    };

    let min_similarity = query_params
        .get("min_similarity")
        .and_then(|v| v.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite())
        .map_or(DEFAULT_SEMANTIC_MIN_SIMILARITY, |v| v.clamp(-1.0, 1.0));

    let site_opt = match query_params.get("site").map(String::as_str) {
        Some(raw) if !raw.trim().is_empty() => match resolve_requested_site(&graph, Some(raw)) {
            Ok(s) => Some(s),
            Err(resp) => return resp,
        },
        _ => None,
    };

    let collection_opt = query_params
        .get("collection")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let tokens = sanitize_search_tokens(&raw_query);
    if tokens.is_empty() {
        return api_json_response(
            StatusCode::OK,
            json!({
                "query": raw_query,
                "data": [],
                "meta": {
                    "total": 0,
                    "limit": limit,
                    "mode": "keyword",
                    "fallback": false,
                }
            }),
        );
    }

    // O(1) short-circuit for unknown collections before touching FTS5 or rate limiters.
    if let Some(col) = collection_opt
        && !graph.collections.contains_key(col)
    {
        let (mode_label, fallback) = match requested_mode {
            PublicSearchMode::Keyword => ("keyword", false),
            PublicSearchMode::Hybrid => {
                if state.semantic_search().is_enabled() {
                    ("hybrid", false)
                } else {
                    ("keyword", true)
                }
            }
            PublicSearchMode::Semantic => {
                if state.semantic_search().is_enabled() {
                    ("semantic", false)
                } else {
                    ("keyword", true)
                }
            }
        };
        return api_json_response(
            StatusCode::OK,
            json!({
                "query": raw_query,
                "data": [],
                "meta": {
                    "total": 0,
                    "limit": limit,
                    "mode": mode_label,
                    "fallback": fallback,
                }
            }),
        );
    }

    let site_fallback_chain: Option<Vec<String>> = site_opt
        .as_deref()
        .map(|site| graph.resolve_site_fallback_chain(site));

    // O(cluster_size) site-fallback visibility filter matching `EntryQuery::with_site_fallback(true)`:
    // ensures an entry is published, <= now, within `site_fallback_chain`, and not shadowed by a
    // higher-priority visible translation sibling in the same lineage cluster.
    let entry_visible_for_site_scope = |entry: &Entry| -> bool {
        if !is_entry_publicly_visible(entry, now) {
            return false;
        }
        if let Some(col) = collection_opt
            && entry.collection != col
        {
            return false;
        }
        let Some(ref chain) = site_fallback_chain else {
            return true;
        };
        let Some(my_rank) = chain.iter().position(|s| s == &entry.site) else {
            return false;
        };
        if my_rank == 0 {
            return true;
        }
        if let Some(cluster_ids) = graph.translation_cluster_ids(entry) {
            for sibling_id in cluster_ids {
                if sibling_id == &entry.id {
                    continue;
                }
                if let Some(sibling) = graph.entries_by_id.get(sibling_id)
                    && is_entry_publicly_visible(sibling, now)
                    && let Some(sib_rank) = chain.iter().position(|s| s == &sibling.site)
                    && sib_rank < my_rank
                {
                    return false;
                }
            }
        }
        true
    };

    // Fast indexed keyword search backed by the shared SQLite FTS5 WAL reader pool (O(log N) BM25),
    // verified against `synced_generation == graph.generation` (preventing stale redacted text leaks
    // during async sync windows) and adaptively paged with multi-site SQL pushdown (preventing draft
    // starvation). Returns `(ranked_hits, exact_visible_total)` so `meta.total` always reflects the
    // exact count of matching publicly visible entries and `mode=hybrid` receives full candidate depth.
    let compute_keyword_hits = |target_hits: usize, compute_exact_total: bool| {
        let state = &state;
        let graph = &graph;
        let raw_query = &raw_query;
        let tokens = &tokens;
        let site_opt = &site_opt;
        let site_fallback_chain = &site_fallback_chain;
        let entry_visible_for_site_scope = &entry_visible_for_site_scope;
        async move {
            if let Ok(fts) = state.search_index().await
                && fts.synced_generation() == graph.generation
            {
                let col_arr = collection_opt.map(|c| [c]);
                let site_refs: Option<Vec<&str>> = site_fallback_chain
                    .as_ref()
                    .map(|chain| chain.iter().map(String::as_str).collect());
                let first_page_size = target_hits
                    .saturating_add(target_hits / 2)
                    .clamp(24, 256);
                let wider_page_size = target_hits.saturating_mul(4).clamp(64, 256);
                let max_pages = 4usize;

                let mut seen_ids: HashSet<String> = HashSet::with_capacity(first_page_size);
                let mut filtered: Vec<SearchHit> =
                    Vec::with_capacity(target_hits.min(first_page_size));
                let mut offset = 0usize;
                let mut fts_exhausted = false;
                let mut fts_ok = true;

                for page_idx in 0..max_pages {
                    let page_size = if page_idx == 0 {
                        first_page_size
                    } else {
                        wider_page_size
                    };
                    match fts
                        .search_scoped_sites(
                            raw_query,
                            col_arr.as_ref().map(|a| a.as_slice()),
                            site_refs.as_deref(),
                            page_size,
                            offset,
                        )
                        .await
                    {
                        Ok(raw_hits) => {
                            let raw_len = raw_hits.len();
                            for hit in raw_hits {
                                let Some(entry) = graph.entries_by_id.get(&hit.entry_id) else {
                                    continue;
                                };
                                if entry.site != hit.site
                                    || entry.collection != hit.collection
                                    || !entry_visible_for_site_scope(entry)
                                {
                                    continue;
                                }
                                if seen_ids.insert(hit.entry_id.clone()) {
                                    filtered.push(hit);
                                }
                            }
                            if raw_len < page_size {
                                fts_exhausted = true;
                                break;
                            }
                            if filtered.len() >= target_hits {
                                break;
                            }
                            offset += raw_len;
                        }
                        Err(_) => {
                            fts_ok = false;
                            break;
                        }
                    }
                }

                if fts_ok && (fts_exhausted || filtered.len() >= target_hits) {
                    if fts_exhausted || !compute_exact_total {
                        let count = filtered.len();
                        return (filtered, Some(count));
                    }
                    if let Ok(all_ids) = fts
                        .search_scoped_sites_entry_ids(
                            raw_query,
                            col_arr.as_ref().map(|a| a.as_slice()),
                            site_refs.as_deref(),
                        )
                        .await
                    {
                        let mut counted_ids: HashSet<String> = HashSet::with_capacity(all_ids.len());
                        for (entry_id, row_col, row_site) in all_ids {
                            let Some(entry) = graph.entries_by_id.get(&entry_id) else {
                                continue;
                            };
                            if entry.site != row_site
                                || entry.collection != row_col
                                || !entry_visible_for_site_scope(entry)
                            {
                                continue;
                            }
                            counted_ids.insert(entry_id);
                        }
                        return (filtered, Some(counted_ids.len()));
                    }
                }
            }

            // Linear fallback (only if FTS5 initialization fails or is lagging).
            let mut entry_query = EntryQuery::new(graph)
                .status(EntryStatus::Published)
                .as_of(now);
            if let Some(col) = collection_opt {
                entry_query = entry_query.collection(col);
            }
            if let Some(ref site) = *site_opt {
                entry_query = entry_query.site(site).with_site_fallback(true);
            }
            let mut hits: Vec<SearchHit> = Vec::new();
            for entry in entry_query.get() {
                if !is_entry_publicly_visible(&entry, now) {
                    continue;
                }
                let (title, body_text) = extract_searchable_entry_fields_in_graph(&entry, graph);
                let Some(score) = score_entry_match(tokens, &title, &entry.slug, &body_text) else {
                    continue;
                };

                let snippet_source = if !body_text.is_empty() && has_any_token(&body_text, tokens) {
                    body_text.as_str()
                } else if !title.is_empty() {
                    title.as_str()
                } else {
                    entry.slug.as_str()
                };
                let snippet = build_safe_snippet(snippet_source, tokens);

                hits.push(SearchHit {
                    entry_id: entry.id.clone(),
                    collection: entry.collection.clone(),
                    site: entry.site.clone(),
                    title,
                    slug: entry.slug.clone(),
                    snippet,
                    score,
                });
            }

            hits.sort_by(|a, b| {
                b.score
                    .total_cmp(&a.score)
                    .then_with(|| a.entry_id.cmp(&b.entry_id))
                    .then_with(|| a.site.cmp(&b.site))
            });
            let total = hits.len();
            (hits, Some(total))
        }
    };

    let (effective_mode, fallback, ranked_hits, exact_total_override): (
        &str,
        bool,
        Vec<SearchHit>,
        Option<usize>,
    ) = match requested_mode {
        PublicSearchMode::Keyword => {
            let (hits, exact_total) = compute_keyword_hits(limit, true).await;
            ("keyword", false, hits, exact_total)
        }
        PublicSearchMode::Hybrid | PublicSearchMode::Semantic => {
            // Guard unauthenticated public semantic/hybrid queries per IPv4 / IPv6 `/64`
            // network so abusive traffic cannot burn workspace AI embedding quotas; fall back
            // cleanly to zero-cost keyword search when disabled or rate-limited.
            let semantic = state.semantic_search();
            let allowed_by_rate_limit = if semantic.is_enabled() {
                let ip_bucket = request.ip_network();
                let rate_key = format!("content_api:semantic_search:{ip_bucket}");
                let rpm = graph.config.ai.rate_limit_rpm.max(1);
                matches!(
                    rate_limit::attempt(&rate_key, Limit::per_minute(rpm)).await,
                    Ok(Ok(_))
                )
            } else {
                false
            };

            if !allowed_by_rate_limit {
                let (hits, exact_total) = compute_keyword_hits(limit, true).await;
                ("keyword", true, hits, exact_total)
            } else {
                let site_refs: Option<Vec<&str>> = site_fallback_chain
                    .as_ref()
                    .map(|chain| chain.iter().map(String::as_str).collect());
                let col_arr = collection_opt.map(|c| [c]);
                let fetch_limit = limit.saturating_mul(4).clamp(limit, 200);

                match semantic
                    .search_similar_scoped(
                        &raw_query,
                        col_arr.as_ref().map(|a| a.as_slice()),
                        site_refs.as_deref(),
                        true,
                        min_similarity,
                        fetch_limit,
                    )
                    .await
                {
                    Ok(raw_sem) => {
                        let visible_sem: Vec<SemanticHit> = raw_sem
                            .into_iter()
                            .filter(|hit| {
                                graph.entries_by_id.get(&hit.entry_id).is_some_and(|entry| {
                                    entry.site == hit.site
                                        && entry.collection == hit.collection
                                        && entry_visible_for_site_scope(entry)
                                })
                            })
                            .collect();

                        if requested_mode == PublicSearchMode::Hybrid {
                            let (keyword_hits, _) = compute_keyword_hits(fetch_limit, false).await;
                            let merged =
                                hybrid_rrf_merge(&keyword_hits, &visible_sem, usize::MAX);
                            ("hybrid", false, merged, None)
                        } else {
                            let sem_as_hits = visible_sem
                                .into_iter()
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
                            ("semantic", false, sem_as_hits, None)
                        }
                    }
                    Err(err) => {
                        if !matches!(err, SearchError::NotConfigured(_)) {
                            tracing::warn!(
                                target: "stoke::search::content_api",
                                error = %err,
                                "semantic search failed during public Content API query; falling back to keyword search"
                            );
                        }
                        let (hits, exact_total) = compute_keyword_hits(limit, true).await;
                        ("keyword", true, hits, exact_total)
                    }
                }
            }
        }
    };

    // Final defense-in-depth projection: strictly verify live public visibility & strip paths.
    let mut hits: Vec<PublicSearchHit> = ranked_hits
        .into_iter()
        .filter_map(|hit| {
            let entry = graph.entries_by_id.get(&hit.entry_id)?;
            if entry.site != hit.site
                || entry.collection != hit.collection
                || !is_entry_publicly_visible(entry, now)
            {
                return None;
            }
            Some(PublicSearchHit {
                id: entry.id.clone(),
                collection: entry.collection.clone(),
                site: entry.site.clone(),
                slug: entry.slug.clone(),
                uri: entry.uri.clone(),
                title: hit.title,
                published_at: entry.published_at,
                snippet: hit.snippet,
                score: hit.score,
            })
        })
        .collect();

    let total = exact_total_override.unwrap_or(hits.len()).max(hits.len());
    hits.truncate(limit);

    api_json_response(
        StatusCode::OK,
        json!({
            "query": raw_query,
            "data": hits,
            "meta": {
                "total": total,
                "limit": limit,
                "mode": effective_mode,
                "fallback": fallback,
            }
        }),
    )
}

// =============================================================================
// Internal Sanitization, Augmentation, Navigation & Search Helpers
// =============================================================================

fn parse_query_params(request: &Request) -> HashMap<String, String> {
    let raw_query = request.uri().query().unwrap_or("");
    url::form_urlencoded::parse(raw_query.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn parse_sort_dir(raw: Option<&str>) -> Option<SortDirection> {
    match raw?.trim().to_ascii_lowercase().as_str() {
        "asc" => Some(SortDirection::Asc),
        "desc" => Some(SortDirection::Desc),
        _ => None,
    }
}

fn resolve_requested_site(
    graph: &ContentGraph,
    requested: Option<&str>,
) -> Result<String, Response> {
    if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        if graph.config.site(raw).is_some() {
            return Ok(raw.to_owned());
        }
        return Err(api_error_response(
            StatusCode::NOT_FOUND,
            "site_not_found",
            format!("Site '{raw}' is not configured."),
        ));
    }

    let default_site = graph
        .config
        .default_site()
        .or_else(|| graph.config.sites.first())
        .map_or_else(|| "default".to_owned(), |s| s.handle.clone());
    Ok(default_site)
}

fn compute_content_api_etag(
    graph: &ContentGraph,
    assets_epoch: u64,
    now: DateTime<Utc>,
    discriminator: &str,
) -> String {
    // Include the next scheduled publish boundary (`published_at > now`, full sub-second precision)
    // and `assets_epoch` so ETags automatically roll over when scheduled entries mature OR when
    // asset sidecar metadata (`alt`, `caption`, `focal_point`) changes.
    let (next_sched_secs, next_sched_nanos) = graph
        .next_scheduled_publish_at(now)
        .map_or((0_i64, 0_u32), |dt| (dt.timestamp(), dt.timestamp_subsec_nanos()));
    let mut hasher = blake3::Hasher::new();
    hasher.update(&graph.instance_id().to_le_bytes());
    hasher.update(&graph.generation.to_le_bytes());
    hasher.update(&assets_epoch.to_le_bytes());
    hasher.update(&next_sched_secs.to_le_bytes());
    hasher.update(&next_sched_nanos.to_le_bytes());
    hasher.update(discriminator.as_bytes());
    hasher.finalize().to_hex()[..32].to_owned()
}

fn api_not_modified_response(etag: &str) -> Response {
    let mut resp = StatusCode::NOT_MODIFIED.into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CONTENT_API_CACHE_CONTROL),
    );
    let quoted = format!("\"{etag}\"");
    if let Ok(val) = HeaderValue::from_str(&quoted) {
        headers.insert(ETAG, val);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn api_json_response_with_etag(status: StatusCode, payload: Value, etag: &str) -> Response {
    let mut resp = api_json_response(status, payload);
    let quoted = format!("\"{etag}\"");
    if let Ok(val) = HeaderValue::from_str(&quoted) {
        resp.headers_mut().insert(ETAG, val);
    }
    resp
}

fn api_json_response(status: StatusCode, payload: Value) -> Response {
    let mut resp = (status, Json(payload)).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(CONTENT_API_CACHE_CONTROL),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    resp
}

fn augment_global_values(
    global: &GlobalSet,
    target_site: &str,
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> IndexMap<String, Value> {
    let resolved_blueprint = graph
        .blueprint_for_global(global)
        .map_or_else(|| global.blueprint.clone(), |bp| bp.key());

    // Synthetic in-memory Entry reusing the full 18-field-type Augmenter pipeline without
    // exposing `source_path` or touching disk.
    let synthetic = Entry {
        id: format!("__global__:{}:{}", global.site, global.handle),
        collection: "__globals__".to_owned(),
        blueprint: resolved_blueprint,
        site: global.site.clone(),
        origin_id: None,
        slug: global.handle.clone(),
        uri: None,
        status: EntryStatus::Published,
        published_at: None,
        updated_at: global.updated_at,
        updated_by: None,
        data: global.data.clone(),
        body_markdown: None,
        source_path: PathBuf::new(),
        content_hash: String::new(),
    };

    let augmented = Augmenter::new(graph)
        .with_published_as_of(now)
        .augment_for_site(&synthetic, target_site);
    let mut out = IndexMap::with_capacity(augmented.fields.len());
    for (key, val) in &augmented.fields {
        let projected = sanitize_augmented_value(val, graph, now).unwrap_or(Value::Null);
        out.insert(key.clone(), projected);
    }
    out
}

fn is_augmented_entry_public(entry: &AugmentedEntry, graph: &ContentGraph, now: DateTime<Utc>) -> bool {
    let graph_visible = graph
        .entry(&entry.id)
        .is_some_and(|raw| is_entry_publicly_visible(raw, now));
    graph_visible
        && entry.status == EntryStatus::Published
        && entry.published_at.is_none_or(|dt| dt <= now)
}

fn is_summary_public(summary: &AugmentedEntrySummary, graph: &ContentGraph, now: DateTime<Utc>) -> bool {
    let graph_visible = graph
        .entry(&summary.id)
        .is_some_and(|raw| is_entry_publicly_visible(raw, now));
    graph_visible
        && summary.status == EntryStatus::Published
        && summary.published_at.is_none_or(|dt| dt <= now)
}

fn sanitize_blocks(
    blocks: &[AugmentedBlock],
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> Vec<Value> {
    blocks
        .iter()
        .map(|block| {
            let mut values = Map::with_capacity(block.values.len());
            for (k, v) in &block.values {
                let projected = sanitize_augmented_value(v, graph, now).unwrap_or(Value::Null);
                values.insert(k.clone(), projected);
            }
            json!({
                "id": block.id,
                "block_type": block.block_type,
                "values": values,
            })
        })
        .collect()
}

/// Projects an [`AugmentedValue`] into clean public JSON, returning `None` when a related entry
/// or entry link points to a draft/unpublished/future-dated entry so callers can strip it.
fn sanitize_augmented_value(
    val: &AugmentedValue,
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> Option<Value> {
    match val {
        AugmentedValue::Null => Some(Value::Null),
        AugmentedValue::Bool(b) => Some(Value::Bool(*b)),
        AugmentedValue::Integer(i) => Some(json!(i)),
        AugmentedValue::Float(f) => Some(json!(f)),
        AugmentedValue::Date(d) => Some(json!(d)),
        AugmentedValue::DateTime(dt) => Some(json!(dt)),
        AugmentedValue::String(s) => Some(Value::String(s.clone())),
        AugmentedValue::Markdown(md) => Some(json!({
            "html": md.html,
            "plain_text": md.plain_text,
            "toc": md.toc,
        })),
        AugmentedValue::Aesop(aesop) => Some(json!({
            "html": aesop.html,
            "plain_text": aesop.plain_text,
            "blocks": sanitize_blocks(&aesop.blocks, graph, now),
        })),
        AugmentedValue::Replicator(blocks) => {
            Some(Value::Array(sanitize_blocks(blocks, graph, now)))
        }
        AugmentedValue::Entry(related) => {
            if !is_augmented_entry_public(related, graph, now) {
                return None;
            }
            let public_rel = PublicEntry::from_augmented(related, graph, now);
            serde_json::to_value(public_rel).ok()
        }
        AugmentedValue::EntrySummary(summary) => {
            if !is_summary_public(summary, graph, now) {
                return None;
            }
            serde_json::to_value(summary).ok()
        }
        AugmentedValue::Term(term) => {
            let public_term = PublicTerm::from_term(term);
            serde_json::to_value(public_term).ok()
        }
        AugmentedValue::Asset(asset) => serde_json::to_value(asset).ok(),
        AugmentedValue::Link(link) => {
            if link.kind.eq_ignore_ascii_case("entry") {
                let eid = link.entry_id.as_deref()?;
                let visible = graph
                    .entry(eid)
                    .is_some_and(|e| is_entry_publicly_visible(e, now));
                if !visible {
                    return None;
                }
            }
            serde_json::to_value(link).ok()
        }
        AugmentedValue::List(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                if let Some(projected) = sanitize_augmented_value(item, graph, now) {
                    out.push(projected);
                }
            }
            Some(Value::Array(out))
        }
        AugmentedValue::Map(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                let projected = sanitize_augmented_value(v, graph, now).unwrap_or(Value::Null);
                out.insert(k.clone(), projected);
            }
            Some(Value::Object(out))
        }
    }
}

fn sanitize_field_value(val: &FieldValue) -> Value {
    val.to_json_value().unwrap_or(Value::Null)
}

fn filter_nav_nodes(
    nodes: &[NavNode],
    target_site: &str,
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> Vec<PublicNavItem> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        let mut resolved_entry_id = node.entry_id.clone();
        let resolved_url = if let Some(eid) = node.entry_id.as_deref().filter(|s| !s.is_empty()) {
            let Some(raw_entry) = graph.entry(eid) else {
                continue;
            };
            let entry = graph.resolve_entry_for_site_matching(
                raw_entry,
                target_site,
                |cand| is_entry_publicly_visible(cand, now),
            );
            if !is_entry_publicly_visible(&entry, now) {
                continue;
            }
            resolved_entry_id = Some(entry.id.clone());
            node.url
                .clone()
                .or_else(|| graph.public_nav_entry_uri(&entry, target_site))
        } else {
            node.url.clone()
        };

        let children = filter_nav_nodes(&node.children, target_site, graph, now);
        let data = node
            .data
            .iter()
            .map(|(k, v)| (k.clone(), sanitize_field_value(v)))
            .collect();

        out.push(PublicNavItem {
            id: node.id.clone(),
            title: node.title.clone(),
            url: resolved_url,
            target: node.target.clone(),
            entry_id: resolved_entry_id,
            data,
            children,
        });
    }
    out
}

fn split_lower_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn count_word_matches(words: &[String], needle: &str, prefix: bool) -> usize {
    words
        .iter()
        .filter(|w| {
            if prefix {
                w.starts_with(needle)
            } else {
                w.as_str() == needle
            }
        })
        .count()
}

fn score_entry_match(
    tokens: &[SearchToken],
    title: &str,
    slug: &str,
    body_text: &str,
) -> Option<f64> {
    let title_words = split_lower_words(title);
    let slug_words = split_lower_words(slug);
    let body_words = split_lower_words(body_text);

    let last_idx = tokens.len().saturating_sub(1);
    let mut total_score = 0.0_f64;

    for (idx, tok) in tokens.iter().enumerate() {
        let needle = tok.text.to_lowercase();
        let allow_prefix = tok.explicit_prefix || idx == last_idx;

        let title_exact = title_words.iter().filter(|w| w.as_str() == needle).count();
        let title_prefix = if allow_prefix {
            title_words
                .iter()
                .filter(|w| w.as_str() != needle && w.starts_with(&needle))
                .count()
        } else {
            0
        };
        let slug_hits = count_word_matches(&slug_words, &needle, allow_prefix);
        let body_hits = count_word_matches(&body_words, &needle, allow_prefix);

        let token_hits = title_exact + title_prefix + slug_hits + body_hits;
        if token_hits == 0 {
            return None;
        }

        total_score += (title_exact as f64) * 10.0
            + (title_prefix as f64) * 6.0
            + (slug_hits as f64) * 5.0
            + ((body_hits.min(10)) as f64) * 2.0;
    }

    (total_score > 0.0).then_some(total_score)
}

fn has_any_token(text: &str, tokens: &[SearchToken]) -> bool {
    let words = split_lower_words(text);
    tokens.iter().any(|tok| {
        let needle = tok.text.to_lowercase();
        words.iter().any(|w| w.starts_with(&needle))
    })
}

fn build_safe_snippet(source: &str, tokens: &[SearchToken]) -> String {
    let lower_needles: Vec<String> = tokens.iter().map(|t| t.text.to_lowercase()).collect();

    // Map lowered UTF-8 byte offsets back to original character indices so Unicode case
    // expansions (e.g. `İ` -> `i\u{0307}`) never produce out-of-bounds slices.
    let chars: Vec<char> = source.chars().collect();
    let mut lower_source = String::with_capacity(source.len());
    let mut lower_byte_to_orig_char: Vec<usize> = Vec::with_capacity(source.len());
    for (char_idx, ch) in chars.iter().enumerate() {
        for lc in ch.to_lowercase() {
            let mut buf = [0u8; 4];
            let encoded = lc.encode_utf8(&mut buf);
            lower_source.push_str(encoded);
            lower_byte_to_orig_char.resize(lower_source.len(), char_idx);
        }
    }

    let first_match_char = lower_needles
        .iter()
        .filter_map(|needle| lower_source.find(needle.as_str()))
        .min()
        .and_then(|byte_idx| lower_byte_to_orig_char.get(byte_idx).copied())
        .unwrap_or(0)
        .min(chars.len());

    let half = SNIPPET_WINDOW_CHARS / 2;
    let start_char = first_match_char.saturating_sub(half).min(chars.len());
    let end_char = (start_char + SNIPPET_WINDOW_CHARS).min(chars.len());
    let window: String = chars[start_char..end_char].iter().collect();

    // Wrap matched alphanumeric words in `\u{0002}...\u{0003}` sentinels, then HTML-escape via
    // `sanitize_snippet_with_sentinels` so raw `<script>` tags in source text are neutralized.
    let mut marked = String::with_capacity(window.len() + 32);
    if start_char > 0 {
        marked.push_str("...");
    }

    let mut current_word = String::new();
    for ch in window.chars() {
        if ch.is_alphanumeric() {
            current_word.push(ch);
        } else {
            flush_marked_word(&mut marked, &mut current_word, &lower_needles);
            marked.push(ch);
        }
    }
    flush_marked_word(&mut marked, &mut current_word, &lower_needles);

    if end_char < chars.len() {
        marked.push_str("...");
    }

    sanitize_snippet_with_sentinels(&marked)
}

fn flush_marked_word(out: &mut String, word: &mut String, lower_needles: &[String]) {
    if word.is_empty() {
        return;
    }
    let lower = word.to_lowercase();
    let matched = lower_needles.iter().any(|needle| lower.starts_with(needle));
    if matched {
        out.push('\u{0002}');
        out.push_str(word);
        out.push('\u{0003}');
    } else {
        out.push_str(word);
    }
    word.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snippet_builder_escapes_html_and_wraps_matches_in_mark() {
        let tokens = sanitize_search_tokens("rust xss");
        let raw = "Learn <script>alert('xss')</script> with Rust safely!";
        let snippet = build_safe_snippet(raw, &tokens);

        assert!(!snippet.contains("<script>"), "XSS payload leaked: {snippet}");
        assert!(snippet.contains("&lt;script&gt;"), "expected escaped tag: {snippet}");
        assert!(snippet.contains("<mark>Rust</mark>"), "expected mark around Rust: {snippet}");
        assert!(snippet.contains("<mark>xss</mark>"), "expected mark around xss: {snippet}");
    }

    #[test]
    fn score_entry_match_requires_all_tokens_and_ranks_title_higher() {
        let tokens = sanitize_search_tokens("stoke cms");
        let title_hit = score_entry_match(&tokens, "Stoke CMS Guide", "guide", "overview").unwrap();
        let body_hit = score_entry_match(&tokens, "Overview", "overview", "stoke cms details").unwrap();
        assert!(title_hit > body_hit);

        let partial = score_entry_match(&tokens, "Stoke Only", "stoke", "no second word");
        assert!(partial.is_none());
    }

    #[test]
    fn snippet_builder_handles_unicode_case_expansion_without_panicking() {
        // `İ` (U+0130) expands from 1 char to 2 chars under `.to_lowercase()`.
        let raw = format!("{} rust engine", "İ".repeat(120));
        let tokens = sanitize_search_tokens("rust");
        let snippet = build_safe_snippet(&raw, &tokens);
        assert!(
            snippet.contains("<mark>rust</mark>"),
            "expected highlighted match after Unicode expansion: {snippet}"
        );
    }
}
