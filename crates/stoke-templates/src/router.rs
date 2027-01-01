//! Multi-site URI pattern router and template fallback resolver (`T2.1`).
//!
//! Resolves incoming `(host, path)` requests against an immutable [`ContentGraph`] snapshot in
//! strict documented precedence:
//!
//! 1. **Site selection** (normalized host/domain match + longest segment-aligned `url_prefix`
//!    match, falling back to the configured default site).
//! 2. **Exact `entries_by_uri` match** (walking `resolve_site_fallback_chain`, enforcing draft and
//!    future-dated publication visibility when `include_drafts == false`).
//! 3. **Collection archive route** (e.g., `/articles` derived from `/articles/{slug}`).
//! 4. **Taxonomy archive routes** (specific term URI `/tags/{slug}` then taxonomy index `/tags`).
//! 5. **Custom route overrides** (exact or `{param}` segment-capturing routes).
//! 6. **404 Not Found** (`errors/404.html` -> `404.html`).

use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use stoke_core::config::{SiteConfig, StokeConfig};
use stoke_core::models::{CollectionConfig, Entry, TaxonomyConfig, Term};
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::{ContentGraph, normalize_uri};

use crate::seo::join_site_page_url;

/// Maximum length accepted for a relative template path.
const MAX_TEMPLATE_PATH_LEN: usize = 256;

/// Custom route override evaluated after entries, collection archives, and taxonomy archives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomRoute {
    /// Route pattern relative to the matched site's `url_prefix` (e.g. `"/search"` or `"/authors/{username}"`).
    pub pattern: String,
    /// Relative MiniJinja template path (e.g. `"search/index.html"`).
    pub template: String,
    /// Optional list of site handles restricting this route (empty means all sites).
    #[serde(default)]
    pub sites: Vec<String>,
    /// Optional static default variables exposed in the Data Cascade for this route.
    #[serde(default)]
    pub data: IndexMap<String, Value>,
}

impl CustomRoute {
    /// Creates a new custom route applying to all sites.
    #[must_use]
    pub fn new(pattern: impl Into<String>, template: impl Into<String>) -> Self {
        Self {
            pattern: pattern.into(),
            template: template.into(),
            sites: Vec::new(),
            data: IndexMap::new(),
        }
    }

    /// Restricts this custom route to the provided site handles.
    #[must_use]
    pub fn with_sites<I, S>(mut self, sites: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.sites = sites.into_iter().map(Into::into).collect();
        self
    }

    /// Attaches static default variables to this custom route.
    #[must_use]
    pub fn with_data(mut self, data: IndexMap<String, Value>) -> Self {
        self.data = data;
        self
    }
}

/// Outcome of resolving an incoming `(host, path)` request against a [`ContentGraph`].
#[derive(Debug, Clone)]
pub enum RouteMatch {
    /// Exact entry match from `entries_by_uri` (primary site or fallback site).
    Entry {
        /// Matched [`SiteConfig`].
        site: SiteConfig,
        /// Site-local normalized path (with non-root `site.url_prefix` stripped).
        matched_path: String,
        /// Matched [`Entry`].
        entry: Arc<Entry>,
        /// Owning [`CollectionConfig`], if present in the graph.
        collection: Option<Arc<CollectionConfig>>,
        /// Fallback site handle when served via `site.fallback_site`, else `None`.
        fallback_from_site: Option<String>,
        /// Highest-priority candidate template path.
        template: String,
        /// Ordered fallback list of candidate template paths.
        template_candidates: Vec<String>,
    },
    /// Collection archive match (e.g. `"/articles"` for route `"/articles/{slug}"`).
    CollectionArchive {
        /// Matched [`SiteConfig`].
        site: SiteConfig,
        /// Site-local normalized path.
        matched_path: String,
        /// Matched [`CollectionConfig`].
        collection: Arc<CollectionConfig>,
        /// Highest-priority candidate template path.
        template: String,
        /// Ordered fallback list of candidate template paths.
        template_candidates: Vec<String>,
    },
    /// Taxonomy index match (e.g. `"/tags"`).
    TaxonomyIndex {
        /// Matched [`SiteConfig`].
        site: SiteConfig,
        /// Site-local normalized path.
        matched_path: String,
        /// Matched [`TaxonomyConfig`].
        taxonomy: Arc<TaxonomyConfig>,
        /// Highest-priority candidate template path.
        template: String,
        /// Ordered fallback list of candidate template paths.
        template_candidates: Vec<String>,
    },
    /// Taxonomy term archive match (e.g. `"/tags/rust"`).
    TaxonomyTerm {
        /// Matched [`SiteConfig`].
        site: SiteConfig,
        /// Site-local normalized path.
        matched_path: String,
        /// Owning [`TaxonomyConfig`].
        taxonomy: Arc<TaxonomyConfig>,
        /// Matched [`Term`].
        term: Arc<Term>,
        /// Fallback site handle when served via `site.fallback_site`, else `None`.
        fallback_from_site: Option<String>,
        /// Highest-priority candidate template path.
        template: String,
        /// Ordered fallback list of candidate template paths.
        template_candidates: Vec<String>,
    },
    /// Custom route override match.
    Custom {
        /// Matched [`SiteConfig`].
        site: SiteConfig,
        /// Site-local normalized path.
        matched_path: String,
        /// Matched [`CustomRoute`] definition.
        route: CustomRoute,
        /// Captured `{param}` path parameters in pattern declaration order.
        params: IndexMap<String, String>,
        /// Highest-priority candidate template path.
        template: String,
        /// Ordered fallback list of candidate template paths.
        template_candidates: Vec<String>,
    },
    /// No route matched (or entry is unpublished/future-dated while `include_drafts == false`).
    NotFound {
        /// Matched [`SiteConfig`].
        site: SiteConfig,
        /// Site-local normalized path.
        matched_path: String,
        /// Highest-priority 404 template path (`"errors/404.html"`).
        template: String,
        /// Ordered fallback list of 404 template paths.
        template_candidates: Vec<String>,
    },
}

impl RouteMatch {
    /// Returns the resolved [`SiteConfig`].
    #[must_use]
    pub const fn site(&self) -> &SiteConfig {
        match self {
            Self::Entry { site, .. }
            | Self::CollectionArchive { site, .. }
            | Self::TaxonomyIndex { site, .. }
            | Self::TaxonomyTerm { site, .. }
            | Self::Custom { site, .. }
            | Self::NotFound { site, .. } => site,
        }
    }

    /// Returns the normalized site-local path matched by this route.
    #[must_use]
    pub fn matched_path(&self) -> &str {
        match self {
            Self::Entry { matched_path, .. }
            | Self::CollectionArchive { matched_path, .. }
            | Self::TaxonomyIndex { matched_path, .. }
            | Self::TaxonomyTerm { matched_path, .. }
            | Self::Custom { matched_path, .. }
            | Self::NotFound { matched_path, .. } => matched_path,
        }
    }

    /// Returns the primary (highest-priority) template path for this match.
    #[must_use]
    pub fn template(&self) -> &str {
        match self {
            Self::Entry { template, .. }
            | Self::CollectionArchive { template, .. }
            | Self::TaxonomyIndex { template, .. }
            | Self::TaxonomyTerm { template, .. }
            | Self::Custom { template, .. }
            | Self::NotFound { template, .. } => template,
        }
    }

    /// Returns the ordered list of fallback candidate template paths.
    #[must_use]
    pub fn template_candidates(&self) -> &[String] {
        match self {
            Self::Entry {
                template_candidates,
                ..
            }
            | Self::CollectionArchive {
                template_candidates,
                ..
            }
            | Self::TaxonomyIndex {
                template_candidates,
                ..
            }
            | Self::TaxonomyTerm {
                template_candidates,
                ..
            }
            | Self::Custom {
                template_candidates,
                ..
            }
            | Self::NotFound {
                template_candidates,
                ..
            } => template_candidates,
        }
    }

    /// Returns `true` when this route resolved to [`RouteMatch::NotFound`].
    #[must_use]
    pub const fn is_not_found(&self) -> bool {
        matches!(self, Self::NotFound { .. })
    }

    /// Picks the first candidate template for which `exists(candidate)` returns `true`.
    #[must_use]
    pub fn select_template(&self, exists: impl Fn(&str) -> bool) -> String {
        select_template(self.template_candidates(), exists)
    }
}

/// Multi-site URI pattern router operating over immutable [`ContentGraph`] snapshots.
#[derive(Debug, Clone, Default)]
pub struct SiteRouter {
    custom_routes: Vec<CustomRoute>,
}

impl SiteRouter {
    /// Creates an empty [`SiteRouter`] with no custom routes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            custom_routes: Vec::new(),
        }
    }

    /// Creates a [`SiteRouter`] pre-populated with custom route overrides.
    #[must_use]
    pub const fn with_custom_routes(custom_routes: Vec<CustomRoute>) -> Self {
        Self { custom_routes }
    }

    /// Appends a custom route override to this router.
    pub fn add_custom_route(&mut self, route: CustomRoute) -> &mut Self {
        self.custom_routes.push(route);
        self
    }

    /// Returns the registered custom routes in evaluation order.
    #[must_use]
    pub fn custom_routes(&self) -> &[CustomRoute] {
        &self.custom_routes
    }

    /// Resolves only the active [`SiteConfig`] and site-local normalized path for `(host, path)`
    /// without scanning entries, archives, or custom routes.
    #[must_use]
    pub fn resolve_site(graph: &ContentGraph, host: &str, path: &str) -> (SiteConfig, String) {
        let normalized_path = normalize_request_path(path);
        resolve_site_and_local_path(&graph.config, host, &normalized_path)
    }

    /// Returns the link to `site`'s public homepage for a visitor currently on `host`.
    ///
    /// Yields the root-relative `url_prefix` when `host` itself serves the site there, so local
    /// and staging hosts link to themselves instead of the configured production URL. Otherwise
    /// (e.g. a site on its own domain) yields the absolute URL built from `site.url`.
    #[must_use]
    pub fn home_url(config: &StokeConfig, host: &str, site: &SiteConfig) -> String {
        let path = normalize_uri(&site.url_prefix);
        let (served, local_path) = resolve_site_and_local_path(config, host, &path);
        if served.handle == site.handle && local_path == "/" {
            return path;
        }

        let absolute = join_site_page_url(site, "/");
        if absolute.starts_with("https://") || absolute.starts_with("http://") {
            absolute
        } else {
            path
        }
    }

    /// Resolves `(host, path)` against `graph` using `Utc::now()` for publication visibility.
    #[must_use]
    pub fn resolve(
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
    ) -> RouteMatch {
        Self::resolve_at(graph, host, path, include_drafts, Utc::now())
    }

    /// Resolves `(host, path)` against `graph` using an explicit `now` timestamp.
    #[must_use]
    pub fn resolve_at(
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
        now: DateTime<Utc>,
    ) -> RouteMatch {
        Self::new().resolve_request_at(graph, host, path, include_drafts, now)
    }

    /// Resolves `(host, path)` against `graph` (including registered custom routes) using `Utc::now()`.
    #[must_use]
    pub fn resolve_request(
        &self,
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
    ) -> RouteMatch {
        self.resolve_request_at(graph, host, path, include_drafts, Utc::now())
    }

    /// Resolves `(host, path)` against `graph` (including registered custom routes) at `now`.
    ///
    /// This template-agnostic variant matches collection and taxonomy archive routes unconditionally;
    /// callers with access to a [`crate::engine::TemplateEngine`] should prefer
    /// [`Self::resolve_request_with_templates`] or [`Self::resolve_request_with_templates_at`] so
    /// optional archive/taxonomy routes without any candidate template fall through cleanly.
    #[must_use]
    pub fn resolve_request_at(
        &self,
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
        now: DateTime<Utc>,
    ) -> RouteMatch {
        self.resolve_request_inner(graph, host, path, include_drafts, now, None)
    }

    /// Resolves `(host, path)` against `graph` using `Utc::now()`, requiring at least one existing
    /// template in `templates` for optional collection archive and taxonomy index/term routes.
    #[must_use]
    pub fn resolve_request_with_templates(
        &self,
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
        templates: &crate::engine::TemplateEngine,
    ) -> RouteMatch {
        self.resolve_request_with_engine_at(graph, host, path, include_drafts, Utc::now(), templates)
    }

    /// Resolves `(host, path)` against `graph` at `now`, checking `templates` before matching
    /// optional collection archive, taxonomy term, and taxonomy index routes.
    #[must_use]
    pub fn resolve_request_with_engine_at(
        &self,
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
        now: DateTime<Utc>,
        templates: &crate::engine::TemplateEngine,
    ) -> RouteMatch {
        self.resolve_request_with_templates_at(
            graph,
            host,
            path,
            include_drafts,
            now,
            |cand| templates.has_template(cand),
        )
    }

    /// Resolves `(host, path)` against `graph` at `now`, checking `has_template` before matching
    /// optional collection archive, taxonomy term, and taxonomy index routes.
    ///
    /// Exact entry matches (`RouteMatch::Entry`) always resolve regardless of `has_template` so a
    /// missing entry template continues to surface as an explicit error.
    #[must_use]
    pub fn resolve_request_with_templates_at(
        &self,
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
        now: DateTime<Utc>,
        has_template: impl Fn(&str) -> bool,
    ) -> RouteMatch {
        self.resolve_request_inner(graph, host, path, include_drafts, now, Some(&has_template))
    }

    fn resolve_request_inner(
        &self,
        graph: &ContentGraph,
        host: &str,
        path: &str,
        include_drafts: bool,
        now: DateTime<Utc>,
        template_exists: Option<&dyn Fn(&str) -> bool>,
    ) -> RouteMatch {
        let normalized_path = normalize_request_path(path);
        let (site, local_path) = resolve_site_and_local_path(&graph.config, host, &normalized_path);
        let site_chain = graph.resolve_site_fallback_chain(&site.handle);

        // 1. Exact `entries_by_uri` match (primary site -> fallback_site chain).
        for (idx, candidate_site) in site_chain.iter().enumerate() {
            if let Some(entry) = graph.entry_by_uri(candidate_site, &local_path) {
                let collection = graph.collections.get(&entry.collection).cloned();
                if let Some(col) = collection.as_deref()
                    && !collection_allows_site(col, &site.handle)
                {
                    continue;
                }

                if !is_entry_visible(entry, include_drafts, now) {
                    // An unpublished/future entry exists at this exact URI; do not leak a fallback
                    // site's entry or fall through to an archive/custom route.
                    return not_found_match(site, local_path);
                }

                let template_candidates =
                    entry_template_candidates_in_graph(graph, entry, collection.as_deref());
                let template = template_candidates
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "default.html".to_owned());
                let fallback_from_site = if idx > 0 {
                    Some(candidate_site.clone())
                } else {
                    None
                };

                return RouteMatch::Entry {
                    site,
                    matched_path: local_path,
                    entry: Arc::clone(entry),
                    collection,
                    fallback_from_site,
                    template,
                    template_candidates,
                };
            }
        }

        // 2. Collection archive route (e.g. `/articles` from `/articles/{slug}`).
        //    When `template_exists` is supplied, skip collections that have no matching archive
        //    template so requests fall through to custom routes or 404 instead of 500.
        if let Some((collection, template, template_candidates)) =
            match_collection_archive(graph, &site.handle, &local_path, template_exists)
        {
            return RouteMatch::CollectionArchive {
                site,
                matched_path: local_path,
                collection,
                template,
                template_candidates,
            };
        }

        // 3. Taxonomy archive routes (specific term first, then taxonomy index).
        //    Same optional-template rule: skip when no candidate template exists.
        if let Some(matched) = match_taxonomy_term(
            graph,
            &site.handle,
            &site_chain,
            &local_path,
            template_exists,
        ) {
            return RouteMatch::TaxonomyTerm {
                site,
                matched_path: local_path,
                taxonomy: matched.taxonomy,
                term: matched.term,
                fallback_from_site: matched.fallback_from_site,
                template: matched.template,
                template_candidates: matched.template_candidates,
            };
        }

        if let Some((taxonomy, template, template_candidates)) =
            match_taxonomy_index(graph, &site.handle, &local_path, template_exists)
        {
            return RouteMatch::TaxonomyIndex {
                site,
                matched_path: local_path,
                taxonomy,
                template,
                template_candidates,
            };
        }

        // 4. Custom route overrides.
        if let Some((route, params)) = self.match_custom_route(&site.handle, &local_path) {
            let template_candidates = custom_route_template_candidates(&route);
            let template = template_candidates
                .first()
                .cloned()
                .unwrap_or_else(|| "default.html".to_owned());
            return RouteMatch::Custom {
                site,
                matched_path: local_path,
                route,
                params,
                template,
                template_candidates,
            };
        }

        // 5. 404 Not Found.
        not_found_match(site, local_path)
    }

    fn match_custom_route(
        &self,
        site_handle: &str,
        local_path: &str,
    ) -> Option<(CustomRoute, IndexMap<String, String>)> {
        for route in &self.custom_routes {
            if !route.sites.is_empty() && !route.sites.iter().any(|s| s == site_handle) {
                continue;
            }
            if let Some(params) = match_route_pattern(&route.pattern, local_path) {
                return Some((route.clone(), params));
            }
        }
        None
    }
}

/// Computes the ordered, deduplicated template fallback candidates for an [`Entry`] using
/// `graph.resolve_entry_field(entry, "template")` so multi-site `origin_id` inheritance stays
/// consistent with [`crate::cascade::DataCascade`]:
///
/// 1. Resolved `template` field (if non-empty string passing safe relative template path checks)
/// 2. `collection.template` (if present and safe)
/// 3. `"{collection}/show.html"`
/// 4. `"default.html"`
#[must_use]
pub fn entry_template_candidates_in_graph(
    graph: &ContentGraph,
    entry: &Entry,
    collection: Option<&CollectionConfig>,
) -> Vec<String> {
    let mut candidates = Vec::with_capacity(4);

    if let FieldValue::String(raw) = graph.resolve_entry_field(entry, "template")
        && let Some(safe) = normalize_safe_template_path(&raw)
    {
        push_unique(&mut candidates, safe);
    }

    append_collection_and_default_candidates(&mut candidates, &entry.collection, collection);
    candidates
}

/// Computes the ordered, deduplicated template fallback candidates for an [`Entry`]:
///
/// 1. `entry.data["template"]` (if non-empty string passing safe relative template path checks)
/// 2. `collection.template` (if present and safe)
/// 3. `"{collection}/show.html"`
/// 4. `"default.html"`
#[must_use]
pub fn entry_template_candidates(
    entry: &Entry,
    collection: Option<&CollectionConfig>,
) -> Vec<String> {
    let mut candidates = Vec::with_capacity(4);

    if let Some(FieldValue::String(raw)) = entry.data.get("template")
        && let Some(safe) = normalize_safe_template_path(raw)
    {
        push_unique(&mut candidates, safe);
    }

    append_collection_and_default_candidates(&mut candidates, &entry.collection, collection);
    candidates
}

fn append_collection_and_default_candidates(
    candidates: &mut Vec<String>,
    collection_handle: &str,
    collection: Option<&CollectionConfig>,
) {
    if let Some(col_tpl) = collection.and_then(|c| c.template.as_deref())
        && let Some(safe) = normalize_safe_template_path(col_tpl)
    {
        push_unique(candidates, safe);
    }

    let convention = format!("{collection_handle}/show.html");
    if let Some(safe) = normalize_safe_template_path(&convention) {
        push_unique(candidates, safe);
    }

    push_unique(candidates, "default.html".to_owned());
}

/// Selects the first candidate template path for which `exists(candidate)` returns `true`.
///
/// Falls back to the last candidate (typically `"default.html"` or `"404.html"`) if none match.
#[must_use]
pub fn select_template(candidates: &[String], exists: impl Fn(&str) -> bool) -> String {
    for candidate in candidates {
        if exists(candidate) {
            return candidate.clone();
        }
    }
    candidates
        .last()
        .cloned()
        .unwrap_or_else(|| "default.html".to_owned())
}

/// Validates and trims a relative template path, rejecting path traversal (`..`), leading `/`,
/// backslashes, colons, empty segments, and control characters.
#[must_use]
pub(crate) fn normalize_safe_template_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_TEMPLATE_PATH_LEN
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
        || trimmed.contains('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }

    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') {
            return None;
        }
    }

    Some(trimmed.to_owned())
}

/// Normalizes a request `Host` header value (lowercase, strips optional scheme and `:port`).
#[must_use]
pub fn normalize_host(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let without_scheme = trimmed
        .split_once("://")
        .map_or(trimmed, |(_, rest)| rest);

    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");

    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, rest)| rest);

    let host_only = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed
            .split_once(']')
            .map_or(host_port, |(ipv6, _)| ipv6)
    } else if let Some((h, port)) = host_port.rsplit_once(':') {
        if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) {
            h
        } else {
            host_port
        }
    } else {
        host_port
    };

    host_only.trim_end_matches('.').to_ascii_lowercase()
}

/// Normalizes an incoming request path, stripping `#fragment` and `?query` before calling
/// [`stoke_core::store::normalize_uri`].
#[must_use]
pub(crate) fn normalize_request_path(raw: &str) -> String {
    let without_fragment = raw.split_once('#').map_or(raw, |(before, _)| before);
    let without_query = without_fragment
        .split_once('?')
        .map_or(without_fragment, |(before, _)| before);
    normalize_uri(without_query.trim())
}

// =============================================================================
// Internal Resolution Helpers
// =============================================================================

fn not_found_match(site: SiteConfig, matched_path: String) -> RouteMatch {
    RouteMatch::NotFound {
        site,
        matched_path,
        template: "errors/404.html".to_owned(),
        template_candidates: vec!["errors/404.html".to_owned(), "404.html".to_owned()],
    }
}

pub(crate) fn is_entry_visible(entry: &Entry, include_drafts: bool, now: DateTime<Utc>) -> bool {
    if include_drafts {
        return true;
    }
    entry.status == EntryStatus::Published && entry.published_at.is_none_or(|dt| dt <= now)
}

fn collection_allows_site(col: &CollectionConfig, site_handle: &str) -> bool {
    col.sites.is_empty() || col.sites.iter().any(|s| s == site_handle)
}

fn taxonomy_allows_site(tax: &TaxonomyConfig, site_handle: &str) -> bool {
    tax.sites.is_empty() || tax.sites.iter().any(|s| s == site_handle)
}

fn resolve_site_and_local_path(
    config: &StokeConfig,
    host: &str,
    normalized_path: &str,
) -> (SiteConfig, String) {
    let sites = &config.sites;
    if sites.is_empty() {
        return (SiteConfig::default(), normalized_path.to_owned());
    }

    let req_host = normalize_host(host);
    let host_matches: Vec<(usize, &SiteConfig)> = if req_host.is_empty() {
        Vec::new()
    } else {
        sites
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                let configured_host = normalize_host(&s.url);
                !configured_host.is_empty() && configured_host == req_host
            })
            .collect()
    };

    let candidates: Vec<(usize, &SiteConfig)> = if host_matches.is_empty() {
        sites.iter().enumerate().collect()
    } else {
        host_matches
    };

    // Match longest `url_prefix` on exact path-segment boundaries.
    let mut best: Option<(usize, bool, usize, &SiteConfig, String)> = None;
    for &(decl_idx, site) in &candidates {
        let prefix = normalize_uri(&site.url_prefix);
        if let Some(local_path) = strip_url_prefix(normalized_path, &prefix) {
            let prefix_len = if prefix == "/" { 0 } else { prefix.len() };
            let is_better = match &best {
                None => true,
                Some((best_len, best_default, best_idx, _, _)) => {
                    (prefix_len, site.default, std::cmp::Reverse(decl_idx))
                        > (*best_len, *best_default, std::cmp::Reverse(*best_idx))
                }
            };
            if is_better {
                best = Some((prefix_len, site.default, decl_idx, site, local_path));
            }
        }
    }

    if let Some((_, _, _, site, local_path)) = best {
        return (site.clone(), local_path);
    }

    // Fallback: default site among candidates, else global default site, else first site.
    let fallback_site = candidates
        .iter()
        .find(|(_, s)| s.default)
        .map(|(_, s)| *s)
        .or_else(|| config.default_site())
        .or_else(|| sites.first())
        .cloned()
        .unwrap_or_default();

    (fallback_site, normalized_path.to_owned())
}

/// Strips a normalized `url_prefix` on exact path-segment boundaries.
///
/// - `prefix == "/"` matches every path and returns `path` unchanged.
/// - `prefix == "/fr"` matches `"/fr"` -> `Some("/")` and `"/fr/about"` -> `Some("/about")`,
///   and rejects `"/french"` -> `None`.
fn strip_url_prefix(path: &str, normalized_prefix: &str) -> Option<String> {
    if normalized_prefix == "/" {
        return Some(path.to_owned());
    }
    if path == normalized_prefix {
        return Some("/".to_owned());
    }
    let rest = path.strip_prefix(normalized_prefix)?;
    if rest.starts_with('/') {
        Some(normalize_uri(rest))
    } else {
        None
    }
}

/// Extracts the static archive path leading up to the first `{placeholder}` segment.
///
/// Examples:
/// - `"/articles/{slug}"` -> `Some("/articles")`
/// - `"/blog/{year}/{month}/{slug}"` -> `Some("/blog")`
/// - `"/{slug}"` / `"/{parent_uri}/{slug}"` -> `None`
fn static_prefix_before_placeholder(pattern: &str) -> Option<String> {
    let normalized = normalize_uri(pattern);
    if normalized == "/" {
        return None;
    }

    let mut static_segments = Vec::new();
    for seg in normalized.trim_start_matches('/').split('/') {
        if seg.contains('{') || seg.contains('}') {
            break;
        }
        if !seg.is_empty() {
            static_segments.push(seg);
        }
    }

    if static_segments.is_empty() {
        None
    } else {
        Some(format!("/{}", static_segments.join("/")))
    }
}

fn pick_optional_route_template(
    candidates: &[String],
    template_exists: Option<&dyn Fn(&str) -> bool>,
) -> Option<String> {
    match template_exists {
        Some(exists) => candidates.iter().find(|cand| exists(cand)).cloned(),
        None => Some(
            candidates
                .first()
                .cloned()
                .unwrap_or_else(|| "default.html".to_owned()),
        ),
    }
}

fn match_collection_archive(
    graph: &ContentGraph,
    site_handle: &str,
    local_path: &str,
    template_exists: Option<&dyn Fn(&str) -> bool>,
) -> Option<(Arc<CollectionConfig>, String, Vec<String>)> {
    let mut handles: Vec<&String> = graph.collections.keys().collect();
    handles.sort();

    for handle in handles {
        let col = &graph.collections[handle];
        if !collection_allows_site(col, site_handle) {
            continue;
        }
        let Some(route_pattern) = col.route.as_deref() else {
            continue;
        };
        if static_prefix_before_placeholder(route_pattern).as_deref() == Some(local_path) {
            let candidates = collection_archive_template_candidates(&col.handle);
            let Some(selected) = pick_optional_route_template(&candidates, template_exists) else {
                continue;
            };
            return Some((Arc::clone(col), selected, candidates));
        }
    }

    None
}

struct MatchedTaxonomyTerm {
    taxonomy: Arc<TaxonomyConfig>,
    term: Arc<Term>,
    fallback_from_site: Option<String>,
    template: String,
    template_candidates: Vec<String>,
}

fn match_taxonomy_term(
    graph: &ContentGraph,
    site_handle: &str,
    site_chain: &[String],
    local_path: &str,
    template_exists: Option<&dyn Fn(&str) -> bool>,
) -> Option<MatchedTaxonomyTerm> {
    let mut tax_handles: Vec<&String> = graph.taxonomies.keys().collect();
    tax_handles.sort();

    for tax_handle in tax_handles {
        let taxonomy = &graph.taxonomies[tax_handle];
        if !taxonomy_allows_site(taxonomy, site_handle) {
            continue;
        }

        let expanded_pattern = match taxonomy.route.as_deref() {
            Some(pattern) => pattern.replace("{taxonomy}", &taxonomy.handle),
            None => format!("/{}/{{slug}}", taxonomy.handle),
        };

        // Fast O(1) path: when the route pattern includes `{slug}`, match the pattern first and
        // look up directly via `ContentGraph::term_by_slug` (zero template checks or scans on 404s).
        if expanded_pattern.contains("{slug}") {
            let Some(params) = match_route_pattern(&expanded_pattern, local_path) else {
                continue;
            };
            let Some(slug) = params.get("slug") else {
                continue;
            };
            for (idx, candidate_site) in site_chain.iter().enumerate() {
                if let Some(term) = graph.term_by_slug(&taxonomy.handle, candidate_site, slug)
                    && term_resolved_uri(taxonomy, term) == local_path
                {
                    let candidates = taxonomy_term_template_candidates(taxonomy);
                    let Some(selected) = pick_optional_route_template(&candidates, template_exists)
                    else {
                        break;
                    };
                    let fallback_from_site = if idx > 0 {
                        Some(candidate_site.clone())
                    } else {
                        None
                    };
                    return Some(MatchedTaxonomyTerm {
                        taxonomy: Arc::clone(taxonomy),
                        term: Arc::clone(term),
                        fallback_from_site,
                        template: selected,
                        template_candidates: candidates,
                    });
                }
            }
            continue;
        }

        // Slow fallback for exotic custom route patterns without `{slug}` (e.g. `/{taxonomy}/{id}`).
        let candidates = taxonomy_term_template_candidates(taxonomy);
        let Some(selected) = pick_optional_route_template(&candidates, template_exists) else {
            continue;
        };
        for (idx, candidate_site) in site_chain.iter().enumerate() {
            let mut matching_terms: Vec<&Arc<Term>> = graph
                .terms_by_id
                .values()
                .filter(|t| t.taxonomy == taxonomy.handle && t.site == *candidate_site)
                .filter(|t| term_resolved_uri(taxonomy, t) == local_path)
                .collect();

            matching_terms.sort_by(|a, b| a.id.cmp(&b.id));
            if let Some(term) = matching_terms.into_iter().next() {
                let fallback_from_site = if idx > 0 {
                    Some(candidate_site.clone())
                } else {
                    None
                };
                return Some(MatchedTaxonomyTerm {
                    taxonomy: Arc::clone(taxonomy),
                    term: Arc::clone(term),
                    fallback_from_site,
                    template: selected,
                    template_candidates: candidates,
                });
            }
        }
    }

    None
}

fn match_taxonomy_index(
    graph: &ContentGraph,
    site_handle: &str,
    local_path: &str,
    template_exists: Option<&dyn Fn(&str) -> bool>,
) -> Option<(Arc<TaxonomyConfig>, String, Vec<String>)> {
    let mut tax_handles: Vec<&String> = graph.taxonomies.keys().collect();
    tax_handles.sort();

    for tax_handle in tax_handles {
        let taxonomy = &graph.taxonomies[tax_handle];
        if !taxonomy_allows_site(taxonomy, site_handle) {
            continue;
        }

        let index_path = match taxonomy.route.as_deref() {
            Some(pattern) => {
                let expanded = pattern.replace("{taxonomy}", &taxonomy.handle);
                static_prefix_before_placeholder(&expanded)
            }
            None => Some(format!("/{}", taxonomy.handle)),
        };

        if index_path.as_deref() == Some(local_path) {
            let candidates = taxonomy_index_template_candidates(&taxonomy.handle);
            let Some(selected) = pick_optional_route_template(&candidates, template_exists) else {
                continue;
            };
            return Some((Arc::clone(taxonomy), selected, candidates));
        }
    }

    None
}

fn term_resolved_uri(taxonomy: &TaxonomyConfig, term: &Term) -> String {
    if let Some(uri) = term.uri.as_deref() {
        return normalize_uri(uri);
    }
    let clean_slug = term.slug.trim_matches('/');
    match taxonomy.route.as_deref() {
        Some(pattern) => {
            let substituted = pattern
                .replace("{slug}", clean_slug)
                .replace("{taxonomy}", &term.taxonomy)
                .replace("{site}", &term.site)
                .replace("{id}", &term.id);
            normalize_uri(&substituted)
        }
        None => normalize_uri(&format!("/{}/{clean_slug}", taxonomy.handle)),
    }
}

fn match_route_pattern(pattern: &str, local_path: &str) -> Option<IndexMap<String, String>> {
    let norm_pattern = normalize_uri(pattern);
    let pat_segments = split_uri_segments(&norm_pattern);
    let req_segments = split_uri_segments(local_path);

    if pat_segments.len() != req_segments.len() {
        return None;
    }

    let mut params = IndexMap::new();
    for (pat_seg, req_seg) in pat_segments.iter().zip(req_segments.iter()) {
        if pat_seg.starts_with('{') && pat_seg.ends_with('}') && pat_seg.len() > 2 {
            let key = &pat_seg[1..pat_seg.len() - 1];
            if !is_valid_param_name(key) || !is_safe_param_value(req_seg) {
                return None;
            }
            params.insert(key.to_owned(), (*req_seg).to_owned());
        } else if pat_seg != req_seg {
            return None;
        }
    }

    Some(params)
}

fn split_uri_segments(normalized: &str) -> Vec<&str> {
    if normalized == "/" {
        Vec::new()
    } else {
        normalized
            .trim_start_matches('/')
            .split('/')
            .filter(|s| !s.is_empty())
            .collect()
    }
}

fn is_valid_param_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_safe_param_value(val: &str) -> bool {
    !val.is_empty()
        && val != "."
        && val != ".."
        && !val.contains("..")
        && !val.contains('/')
        && !val.contains('\\')
        && !val.chars().any(char::is_control)
}

fn collection_archive_template_candidates(collection_handle: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    let index = format!("{collection_handle}/index.html");
    if let Some(safe) = normalize_safe_template_path(&index) {
        push_unique(&mut out, safe);
    }
    push_unique(&mut out, "default.html".to_owned());
    out
}

fn taxonomy_term_template_candidates(taxonomy: &TaxonomyConfig) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    if let Some(tpl) = taxonomy.template.as_deref()
        && let Some(safe) = normalize_safe_template_path(tpl)
    {
        push_unique(&mut out, safe);
    }
    let show = format!("{}/show.html", taxonomy.handle);
    if let Some(safe) = normalize_safe_template_path(&show) {
        push_unique(&mut out, safe);
    }
    push_unique(&mut out, "taxonomy/show.html".to_owned());
    push_unique(&mut out, "default.html".to_owned());
    out
}

fn taxonomy_index_template_candidates(taxonomy_handle: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(3);
    let index = format!("{taxonomy_handle}/index.html");
    if let Some(safe) = normalize_safe_template_path(&index) {
        push_unique(&mut out, safe);
    }
    push_unique(&mut out, "taxonomy/index.html".to_owned());
    push_unique(&mut out, "default.html".to_owned());
    out
}

fn custom_route_template_candidates(route: &CustomRoute) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    if let Some(safe) = normalize_safe_template_path(&route.template) {
        push_unique(&mut out, safe);
    }
    push_unique(&mut out, "default.html".to_owned());
    out
}

fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.iter().any(|existing| existing == &item) {
        list.push(item);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chrono::TimeZone;
    use tempfile::TempDir;

    use super::*;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    async fn build_multi_site_graph(dir: &TempDir) -> ContentGraph {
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
  - handle: de
    name: German
    locale: de
    url_prefix: /
    url: https://de.example.com
    fallback_site: en
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        // Collections: `home` (root `/`), `articles` (dated + archive), `pages` (structured 3+ levels).
        write_file(
            dir.path(),
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\n",
        );
        write_file(
            dir.path(),
            "content/collections/home/home.md",
            "---\nid: page_home\ntitle: Home\nslug: home\nstatus: published\n---\nHome",
        );
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ntemplate: articles/custom_show.html\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{parent_uri}/{slug}\nstructured: true\n",
        );

        // Entries in `articles`.
        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            "---\nid: art_en_hello\ntitle: Hello Stoke\nslug: hello\nstatus: published\npublished_at: 2026-01-10T12:00:00Z\n---\nEnglish body.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/special.md",
            "---\nid: art_en_special\ntitle: Special Template\nslug: special\nstatus: published\ntemplate: landing/feature.html\n---\nSpecial body.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/unsafe_tpl.md",
            "---\nid: art_en_unsafe\ntitle: Unsafe Template\nslug: unsafe-tpl\nstatus: published\ntemplate: ../secrets/leak.html\n---\nUnsafe body.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/draft_post.md",
            "---\nid: art_en_draft\ntitle: Secret Draft\nslug: draft-post\nstatus: draft\n---\nDraft body.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/future_post.md",
            "---\nid: art_en_future\ntitle: Future Launch\nslug: future-post\nstatus: published\npublished_at: 2030-06-01T00:00:00Z\n---\nFuture body.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/fr/hello.md",
            "---\nid: art_fr_hello\norigin_id: art_en_hello\ntitle: Bonjour Stoke\nslug: bonjour\nstatus: published\npublished_at: 2026-01-10T12:00:00Z\n---\nFrench body.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/fr/localized_draft.md",
            "---\nid: art_fr_draft_shadow\norigin_id: art_en_hello\ntitle: Brouillon\nslug: hello\nstatus: draft\n---\nFrench draft shadowing English /articles/hello.",
        );
        write_file(
            dir.path(),
            "content/collections/articles/de/willkommen.md",
            "---\nid: art_de_willkommen\ntitle: Willkommen\nslug: willkommen\nstatus: published\n---\nGerman body.",
        );

        // Structured 4-level pages tree: /docs -> /docs/guides -> /docs/guides/routing -> /docs/guides/routing/multi-site
        write_file(
            dir.path(),
            "content/collections/pages/docs.md",
            "---\nid: page_docs\ntitle: Docs\nslug: docs\nstatus: published\n---\nDocs",
        );
        write_file(
            dir.path(),
            "content/collections/pages/guides.md",
            "---\nid: page_guides\ntitle: Guides\nslug: guides\nstatus: published\n---\nGuides",
        );
        write_file(
            dir.path(),
            "content/collections/pages/routing.md",
            "---\nid: page_routing\ntitle: Routing\nslug: routing\nstatus: published\n---\nRouting",
        );
        write_file(
            dir.path(),
            "content/collections/pages/multi_site.md",
            "---\nid: page_multi\ntitle: Multi-Site\nslug: multi-site\nstatus: published\n---\nMulti-Site",
        );
        write_file(
            dir.path(),
            "content/collections/pages/french.md",
            "---\nid: page_french\ntitle: French Cuisine\nslug: french\nstatus: published\n---\nNot under /fr prefix!",
        );
        write_file(
            dir.path(),
            "content/trees/collections/pages.yaml",
            r#"
tree:
  - entry: page_french
  - entry: page_docs
    children:
      - entry: page_guides
        children:
          - entry: page_routing
            children:
              - entry: page_multi
"#,
        );

        // Taxonomies: `tags` (with explicit route) and `topics` (default convention route).
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\ntemplate: tags/term.html\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/rust.yaml",
            "id: tag_en_rust\ntitle: Rust\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/fr/rust.yaml",
            "id: tag_fr_rust\ntitle: Rust (FR)\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/topics/taxonomy.yaml",
            "title: Topics\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/topics/cms.yaml",
            "id: topic_en_cms\ntitle: CMS\n",
        );

        ContentGraph::build(dir.path(), config).await.unwrap()
    }

    #[tokio::test]
    async fn resolves_multi_site_by_prefix_segment_boundary_and_host() {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // Root English page on example.com
        let root_en = SiteRouter::resolve_at(&graph, "example.com:8080", "/", false, now);
        match root_en {
            RouteMatch::Entry {
                site,
                matched_path,
                entry,
                fallback_from_site,
                ..
            } => {
                assert_eq!(site.handle, "en");
                assert_eq!(matched_path, "/");
                assert_eq!(entry.id, "page_home");
                assert_eq!(fallback_from_site, None);
            }
            other => panic!("expected Entry, got {other:?}"),
        }

        // Prefix `/fr` exact root -> local_path `/` (falls back to `en` home page)
        let root_fr = SiteRouter::resolve_at(&graph, "example.com", "/fr", false, now);
        match root_fr {
            RouteMatch::Entry {
                site,
                matched_path,
                entry,
                fallback_from_site,
                ..
            } => {
                assert_eq!(site.handle, "fr");
                assert_eq!(matched_path, "/");
                assert_eq!(entry.id, "page_home");
                assert_eq!(fallback_from_site.as_deref(), Some("en"));
            }
            other => panic!("expected fallback Entry, got {other:?}"),
        }

        // Prefix `/fr/articles/bonjour` -> French entry
        let fr_article =
            SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/bonjour/", false, now);
        match fr_article {
            RouteMatch::Entry {
                site,
                matched_path,
                entry,
                fallback_from_site,
                ..
            } => {
                assert_eq!(site.handle, "fr");
                assert_eq!(matched_path, "/articles/bonjour");
                assert_eq!(entry.id, "art_fr_hello");
                assert_eq!(fallback_from_site, None);
            }
            other => panic!("expected French Entry, got {other:?}"),
        }

        // Segment boundary: `/french` MUST NOT match `/fr` site prefix!
        let french_page = SiteRouter::resolve_at(&graph, "example.com", "/french", false, now);
        match french_page {
            RouteMatch::Entry {
                site,
                matched_path,
                entry,
                ..
            } => {
                assert_eq!(site.handle, "en");
                assert_eq!(matched_path, "/french");
                assert_eq!(entry.id, "page_french");
            }
            other => panic!("expected English /french Entry, got {other:?}"),
        }

        // Domain-based multi-site: `de.example.com` matches `de` site directly
        let de_article = SiteRouter::resolve_at(
            &graph,
            "DE.EXAMPLE.COM:443",
            "/articles/willkommen?utm_source=test#top",
            false,
            now,
        );
        match de_article {
            RouteMatch::Entry {
                site,
                matched_path,
                entry,
                fallback_from_site,
                ..
            } => {
                assert_eq!(site.handle, "de");
                assert_eq!(matched_path, "/articles/willkommen");
                assert_eq!(entry.id, "art_de_willkommen");
                assert_eq!(fallback_from_site, None);
            }
            other => panic!("expected German Entry, got {other:?}"),
        }

        // Domain-based fallback: `de.example.com/articles/hello` falls back to `en`
        let de_fallback =
            SiteRouter::resolve_at(&graph, "de.example.com", "/articles/hello", false, now);
        match de_fallback {
            RouteMatch::Entry {
                site,
                entry,
                fallback_from_site,
                ..
            } => {
                assert_eq!(site.handle, "de");
                assert_eq!(entry.id, "art_en_hello");
                assert_eq!(fallback_from_site.as_deref(), Some("en"));
            }
            other => panic!("expected German->English fallback Entry, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn resolves_structured_nested_urls_and_enforces_draft_and_future_visibility() {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // 4-level structured URL
        let nested = SiteRouter::resolve_at(
            &graph,
            "example.com",
            "/docs/guides/routing/multi-site",
            false,
            now,
        );
        match nested {
            RouteMatch::Entry {
                entry,
                template,
                template_candidates,
                ..
            } => {
                assert_eq!(entry.id, "page_multi");
                assert_eq!(template, "pages/show.html");
                assert_eq!(template_candidates, vec!["pages/show.html", "default.html"]);
            }
            other => panic!("expected nested page Entry, got {other:?}"),
        }

        // Draft returns 404 when include_drafts == false, 200 when true
        let draft_hidden =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/draft-post", false, now);
        assert!(draft_hidden.is_not_found());
        assert_eq!(draft_hidden.template(), "errors/404.html");

        let draft_visible =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/draft-post", true, now);
        assert!(matches!(
            draft_visible,
            RouteMatch::Entry { ref entry, .. } if entry.id == "art_en_draft"
        ));

        // Future-dated published entry returns 404 before published_at, 200 after or with include_drafts
        let future_hidden =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/future-post", false, now);
        assert!(future_hidden.is_not_found());

        let future_preview =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/future-post", true, now);
        assert!(matches!(
            future_preview,
            RouteMatch::Entry { ref entry, .. } if entry.id == "art_en_future"
        ));

        let after_launch = Utc.with_ymd_and_hms(2030, 6, 2, 0, 0, 0).unwrap();
        let future_live = SiteRouter::resolve_at(
            &graph,
            "example.com",
            "/articles/future-post",
            false,
            after_launch,
        );
        assert!(matches!(
            future_live,
            RouteMatch::Entry { ref entry, .. } if entry.id == "art_en_future"
        ));

        // Localized draft on `fr` at `/articles/hello` MUST NOT leak `en` published entry!
        let fr_shadowed =
            SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/hello", false, now);
        assert!(fr_shadowed.is_not_found());

        let fr_shadowed_preview =
            SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/hello", true, now);
        assert!(matches!(
            fr_shadowed_preview,
            RouteMatch::Entry { ref entry, fallback_from_site: None, .. } if entry.id == "art_fr_draft_shadow"
        ));
    }

    #[tokio::test]
    async fn resolves_collection_archive_taxonomies_custom_routes_and_404() {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        let mut router = SiteRouter::new();
        router.add_custom_route(CustomRoute::new("/search", "search/index.html"));
        router.add_custom_route(
            CustomRoute::new("/authors/{username}/feed", "authors/feed.html")
                .with_sites(["en"]),
        );

        // Collection archive `/articles`
        let archive = router.resolve_request_at(&graph, "example.com", "/articles", false, now);
        match archive {
            RouteMatch::CollectionArchive {
                collection,
                template,
                template_candidates,
                ..
            } => {
                assert_eq!(collection.handle, "articles");
                assert_eq!(template, "articles/index.html");
                assert_eq!(
                    template_candidates,
                    vec!["articles/index.html", "default.html"]
                );
            }
            other => panic!("expected CollectionArchive, got {other:?}"),
        }

        // Taxonomy index `/tags`
        let tags_index = router.resolve_request_at(&graph, "example.com", "/tags", false, now);
        match tags_index {
            RouteMatch::TaxonomyIndex {
                taxonomy,
                template_candidates,
                ..
            } => {
                assert_eq!(taxonomy.handle, "tags");
                assert_eq!(
                    template_candidates,
                    vec!["tags/index.html", "taxonomy/index.html", "default.html"]
                );
            }
            other => panic!("expected TaxonomyIndex, got {other:?}"),
        }

        // Taxonomy term `/tags/rust` (EN) & `/fr/tags/rust` (FR)
        let tag_en = router.resolve_request_at(&graph, "example.com", "/tags/rust", false, now);
        match tag_en {
            RouteMatch::TaxonomyTerm {
                taxonomy,
                term,
                template_candidates,
                fallback_from_site,
                ..
            } => {
                assert_eq!(taxonomy.handle, "tags");
                assert_eq!(term.id, "tag_en_rust");
                assert_eq!(fallback_from_site, None);
                assert_eq!(
                    template_candidates,
                    vec![
                        "tags/term.html",
                        "tags/show.html",
                        "taxonomy/show.html",
                        "default.html"
                    ]
                );
            }
            other => panic!("expected TaxonomyTerm, got {other:?}"),
        }

        let tag_fr =
            router.resolve_request_at(&graph, "example.com", "/fr/tags/rust", false, now);
        match tag_fr {
            RouteMatch::TaxonomyTerm {
                site,
                term,
                fallback_from_site,
                ..
            } => {
                assert_eq!(site.handle, "fr");
                assert_eq!(term.id, "tag_fr_rust");
                assert_eq!(fallback_from_site, None);
            }
            other => panic!("expected French TaxonomyTerm, got {other:?}"),
        }

        // Default-routed taxonomy without explicit `route` in taxonomy.yaml (`/topics/cms`)
        let topic_cms =
            router.resolve_request_at(&graph, "example.com", "/topics/cms", false, now);
        assert!(matches!(
            topic_cms,
            RouteMatch::TaxonomyTerm { ref term, .. } if term.id == "topic_en_cms"
        ));

        // Custom route with `{param}` capture
        let custom = router.resolve_request_at(
            &graph,
            "example.com",
            "/authors/alice/feed",
            false,
            now,
        );
        match custom {
            RouteMatch::Custom {
                params,
                template,
                template_candidates,
                ..
            } => {
                assert_eq!(params.get("username").map(String::as_str), Some("alice"));
                assert_eq!(template, "authors/feed.html");
                assert_eq!(template_candidates, vec!["authors/feed.html", "default.html"]);
            }
            other => panic!("expected Custom route, got {other:?}"),
        }

        // Custom route restricted to `en` does not match `fr`
        let custom_wrong_site = router.resolve_request_at(
            &graph,
            "example.com",
            "/fr/authors/alice/feed",
            false,
            now,
        );
        assert!(custom_wrong_site.is_not_found());

        // Traversal attempt in `{param}` is rejected
        let custom_traversal = router.resolve_request_at(
            &graph,
            "example.com",
            "/authors/../feed",
            false,
            now,
        );
        assert!(custom_traversal.is_not_found());

        // Unknown route returns 404
        let missing =
            router.resolve_request_at(&graph, "example.com", "/does-not-exist", false, now);
        assert!(missing.is_not_found());
        assert_eq!(missing.template_candidates(), &["errors/404.html", "404.html"]);
    }

    #[tokio::test]
    async fn resolves_template_fallback_order_and_rejects_unsafe_entry_template() {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // Full 4-tier fallback: entry.template -> collection.template -> {collection}/show.html -> default.html
        let special =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/special", false, now);
        assert_eq!(
            special.template_candidates(),
            &[
                "landing/feature.html",
                "articles/custom_show.html",
                "articles/show.html",
                "default.html",
            ]
        );
        assert_eq!(
            special.select_template(|t| t == "articles/show.html" || t == "default.html"),
            "articles/show.html"
        );
        assert_eq!(special.select_template(|_| false), "default.html");

        // Unsafe traversal in `entry.template` (`../secrets/leak.html`) is stripped before fallback!
        let unsafe_tpl =
            SiteRouter::resolve_at(&graph, "example.com", "/articles/unsafe-tpl", false, now);
        assert_eq!(
            unsafe_tpl.template_candidates(),
            &[
                "articles/custom_show.html",
                "articles/show.html",
                "default.html",
            ]
        );
        assert_eq!(unsafe_tpl.template(), "articles/custom_show.html");

        // Direct path validation edge cases
        assert!(normalize_safe_template_path("articles/show.html").is_some());
        assert!(normalize_safe_template_path("../secret.html").is_none());
        assert!(normalize_safe_template_path("/abs/path.html").is_none());
        assert!(normalize_safe_template_path("a\\b.html").is_none());
        assert!(normalize_safe_template_path("a//b.html").is_none());
        assert!(normalize_safe_template_path("./a.html").is_none());
        assert!(normalize_safe_template_path("a\0b.html").is_none());
    }

    #[tokio::test]
    async fn honors_longest_prefix_precedence_dated_archives_term_fallback_and_entry_over_custom() {
        let dir = TempDir::new().unwrap();
        let config_yaml = r#"
sites:
  - handle: root
    name: Root
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://example.com
    fallback_site: root
  - handle: en_us
    name: English US
    locale: en-US
    url_prefix: /en/us
    url: https://example.com
    fallback_site: en
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();
        write_file(
            dir.path(),
            "content/collections/blog/collection.yaml",
            "title: Blog\nroute: /blog/{year}/{month}/{slug}\ndated: true\n",
        );
        write_file(
            dir.path(),
            "content/collections/blog/2026-05-01.launch.md",
            "---\nid: blog_root\ntitle: Launch\nslug: launch\nstatus: published\npublished_at: 2026-05-01T10:00:00Z\n---\nBody",
        );
        write_file(
            dir.path(),
            "content/collections/blog/en_us/2026-05-01.us-only.md",
            "---\nid: blog_us\ntitle: US Launch\nslug: us-only\nstatus: published\npublished_at: 2026-05-01T10:00:00Z\n---\nBody",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/rust.yaml",
            "id: tag_root_rust\ntitle: Rust\n",
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // Longest prefix `/en/us` beats `/en` and `/`
        let us_entry = SiteRouter::resolve_at(
            &graph,
            "unknown-host.test",
            "/en/us/blog/2026/05/us-only",
            false,
            now,
        );
        assert!(matches!(
            us_entry,
            RouteMatch::Entry { ref site, ref entry, fallback_from_site: None, .. }
            if site.handle == "en_us" && entry.id == "blog_us"
        ));

        // Dated collection archive `/blog` derived from `/blog/{year}/{month}/{slug}`
        let blog_archive = SiteRouter::resolve_at(&graph, "example.com", "/en/us/blog", false, now);
        assert!(matches!(
            blog_archive,
            RouteMatch::CollectionArchive { ref site, ref collection, .. }
            if site.handle == "en_us" && collection.handle == "blog"
        ));

        // Multi-hop fallback for taxonomy term: en_us -> en -> root
        let tag_fb = SiteRouter::resolve_at(&graph, "example.com", "/en/us/tags/rust", false, now);
        assert!(matches!(
            tag_fb,
            RouteMatch::TaxonomyTerm { ref site, ref term, ref fallback_from_site, .. }
            if site.handle == "en_us"
                && term.id == "tag_root_rust"
                && fallback_from_site.as_deref() == Some("root")
        ));

        // Exact entry beats custom route at the same URI
        let mut router = SiteRouter::new();
        router.add_custom_route(CustomRoute::new(
            "/blog/2026/05/launch",
            "custom/override.html",
        ));
        let resolved =
            router.resolve_request_at(&graph, "example.com", "/blog/2026/05/launch", false, now);
        assert!(matches!(
            resolved,
            RouteMatch::Entry { ref entry, .. } if entry.id == "blog_root"
        ));
    }

    #[tokio::test]
    async fn enforces_collection_and_taxonomy_site_scoping_and_inherited_origin_template() {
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

        // Collection and taxonomy restricted strictly to `en` (excluding `fr`).
        write_file(
            dir.path(),
            "content/collections/us_press/collection.yaml",
            "title: US Press\nroute: /us-press/{slug}\nsites:\n  - en\n",
        );
        write_file(
            dir.path(),
            "content/collections/us_press/release.md",
            "---\nid: press_1\ntitle: US Launch\nslug: release\nstatus: published\n---\nPress",
        );
        write_file(
            dir.path(),
            "content/taxonomies/us_topics/taxonomy.yaml",
            "title: US Topics\nroute: /us-topics/{slug}\nsites:\n  - en\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/us_topics/policy.yaml",
            "id: topic_policy\ntitle: Policy\n",
        );

        // Multi-site collection with localized entry inheriting non-localizable `template` from origin.
        write_file(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        localizable: true
      - handle: template
        display: Template
        type: text
        localizable: false
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: article\nsites:\n  - en\n  - fr\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/en/launch.md",
            "---\nid: art_en\ntitle: Launch\nslug: launch\nstatus: published\ntemplate: landing/hero.html\n---\nEN",
        );
        write_file(
            dir.path(),
            "content/collections/articles/fr/lancement.md",
            "---\nid: art_fr\norigin_id: art_en\ntitle: Lancement\nslug: lancement\nstatus: published\n---\nFR",
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // Enabled on `en`.
        assert!(matches!(
            SiteRouter::resolve_at(&graph, "example.com", "/us-press", false, now),
            RouteMatch::CollectionArchive { .. }
        ));
        assert!(matches!(
            SiteRouter::resolve_at(&graph, "example.com", "/us-press/release", false, now),
            RouteMatch::Entry { .. }
        ));
        assert!(matches!(
            SiteRouter::resolve_at(&graph, "example.com", "/us-topics", false, now),
            RouteMatch::TaxonomyIndex { .. }
        ));
        assert!(matches!(
            SiteRouter::resolve_at(&graph, "example.com", "/us-topics/policy", false, now),
            RouteMatch::TaxonomyTerm { .. }
        ));

        // Strictly blocked on `fr` despite `fallback_site: en`.
        for forbidden in [
            "/fr/us-press",
            "/fr/us-press/release",
            "/fr/us-topics",
            "/fr/us-topics/policy",
        ] {
            assert!(
                SiteRouter::resolve_at(&graph, "example.com", forbidden, false, now).is_not_found(),
                "expected 404 for site-excluded route {forbidden}"
            );
        }

        // Inherited origin `template` resolves consistently in `SiteRouter`.
        let fr_match = SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/lancement", false, now);
        assert_eq!(fr_match.template(), "landing/hero.html");
        assert_eq!(fr_match.template_candidates()[0], "landing/hero.html");
    }

    #[tokio::test]
    async fn resolve_request_with_templates_skips_templateless_archives_and_taxonomies_but_keeps_entries()
    {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let now = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        let router = SiteRouter::new();

        // With zero templates available, collection archives and taxonomy routes resolve to 404.
        for path in ["/articles", "/articles/", "/tags", "/tags/", "/tags/rust"] {
            let m = router.resolve_request_with_templates_at(
                &graph,
                "example.com",
                path,
                false,
                now,
                |_| false,
            );
            assert!(
                m.is_not_found(),
                "expected 404 when no candidate template exists for {path}, got {m:?}"
            );
        }

        // Exact entry routes ALWAYS remain `RouteMatch::Entry` even when no template exists.
        let entry_match = router.resolve_request_with_templates_at(
            &graph,
            "example.com",
            "/articles/hello",
            false,
            now,
            |_| false,
        );
        assert!(matches!(entry_match, RouteMatch::Entry { .. }));

        // When a candidate template exists, archives and taxonomy routes resolve cleanly and pick
        // the first existing candidate as `template`.
        let archive_default = router.resolve_request_with_templates_at(
            &graph,
            "example.com",
            "/articles",
            false,
            now,
            |c| c == "default.html",
        );
        assert!(matches!(
            archive_default,
            RouteMatch::CollectionArchive { ref template, .. } if template == "default.html"
        ));

        let tax_index_fallback = router.resolve_request_with_templates_at(
            &graph,
            "example.com",
            "/tags",
            false,
            now,
            |c| c == "taxonomy/index.html",
        );
        assert!(matches!(
            tax_index_fallback,
            RouteMatch::TaxonomyIndex { ref template, .. } if template == "taxonomy/index.html"
        ));

        let tax_term_fallback = router.resolve_request_with_templates_at(
            &graph,
            "example.com",
            "/tags/rust",
            false,
            now,
            |c| c == "taxonomy/show.html",
        );
        assert!(matches!(
            tax_term_fallback,
            RouteMatch::TaxonomyTerm { ref template, .. } if template == "taxonomy/show.html"
        ));

        // When a collection archive has no template, resolution falls through to CustomRoute.
        let custom_router =
            SiteRouter::with_custom_routes(vec![CustomRoute::new("/articles", "custom/articles.html")]);
        let fell_through = custom_router.resolve_request_with_templates_at(
            &graph,
            "example.com",
            "/articles",
            false,
            now,
            |c| c == "custom/articles.html",
        );
        assert!(matches!(
            fell_through,
            RouteMatch::Custom { ref route, .. } if route.template == "custom/articles.html"
        ));
    }

    #[tokio::test]
    async fn home_url_stays_on_the_serving_host_and_uses_other_domains_when_needed() {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let home = |host: &str, handle: &str| {
            let site = graph
                .config
                .sites
                .iter()
                .find(|s| s.handle == handle)
                .unwrap();
            SiteRouter::home_url(&graph.config, host, site)
        };

        // The configured host serves its own sites, with or without a port.
        assert_eq!(home("example.com", "en"), "/");
        assert_eq!(home("example.com:443", "fr"), "/fr");
        assert_eq!(home("de.example.com", "de"), "/");

        // Sites on another domain need an absolute URL, in both directions.
        assert_eq!(home("example.com", "de"), "https://de.example.com/");
        assert_eq!(home("de.example.com", "en"), "https://example.com/");
        assert_eq!(home("de.example.com", "fr"), "https://example.com/fr");

        // An unconfigured (local) host serves the default site and prefixed sites itself, but
        // cannot tell apart a second site mounted at `/`.
        assert_eq!(home("127.0.0.1:8000", "en"), "/");
        assert_eq!(home("127.0.0.1:8000", "fr"), "/fr");
        assert_eq!(home("127.0.0.1:8000", "de"), "https://de.example.com/");
    }

    #[tokio::test]
    async fn home_url_never_returns_a_non_http_scheme() {
        let dir = TempDir::new().unwrap();
        let graph = build_multi_site_graph(&dir).await;
        let site = SiteConfig {
            handle: "other".to_owned(),
            url: "javascript:alert(1)".to_owned(),
            ..SiteConfig::default()
        };
        assert_eq!(SiteRouter::home_url(&graph.config, "example.com", &site), "/");
    }
}
