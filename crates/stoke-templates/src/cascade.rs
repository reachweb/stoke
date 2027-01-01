//! Seven-layer Data Cascade assembler (`T2.1`) and MiniJinja context bridge.
//!
//! [`DataCascade::assemble`] merges variables in strict documented precedence (later layers
//! override earlier top-level keys while preserving scoped namespaces such as `globals.*`,
//! `ancestors`, `entry.*`, `entry.raw.*`, and `request.query.*`):
//!
//! 1. **`config` / `site`** — brand configuration, site list, and active [`SiteConfig`].
//! 2. **`globals`** — all [`GlobalSet`] records resolved across `resolve_site_fallback_chain`
//!    (local site overrides fallback site). Stored under `globals.<handle>.<field>`, with fields
//!    also promoted to top-level so collection/ancestor/entry layers can override them, and any
//!    global set named `"site"` merged into the `site` object (preserving `site.handle` and
//!    keeping `site.locale` unless overridden).
//! 3. **`nav`** — all [`NavTree`] handles resolved across `resolve_site_fallback_chain` with
//!    `entry_id` -> URI resolution and `is_current` / `is_parent` active-trail flags (exposed
//!    under `nav.<handle>` and alias `navs.<handle>`).
//! 4. **Collection / Taxonomy / Custom route defaults** — `collection` (or `taxonomy` / `term`)
//!    metadata, default `layout`, and resolved `template`.
//! 5. **Ancestor tree entries** (for structured collections) — ordered root -> direct parent under
//!    `ancestors`, with non-null ancestor data fields promoted in root -> parent order so closer
//!    ancestors override further ancestors and global/collection defaults.
//! 6. **Augmented `entry`** — hydrated via [`Augmenter`] into `entry` (system metadata, augmented
//!    fields at `entry.<field>` and `entry.fields`, and unaugmented resolved fields at
//!    `entry.raw.<field>`), with entry fields and core metadata promoted to top-level.
//! 7. **`request`** — normalized `{ host, path, matched_path, query }` with strictly sanitized
//!    query parameters scoped exclusively under `request.query` (never able to clobber top-level
//!    CMS keys, while preventing an entry field named `request` from shadowing `request`).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, LazyLock, OnceLock, RwLock};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use stoke_core::augment::{
    AugmentedBlock, AugmentedEntry, AugmentedValue, Augmenter, RenderedAesop, RenderedMarkdown,
};
use stoke_core::config::SiteConfig;
use stoke_core::models::{CollectionConfig, Entry, NavNode, TaxonomyConfig, Term};
use stoke_core::schema::FieldValue;
use stoke_core::store::{ContentGraph, normalize_uri};

use crate::router::{
    RouteMatch, entry_template_candidates_in_graph, is_entry_visible, normalize_host,
    normalize_request_path, normalize_safe_template_path,
};

/// Maximum number of query parameters retained after sanitization.
pub const MAX_QUERY_PARAMS: usize = 64;

/// Maximum UTF-8 byte length permitted for a single query parameter key or value.
pub const MAX_QUERY_PARAM_BYTES: usize = 1024;

/// Maximum structured collection ancestor hops walked when assembling `ancestors`.
const MAX_ANCESTOR_HOPS: usize = 32;

/// Maximum navigation nesting depth walked when resolving [`NavNode`] trees.
const MAX_NAV_DEPTH: usize = 32;

/// Top-level cascade namespace keys that cannot be overwritten by promoted global, ancestor,
/// custom route, or entry fields.
const PROTECTED_NAMESPACE_KEYS: &[&str] = &[
    "config",
    "site",
    "globals",
    "nav",
    "navs",
    "collection",
    "taxonomy",
    "term",
    "ancestors",
    "entry",
    "request",
];

/// System routing keys on `site` that `content/globals/site.yaml` cannot overwrite.
const PROTECTED_SITE_CONFIG_KEYS: &[&str] = &[
    "handle",
    "url_prefix",
    "default",
    "fallback_site",
    "og_locale",
];

/// Entry identity/system keys that are never inherited from ancestor tree entries during Layer 5
/// promotion (each entry owns its own identity metadata in Layer 6).
const ANCESTOR_NON_INHERITED_KEYS: &[&str] = &[
    "id",
    "slug",
    "uri",
    "local_uri",
    "title",
    "status",
    "blueprint",
    "origin_id",
    "published_at",
    "updated_at",
    "updated_by",
    "content_hash",
    "template",
    "seo_title",
    "seo_description",
    "seo_canonical",
    "seo_image",
    "seo_noindex",
    "seo_schema_type",
    "seo_json_ld",
];

/// Sanitized HTTP request metadata passed into [`DataCascade::assemble`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CascadeRequest {
    /// Request `Host` header value (normalized on assembly).
    pub host: String,
    /// Request path (normalized on assembly).
    pub path: String,
    /// Query parameters (sanitized on construction and assembly).
    pub query_params: IndexMap<String, String>,
}

impl CascadeRequest {
    /// Creates a [`CascadeRequest`] with normalized host/path and sanitized query parameters.
    #[must_use]
    pub fn new(
        host: impl Into<String>,
        path: impl Into<String>,
        query_params: IndexMap<String, String>,
    ) -> Self {
        Self {
            host: normalize_host(&host.into()),
            path: normalize_request_path(&path.into()),
            query_params: sanitize_query_map(&query_params),
        }
    }

    /// Parses a raw request URI (with optional `?query` and `#fragment`) into a sanitized
    /// [`CascadeRequest`].
    #[must_use]
    pub fn from_uri(host: impl Into<String>, raw_path: impl AsRef<str>) -> Self {
        let raw = raw_path.as_ref();
        let without_fragment = raw.split_once('#').map_or(raw, |(before, _)| before);
        let (path_part, query_part) = without_fragment
            .split_once('?')
            .map_or((without_fragment, ""), |(p, q)| (p, q));

        Self {
            host: normalize_host(&host.into()),
            path: normalize_uri(path_part.trim()),
            query_params: parse_and_sanitize_query_string(query_part),
        }
    }

    /// Returns a freshly sanitized copy of `self.query_params`.
    #[must_use]
    pub fn sanitized_query_params(&self) -> IndexMap<String, String> {
        sanitize_query_map(&self.query_params)
    }
}

/// Resolved navigation menu node exposed in `nav.<handle>`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedNavNode {
    /// Optional navigation item ID.
    pub id: Option<String>,
    /// Display title.
    pub title: String,
    /// Resolved URL (from referenced `entry_id`'s URI or explicit `url`).
    pub url: Option<String>,
    /// Referenced collection entry ID, if any.
    pub entry_id: Option<String>,
    /// Optional HTML link target (e.g. `"_blank"`).
    pub target: Option<String>,
    /// Custom metadata fields attached to the navigation node.
    pub data: IndexMap<String, Value>,
    /// `true` when this node's URL matches the currently matched route path.
    pub is_current: bool,
    /// `true` when any descendant node has `is_current == true`.
    pub is_parent: bool,
    /// Resolved child navigation nodes.
    pub children: Vec<ResolvedNavNode>,
}

/// Maximum cached `(graph_instance, generation, site)` base-cascade entries kept in memory.
const MAX_BASE_CASCADE_CACHE_ENTRIES: usize = 256;

struct CachedBaseCascade {
    json_vars: IndexMap<String, Value>,
    minijinja_vars: OnceLock<IndexMap<String, minijinja::Value>>,
}

type BaseCascadeCacheKey = (u64, u64, String);

static BASE_CASCADE_CACHE: LazyLock<RwLock<HashMap<BaseCascadeCacheKey, Arc<CachedBaseCascade>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn cached_site_base_cascade(graph: &ContentGraph, site: &SiteConfig) -> Arc<CachedBaseCascade> {
    let key = (graph.instance_id(), graph.generation, site.handle.clone());
    if let Ok(guard) = BASE_CASCADE_CACHE.read()
        && let Some(hit) = guard.get(&key)
    {
        return Arc::clone(hit);
    }

    let mut variables: IndexMap<String, Value> = IndexMap::new();
    let config_val = build_config_value(graph);
    let mut site_obj = build_site_object(site);
    variables.insert("config".to_owned(), config_val);
    variables.insert("site".to_owned(), Value::Object(site_obj.clone()));

    let global_chain = graph.global_fallback_chain(&site.handle);
    let globals_by_handle = collect_merged_globals(graph, &global_chain);
    let mut globals_obj = Map::new();
    for (handle, fields) in &globals_by_handle {
        globals_obj.insert(handle.clone(), Value::Object(fields.clone()));
    }
    variables.insert("globals".to_owned(), Value::Object(globals_obj));

    for (handle, fields) in &globals_by_handle {
        if handle == "site" {
            continue;
        }
        promote_json_map(&mut variables, fields);
    }
    if let Some(site_global) = globals_by_handle.get("site") {
        promote_json_map(&mut variables, site_global);
        for (k, v) in site_global {
            if PROTECTED_SITE_CONFIG_KEYS.contains(&k.as_str()) {
                continue;
            }
            site_obj.insert(k.clone(), v.clone());
        }
        variables.insert("site".to_owned(), Value::Object(site_obj));
    }

    let entry = Arc::new(CachedBaseCascade {
        json_vars: variables,
        minijinja_vars: OnceLock::new(),
    });
    if let Ok(mut guard) = BASE_CASCADE_CACHE.write() {
        if guard.len() >= MAX_BASE_CASCADE_CACHE_ENTRIES {
            guard.clear();
        }
        guard.insert(key, Arc::clone(&entry));
    }
    entry
}

/// Assembled template rendering context produced by [`DataCascade::assemble`].
#[derive(Debug, Clone)]
pub struct DataCascade {
    variables: IndexMap<String, Value>,
    template: String,
    template_candidates: Vec<String>,
}

impl DataCascade {
    /// Assembles the full 7-layer Data Cascade for `resolved` using default [`Augmenter`] settings.
    ///
    /// Navigation items pointing to draft or future-dated entries are omitted from public renders
    /// unless `resolved` itself matched an unpublished/future preview entry.
    #[must_use]
    pub fn assemble(
        graph: &ContentGraph,
        resolved: &RouteMatch,
        request: &CascadeRequest,
    ) -> Self {
        let augmenter = Augmenter::new(graph);
        Self::assemble_with_augmenter(&augmenter, resolved, request)
    }

    /// Assembles the full 7-layer Data Cascade using a caller-configured [`Augmenter`].
    #[must_use]
    pub fn assemble_with_augmenter(
        augmenter: &Augmenter<'_>,
        resolved: &RouteMatch,
        request: &CascadeRequest,
    ) -> Self {
        let now = Utc::now();
        let include_drafts = matches!(
            resolved,
            RouteMatch::Entry { entry, .. } if !is_entry_visible(entry, false, now)
        );
        Self::assemble_with_options(augmenter, resolved, request, include_drafts, now)
    }

    /// Assembles the full 7-layer Data Cascade with explicit draft-visibility and clock settings.
    #[must_use]
    pub fn assemble_with_options(
        augmenter: &Augmenter<'_>,
        resolved: &RouteMatch,
        request: &CascadeRequest,
        include_drafts: bool,
        now: DateTime<Utc>,
    ) -> Self {
        Self::assemble_internal(augmenter, resolved, request, include_drafts, now, true)
    }

    /// Assembles Layers 1–5 and Layer 7 of the Data Cascade without running eager Layer 6 entry
    /// augmentation (`augmenter.augment(entry)`).
    ///
    /// Intended for callers pairing the base cascade with [`crate::lazy_entry::LazyCascadeContext`]
    /// and [`crate::lazy_entry::LazyEntry`] so entry fields, Markdown, and relations hydrate
    /// strictly on demand without paying double augmentation cost on every public page request.
    #[must_use]
    pub fn assemble_lazy_base_with_options(
        augmenter: &Augmenter<'_>,
        resolved: &RouteMatch,
        request: &CascadeRequest,
        include_drafts: bool,
        now: DateTime<Utc>,
    ) -> Self {
        Self::assemble_internal(augmenter, resolved, request, include_drafts, now, false)
    }

    /// Assembles Layers 1–5 and Layer 7 directly into a MiniJinja variable map, reusing the
    /// generation-cached Layer 1–2 (`config`, `site`, `globals`) `minijinja::Value` map so hot
    /// SSR renders, static exports, and link checks skip repeated JSON serialization and
    /// `serde_json::Value -> minijinja::Value` conversion of immutable site globals.
    #[must_use]
    pub fn assemble_lazy_minijinja_base_with_options(
        augmenter: &Augmenter<'_>,
        resolved: &RouteMatch,
        request: &CascadeRequest,
        include_drafts: bool,
        now: DateTime<Utc>,
    ) -> IndexMap<String, minijinja::Value> {
        let graph = augmenter.graph;
        let site = resolved.site();
        let site_chain = graph.resolve_site_fallback_chain(&site.handle);

        // Layers 1–2: clone cached MiniJinja values (O(K) cheap ref-count bumps).
        let cached_base = cached_site_base_cascade(graph, site);
        let mut variables: IndexMap<String, minijinja::Value> = cached_base
            .minijinja_vars
            .get_or_init(|| {
                cached_base
                    .json_vars
                    .iter()
                    .map(|(k, v)| (k.clone(), minijinja::Value::from_serialize(v)))
                    .collect()
            })
            .clone();

        // Layer 3: `nav` handles (with active-trail flags for `resolved.matched_path()`).
        let nav_obj = collect_resolved_navs(
            graph,
            &site_chain,
            site,
            resolved.matched_path(),
            include_drafts,
            now,
        );
        let nav_val = minijinja::Value::from_serialize(&nav_obj);
        variables.insert("nav".to_owned(), nav_val.clone());
        variables.insert("navs".to_owned(), nav_val);

        // Layer 4: Collection / Taxonomy / Custom route defaults.
        variables.insert(
            "template".to_owned(),
            minijinja::Value::from(resolved.template()),
        );

        match resolved {
            RouteMatch::Entry {
                collection: Some(col),
                ..
            }
            | RouteMatch::CollectionArchive {
                collection: col, ..
            } => {
                variables.insert(
                    "collection".to_owned(),
                    minijinja::Value::from_serialize(build_collection_value(col)),
                );
                if let Some(layout) = col
                    .layout
                    .as_deref()
                    .and_then(normalize_safe_template_path)
                {
                    variables.insert("layout".to_owned(), minijinja::Value::from(layout));
                }
            }
            RouteMatch::TaxonomyIndex { taxonomy, .. } => {
                variables.insert(
                    "taxonomy".to_owned(),
                    minijinja::Value::from_serialize(build_taxonomy_value(taxonomy)),
                );
                if let Some(layout) = taxonomy
                    .layout
                    .as_deref()
                    .and_then(normalize_safe_template_path)
                {
                    variables.insert("layout".to_owned(), minijinja::Value::from(layout));
                }
            }
            RouteMatch::TaxonomyTerm { taxonomy, term, .. } => {
                variables.insert(
                    "taxonomy".to_owned(),
                    minijinja::Value::from_serialize(build_taxonomy_value(taxonomy)),
                );
                if let Some(layout) = taxonomy
                    .layout
                    .as_deref()
                    .and_then(normalize_safe_template_path)
                {
                    variables.insert("layout".to_owned(), minijinja::Value::from(layout));
                }
                let term_val = build_term_value(Some(graph), Some(&site.handle), term);
                variables.insert(
                    "term".to_owned(),
                    minijinja::Value::from_serialize(&term_val),
                );
                let mut promoted_term: IndexMap<String, Value> = IndexMap::new();
                promote_term_fields(&mut promoted_term, graph, &site.handle, term);
                for (k, v) in promoted_term {
                    variables.insert(k, minijinja::Value::from_serialize(&v));
                }
            }
            RouteMatch::Custom { route, params, .. } => {
                let mut promoted: IndexMap<String, Value> = IndexMap::new();
                let route_data: Map<String, Value> = route
                    .data
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                promote_json_map(&mut promoted, &route_data);
                for (k, v) in promoted {
                    variables.insert(k, minijinja::Value::from_serialize(&v));
                }
                let params_val = minijinja::Value::from_iter(
                    params
                        .iter()
                        .map(|(k, v)| (k.clone(), minijinja::Value::from(v.as_str()))),
                );
                variables.insert("route_params".to_owned(), params_val);
            }
            RouteMatch::Entry {
                collection: None, ..
            }
            | RouteMatch::NotFound { .. } => {}
        }

        // Layer 5: Ancestor tree entries (fast path when non-structured / root page).
        if let RouteMatch::Entry { entry, .. } = resolved {
            let ancestor_entries = collect_ancestor_entries(graph, entry, include_drafts, now);
            if ancestor_entries.is_empty() {
                variables.insert(
                    "ancestors".to_owned(),
                    minijinja::Value::from(Vec::<minijinja::Value>::new()),
                );
            } else {
                let visibility = CascadeVisibility {
                    graph,
                    include_drafts,
                    now,
                };
                let effective_augmenter = if include_drafts {
                    augmenter.clone()
                } else {
                    augmenter.clone().with_published_as_of(now)
                };
                let ancestor_augmenter = effective_augmenter
                    .with_max_depth(augmenter.max_depth.min(1));
                let mut ancestor_values = Vec::with_capacity(ancestor_entries.len());
                let mut promoted_ancestors: IndexMap<String, Value> = IndexMap::new();

                for ancestor in &ancestor_entries {
                    let ancestor_aug = ancestor_augmenter.augment_for_site(ancestor, &site.handle);
                    let ancestor_summary = ancestor_augmenter.entry_summary(ancestor, false);
                    ancestor_values.push(build_ancestor_value(
                        ancestor,
                        &ancestor_summary,
                        &ancestor_aug,
                        Some(&visibility),
                    ));
                    for (k, v) in &ancestor_aug.fields {
                        if is_protected_namespace_key(k)
                            || is_ancestor_non_inherited_key(k)
                            || matches!(v, AugmentedValue::Null)
                        {
                            continue;
                        }
                        let json_val = augmented_value_to_json_filtered(v, Some(&visibility));
                        if json_val.is_null() {
                            continue;
                        }
                        promote_safe_field(&mut promoted_ancestors, k, json_val);
                    }
                }
                for (k, v) in promoted_ancestors {
                    variables.insert(k, minijinja::Value::from_serialize(&v));
                }
                variables.insert(
                    "ancestors".to_owned(),
                    minijinja::Value::from_serialize(&ancestor_values),
                );
            }
        }

        // Layer 7: `request` query params.
        let sanitized_query = request.sanitized_query_params();
        let query_val = minijinja::Value::from_iter(
            sanitized_query
                .into_iter()
                .map(|(k, v)| (k, minijinja::Value::from(v))),
        );
        let request_val = minijinja::Value::from_iter([
            (
                "host".to_owned(),
                minijinja::Value::from(normalize_host(&request.host)),
            ),
            (
                "path".to_owned(),
                minijinja::Value::from(normalize_request_path(&request.path)),
            ),
            (
                "matched_path".to_owned(),
                minijinja::Value::from(resolved.matched_path()),
            ),
            ("query".to_owned(), query_val),
        ]);
        variables.insert("request".to_owned(), request_val);

        variables
    }

    fn assemble_internal(
        augmenter: &Augmenter<'_>,
        resolved: &RouteMatch,
        request: &CascadeRequest,
        include_drafts: bool,
        now: DateTime<Utc>,
        include_entry_layer: bool,
    ) -> Self {
        let graph = augmenter.graph;
        let site = resolved.site();
        let site_chain = graph.resolve_site_fallback_chain(&site.handle);

        // Layers 1–2: reuse generation-cached `config`, `site`, `globals`, and promoted globals.
        let cached_base = cached_site_base_cascade(graph, site);
        let mut variables: IndexMap<String, Value> = cached_base.json_vars.clone();

        // ---------------------------------------------------------------------
        // Layer 3: `nav` handles (with site fallback inheritance)
        // ---------------------------------------------------------------------
        let nav_obj = collect_resolved_navs(
            graph,
            &site_chain,
            site,
            resolved.matched_path(),
            include_drafts,
            now,
        );
        variables.insert("nav".to_owned(), Value::Object(nav_obj.clone()));
        variables.insert("navs".to_owned(), Value::Object(nav_obj));

        // ---------------------------------------------------------------------
        // Layer 4: Collection / Taxonomy / Custom route defaults
        // ---------------------------------------------------------------------
        variables.insert(
            "template".to_owned(),
            Value::String(resolved.template().to_owned()),
        );

        match resolved {
            RouteMatch::Entry {
                collection: Some(col),
                ..
            }
            | RouteMatch::CollectionArchive {
                collection: col, ..
            } => {
                variables.insert("collection".to_owned(), build_collection_value(col));
                if let Some(layout) = col
                    .layout
                    .as_deref()
                    .and_then(normalize_safe_template_path)
                {
                    variables.insert("layout".to_owned(), Value::String(layout));
                }
            }
            RouteMatch::TaxonomyIndex { taxonomy, .. } => {
                variables.insert("taxonomy".to_owned(), build_taxonomy_value(taxonomy));
                if let Some(layout) = taxonomy
                    .layout
                    .as_deref()
                    .and_then(normalize_safe_template_path)
                {
                    variables.insert("layout".to_owned(), Value::String(layout));
                }
            }
            RouteMatch::TaxonomyTerm { taxonomy, term, .. } => {
                variables.insert("taxonomy".to_owned(), build_taxonomy_value(taxonomy));
                if let Some(layout) = taxonomy
                    .layout
                    .as_deref()
                    .and_then(normalize_safe_template_path)
                {
                    variables.insert("layout".to_owned(), Value::String(layout));
                }
                let term_val = build_term_value(Some(graph), Some(&site.handle), term);
                variables.insert("term".to_owned(), term_val);
                promote_term_fields(&mut variables, graph, &site.handle, term);
            }
            RouteMatch::Custom { route, params, .. } => {
                promote_json_map(&mut variables, &route.data.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
                let params_map: Map<String, Value> = params
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                variables.insert("route_params".to_owned(), Value::Object(params_map));
            }
            RouteMatch::Entry {
                collection: None, ..
            }
            | RouteMatch::NotFound { .. } => {}
        }

        // ---------------------------------------------------------------------
        // Layer 5 & Layer 6: Ancestor tree entries + Augmented `entry`
        // ---------------------------------------------------------------------
        if let RouteMatch::Entry { entry, .. } = resolved {
            let ancestor_entries = collect_ancestor_entries(graph, entry, include_drafts, now);
            let needs_augmenter = !ancestor_entries.is_empty() || include_entry_layer;
            let visibility = CascadeVisibility {
                graph,
                include_drafts,
                now,
            };
            let effective_augmenter = if needs_augmenter {
                Some(if include_drafts {
                    augmenter.clone()
                } else {
                    augmenter.clone().with_published_as_of(now)
                })
            } else {
                None
            };

            let mut ancestor_values = Vec::with_capacity(ancestor_entries.len());
            if !ancestor_entries.is_empty()
                && let Some(ref eff_aug) = effective_augmenter
            {
                let ancestor_augmenter = eff_aug
                    .clone()
                    .with_max_depth(eff_aug.max_depth.min(1));

                for ancestor in &ancestor_entries {
                    let ancestor_aug = ancestor_augmenter.augment_for_site(ancestor, &site.handle);
                    let ancestor_summary = ancestor_augmenter.entry_summary(ancestor, false);
                    ancestor_values.push(build_ancestor_value(
                        ancestor,
                        &ancestor_summary,
                        &ancestor_aug,
                        Some(&visibility),
                    ));

                    // Promote non-null ancestor fields in root -> direct-parent order so closer
                    // ancestors override further ancestors and global/collection defaults.
                    for (k, v) in &ancestor_aug.fields {
                        if is_protected_namespace_key(k)
                            || is_ancestor_non_inherited_key(k)
                            || matches!(v, AugmentedValue::Null)
                        {
                            continue;
                        }
                        let json_val = augmented_value_to_json_filtered(v, Some(&visibility));
                        if json_val.is_null() {
                            continue;
                        }
                        promote_safe_field(&mut variables, k, json_val);
                    }
                }
            }
            variables.insert("ancestors".to_owned(), Value::Array(ancestor_values));

            // Layer 6: Augmented `entry` (skipped when caller pairs base cascade with `LazyEntry`).
            if include_entry_layer
                && let Some(ref effective_augmenter) = effective_augmenter
            {
                let augmented = effective_augmenter.augment_for_site(entry, &site.handle);
                let raw_map = build_resolved_raw_entry_map(graph, entry, &augmented);
                let entry_val = build_augmented_entry_value(
                    entry.uri.as_deref(),
                    &augmented,
                    Some(raw_map),
                    Some(&visibility),
                );
                variables.insert("entry".to_owned(), entry_val);

                // Promote augmented entry fields to top-level (overriding globals, collection
                // defaults, and ancestor values). Skip `AugmentedValue::Null` unless explicitly
                // present in `entry.data` so unset optional blueprint fields preserve inherited
                // cascade defaults.
                for (k, aug_val) in &augmented.fields {
                    if is_protected_namespace_key(k) {
                        continue;
                    }
                    if matches!(aug_val, AugmentedValue::Null) && !entry.data.contains_key(k) {
                        continue;
                    }
                    promote_safe_field(
                        &mut variables,
                        k,
                        augmented_value_to_json_filtered(aug_val, Some(&visibility)),
                    );
                }

                // Promote core entry metadata to top-level.
                promote_core_entry_metadata(&mut variables, entry, &augmented);
            }
        }

        // ---------------------------------------------------------------------
        // Layer 7: `request` query params (sanitized, scoped under `request`)
        // ---------------------------------------------------------------------
        let sanitized_query = request.sanitized_query_params();
        let query_obj: Map<String, Value> = sanitized_query
            .into_iter()
            .map(|(k, v)| (k, Value::String(v)))
            .collect();

        let mut request_obj = Map::new();
        request_obj.insert("host".to_owned(), Value::String(normalize_host(&request.host)));
        request_obj.insert(
            "path".to_owned(),
            Value::String(normalize_request_path(&request.path)),
        );
        request_obj.insert(
            "matched_path".to_owned(),
            Value::String(resolved.matched_path().to_owned()),
        );
        request_obj.insert("query".to_owned(), Value::Object(query_obj));
        variables.insert("request".to_owned(), Value::Object(request_obj));

        Self {
            variables,
            template: resolved.template().to_owned(),
            template_candidates: resolved.template_candidates().to_vec(),
        }
    }

    /// Convenience helper assembling a [`DataCascade`] directly for a known [`Entry`].
    #[must_use]
    pub fn assemble_for_entry(
        graph: &ContentGraph,
        site: &SiteConfig,
        entry: &Arc<Entry>,
        request: &CascadeRequest,
    ) -> Self {
        let collection = graph.collections.get(&entry.collection).cloned();
        let template_candidates =
            entry_template_candidates_in_graph(graph, entry, collection.as_deref());
        let template = template_candidates
            .first()
            .cloned()
            .unwrap_or_else(|| "default.html".to_owned());
        let matched_path = entry
            .uri
            .as_deref()
            .map(normalize_uri)
            .unwrap_or_else(|| normalize_request_path(&request.path));
        let fallback_from_site = if entry.site != site.handle {
            Some(entry.site.clone())
        } else {
            None
        };

        let resolved = RouteMatch::Entry {
            site: site.clone(),
            matched_path,
            entry: Arc::clone(entry),
            collection,
            fallback_from_site,
            template,
            template_candidates,
        };
        Self::assemble(graph, &resolved, request)
    }

    /// Returns all assembled top-level cascade variables in deterministic insertion order.
    #[must_use]
    pub const fn variables(&self) -> &IndexMap<String, Value> {
        &self.variables
    }

    /// Consumes the cascade and returns the underlying variable map.
    #[must_use]
    pub fn into_variables(self) -> IndexMap<String, Value> {
        self.variables
    }

    /// Looks up a single top-level variable by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.variables.get(key)
    }

    /// Returns the primary resolved template path.
    #[must_use]
    pub fn template(&self) -> &str {
        &self.template
    }

    /// Returns the ordered fallback list of candidate template paths.
    #[must_use]
    pub fn template_candidates(&self) -> &[String] {
        &self.template_candidates
    }

    /// Converts the assembled cascade into a [`minijinja::Value`] ready for template rendering.
    #[must_use]
    pub fn to_minijinja_value(&self) -> minijinja::Value {
        minijinja::Value::from_serialize(&self.variables)
    }
}

// =============================================================================
// Layer Builders
// =============================================================================

fn build_config_value(graph: &ContentGraph) -> Value {
    let brand = &graph.config.brand;
    let mut brand_obj = Map::new();
    brand_obj.insert("name".to_owned(), Value::String(brand.name.clone()));
    brand_obj.insert(
        "accent_hex".to_owned(),
        Value::String(brand.accent_hex.clone()),
    );
    brand_obj.insert(
        "cp_prefix".to_owned(),
        Value::String(brand.cp_prefix.clone()),
    );
    brand_obj.insert(
        "logo_svg".to_owned(),
        brand
            .logo_svg
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );

    let sites_arr: Vec<Value> = graph
        .config
        .sites
        .iter()
        .map(|s| Value::Object(build_site_object(s)))
        .collect();

    let mut cfg_obj = Map::new();
    cfg_obj.insert("brand".to_owned(), Value::Object(brand_obj));
    cfg_obj.insert("sites".to_owned(), Value::Array(sites_arr));
    Value::Object(cfg_obj)
}

fn build_site_object(site: &SiteConfig) -> Map<String, Value> {
    let mut obj = Map::new();
    obj.insert("handle".to_owned(), Value::String(site.handle.clone()));
    obj.insert("name".to_owned(), Value::String(site.name.clone()));
    obj.insert("locale".to_owned(), Value::String(site.locale.clone()));
    obj.insert(
        "og_locale".to_owned(),
        site.og_locale
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "url_prefix".to_owned(),
        Value::String(site.url_prefix.clone()),
    );
    obj.insert("url".to_owned(), Value::String(site.url.clone()));
    obj.insert("default".to_owned(), Value::Bool(site.default));
    obj.insert(
        "fallback_site".to_owned(),
        site.fallback_site
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj
}

fn collect_merged_globals(
    graph: &ContentGraph,
    site_chain: &[String],
) -> IndexMap<String, Map<String, Value>> {
    let chain_set: HashSet<&str> = site_chain.iter().map(String::as_str).collect();
    let mut handles: BTreeSet<&str> = BTreeSet::new();
    for (site_handle, global_handle) in graph.globals.keys() {
        if chain_set.contains(site_handle.as_str()) {
            handles.insert(global_handle.as_str());
        }
    }

    let mut out = IndexMap::with_capacity(handles.len());
    let primary_site = site_chain.first().map(String::as_str).unwrap_or("default");
    for handle in handles {
        let mut merged = Map::new();
        if let Some(effective) = graph.merged_global_data(primary_site, handle) {
            for (k, fv) in &effective {
                merged.insert(k.clone(), field_value_to_json(fv));
            }
        }
        out.insert(handle.to_owned(), merged);
    }
    out
}

fn collect_resolved_navs(
    graph: &ContentGraph,
    site_chain: &[String],
    site: &SiteConfig,
    matched_path: &str,
    include_drafts: bool,
    now: DateTime<Utc>,
) -> Map<String, Value> {
    let chain_set: HashSet<&str> = site_chain.iter().map(String::as_str).collect();
    let mut handles: BTreeSet<&str> = BTreeSet::new();
    for (site_handle, nav_handle) in graph.navigations.keys() {
        if chain_set.contains(site_handle.as_str()) {
            handles.insert(nav_handle.as_str());
        }
    }

    let mut nav_map = Map::new();
    for handle in handles {
        for candidate_site in site_chain {
            if let Some(nav_tree) = graph
                .navigations
                .get(&(candidate_site.clone(), handle.to_owned()))
            {
                let resolved_nodes: Vec<ResolvedNavNode> = nav_tree
                    .tree
                    .iter()
                    .filter_map(|node| {
                        resolve_nav_node(graph, site, node, matched_path, include_drafts, now, 0)
                    })
                    .collect();
                let val = serde_json::to_value(&resolved_nodes).unwrap_or(Value::Array(Vec::new()));
                nav_map.insert(handle.to_owned(), val);
                break;
            }
        }
    }
    nav_map
}

pub(crate) fn resolve_nav_node(
    graph: &ContentGraph,
    site: &SiteConfig,
    node: &NavNode,
    matched_path: &str,
    include_drafts: bool,
    now: DateTime<Utc>,
    depth: usize,
) -> Option<ResolvedNavNode> {
    let mut resolved_entry_id = node.entry_id.clone();
    let resolved_url = if let Some(id) = node.entry_id.as_deref() {
        if let Some(raw_entry) = graph.entry(id) {
            let entry = graph.resolve_entry_for_site_matching(
                raw_entry,
                &site.handle,
                |cand| is_entry_visible(cand, include_drafts, now),
            );
            if !is_entry_visible(&entry, include_drafts, now) {
                return None;
            }
            resolved_entry_id = Some(entry.id.clone());
            graph
                .public_nav_entry_uri(&entry, &site.handle)
                .or_else(|| node.url.clone())
        } else {
            node.url.clone()
        }
    } else {
        node.url.as_deref().map(|raw| {
            apply_trailing_slash_to_nav_url(raw, graph.config.trailing_slash)
        })
    };

    let is_current = resolved_url
        .as_deref()
        .is_some_and(|url| nav_url_matches_path(url, &site.url_prefix, matched_path));

    let children = if depth < MAX_NAV_DEPTH {
        node.children
            .iter()
            .filter_map(|child| {
                resolve_nav_node(
                    graph,
                    site,
                    child,
                    matched_path,
                    include_drafts,
                    now,
                    depth + 1,
                )
            })
            .collect()
    } else {
        Vec::new()
    };

    let is_parent = children.iter().any(|c| c.is_current || c.is_parent);

    let data: IndexMap<String, Value> = node
        .data
        .iter()
        .map(|(k, v)| (k.clone(), field_value_to_json(v)))
        .collect();

    Some(ResolvedNavNode {
        id: node.id.clone(),
        title: node.title.clone(),
        url: resolved_url,
        entry_id: resolved_entry_id,
        target: node.target.clone(),
        data,
        is_current,
        is_parent,
        children,
    })
}

fn apply_trailing_slash_to_nav_url(
    raw: &str,
    mode: stoke_core::config::TrailingSlashMode,
) -> String {
    if mode == stoke_core::config::TrailingSlashMode::Never {
        return raw.to_owned();
    }
    let trimmed = raw.trim();
    if !trimmed.starts_with('/') || trimmed.starts_with("//") {
        return raw.to_owned();
    }
    let split_idx = trimmed.find(['?', '#']).unwrap_or(trimmed.len());
    let (path, suffix) = trimmed.split_at(split_idx);
    let formatted = stoke_core::store::graph::apply_trailing_slash(path, mode);
    format!("{formatted}{suffix}")
}

pub(crate) fn prefix_site_url(site_url_prefix: &str, entry_uri: &str) -> String {
    let normalized_prefix = normalize_uri(site_url_prefix);
    let normalized_uri = normalize_uri(entry_uri);
    if normalized_prefix == "/" {
        normalized_uri
    } else if normalized_uri == "/" {
        normalized_prefix
    } else {
        format!("{normalized_prefix}{normalized_uri}")
    }
}

pub(crate) fn nav_url_matches_path(url: &str, site_url_prefix: &str, matched_path: &str) -> bool {
    let trimmed = url.trim();
    if !trimmed.starts_with('/') || trimmed.starts_with("//") {
        return false;
    }

    let normalized_url = normalize_request_path(trimmed);
    let normalized_matched = normalize_uri(matched_path);
    if normalized_url == normalized_matched {
        return true;
    }

    let normalized_prefix = normalize_uri(site_url_prefix);
    if normalized_prefix != "/" {
        let strip_prefix = |p: &str| -> String {
            if p == normalized_prefix {
                "/".to_owned()
            } else if let Some(rest) = p.strip_prefix(&normalized_prefix)
                && rest.starts_with('/')
            {
                normalize_uri(rest)
            } else {
                p.to_owned()
            }
        };
        if strip_prefix(&normalized_url) == strip_prefix(&normalized_matched) {
            return true;
        }
    }

    false
}

fn build_collection_value(col: &CollectionConfig) -> Value {
    let mut obj = Map::new();
    obj.insert("handle".to_owned(), Value::String(col.handle.clone()));
    obj.insert("title".to_owned(), Value::String(col.title.clone()));
    obj.insert(
        "route".to_owned(),
        col.route
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "template".to_owned(),
        col.template
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "layout".to_owned(),
        col.layout
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert("dated".to_owned(), Value::Bool(col.dated));
    obj.insert("structured".to_owned(), Value::Bool(col.structured));
    obj.insert(
        "sort_field".to_owned(),
        col.sort_field
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "sort_dir".to_owned(),
        serde_json::to_value(col.sort_dir).unwrap_or(Value::Null),
    );
    obj.insert(
        "taxonomies".to_owned(),
        Value::Array(
            col.taxonomies
                .iter()
                .map(|t| Value::String(t.clone()))
                .collect(),
        ),
    );
    Value::Object(obj)
}

fn build_taxonomy_value(tax: &TaxonomyConfig) -> Value {
    let mut obj = Map::new();
    obj.insert("handle".to_owned(), Value::String(tax.handle.clone()));
    obj.insert("title".to_owned(), Value::String(tax.title.clone()));
    obj.insert(
        "route".to_owned(),
        tax.route
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "template".to_owned(),
        tax.template
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "layout".to_owned(),
        tax.layout
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "sites".to_owned(),
        Value::Array(tax.sites.iter().map(|s| Value::String(s.clone())).collect()),
    );
    Value::Object(obj)
}

fn build_term_value(
    graph: Option<&ContentGraph>,
    active_site: Option<&str>,
    term: &Term,
) -> Value {
    let mut obj = Map::new();
    for (k, fv) in &term.data {
        obj.insert(k.clone(), field_value_to_json(fv));
    }
    let public_uri = match graph {
        Some(g) => Some(g.public_term_uri_for_site(active_site.unwrap_or(&term.site), term)),
        None => term.uri.clone(),
    };
    obj.insert("id".to_owned(), Value::String(term.id.clone()));
    obj.insert("taxonomy".to_owned(), Value::String(term.taxonomy.clone()));
    obj.insert("site".to_owned(), Value::String(term.site.clone()));
    obj.insert("slug".to_owned(), Value::String(term.slug.clone()));
    obj.insert("title".to_owned(), Value::String(term.title.clone()));
    obj.insert(
        "blueprint".to_owned(),
        Value::String(term.blueprint.clone()),
    );
    obj.insert(
        "uri".to_owned(),
        public_uri.map_or(Value::Null, Value::String),
    );
    obj.insert(
        "local_uri".to_owned(),
        term.uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "updated_at".to_owned(),
        Value::String(term.updated_at.to_rfc3339()),
    );
    Value::Object(obj)
}

fn build_hydrated_term_value(graph: Option<&ContentGraph>, term: &Term) -> Value {
    let mut obj = Map::new();
    for (k, fv) in &term.data {
        obj.insert(k.clone(), field_value_to_json(fv));
    }
    let raw_local_uri = graph
        .and_then(|g| g.term(&term.id))
        .and_then(|raw| raw.uri.clone());
    let public_uri = term.uri.clone().or_else(|| {
        graph.map(|g| g.public_term_uri_for_site(&term.site, term))
    });
    obj.insert("id".to_owned(), Value::String(term.id.clone()));
    obj.insert("taxonomy".to_owned(), Value::String(term.taxonomy.clone()));
    obj.insert("site".to_owned(), Value::String(term.site.clone()));
    obj.insert("slug".to_owned(), Value::String(term.slug.clone()));
    obj.insert("title".to_owned(), Value::String(term.title.clone()));
    obj.insert(
        "blueprint".to_owned(),
        Value::String(term.blueprint.clone()),
    );
    obj.insert(
        "uri".to_owned(),
        public_uri.map_or(Value::Null, Value::String),
    );
    obj.insert(
        "local_uri".to_owned(),
        raw_local_uri.map_or(Value::Null, Value::String),
    );
    obj.insert(
        "updated_at".to_owned(),
        Value::String(term.updated_at.to_rfc3339()),
    );
    Value::Object(obj)
}

fn promote_term_fields(
    variables: &mut IndexMap<String, Value>,
    graph: &ContentGraph,
    active_site: &str,
    term: &Term,
) {
    for (k, fv) in &term.data {
        if !is_protected_namespace_key(k) {
            promote_safe_field(variables, k, field_value_to_json(fv));
        }
    }
    let public_uri = graph.public_term_uri_for_site(active_site, term);
    variables.insert("id".to_owned(), Value::String(term.id.clone()));
    variables.insert("slug".to_owned(), Value::String(term.slug.clone()));
    variables.insert("title".to_owned(), Value::String(term.title.clone()));
    variables.insert("uri".to_owned(), Value::String(public_uri));
    variables.insert(
        "local_uri".to_owned(),
        term.uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
}

fn collect_ancestor_entries<'a>(
    graph: &'a ContentGraph,
    entry: &Entry,
    include_drafts: bool,
    now: DateTime<Utc>,
) -> Vec<&'a Arc<Entry>> {
    let mut ancestors = Vec::new();
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(entry.id.as_str());

    let mut current_id = entry.id.as_str();
    for _ in 0..MAX_ANCESTOR_HOPS {
        let Some(meta) = graph.tree_meta_by_entry_id.get(current_id) else {
            break;
        };
        let Some(parent_id) = meta.parent_id.as_deref() else {
            break;
        };
        if !visited.insert(parent_id) {
            break;
        }
        let Some(parent_entry) = graph.entries_by_id.get(parent_id) else {
            break;
        };
        if crate::router::is_entry_visible(parent_entry, include_drafts, now) {
            ancestors.push(parent_entry);
        }
        current_id = parent_entry.id.as_str();
    }

    // Order root -> grandparent -> direct parent.
    ancestors.reverse();
    ancestors
}

fn build_ancestor_value(
    entry: &Entry,
    summary: &stoke_core::augment::AugmentedEntrySummary,
    augmented: &AugmentedEntry,
    visibility: Option<&CascadeVisibility<'_>>,
) -> Value {
    let mut obj = Map::new();
    let mut fields_map = Map::new();
    for (k, v) in &augmented.fields {
        let json_val = augmented_value_to_json_filtered(v, visibility);
        obj.insert(k.clone(), json_val.clone());
        fields_map.insert(k.clone(), json_val);
    }

    obj.insert("id".to_owned(), Value::String(summary.id.clone()));
    obj.insert(
        "collection".to_owned(),
        Value::String(summary.collection.clone()),
    );
    obj.insert("site".to_owned(), Value::String(summary.site.clone()));
    obj.insert("slug".to_owned(), Value::String(summary.slug.clone()));
    obj.insert(
        "uri".to_owned(),
        summary
            .uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "local_uri".to_owned(),
        entry
            .uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "title".to_owned(),
        summary
            .title
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "status".to_owned(),
        serde_json::to_value(summary.status).unwrap_or(Value::Null),
    );
    obj.insert(
        "published_at".to_owned(),
        summary
            .published_at
            .map_or(Value::Null, |dt| Value::String(dt.to_rfc3339())),
    );
    obj.insert("truncated".to_owned(), Value::Bool(summary.truncated));
    obj.insert("fields".to_owned(), Value::Object(fields_map));
    Value::Object(obj)
}

fn build_resolved_raw_entry_map(
    graph: &ContentGraph,
    entry: &Entry,
    augmented: &AugmentedEntry,
) -> Map<String, Value> {
    let mut raw_map = Map::new();
    for key in augmented.fields.keys() {
        let resolved = graph.resolve_entry_field(entry, key);
        raw_map.insert(key.clone(), field_value_to_json(&resolved));
    }
    for key in entry.data.keys() {
        if !raw_map.contains_key(key) {
            let resolved = graph.resolve_entry_field(entry, key);
            raw_map.insert(key.clone(), field_value_to_json(&resolved));
        }
    }
    raw_map
}

fn build_augmented_entry_value(
    local_uri: Option<&str>,
    aug: &AugmentedEntry,
    raw_map: Option<Map<String, Value>>,
    visibility: Option<&CascadeVisibility<'_>>,
) -> Value {
    let mut obj = Map::new();
    let mut fields_map = Map::new();

    for (k, v) in &aug.fields {
        let json_val = augmented_value_to_json_filtered(v, visibility);
        obj.insert(k.clone(), json_val.clone());
        fields_map.insert(k.clone(), json_val);
    }

    obj.insert("id".to_owned(), Value::String(aug.id.clone()));
    obj.insert(
        "collection".to_owned(),
        Value::String(aug.collection.clone()),
    );
    obj.insert("blueprint".to_owned(), Value::String(aug.blueprint.clone()));
    obj.insert("site".to_owned(), Value::String(aug.site.clone()));
    obj.insert(
        "origin_id".to_owned(),
        aug.origin_id
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert("slug".to_owned(), Value::String(aug.slug.clone()));
    obj.insert(
        "uri".to_owned(),
        aug.uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "local_uri".to_owned(),
        local_uri.map_or(Value::Null, |s| Value::String(s.to_owned())),
    );
    obj.insert(
        "title".to_owned(),
        aug.title
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "status".to_owned(),
        serde_json::to_value(aug.status).unwrap_or(Value::Null),
    );
    obj.insert(
        "published_at".to_owned(),
        aug.published_at
            .map_or(Value::Null, |dt| Value::String(dt.to_rfc3339())),
    );
    obj.insert(
        "updated_at".to_owned(),
        Value::String(aug.updated_at.to_rfc3339()),
    );
    obj.insert(
        "updated_by".to_owned(),
        aug.updated_by
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "content_hash".to_owned(),
        Value::String(aug.content_hash.clone()),
    );
    obj.insert(
        "body_html".to_owned(),
        aug.body_html
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    obj.insert(
        "toc".to_owned(),
        serde_json::to_value(&aug.toc).unwrap_or(Value::Array(Vec::new())),
    );
    obj.insert("word_count".to_owned(), Value::from(aug.word_count));
    obj.insert(
        "reading_time_minutes".to_owned(),
        Value::from(aug.reading_time_minutes),
    );
    obj.insert("excerpt".to_owned(), Value::String(aug.excerpt.clone()));
    obj.insert("fields".to_owned(), Value::Object(fields_map));

    if let Some(raw) = raw_map {
        obj.insert("raw".to_owned(), Value::Object(raw));
    }

    Value::Object(obj)
}

fn promote_core_entry_metadata(
    variables: &mut IndexMap<String, Value>,
    entry: &Entry,
    aug: &AugmentedEntry,
) {
    variables.insert("id".to_owned(), Value::String(aug.id.clone()));
    variables.insert("slug".to_owned(), Value::String(aug.slug.clone()));
    variables.insert(
        "uri".to_owned(),
        aug.uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    variables.insert(
        "local_uri".to_owned(),
        entry
            .uri
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    if let Some(title) = &aug.title {
        variables.insert("title".to_owned(), Value::String(title.clone()));
    }
    variables.insert(
        "status".to_owned(),
        serde_json::to_value(aug.status).unwrap_or(Value::Null),
    );
    variables.insert(
        "published_at".to_owned(),
        aug.published_at
            .map_or(Value::Null, |dt| Value::String(dt.to_rfc3339())),
    );
    variables.insert(
        "updated_at".to_owned(),
        Value::String(aug.updated_at.to_rfc3339()),
    );
    variables.insert(
        "body_html".to_owned(),
        aug.body_html
            .as_ref()
            .map_or(Value::Null, |s| Value::String(s.clone())),
    );
    variables.insert(
        "toc".to_owned(),
        serde_json::to_value(&aug.toc).unwrap_or(Value::Array(Vec::new())),
    );
    variables.insert("word_count".to_owned(), Value::from(aug.word_count));
    variables.insert(
        "reading_time_minutes".to_owned(),
        Value::from(aug.reading_time_minutes),
    );
    variables.insert("excerpt".to_owned(), Value::String(aug.excerpt.clone()));
}

fn promote_json_map(variables: &mut IndexMap<String, Value>, source: &Map<String, Value>) {
    for (k, v) in source {
        if !is_protected_namespace_key(k) {
            promote_safe_field(variables, k, v.clone());
        }
    }
}

/// Inserts a promoted cascade variable while enforcing safe relative template-path validation
/// whenever any layer sets `"template"` or `"layout"`.
fn promote_safe_field(variables: &mut IndexMap<String, Value>, key: &str, value: Value) {
    if key == "template" || key == "layout" {
        if let Value::String(raw_path) = value
            && let Some(safe) = normalize_safe_template_path(&raw_path)
        {
            variables.insert(key.to_owned(), Value::String(safe));
        }
        return;
    }
    variables.insert(key.to_owned(), value);
}

fn is_protected_namespace_key(key: &str) -> bool {
    PROTECTED_NAMESPACE_KEYS.contains(&key)
}

fn is_ancestor_non_inherited_key(key: &str) -> bool {
    ANCESTOR_NON_INHERITED_KEYS.contains(&key)
}

// =============================================================================
// Untagged Template-Friendly JSON Conversions
// =============================================================================

struct CascadeVisibility<'a> {
    graph: &'a ContentGraph,
    include_drafts: bool,
    now: DateTime<Utc>,
}

impl CascadeVisibility<'_> {
    fn is_entry_id_visible(&self, entry_id: &str) -> bool {
        if self.include_drafts {
            return true;
        }
        self.graph
            .entries_by_id
            .get(entry_id)
            .is_some_and(|e| crate::router::is_entry_visible(e, false, self.now))
    }
}

/// Converts an [`AugmentedValue`] into a clean, untagged [`serde_json::Value`] suitable for
/// direct MiniJinja template access (e.g. `{{ title }}`, `{{ hero.url }}`, `{{ author.title }}`).
#[must_use]
pub fn augmented_value_to_json(val: &AugmentedValue) -> Value {
    augmented_value_to_json_filtered(val, None)
}

fn augmented_value_to_json_filtered(
    val: &AugmentedValue,
    visibility: Option<&CascadeVisibility<'_>>,
) -> Value {
    match val {
        AugmentedValue::Null => Value::Null,
        AugmentedValue::Bool(b) => Value::Bool(*b),
        AugmentedValue::Integer(n) => Value::from(*n),
        AugmentedValue::Float(f) => serde_json::Number::from_f64(*f)
            .map_or(Value::Null, Value::Number),
        AugmentedValue::Date(d) => Value::String(d.format("%Y-%m-%d").to_string()),
        AugmentedValue::DateTime(dt) => Value::String(dt.to_rfc3339()),
        AugmentedValue::String(s) => Value::String(s.clone()),
        AugmentedValue::Markdown(md) => rendered_markdown_to_json(md),
        AugmentedValue::Aesop(aesop) => rendered_aesop_to_json(aesop, visibility),
        AugmentedValue::Replicator(blocks) => Value::Array(
            blocks
                .iter()
                .map(|b| augmented_block_to_json(b, visibility))
                .collect(),
        ),
        AugmentedValue::Entry(entry) => {
            if visibility.is_some_and(|vis| !vis.is_entry_id_visible(&entry.id)) {
                Value::Null
            } else {
                let local_uri = visibility
                    .and_then(|vis| vis.graph.entry(&entry.id))
                    .and_then(|e| e.uri.as_deref());
                build_augmented_entry_value(local_uri, entry, None, visibility)
            }
        }
        AugmentedValue::EntrySummary(summary) => {
            if visibility.is_some_and(|vis| !vis.is_entry_id_visible(&summary.id)) {
                Value::Null
            } else {
                serde_json::to_value(summary).unwrap_or(Value::Null)
            }
        }
        AugmentedValue::Term(term) => build_hydrated_term_value(visibility.map(|v| v.graph), term),
        AugmentedValue::Asset(asset) => serde_json::to_value(asset).unwrap_or(Value::Null),
        AugmentedValue::Link(link) => {
            if link.kind == "entry"
                && let Some(vis) = visibility
                && link
                    .entry_id
                    .as_deref()
                    .is_some_and(|id| !vis.is_entry_id_visible(id))
            {
                Value::Null
            } else {
                serde_json::to_value(link).unwrap_or(Value::Null)
            }
        }
        AugmentedValue::List(items) => Value::Array(
            items
                .iter()
                .filter_map(|item| {
                    let was_entry_ref = matches!(
                        item,
                        AugmentedValue::Entry(_)
                            | AugmentedValue::EntrySummary(_)
                            | AugmentedValue::Link(_)
                    );
                    let json = augmented_value_to_json_filtered(item, visibility);
                    if was_entry_ref && json.is_null() {
                        None
                    } else {
                        Some(json)
                    }
                })
                .collect(),
        ),
        AugmentedValue::Map(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), augmented_value_to_json_filtered(v, visibility)))
                .collect(),
        ),
    }
}

fn rendered_markdown_to_json(md: &RenderedMarkdown) -> Value {
    let mut obj = Map::new();
    obj.insert("html".to_owned(), Value::String(md.html.clone()));
    obj.insert(
        "toc".to_owned(),
        serde_json::to_value(&md.toc).unwrap_or(Value::Array(Vec::new())),
    );
    obj.insert(
        "plain_text".to_owned(),
        Value::String(md.plain_text.clone()),
    );
    Value::Object(obj)
}

fn rendered_aesop_to_json(
    aesop: &RenderedAesop,
    visibility: Option<&CascadeVisibility<'_>>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("html".to_owned(), Value::String(aesop.html.clone()));
    obj.insert(
        "blocks".to_owned(),
        Value::Array(
            aesop.blocks
                .iter()
                .map(|b| augmented_block_to_json(b, visibility))
                .collect(),
        ),
    );
    obj.insert(
        "plain_text".to_owned(),
        Value::String(aesop.plain_text.clone()),
    );
    Value::Object(obj)
}

fn augmented_block_to_json(
    block: &AugmentedBlock,
    visibility: Option<&CascadeVisibility<'_>>,
) -> Value {
    let mut obj = Map::new();
    let mut values_map = Map::new();
    for (k, v) in &block.values {
        let json_val = augmented_value_to_json_filtered(v, visibility);
        obj.insert(k.clone(), json_val.clone());
        values_map.insert(k.clone(), json_val);
    }
    obj.insert("id".to_owned(), Value::String(block.id.clone()));
    obj.insert("type".to_owned(), Value::String(block.block_type.clone()));
    obj.insert(
        "block_type".to_owned(),
        Value::String(block.block_type.clone()),
    );
    obj.insert("values".to_owned(), Value::Object(values_map));
    Value::Object(obj)
}

fn field_value_to_json(val: &FieldValue) -> Value {
    val.to_json_value().unwrap_or(Value::Null)
}

// =============================================================================
// Query Parameter Parsing & Sanitization
// =============================================================================

fn parse_and_sanitize_query_string(query: &str) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    if query.is_empty() {
        return out;
    }

    for pair in query.split('&') {
        if out.len() >= MAX_QUERY_PARAMS {
            break;
        }
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
        let decoded_key = percent_decode_utf8(raw_key);
        let decoded_val = percent_decode_utf8(raw_val);

        if let Some((clean_key, clean_val)) = sanitize_query_pair(&decoded_key, &decoded_val) {
            out.insert(clean_key, clean_val);
        }
    }

    out
}

fn sanitize_query_map(input: &IndexMap<String, String>) -> IndexMap<String, String> {
    let mut out = IndexMap::new();
    for (k, v) in input {
        if out.len() >= MAX_QUERY_PARAMS {
            break;
        }
        if let Some((clean_key, clean_val)) = sanitize_query_pair(k, v) {
            out.insert(clean_key, clean_val);
        }
    }
    out
}

fn sanitize_query_pair(raw_key: &str, raw_val: &str) -> Option<(String, String)> {
    let clean_key: String = raw_key
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if !is_valid_query_key(&clean_key) {
        return None;
    }
    let clean_val = strip_control_chars_and_truncate(raw_val, MAX_QUERY_PARAM_BYTES);
    Some((clean_key, clean_val))
}

fn is_valid_query_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= MAX_QUERY_PARAM_BYTES
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '[' | ']'))
}

fn strip_control_chars_and_truncate(input: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(input.len().min(max_bytes));
    for ch in input.chars() {
        if ch.is_control() {
            continue;
        }
        let ch_len = ch.len_utf8();
        if out.len() + ch_len > max_bytes {
            break;
        }
        out.push(ch);
    }
    out
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use tempfile::TempDir;

    use super::*;
    use crate::router::{CustomRoute, SiteRouter};
    use stoke_core::config::StokeConfig;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    async fn build_cascade_graph(dir: &TempDir) -> ContentGraph {
        let config_yaml = r##"
brand:
  name: Stoke Studio
  accent_hex: "#1B1B1F"
  cp_prefix: /cp
sites:
  - handle: en
    name: English Site
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
  - handle: fr
    name: French Site
    locale: fr
    url_prefix: /fr
    url: https://example.com
    fallback_site: en
"##;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        // Blueprint for `pages` with a markdown field to verify `entry.<field>` vs `entry.raw.<field>`
        write_file(
            dir.path(),
            "blueprints/collections/pages/page.yaml",
            r#"
handle: page
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: summary_md
        display: Summary
        type: markdown
      - handle: hero_cta
        display: Hero CTA
        type: text
      - handle: section_theme
        display: Section Theme
        type: text
      - handle: inherited_grandparent
        display: Inherited Grandparent
        type: text
      - handle: layout
        display: Layout
        type: text
      - handle: request
        display: Request Shadow Attempt
        type: text
"#,
        );

        // Structured collection with collection-level `layout`
        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            r#"
title: Pages
route: /{parent_uri}/{slug}
structured: true
layout: layouts/collection.html
default_blueprint: collections/pages/page
"#,
        );

        // 3-level hierarchy: grandparent (docs) -> parent (guides) -> child (routing)
        write_file(
            dir.path(),
            "content/collections/pages/docs.md",
            r#"---
id: page_docs
title: Documentation
slug: docs
status: published
hero_cta: Grandparent CTA
section_theme: slate
inherited_grandparent: From Grandparent
---
Docs root.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/pages/guides.md",
            r#"---
id: page_guides
title: Guides
slug: guides
status: published
hero_cta: Parent CTA
section_theme: indigo
---
Guides section.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/pages/routing.md",
            r#"---
id: page_routing
title: Routing Deep Dive
slug: routing
status: published
summary_md: "**Fast** flat-file routing."
hero_cta: Entry CTA
layout: layouts/entry_override.html
request: attacker-shadow-attempt
---
# Overview

Stoke resolves URIs lock-free.
"#,
        );
        write_file(
            dir.path(),
            "content/trees/collections/pages.yaml",
            r#"
tree:
  - entry: page_docs
    children:
      - entry: page_guides
        children:
          - entry: page_routing
"#,
        );

        // Globals (EN + FR override)
        write_file(
            dir.path(),
            "content/globals/site.yaml",
            r#"
tagline: Global English Tagline
theme_mode: light
hero_cta: Global CTA
layout: layouts/global.html
"#,
        );
        write_file(
            dir.path(),
            "content/globals/fr/site.yaml",
            r#"
tagline: Slogan Francais
"#,
        );
        write_file(
            dir.path(),
            "content/globals/footer.yaml",
            r#"
copyright: "© 2026 Stoke"
"#,
        );

        // Navigations (EN)
        write_file(
            dir.path(),
            "content/trees/navigations/main.yaml",
            r#"
title: Main Nav
tree:
  - id: nav_docs
    title: Docs
    entry_id: page_docs
    children:
      - id: nav_guides
        title: Guides
        entry_id: page_guides
        children:
          - id: nav_routing
            title: Routing
            entry_id: page_routing
  - id: nav_ext
    title: GitHub
    url: https://github.com/reachweb/stoke
    target: _blank
"#,
        );

        ContentGraph::build(dir.path(), config).await.unwrap()
    }

    #[tokio::test]
    async fn assembles_all_seven_layers_in_strict_precedence_and_renders_with_minijinja() {
        let dir = TempDir::new().unwrap();
        let graph = build_cascade_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        let raw_uri = "/docs/guides/routing?page=2&q=hello+world&site=evil&entry=evil&bad%20key=1&ctrl=ab%00cd%0Aef";
        let resolved = SiteRouter::resolve_at(&graph, "example.com", raw_uri, false, now);
        let request = CascadeRequest::from_uri("EXAMPLE.COM:8080", raw_uri);
        let cascade = DataCascade::assemble(&graph, &resolved, &request);

        // Layer 1: config & site (with `globals.site` fields merged cleanly while keeping handle/locale)
        assert_eq!(cascade.get("config").unwrap()["brand"]["name"], "Stoke Studio");
        assert_eq!(cascade.get("site").unwrap()["handle"], "en");
        assert_eq!(cascade.get("site").unwrap()["locale"], "en");
        assert_eq!(
            cascade.get("site").unwrap()["tagline"],
            "Global English Tagline"
        );

        // Layer 2: globals preserved under `globals.*` AND non-overridden fields promoted to top-level
        assert_eq!(
            cascade.get("globals").unwrap()["site"]["hero_cta"],
            "Global CTA"
        );
        assert_eq!(
            cascade.get("globals").unwrap()["footer"]["copyright"],
            "© 2026 Stoke"
        );
        assert_eq!(cascade.get("theme_mode").unwrap(), "light");
        assert_eq!(cascade.get("copyright").unwrap(), "© 2026 Stoke");

        // Layer 3: nav resolved with entry URIs + active trail (`is_current` / `is_parent`)
        let nav_main = cascade.get("nav").unwrap()["main"].as_array().unwrap();
        assert_eq!(nav_main[0]["url"], "/docs");
        assert_eq!(nav_main[0]["is_current"], false);
        assert_eq!(nav_main[0]["is_parent"], true);
        let guides_node = &nav_main[0]["children"][0];
        assert_eq!(guides_node["url"], "/docs/guides");
        assert_eq!(guides_node["is_current"], false);
        assert_eq!(guides_node["is_parent"], true);
        let routing_node = &guides_node["children"][0];
        assert_eq!(routing_node["url"], "/docs/guides/routing");
        assert_eq!(routing_node["is_current"], true);
        assert_eq!(routing_node["is_parent"], false);
        assert_eq!(nav_main[1]["url"], "https://github.com/reachweb/stoke");
        assert_eq!(nav_main[1]["is_current"], false);

        // Layer 4: collection metadata present
        assert_eq!(cascade.get("collection").unwrap()["handle"], "pages");
        assert_eq!(
            cascade.get("collection").unwrap()["layout"],
            "layouts/collection.html"
        );

        // Layer 5: ancestors ordered root -> grandparent -> direct parent, closer ancestor overrides
        let ancestors = cascade.get("ancestors").unwrap().as_array().unwrap();
        assert_eq!(ancestors.len(), 2);
        assert_eq!(ancestors[0]["id"], "page_docs");
        assert_eq!(ancestors[0]["uri"], "/docs");
        assert_eq!(ancestors[1]["id"], "page_guides");
        assert_eq!(ancestors[1]["uri"], "/docs/guides");

        // Grandparent field inherited through unset parent & child
        assert_eq!(
            cascade.get("inherited_grandparent").unwrap(),
            "From Grandparent"
        );
        // Parent `section_theme: indigo` overrides grandparent `section_theme: slate`
        assert_eq!(cascade.get("section_theme").unwrap(), "indigo");

        // Layer 6: entry overrides global, collection, and ancestor values!
        assert_eq!(cascade.get("hero_cta").unwrap(), "Entry CTA");
        assert_eq!(cascade.get("layout").unwrap(), "layouts/entry_override.html");
        assert_eq!(cascade.get("title").unwrap(), "Routing Deep Dive");
        assert_eq!(cascade.get("slug").unwrap(), "routing");
        assert_eq!(cascade.get("uri").unwrap(), "/docs/guides/routing");

        // Augmented field vs unaugmented `entry.raw.*`
        let summary_aug = cascade.get("summary_md").unwrap();
        assert!(
            summary_aug["html"]
                .as_str()
                .unwrap()
                .contains("<strong>Fast</strong>")
        );
        assert_eq!(cascade.get("entry").unwrap()["summary_md"], *summary_aug);
        assert_eq!(
            cascade.get("entry").unwrap()["raw"]["summary_md"],
            "**Fast** flat-file routing."
        );
        assert!(
            cascade
                .get("body_html")
                .unwrap()
                .as_str()
                .unwrap()
                .contains("Stoke resolves URIs lock-free.")
        );

        // Layer 7: `request` cannot be shadowed by entry field named `request`, AND query params
        // are sanitized and NEVER clobber top-level `site`/`entry`.
        let req = cascade.get("request").unwrap();
        assert_eq!(req["host"], "example.com");
        assert_eq!(req["path"], "/docs/guides/routing");
        assert_eq!(req["matched_path"], "/docs/guides/routing");
        assert_eq!(req["query"]["page"], "2");
        assert_eq!(req["query"]["q"], "hello world");
        assert_eq!(req["query"]["ctrl"], "abcdef");
        assert!(req["query"].get("bad key").is_none());
        // Query param `site=evil` did NOT clobber top-level `site`!
        assert_eq!(cascade.get("site").unwrap()["handle"], "en");
        assert_eq!(cascade.get("entry").unwrap()["id"], "page_routing");

        // Render directly through MiniJinja via `to_minijinja_value()`!
        let mut env = minijinja::Environment::new();
        env.add_template(
            "pages/show.html",
            "{{ title }}|{{ hero_cta }}|{{ globals.site.hero_cta }}|{{ section_theme }}|{{ inherited_grandparent }}|{{ ancestors|length }}|{{ entry.raw.summary_md }}|{{ request.query.q }}",
        )
        .unwrap();
        let rendered = env
            .get_template("pages/show.html")
            .unwrap()
            .render(cascade.to_minijinja_value())
            .unwrap();
        assert_eq!(
            rendered,
            "Routing Deep Dive|Entry CTA|Global CTA|indigo|From Grandparent|2|**Fast** flat-file routing.|hello world"
        );
    }

    #[tokio::test]
    async fn inherits_globals_and_navs_via_site_fallback_and_enforces_query_limits() {
        let dir = TempDir::new().unwrap();
        let graph = build_cascade_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // Request on `/fr/docs/guides` inherits `en` globals & navs while overriding `tagline`
        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/fr/docs/guides", false, now);
        let request = CascadeRequest::from_uri("example.com", "/fr/docs/guides");
        let cascade = DataCascade::assemble(&graph, &resolved, &request);

        assert_eq!(cascade.get("site").unwrap()["handle"], "fr");
        assert_eq!(cascade.get("site").unwrap()["tagline"], "Slogan Francais");
        assert_eq!(cascade.get("theme_mode").unwrap(), "light");
        assert_eq!(cascade.get("copyright").unwrap(), "© 2026 Stoke");
        // Collection layout overrides global layout when entry does not override layout
        assert_eq!(cascade.get("layout").unwrap(), "layouts/collection.html");
        // Nav inherited from fallback `en` site and marks `/docs/guides` active
        let nav_main = cascade.get("nav").unwrap()["main"].as_array().unwrap();
        assert_eq!(nav_main[0]["is_parent"], true);
        assert_eq!(nav_main[0]["children"][0]["is_current"], true);

        // Query param count cap (64) and value length cap (1024 bytes)
        let mut huge_query = IndexMap::new();
        for i in 0..80 {
            huge_query.insert(format!("k{i}"), "x".repeat(2048));
        }
        let capped_req = CascadeRequest::new("example.com", "/docs", huge_query);
        assert_eq!(capped_req.query_params.len(), MAX_QUERY_PARAMS);
        assert_eq!(capped_req.query_params["k0"].len(), MAX_QUERY_PARAM_BYTES);

        // Verify `assemble_for_entry` helper
        let entry = graph.entry("page_docs").unwrap();
        let en_site = graph.config.site("en").unwrap();
        let direct = DataCascade::assemble_for_entry(&graph, en_site, entry, &capped_req);
        assert_eq!(direct.get("id").unwrap(), &json!("page_docs"));
        assert_eq!(direct.get("layout").unwrap(), "layouts/collection.html");
    }

    #[tokio::test]
    async fn assembles_cascades_for_archive_taxonomy_custom_and_not_found_routes() {
        let dir = TempDir::new().unwrap();
        let config = StokeConfig::default();

        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\nlayout: layouts/articles.html\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\nlayout: layouts/tags.html\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/rust.yaml",
            "id: tag_rust\ntitle: Rust\ndescription: Systems language\n",
        );
        write_file(
            dir.path(),
            "content/globals/site.yaml",
            "tagline: Stoke CMS\n",
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        let mut router = SiteRouter::new();
        let mut custom_data = IndexMap::new();
        custom_data.insert("page_heading".to_owned(), json!("Author Feed"));
        router.add_custom_route(
            CustomRoute::new("/authors/{name}", "authors/show.html").with_data(custom_data),
        );

        // CollectionArchive cascade
        let archive_match =
            router.resolve_request_at(&graph, "localhost", "/articles", false, now);
        let archive_cascade = DataCascade::assemble(
            &graph,
            &archive_match,
            &CascadeRequest::from_uri("localhost", "/articles?page=3"),
        );
        assert_eq!(archive_cascade.template(), "articles/index.html");
        assert_eq!(archive_cascade.get("collection").unwrap()["handle"], "articles");
        assert_eq!(archive_cascade.get("layout").unwrap(), "layouts/articles.html");
        assert_eq!(archive_cascade.get("request").unwrap()["query"]["page"], "3");

        // TaxonomyTerm cascade
        let term_match = router.resolve_request_at(&graph, "localhost", "/tags/rust", false, now);
        let term_cascade = DataCascade::assemble(
            &graph,
            &term_match,
            &CascadeRequest::from_uri("localhost", "/tags/rust"),
        );
        assert_eq!(term_cascade.get("taxonomy").unwrap()["handle"], "tags");
        assert_eq!(term_cascade.get("term").unwrap()["id"], "tag_rust");
        assert_eq!(term_cascade.get("title").unwrap(), "Rust");
        assert_eq!(term_cascade.get("description").unwrap(), "Systems language");
        assert_eq!(term_cascade.get("layout").unwrap(), "layouts/tags.html");

        // Custom route cascade
        let custom_match =
            router.resolve_request_at(&graph, "localhost", "/authors/ada", false, now);
        let custom_cascade = DataCascade::assemble(
            &graph,
            &custom_match,
            &CascadeRequest::from_uri("localhost", "/authors/ada"),
        );
        assert_eq!(custom_cascade.template(), "authors/show.html");
        assert_eq!(custom_cascade.get("page_heading").unwrap(), "Author Feed");
        assert_eq!(custom_cascade.get("route_params").unwrap()["name"], "ada");

        // 404 cascade still exposes globals/site/request safely
        let not_found_match =
            router.resolve_request_at(&graph, "localhost", "/missing", false, now);
        let not_found_cascade = DataCascade::assemble(
            &graph,
            &not_found_match,
            &CascadeRequest::from_uri("localhost", "/missing"),
        );
        assert_eq!(not_found_cascade.template(), "errors/404.html");
        assert_eq!(not_found_cascade.get("tagline").unwrap(), "Stoke CMS");
        assert_eq!(
            not_found_cascade.get("request").unwrap()["matched_path"],
            "/missing"
        );
    }

    #[tokio::test]
    async fn sanitizes_templates_protects_site_keys_filters_draft_nav_and_rejects_huge_query_keys() {
        let dir = TempDir::new().unwrap();
        let config_yaml = r#"
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://example.com
    fallback_site: en
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\nlayout: layouts/base.html\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/en/about.md",
            "---\nid: page_about\ntitle: About\nslug: about\nstatus: published\n---\nAbout",
        );
        write_file(
            dir.path(),
            "content/collections/pages/en/secret.md",
            "---\nid: page_secret\ntitle: Secret Draft\nslug: secret\nstatus: draft\n---\nSecret",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\nlayout: layouts/tags.html\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/rust.yaml",
            "id: tag_rust\ntitle: Rust\nlayout: ../../../etc/passwd\ntemplate: ../evil.html\n",
        );
        // Attempt to overwrite protected `site` routing keys and inject unsafe `layout` via global.
        write_file(
            dir.path(),
            "content/globals/site.yaml",
            "handle: hijacked\nurl_prefix: /evil\ndefault: false\nfallback_site: evil\nlayout: ../bad_global.html\ntagline: Safe Tagline\n",
        );
        write_file(
            dir.path(),
            "content/trees/navigations/main.yaml",
            r#"
title: Main Nav
tree:
  - id: nav_about
    title: About
    entry_id: page_about
  - id: nav_secret
    title: Secret Draft
    entry_id: page_secret
"#,
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // 1. Public `/fr/about`: protected `site` keys untouched, draft nav item omitted, and
        //    published nav URL is prefixed with `/fr`.
        let fr_match = SiteRouter::resolve_at(&graph, "example.com", "/fr/about", false, now);
        let fr_req = CascadeRequest::from_uri("example.com", "/fr/about");
        let fr_cascade = DataCascade::assemble_with_options(
            &Augmenter::new(&graph),
            &fr_match,
            &fr_req,
            false,
            now,
        );
        let site_obj = fr_cascade.get("site").unwrap();
        assert_eq!(site_obj["handle"], "fr");
        assert_eq!(site_obj["url_prefix"], "/fr");
        assert_eq!(site_obj["default"], false);
        assert_eq!(site_obj["fallback_site"], "en");
        assert_eq!(site_obj["tagline"], "Safe Tagline");
        assert_eq!(fr_cascade.get("layout").unwrap(), "layouts/base.html");

        let nav_main = fr_cascade.get("nav").unwrap()["main"].as_array().unwrap();
        assert_eq!(nav_main.len(), 1, "draft nav entry must be omitted on public cascade");
        assert_eq!(nav_main[0]["url"], "/fr/about");
        assert_eq!(nav_main[0]["is_current"], true);

        // 2. Term with traversal `layout`/`template` does NOT overwrite safe layout/template.
        let term_match = SiteRouter::resolve_at(&graph, "example.com", "/tags/rust", false, now);
        let term_cascade = DataCascade::assemble(
            &graph,
            &term_match,
            &CascadeRequest::from_uri("example.com", "/tags/rust"),
        );
        assert_eq!(term_cascade.get("layout").unwrap(), "layouts/tags.html");
        assert_eq!(term_cascade.get("template").unwrap(), "tags/show.html");

        // 3. Oversized query key (> MAX_QUERY_PARAM_BYTES) is rejected, not truncated.
        let mut q = IndexMap::new();
        q.insert("k".repeat(MAX_QUERY_PARAM_BYTES + 10), "val".to_owned());
        q.insert("ok".to_owned(), "yes".to_owned());
        let req = CascadeRequest::new("example.com", "/about", q);
        assert_eq!(req.query_params.len(), 1);
        assert_eq!(req.query_params.get("ok").map(String::as_str), Some("yes"));
    }

    #[tokio::test]
    async fn public_cascade_hides_draft_and_future_ancestors_and_relations() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = stoke_core::config::StokeConfig::default();

        write_file(
            dir.path(),
            "blueprints/collections/pages/page.yaml",
            r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: secret_banner
        display: Secret Banner
        type: text
      - handle: related
        display: Related
        type: entries
        config:
          collections: [pages]
      - handle: cta
        display: CTA
        type: link
        config:
          collections: [pages]
"#,
        );
        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{parent_uri}/{slug}\nstructured: true\ndefault_blueprint: collections/pages/page\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/parent-draft.md",
            "---\nid: p_draft\nslug: draft-parent\ntitle: Confidential Parent\nsecret_banner: TOP_SECRET\nstatus: draft\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/child-pub.md",
            r#"---
id: p_child
slug: public-child
title: Public Child
status: published
published_at: 2025-01-01T00:00:00Z
related:
  - p_draft
cta:
  kind: entry
  entry_id: p_draft
  label: Draft Link
---
"#,
        );
        write_file(
            dir.path(),
            "content/trees/collections/pages.yaml",
            r#"
tree:
  - entry: p_draft
    children:
      - entry: p_child
"#,
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        let child_uri = graph.entries_by_id["p_child"].uri.clone().unwrap();

        let route_match = SiteRouter::resolve_at(&graph, "example.com", &child_uri, false, now);
        let req = CascadeRequest::from_uri("example.com", &child_uri);
        let cascade = DataCascade::assemble_with_options(
            &Augmenter::new(&graph),
            &route_match,
            &req,
            false,
            now,
        );

        // Draft ancestor must NOT appear in `ancestors` or promote fields to top-level.
        assert_eq!(cascade.get("ancestors").unwrap().as_array().unwrap().len(), 0);
        assert!(cascade.get("secret_banner").is_none());

        // Draft relations and entry links must be stripped on public cascades.
        assert_eq!(cascade.get("related").unwrap().as_array().unwrap().len(), 0);
        assert!(cascade.get("cta").unwrap().is_null());

        // Also verify LazyEntry::hydrate_link strips draft entry links inside a public RenderScope.
        let tpl_dir = dir.path().join("templates");
        std::fs::create_dir_all(&tpl_dir).unwrap();
        std::fs::write(
            tpl_dir.join("child.html"),
            "CTA={{ cta.url | default('NONE') }}|REL={{ related | length }}",
        )
        .unwrap();
        let engine = crate::TemplateEngine::new(&tpl_dir).unwrap();
        let graph_arc = std::sync::Arc::new(graph);
        let lazy_entry = std::sync::Arc::new(crate::LazyEntry::new(
            std::sync::Arc::clone(&graph_arc),
            std::sync::Arc::clone(&graph_arc.entries_by_id["p_child"]),
        ));
        let ctx = crate::LazyCascadeContext::new(IndexMap::new(), Some(lazy_entry));
        let scope = crate::RenderScope::new(std::sync::Arc::clone(&graph_arc), "default", &child_uri)
            .with_include_drafts(false)
            .with_now(now);
        let rendered = engine
            .render_with_graph("child.html", minijinja::Value::from_object(ctx), scope)
            .unwrap();
        assert_eq!(rendered, "CTA=NONE|REL=0");
    }

    #[tokio::test]
    async fn nav_entry_fallback_uses_origin_uri_when_site_has_no_fallback_chain() {
        let dir = tempfile::TempDir::new().unwrap();
        let config = stoke_core::config::StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "el".to_owned(),
                    name: "Greek".to_owned(),
                    locale: "el".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/en".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "French".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("el".to_owned()),
                },
            ],
            ..stoke_core::config::StokeConfig::default()
        };

        write_file(
            dir.path(),
            "blueprints/collections/games/game.yaml",
            "handle: game\nnamespace: collections/games\ntitle: Game\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n",
        );
        write_file(
            dir.path(),
            "content/collections/games/collection.yaml",
            "title: Games\nroute: /games/{slug}\ndefault_blueprint: collections/games/game\nsites:\n  - el\n  - en\n  - fr\n",
        );
        write_file(
            dir.path(),
            "content/collections/games/el/skaki.md",
            "---\nid: g_skaki_el\ntitle: Skaki\nslug: skaki\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/games/en/chess.md",
            "---\nid: g_skaki_en\norigin_id: g_skaki_el\ntitle: Chess\nslug: chess\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/games/el/tavli.md",
            "---\nid: g_tavli_el\ntitle: Tavli\nslug: tavli\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/trees/navigations/el/main.yaml",
            "title: Main\ntree:\n  - id: n1\n    title: Skaki\n    entry_id: g_skaki_el\n  - id: n2\n    title: Tavli\n    entry_id: g_tavli_el\n",
        );
        write_file(
            dir.path(),
            "content/trees/navigations/en/main.yaml",
            "title: Main EN\ntree:\n  - id: n1\n    title: Chess\n    entry_id: g_skaki_el\n  - id: n2\n    title: Tavli\n    entry_id: g_tavli_el\n",
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // On `en` (`fallback_site: None`), translated `g_skaki_el` -> `/en/games/chess`, while
        // untranslated `g_tavli_el` stays at routable `/games/tavli` (never 404 `/en/games/tavli`).
        let en_match = SiteRouter::resolve_at(&graph, "example.com", "/en/games/chess", false, now);
        let en_cascade = DataCascade::assemble_with_options(
            &Augmenter::new(&graph),
            &en_match,
            &CascadeRequest::from_uri("example.com", "/en/games/chess"),
            false,
            now,
        );
        let en_nav = en_cascade.get("nav").unwrap()["main"].as_array().unwrap();
        assert_eq!(en_nav[0]["entry_id"], "g_skaki_en");
        assert_eq!(en_nav[0]["url"], "/en/games/chess");
        assert_eq!(en_nav[1]["entry_id"], "g_tavli_el");
        assert_eq!(en_nav[1]["url"], "/games/tavli");

        // On `fr` (`fallback_site: Some("el")`), `SiteRouter` serves `el` entries under `/fr/*`,
        // so inherited nav preserves `/fr/games/tavli`.
        let fr_match = SiteRouter::resolve_at(&graph, "example.com", "/fr/games/tavli", false, now);
        let fr_cascade = DataCascade::assemble_with_options(
            &Augmenter::new(&graph),
            &fr_match,
            &CascadeRequest::from_uri("example.com", "/fr/games/tavli"),
            false,
            now,
        );
        let fr_nav = fr_cascade.get("nav").unwrap()["main"].as_array().unwrap();
        assert_eq!(fr_nav[1]["entry_id"], "g_tavli_el");
        assert_eq!(fr_nav[1]["url"], "/fr/games/tavli");
    }
}
