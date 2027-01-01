//! MiniJinja `seo_head(...)` global function, `seo` fieldset resolution, Open Graph,
//! Twitter/X Cards, RSS autodiscovery, and breadcrumb/author extraction.

use std::collections::HashSet;
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use minijinja::value::{Kwargs, ValueKind};
use minijinja::{Environment, Error, State, Value};
use stoke_core::config::SiteConfig;
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::{ContentGraph, normalize_uri};

use crate::engine::{RenderScope, with_optional_render_scope};
use crate::functions::TemplateTranslator;
use crate::filters::{ImageTransformRequest, MediaUrlResolver, extract_asset_input};
use crate::router::normalize_request_path;

use super::hreflang::{
    HreflangLink, build_hreflang_links, cluster_root_key, collect_eligible_cluster_members,
    is_entry_indexable_for_cluster,
};
use super::json_ld::{JsonLdInput, build_json_ld_graph};
use super::{
    DEFAULT_OG_HEIGHT, DEFAULT_OG_WIDTH, MAX_DESCRIPTION_CHARS, OG_MIME_TYPE, collapse_whitespace,
    collection_allows_site, entry_is_seo_noindex, format_og_locale, get_string_attr,
    is_unsafe_url_scheme, join_site_asset_url, join_site_page_url_with_mode, lookup_global_field,
    lookup_global_string, lookup_seo_global_str, markdown_to_meta_description, non_empty_trimmed,
    push_escaped_html, push_meta_name, push_meta_property, resolve_entry_title, rss_feed_url,
    serialize_json_ld_safe, static_prefix_before_placeholder, strip_html_tags,
    truncate_at_word_boundary, validate_http_url, validate_safe_page_or_http_url,
};

/// Registers the `seo_head(...)` global template function on `env`.
pub(crate) fn register_seo_function(
    env: &mut Environment<'static>,
    media_resolver: Arc<dyn MediaUrlResolver>,
    translator: Arc<dyn TemplateTranslator>,
) {
    env.add_function("seo_head", move |state: &State<'_, '_>, kwargs: Kwargs| {
        fn_seo_head(state, kwargs, media_resolver.as_ref(), translator.as_ref())
    });
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedSeoImage {
    pub(crate) url: String,
    pub(crate) alt: String,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) mime_type: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub(crate) struct BreadcrumbItem {
    pub(crate) name: String,
    pub(crate) url: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct AuthorInfo {
    pub(crate) name: String,
    pub(crate) url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageKind {
    Error,
    Homepage,
    DatedEntry,
    InnerPage,
    CollectionArchive,
    TaxonomyIndex,
    TaxonomyTerm,
}

/// Cohesive per-render context extracted once from MiniJinja [`State`] and [`RenderScope`].
struct SeoContext<'a> {
    state: &'a State<'a, 'a>,
    scope: Option<RenderScope>,
    now: DateTime<Utc>,
    site: SiteConfig,
    state_entry: Option<Value>,
    state_collection: Option<Value>,
    state_taxonomy: Option<Value>,
    state_term: Option<Value>,
    state_ancestors: Option<Value>,
    state_globals: Option<Value>,
    state_request: Option<Value>,
    graph_entry: Option<Arc<Entry>>,
    graph_collection: Option<Arc<CollectionConfig>>,
    http_status: Option<i64>,
    is_error_page: bool,
    is_preview: bool,
    state_seo_noindex: bool,
}

impl<'a> SeoContext<'a> {
    fn from_state(state: &'a State<'a, 'a>) -> Self {
        let scope = with_optional_render_scope(Clone::clone);
        let now = scope
            .as_ref()
            .map_or_else(Utc::now, RenderScope::effective_now);
        let site = resolve_effective_site(state, scope.as_ref());

        let state_entry = lookup_defined(state, "entry");
        let state_collection = lookup_defined(state, "collection");
        let state_taxonomy = lookup_defined(state, "taxonomy");
        let state_term = lookup_defined(state, "term");
        let state_ancestors = lookup_defined(state, "ancestors");
        let state_globals = lookup_defined(state, "globals");
        let state_request = lookup_defined(state, "request");

        let is_preview = state.lookup("is_preview").is_some_and(|v| v.is_true());
        let state_seo_noindex = state.lookup("seo_noindex").is_some_and(|v| v.is_true());
        let http_status = state
            .lookup("http_status")
            .and_then(|v| v.as_i64())
            .filter(|&code| code > 0);
        let is_error_page = http_status.is_some_and(|code| code >= 400);

        let graph_entry = scope.as_ref().and_then(|sc| {
            state_entry
                .as_ref()
                .and_then(|ev| get_string_attr(ev, "id"))
                .and_then(|id| sc.graph.entry(&id).cloned())
        });

        let graph_collection = scope.as_ref().and_then(|sc| {
            if let Some(ref e) = graph_entry {
                sc.graph.collections.get(&e.collection).cloned()
            } else {
                state_collection
                    .as_ref()
                    .and_then(|cv| get_string_attr(cv, "handle"))
                    .and_then(|h| sc.graph.collections.get(&h).cloned())
            }
        });

        Self {
            state,
            scope,
            now,
            site,
            state_entry,
            state_collection,
            state_taxonomy,
            state_term,
            state_ancestors,
            state_globals,
            state_request,
            graph_entry,
            graph_collection,
            http_status,
            is_error_page,
            is_preview,
            state_seo_noindex,
        }
    }

    fn graph(&self) -> Option<&ContentGraph> {
        self.scope.as_ref().map(|s| s.graph.as_ref())
    }

    fn include_drafts(&self) -> bool {
        self.scope.as_ref().is_some_and(|s| s.include_drafts)
    }

    fn collection_dated(&self) -> bool {
        self.graph_collection
            .as_ref()
            .map(|c| c.dated)
            .or_else(|| {
                self.state_collection
                    .as_ref()
                    .and_then(|cv| cv.get_attr("dated").ok())
                    .map(|v| v.is_true())
            })
            .unwrap_or(false)
    }

    fn collection_title(&self) -> Option<String> {
        self.graph_collection
            .as_ref()
            .map(|c| c.title.clone())
            .or_else(|| {
                self.state_collection
                    .as_ref()
                    .and_then(|cv| get_string_attr(cv, "title"))
            })
    }

    fn collection_route(&self) -> Option<String> {
        self.graph_collection
            .as_ref()
            .and_then(|c| c.route.clone())
            .or_else(|| {
                self.state_collection
                    .as_ref()
                    .and_then(|cv| get_string_attr(cv, "route"))
            })
    }

    fn taxonomy_title(&self) -> Option<String> {
        self.state_taxonomy
            .as_ref()
            .and_then(|tv| get_string_attr(tv, "title"))
    }

    fn taxonomy_handle(&self) -> Option<String> {
        self.state_taxonomy
            .as_ref()
            .and_then(|tv| get_string_attr(tv, "handle"))
    }

    fn taxonomy_route(&self) -> Option<String> {
        self.state_taxonomy
            .as_ref()
            .and_then(|tv| get_string_attr(tv, "route"))
    }

    fn term_title(&self) -> Option<String> {
        self.state_term
            .as_ref()
            .and_then(|tv| get_string_attr(tv, "title").or_else(|| get_string_attr(tv, "slug")))
    }

    fn local_path(&self) -> String {
        if let Some(uri) = self.graph_entry.as_deref().and_then(|e| e.uri.as_deref())
            && !uri.trim().is_empty()
        {
            return normalize_request_path(uri);
        }
        if let Some(uri) = self
            .state_entry
            .as_ref()
            .and_then(|ev| get_string_attr(ev, "local_uri"))
        {
            return normalize_request_path(&uri);
        }
        if let Some(uri) = self
            .state_entry
            .as_ref()
            .and_then(|ev| get_string_attr(ev, "uri"))
        {
            return stoke_core::store::graph::strip_site_url_prefix(&self.site.url_prefix, &uri);
        }
        if let Some(uri) = self
            .state_term
            .as_ref()
            .and_then(|tv| get_string_attr(tv, "local_uri"))
        {
            return normalize_request_path(&uri);
        }
        if let Some(uri) = self
            .state_term
            .as_ref()
            .and_then(|tv| get_string_attr(tv, "uri"))
        {
            return stoke_core::store::graph::strip_site_url_prefix(&self.site.url_prefix, &uri);
        }
        if let Some(mp) = self
            .state_request
            .as_ref()
            .and_then(|rv| get_string_attr(rv, "matched_path"))
        {
            return normalize_request_path(&mp);
        }
        if let Some(ref sc) = self.scope
            && !sc.current_path.trim().is_empty()
        {
            return normalize_request_path(&sc.current_path);
        }
        if let Some(p) = self
            .state_request
            .as_ref()
            .and_then(|rv| get_string_attr(rv, "path"))
        {
            return stoke_core::store::graph::strip_site_url_prefix(&self.site.url_prefix, &p);
        }
        "/".to_owned()
    }

    fn page_kind(&self, local_path: &str) -> PageKind {
        let has_entry = self.graph_entry.is_some() || self.state_entry.is_some();
        if self.is_error_page {
            PageKind::Error
        } else if has_entry {
            if local_path == "/" {
                PageKind::Homepage
            } else if self.collection_dated() {
                PageKind::DatedEntry
            } else {
                PageKind::InnerPage
            }
        } else if self.state_term.is_some() {
            PageKind::TaxonomyTerm
        } else if self.state_taxonomy.is_some() {
            PageKind::TaxonomyIndex
        } else if self.state_collection.is_some() || self.graph_collection.is_some() {
            PageKind::CollectionArchive
        } else if local_path == "/" {
            PageKind::Homepage
        } else {
            PageKind::InnerPage
        }
    }

    fn resolve_entry_title(&self) -> Option<String> {
        if let (Some(g), Some(e)) = (self.graph(), self.graph_entry.as_deref())
            && let Some(t) = resolve_entry_title(g, e)
        {
            return Some(t);
        }
        if let Some(e) = self.graph_entry.as_deref()
            && let Some(FieldValue::String(s)) = e.data.get("title")
            && let Some(clean) = non_empty_trimmed(Some(s.as_str()))
        {
            return Some(clean.to_owned());
        }
        if let Some(ev) = self.state_entry.as_ref()
            && let Some(t) = get_string_attr(ev, "title")
        {
            return Some(t);
        }
        self.graph_entry
            .as_deref()
            .map(|e| e.slug.clone())
            .or_else(|| {
                self.state_entry
                    .as_ref()
                    .and_then(|ev| get_string_attr(ev, "slug"))
            })
    }

    fn resolve_entry_seo_string(&self, field: &str) -> Option<String> {
        if let Some(e) = self.graph_entry.as_deref()
            && let Some(FieldValue::String(s)) = e.data.get(field)
            && let Some(clean) = non_empty_trimmed(Some(s.as_str()))
        {
            return Some(clean.to_owned());
        }
        self.state_entry
            .as_ref()
            .and_then(|ev| get_string_attr(ev, field))
    }

    fn resolve_description(&self, kw_description: Option<&str>) -> Option<String> {
        // 1. Explicit kwarg override
        if let Some(desc) = non_empty_trimmed(kw_description) {
            return Some(collapse_whitespace(&strip_html_tags(desc)));
        }

        // 2. Entry `seo_description`
        if let Some(desc) = self.resolve_entry_seo_string("seo_description") {
            let clean = collapse_whitespace(&strip_html_tags(&desc));
            if !clean.is_empty() {
                return Some(clean);
            }
        }

        // 3. Entry `excerpt` (consistently truncated to 160 chars across graph & state paths)
        if let Some(e) = self.graph_entry.as_deref() {
            if let Some(FieldValue::String(raw)) = e.data.get("excerpt") {
                let clean = truncate_at_word_boundary(
                    &collapse_whitespace(&strip_html_tags(raw)),
                    MAX_DESCRIPTION_CHARS,
                );
                if !clean.is_empty() {
                    return Some(clean);
                }
            }
            if let Some(g) = self.graph()
                && let FieldValue::String(raw) = g.resolve_entry_field(e, "excerpt")
            {
                let clean = truncate_at_word_boundary(
                    &collapse_whitespace(&strip_html_tags(&raw)),
                    MAX_DESCRIPTION_CHARS,
                );
                if !clean.is_empty() {
                    return Some(clean);
                }
            }

            // 4. Stripped plain-text first 160 chars of `body_markdown`
            let body_md = self
                .graph()
                .and_then(|g| g.resolve_entry_body_markdown(e))
                .or(e.body_markdown.as_deref());
            if let Some(md) = body_md {
                let summary = markdown_to_meta_description(md, MAX_DESCRIPTION_CHARS);
                if !summary.is_empty() {
                    return Some(summary);
                }
            }
        } else if let Some(ev) = self.state_entry.as_ref() {
            if let Some(raw_excerpt) = get_string_attr(ev, "excerpt") {
                let clean = truncate_at_word_boundary(
                    &collapse_whitespace(&strip_html_tags(&raw_excerpt)),
                    MAX_DESCRIPTION_CHARS,
                );
                if !clean.is_empty() {
                    return Some(clean);
                }
            }
            if let Some(raw_md) = get_string_attr(ev, "body_markdown") {
                let summary = markdown_to_meta_description(&raw_md, MAX_DESCRIPTION_CHARS);
                if !summary.is_empty() {
                    return Some(summary);
                }
            }
        }

        // 5. Term description on taxonomy term archives
        if let Some(tv) = self.state_term.as_ref()
            && let Some(desc) = get_string_attr(tv, "description")
        {
            let clean = truncate_at_word_boundary(
                &collapse_whitespace(&strip_html_tags(&desc)),
                MAX_DESCRIPTION_CHARS,
            );
            if !clean.is_empty() {
                return Some(clean);
            }
        }

        // 6. `globals.seo.default_description`
        if let Some(desc) = lookup_seo_global_str(
            self.graph(),
            &self.site.handle,
            self.state_globals.as_ref(),
            "default_description",
        ) {
            let clean = collapse_whitespace(&strip_html_tags(&desc));
            if !clean.is_empty() {
                return Some(clean);
            }
        }

        // 7. `site.description` (from state or `globals.site.description`)
        if let Some(site_val) = lookup_defined(self.state, "site")
            && let Some(desc) = get_string_attr(&site_val, "description")
        {
            let clean = collapse_whitespace(&strip_html_tags(&desc));
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        if let Some(g) = self.graph()
            && let Some(desc) = lookup_global_string(g, &self.site.handle, "site", "description")
        {
            let clean = collapse_whitespace(&strip_html_tags(&desc));
            if !clean.is_empty() {
                return Some(clean);
            }
        }

        None
    }

    fn resolve_seo_image(
        &self,
        kw_image: Option<&Value>,
        media_resolver: &dyn MediaUrlResolver,
        fallback_alt: &str,
    ) -> Option<ResolvedSeoImage> {
        let mut candidates: Vec<(String, Option<String>)> = Vec::new();

        if let Some(v) = kw_image
            && let Some(c) = extract_image_candidate_from_value(v)
        {
            candidates.push(c);
        }

        for field in ["seo_image", "featured_image", "image"] {
            if let Some(e) = self.graph_entry.as_deref() {
                if let Some(fv) = e.data.get(field)
                    && let Some(c) = extract_image_candidate_from_field_value(fv)
                {
                    candidates.push(c);
                } else if let Some(g) = self.graph() {
                    let resolved = g.resolve_entry_field(e, field);
                    if let Some(c) = extract_image_candidate_from_field_value(&resolved) {
                        candidates.push(c);
                    }
                }
            }
            if let Some(ev) = self.state_entry.as_ref()
                && let Ok(val) = ev.get_attr(field)
                && let Some(c) = extract_image_candidate_from_value(&val)
            {
                candidates.push(c);
            }
        }

        if let Some(g) = self.graph()
            && let Some(fv) = lookup_global_field(g, &self.site.handle, "seo", "default_og_image")
            && let Some(c) = extract_image_candidate_from_field_value(&fv)
        {
            candidates.push(c);
        }
        if let Some(gv) = self.state_globals.as_ref()
            && let Ok(seo_ns) = gv.get_attr("seo")
            && let Ok(val) = seo_ns.get_attr("default_og_image")
            && let Some(c) = extract_image_candidate_from_value(&val)
        {
            candidates.push(c);
        }

        let site_chain_owned: Vec<String> = if let Some(g) = self.graph() {
            g.global_fallback_chain(&self.site.handle)
        } else {
            vec![self.site.handle.clone()]
        };
        let site_chain: Vec<&str> = site_chain_owned.iter().map(String::as_str).collect();

        for (raw_path, inline_alt) in candidates {
            if let Some(resolved) = resolve_single_og_image(
                &raw_path,
                inline_alt,
                &self.site,
                &site_chain,
                media_resolver,
                fallback_alt,
            ) {
                return Some(resolved);
            }
        }

        None
    }

    fn trailing_slash(&self) -> stoke_core::config::TrailingSlashMode {
        self.graph()
            .map_or(stoke_core::config::TrailingSlashMode::Never, |g| {
                g.config.trailing_slash
            })
    }

    fn build_breadcrumbs(
        &self,
        page_kind: PageKind,
        current_label: &str,
        translator: &dyn TemplateTranslator,
    ) -> Vec<BreadcrumbItem> {
        if matches!(page_kind, PageKind::Homepage | PageKind::Error) {
            return Vec::new();
        }
        let ts = self.trailing_slash();

        let home_label = {
            let t = translator.translate(Some(&self.site.locale), "Home", &[]);
            if t.trim().is_empty() {
                "Home".to_owned()
            } else {
                t
            }
        };

        let mut crumbs = vec![BreadcrumbItem {
            name: home_label,
            url: Some(join_site_page_url_with_mode(&self.site, "/", ts)),
        }];

        match page_kind {
            PageKind::DatedEntry | PageKind::InnerPage => {
                let mut added_ancestors = false;
                if let Some(anc_val) = self.state_ancestors.as_ref()
                    && anc_val.kind() == ValueKind::Seq
                    && let Ok(iter) = anc_val.try_iter()
                {
                    for anc in iter {
                        // Defense-in-depth: never leak unpublished/draft ancestors into public
                        // BreadcrumbList JSON-LD unless rendering a preview/draft scope.
                        if !self.is_preview
                            && !self.scope.as_ref().is_some_and(|sc| sc.include_drafts)
                            && let Some(status) = get_string_attr(&anc, "status")
                            && !status.eq_ignore_ascii_case("published")
                        {
                            continue;
                        }
                        let anc_title =
                            get_string_attr(&anc, "title").or_else(|| get_string_attr(&anc, "slug"));
                        let anc_uri = get_string_attr(&anc, "local_uri").or_else(|| {
                            get_string_attr(&anc, "uri").map(|u| {
                                stoke_core::store::graph::strip_site_url_prefix(
                                    &self.site.url_prefix,
                                    &u,
                                )
                            })
                        });
                        if let Some(name) = anc_title {
                            if anc_uri.as_deref().map(normalize_uri).as_deref() == Some("/") {
                                continue;
                            }
                            crumbs.push(BreadcrumbItem {
                                name,
                                url: anc_uri
                                    .map(|u| join_site_page_url_with_mode(&self.site, &u, ts)),
                            });
                            added_ancestors = true;
                        }
                    }
                }

                if !added_ancestors
                    && let (Some(col_title), Some(route)) =
                        (self.collection_title(), self.collection_route())
                    && let Some(archive_path) = static_prefix_before_placeholder(&route)
                {
                    crumbs.push(BreadcrumbItem {
                        name: col_title,
                        url: Some(join_site_page_url_with_mode(&self.site, &archive_path, ts)),
                    });
                }

                crumbs.push(BreadcrumbItem {
                    name: current_label.to_owned(),
                    url: None,
                });
            }
            PageKind::CollectionArchive => {
                crumbs.push(BreadcrumbItem {
                    name: self
                        .collection_title()
                        .unwrap_or_else(|| current_label.to_owned()),
                    url: None,
                });
            }
            PageKind::TaxonomyIndex => {
                crumbs.push(BreadcrumbItem {
                    name: self
                        .taxonomy_title()
                        .unwrap_or_else(|| current_label.to_owned()),
                    url: None,
                });
            }
            PageKind::TaxonomyTerm => {
                if let Some(tax_title) = self.taxonomy_title() {
                    let tax_handle = self.taxonomy_handle();
                    let tax_index_path = self
                        .taxonomy_route()
                        .and_then(|r| {
                            let expanded = tax_handle
                                .as_deref()
                                .map_or_else(|| r.clone(), |h| r.replace("{taxonomy}", h));
                            static_prefix_before_placeholder(&expanded)
                        })
                        .or_else(|| tax_handle.map(|h| format!("/{h}")));
                    crumbs.push(BreadcrumbItem {
                        name: tax_title,
                        url: tax_index_path
                            .map(|p| join_site_page_url_with_mode(&self.site, &p, ts)),
                    });
                }
                crumbs.push(BreadcrumbItem {
                    name: self
                        .term_title()
                        .unwrap_or_else(|| current_label.to_owned()),
                    url: None,
                });
            }
            PageKind::Homepage | PageKind::Error => {}
        }

        crumbs
    }

    fn resolve_author(&self) -> Option<AuthorInfo> {
        let include_drafts = self.include_drafts();
        if let Some(ev) = self.state_entry.as_ref()
            && let Ok(author_val) = ev.get_attr("author")
            && let Some(info) = extract_author_from_value(
                &author_val,
                self.graph(),
                &self.site,
                include_drafts,
                self.now,
            )
        {
            return Some(info);
        }

        if let Some(e) = self.graph_entry.as_deref() {
            let fv = e
                .data
                .get("author")
                .cloned()
                .or_else(|| self.graph().map(|g| g.resolve_entry_field(e, "author")));
            if let Some(val) = fv
                && let Some(info) = extract_author_from_field_value(
                    &val,
                    self.graph(),
                    &self.site,
                    include_drafts,
                    self.now,
                )
            {
                return Some(info);
            }
        }

        None
    }

    fn resolve_article_tags(&self) -> Vec<String> {
        let mut tags: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        if let Some(e) = self.graph_entry.as_deref() {
            let fv = e
                .data
                .get("tags")
                .cloned()
                .or_else(|| self.graph().map(|g| g.resolve_entry_field(e, "tags")));
            if let Some(FieldValue::List(items)) = fv {
                for item in items {
                    if let FieldValue::String(raw) = item
                        && let Some(clean) = non_empty_trimmed(Some(&raw))
                    {
                        let label = self
                            .graph()
                            .and_then(|g| {
                                g.term_by_slug("tags", &e.site, clean)
                                    .or_else(|| g.term(clean))
                            })
                            .map_or_else(|| clean.to_owned(), |t| t.title.clone());
                        if seen.insert(label.clone()) {
                            tags.push(label);
                        }
                    }
                }
                return tags;
            }
        }

        if let Some(ev) = self.state_entry.as_ref()
            && let Ok(tv) = ev.get_attr("tags")
            && tv.kind() == ValueKind::Seq
            && let Ok(iter) = tv.try_iter()
        {
            for item in iter {
                let label = if let Some(s) = item.as_str() {
                    non_empty_trimmed(Some(s)).map(str::to_owned)
                } else if item.kind() == ValueKind::Map {
                    get_string_attr(&item, "title").or_else(|| get_string_attr(&item, "slug"))
                } else {
                    None
                };
                if let Some(l) = label
                    && seen.insert(l.clone())
                {
                    tags.push(l);
                }
            }
        }

        tags
    }
}

fn fn_seo_head(
    state: &State<'_, '_>,
    kwargs: Kwargs,
    media_resolver: &dyn MediaUrlResolver,
    translator: &dyn TemplateTranslator,
) -> Result<Value, Error> {
    let kw_title: Option<String> = kwargs.get("title")?;
    let kw_description: Option<String> = kwargs.get("description")?;
    let kw_image: Option<Value> = kwargs.get("image")?;
    let kw_noindex: Option<bool> = kwargs.get("noindex")?;
    let kw_canonical: Option<String> = kwargs.get("canonical")?;
    let kw_json_ld: Option<Value> = kwargs.get("json_ld")?;
    kwargs.assert_all_used()?;

    let extra_json_ld_source = kw_json_ld
        .filter(|v| !v.is_undefined() && !v.is_none())
        .or_else(|| {
            state
                .lookup("seo_json_ld")
                .filter(|v| !v.is_undefined() && !v.is_none())
        });
    let extra_json_ld_nodes = parse_extra_json_ld_nodes(extra_json_ld_source.as_ref())?;

    let ctx = SeoContext::from_state(state);
    let local_path = ctx.local_path();
    let page_kind = ctx.page_kind(&local_path);

    // -------------------------------------------------------------------------
    // Title resolution
    // -------------------------------------------------------------------------
    let entry_raw_title = ctx.resolve_entry_title();
    let state_seo_title = lookup_defined(state, "seo_title")
        .and_then(|v| v.as_str().map(str::to_owned))
        .and_then(|s| non_empty_trimmed(Some(&s)).map(str::to_owned));
    let explicit_title = non_empty_trimmed(kw_title.as_deref())
        .map(str::to_owned)
        .or_else(|| ctx.resolve_entry_seo_string("seo_title"))
        .or(state_seo_title);

    let resolved_title = if let Some(override_title) = explicit_title {
        override_title
    } else {
        match page_kind {
            PageKind::Homepage => match entry_raw_title.as_deref() {
                Some(t) if !t.is_empty() && !t.eq_ignore_ascii_case(&ctx.site.name) => {
                    format!("{t} — {}", ctx.site.name)
                }
                _ => ctx.site.name.clone(),
            },
            PageKind::DatedEntry | PageKind::InnerPage => match entry_raw_title.as_deref() {
                Some(t) if !t.is_empty() => {
                    if ctx.site.name.is_empty() {
                        t.to_owned()
                    } else {
                        format!("{t} — {}", ctx.site.name)
                    }
                }
                _ => ctx.site.name.clone(),
            },
            PageKind::CollectionArchive => match ctx.collection_title().as_deref() {
                Some(t) if !t.is_empty() => format!("{t} — {}", ctx.site.name),
                _ => ctx.site.name.clone(),
            },
            PageKind::TaxonomyTerm => match ctx.term_title().as_deref() {
                Some(t) if !t.is_empty() => format!("{t} — {}", ctx.site.name),
                _ => ctx.site.name.clone(),
            },
            PageKind::TaxonomyIndex => match ctx.taxonomy_title().as_deref() {
                Some(t) if !t.is_empty() => format!("{t} — {}", ctx.site.name),
                _ => ctx.site.name.clone(),
            },
            PageKind::Error => resolve_error_page_title(&ctx, translator),
        }
    };

    let headline_for_article = entry_raw_title
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| resolved_title.clone());

    // -------------------------------------------------------------------------
    // Description & Canonical URL
    // -------------------------------------------------------------------------
    let description = ctx.resolve_description(kw_description.as_deref());

    let self_url = join_site_page_url_with_mode(&ctx.site, &local_path, ctx.trailing_slash());
    let kw_canonical_valid = kw_canonical.as_deref().and_then(validate_http_url);
    let entry_canonical_valid = ctx
        .resolve_entry_seo_string("seo_canonical")
        .and_then(|raw| validate_http_url(&raw));

    let explicit_canonical = kw_canonical_valid.or(entry_canonical_valid);
    let has_external_canonical = explicit_canonical.as_deref().is_some_and(|c| c != self_url);
    let canonical_url = explicit_canonical.unwrap_or_else(|| self_url.clone());

    // -------------------------------------------------------------------------
    // Robots noindex policy (automatic safety locks + explicit/inherited overrides)
    // -------------------------------------------------------------------------
    let entry_noindex_flag = ctx
        .graph_entry
        .as_deref()
        .is_some_and(|e| entry_is_seo_noindex(ctx.graph(), e))
        || ctx
            .state_entry
            .as_ref()
            .and_then(|ev| ev.get_attr("seo_noindex").ok())
            .is_some_and(|v| v.is_true());

    let entry_unpublished_or_future = if let Some(ref e) = ctx.graph_entry {
        e.status != EntryStatus::Published || e.published_at.is_some_and(|dt| dt > ctx.now)
    } else if let Some(ref ev) = ctx.state_entry {
        let status_not_pub = get_string_attr(ev, "status")
            .is_some_and(|s| !s.eq_ignore_ascii_case("published"));
        let future_pub = get_string_attr(ev, "published_at")
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .is_some_and(|dt| dt.with_timezone(&Utc) > ctx.now);
        status_not_pub || future_pub
    } else {
        false
    };

    let is_noindex = kw_noindex == Some(true)
        || entry_noindex_flag
        || ctx.state_seo_noindex
        || entry_unpublished_or_future
        || ctx.include_drafts()
        || ctx.is_preview
        || ctx.is_error_page;

    // -------------------------------------------------------------------------
    // Image resolution (`og` preset 1200x630 JPEG absolute URL)
    // -------------------------------------------------------------------------
    let fallback_alt = entry_raw_title
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&resolved_title);
    let resolved_image = ctx.resolve_seo_image(kw_image.as_ref(), media_resolver, fallback_alt);

    // -------------------------------------------------------------------------
    // Multi-site reciprocal hreflang & og:locale:alternate
    // -------------------------------------------------------------------------
    let mut hreflang_links: Vec<HreflangLink> = Vec::new();
    let mut og_locale_alternates: Vec<String> = Vec::new();

    if !is_noindex
        && !has_external_canonical
        && let (Some(sc), Some(entry)) = (ctx.scope.as_ref(), ctx.graph_entry.as_deref())
        && sc.graph.config.sites.len() > 1
        && is_entry_indexable_for_cluster(&sc.graph, entry, ctx.now).is_some()
    {
        let cluster_key = cluster_root_key(&sc.graph, entry);
        let members = collect_eligible_cluster_members(&sc.graph, &cluster_key, ctx.now);
        if !members.is_empty() {
            hreflang_links = build_hreflang_links(&sc.graph, &cluster_key, &members);

            let current_og_locale = format_og_locale(ctx.site.effective_og_locale());
            let mut seen_alt_locales: HashSet<String> = HashSet::new();
            seen_alt_locales.insert(current_og_locale);
            for member in &members {
                if member.site.handle != ctx.site.handle {
                    let alt_locale = format_og_locale(member.site.effective_og_locale());
                    if seen_alt_locales.insert(alt_locale.clone()) {
                        og_locale_alternates.push(alt_locale);
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Article timestamps & tags
    // -------------------------------------------------------------------------
    let published_time = resolve_entry_timestamp_rfc3339(
        ctx.graph_entry.as_deref().and_then(|e| e.published_at),
        ctx.state_entry.as_ref(),
        "published_at",
    );
    let modified_time = resolve_entry_timestamp_rfc3339(
        ctx.graph_entry.as_deref().map(|e| e.updated_at),
        ctx.state_entry.as_ref(),
        "updated_at",
    );
    let article_tags = if page_kind == PageKind::DatedEntry {
        ctx.resolve_article_tags()
    } else {
        Vec::new()
    };

    // -------------------------------------------------------------------------
    // Emit HTML Head Block
    // -------------------------------------------------------------------------
    let mut html = String::with_capacity(1536);

    html.push_str("<title>");
    push_escaped_html(&mut html, &resolved_title);
    html.push_str("</title>\n");

    if let Some(ref desc) = description {
        push_meta_name(&mut html, "description", desc);
    }

    if is_noindex {
        push_meta_name(&mut html, "robots", "noindex, nofollow");
    }

    if !ctx.is_error_page || kw_canonical.is_some() {
        html.push_str("<link rel=\"canonical\" href=\"");
        push_escaped_html(&mut html, &canonical_url);
        html.push_str("\">\n");
    }

    for alt in &hreflang_links {
        html.push_str("<link rel=\"alternate\" hreflang=\"");
        push_escaped_html(&mut html, &alt.hreflang);
        html.push_str("\" href=\"");
        push_escaped_html(&mut html, &alt.href);
        html.push_str("\">\n");
    }

    // Open Graph
    if !ctx.site.name.is_empty() {
        push_meta_property(&mut html, "og:site_name", &ctx.site.name);
    }
    push_meta_property(
        &mut html,
        "og:locale",
        &format_og_locale(ctx.site.effective_og_locale()),
    );
    for alt_loc in &og_locale_alternates {
        push_meta_property(&mut html, "og:locale:alternate", alt_loc);
    }
    let og_type = if page_kind == PageKind::DatedEntry {
        "article"
    } else {
        "website"
    };
    push_meta_property(&mut html, "og:type", og_type);
    push_meta_property(&mut html, "og:title", &resolved_title);
    if let Some(ref desc) = description {
        push_meta_property(&mut html, "og:description", desc);
    }
    if !ctx.is_error_page || kw_canonical.is_some() {
        push_meta_property(&mut html, "og:url", &canonical_url);
    }

    if let Some(ref img) = resolved_image {
        push_meta_property(&mut html, "og:image", &img.url);
        if let Some(mime) = img.mime_type {
            push_meta_property(&mut html, "og:image:type", mime);
        }
        if let Some(w) = img.width {
            push_meta_property(&mut html, "og:image:width", &w.to_string());
        }
        if let Some(h) = img.height {
            push_meta_property(&mut html, "og:image:height", &h.to_string());
        }
        if !img.alt.is_empty() {
            push_meta_property(&mut html, "og:image:alt", &img.alt);
        }
    }

    if page_kind == PageKind::DatedEntry {
        if let Some(ref pub_ts) = published_time {
            push_meta_property(&mut html, "article:published_time", pub_ts);
        }
        if let Some(ref mod_ts) = modified_time {
            push_meta_property(&mut html, "article:modified_time", mod_ts);
        }
        for tag in &article_tags {
            push_meta_property(&mut html, "article:tag", tag);
        }
    }

    // Twitter / X Cards
    let twitter_card = if resolved_image.is_some() {
        "summary_large_image"
    } else {
        "summary"
    };
    push_meta_name(&mut html, "twitter:card", twitter_card);
    push_meta_name(&mut html, "twitter:title", &resolved_title);
    if let Some(ref desc) = description {
        push_meta_name(&mut html, "twitter:description", desc);
    }
    if let Some(ref img) = resolved_image {
        push_meta_name(&mut html, "twitter:image", &img.url);
        if !img.alt.is_empty() {
            push_meta_name(&mut html, "twitter:image:alt", &img.alt);
        }
    }
    if let Some(tw_site) = lookup_seo_global_str(
        ctx.graph(),
        &ctx.site.handle,
        ctx.state_globals.as_ref(),
        "twitter_site",
    ) {
        push_meta_name(&mut html, "twitter:site", &tw_site);
    }
    if let Some(tw_creator) = lookup_seo_global_str(
        ctx.graph(),
        &ctx.site.handle,
        ctx.state_globals.as_ref(),
        "twitter_creator",
    ) {
        push_meta_name(&mut html, "twitter:creator", &tw_creator);
    }

    // RSS Feed Autodiscovery for dated collections enabled on the active site (prefix-aware).
    if let Some(ref sc) = ctx.scope {
        let mut dated_cols: Vec<&Arc<CollectionConfig>> = sc
            .graph
            .collections
            .values()
            .filter(|c| c.dated && collection_allows_site(c, &ctx.site.handle))
            .collect();
        dated_cols.sort_by(|a, b| a.handle.cmp(&b.handle));

        for col in dated_cols {
            let feed_title = format!("{} — {}", ctx.site.name, col.title);
            let feed_href = rss_feed_url(&ctx.site, &col.handle);
            html.push_str("<link rel=\"alternate\" type=\"application/rss+xml\" title=\"");
            push_escaped_html(&mut html, &feed_title);
            html.push_str("\" href=\"");
            push_escaped_html(&mut html, &feed_href);
            html.push_str("\">\n");
        }
    }

    // 2026-Compliant JSON-LD `@graph` (omitted on 404/500 error pages)
    if page_kind != PageKind::Error {
        let breadcrumbs = ctx.build_breadcrumbs(
            page_kind,
            entry_raw_title.as_deref().unwrap_or(&resolved_title),
            translator,
        );
        let author = if page_kind == PageKind::DatedEntry {
            ctx.resolve_author()
        } else {
            None
        };
        let article_schema_type = resolve_article_schema_type(&ctx);

        let json_ld = build_json_ld_graph(JsonLdInput {
            page_kind,
            site: &ctx.site,
            graph: ctx.graph(),
            state_globals: ctx.state_globals.as_ref(),
            media_resolver,
            canonical_url: &canonical_url,
            page_title: &resolved_title,
            article_headline: &headline_for_article,
            description: description.as_deref(),
            image: resolved_image.as_ref(),
            published_time: published_time.as_deref(),
            modified_time: modified_time.as_deref(),
            breadcrumbs: &breadcrumbs,
            author: author.as_ref(),
            article_schema_type,
            extra_nodes: &extra_json_ld_nodes,
        });

        if let Ok(safe_json) = serialize_json_ld_safe(&json_ld) {
            html.push_str("<script type=\"application/ld+json\">");
            html.push_str(&safe_json);
            html.push_str("</script>\n");
        }
    }

    Ok(Value::from_safe_string(html))
}

fn resolve_single_og_image(
    raw_path: &str,
    inline_alt: Option<String>,
    site: &SiteConfig,
    site_chain: &[&str],
    media_resolver: &dyn MediaUrlResolver,
    fallback_alt: &str,
) -> Option<ResolvedSeoImage> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() || is_unsafe_url_scheme(trimmed) {
        return None;
    }

    if let Some(abs_url) = validate_http_url(trimmed) {
        let alt = inline_alt
            .and_then(|s| non_empty_trimmed(Some(&s)).map(str::to_owned))
            .unwrap_or_else(|| fallback_alt.to_owned());
        return Some(ResolvedSeoImage {
            url: abs_url,
            alt,
            width: None,
            height: None,
            mime_type: None,
        });
    }

    let req = ImageTransformRequest {
        preset: Some("og".to_owned()),
        ..ImageTransformRequest::default()
    };
    let transformed_path = media_resolver.resolve_url(trimmed, &req);
    if transformed_path.is_empty() {
        return None;
    }
    let abs_url = join_site_asset_url(site, &transformed_path)?;

    let sidecar_alt = media_resolver
        .resolve_metadata(trimmed)
        .and_then(|m| m.alt_for_sites(site_chain).map(str::to_owned))
        .and_then(|s| non_empty_trimmed(Some(&s)).map(str::to_owned));

    let alt = inline_alt
        .and_then(|s| non_empty_trimmed(Some(&s)).map(str::to_owned))
        .or(sidecar_alt)
        .unwrap_or_else(|| fallback_alt.to_owned());

    let (width, height) = media_resolver.preset_dimensions("og").map_or(
        (Some(DEFAULT_OG_WIDTH), Some(DEFAULT_OG_HEIGHT)),
        |(w, h)| (w.or(Some(DEFAULT_OG_WIDTH)), h.or(Some(DEFAULT_OG_HEIGHT))),
    );

    Some(ResolvedSeoImage {
        url: abs_url,
        alt,
        width,
        height,
        mime_type: Some(OG_MIME_TYPE),
    })
}

fn extract_image_candidate_from_value(val: &Value) -> Option<(String, Option<String>)> {
    if val.is_undefined() || val.is_none() {
        return None;
    }
    if val.kind() == ValueKind::Seq {
        for item in val.try_iter().ok()? {
            if let Some(found) = extract_image_candidate_from_value(&item) {
                return Some(found);
            }
        }
        return None;
    }
    let extracted = extract_asset_input(val);
    let path = extracted.path?;
    Some((path, extracted.alt))
}

fn extract_image_candidate_from_field_value(fv: &FieldValue) -> Option<(String, Option<String>)> {
    match fv {
        FieldValue::String(s) => non_empty_trimmed(Some(s.as_str())).map(|p| (p.to_owned(), None)),
        FieldValue::List(items) => items
            .iter()
            .find_map(extract_image_candidate_from_field_value),
        FieldValue::Map(map) => {
            let path = map
                .get("path")
                .or_else(|| map.get("url"))
                .and_then(|v| match v {
                    FieldValue::String(s) => {
                        non_empty_trimmed(Some(s.as_str())).map(str::to_owned)
                    }
                    _ => None,
                })?;
            let alt = map.get("alt").and_then(|v| match v {
                FieldValue::String(s) => non_empty_trimmed(Some(s.as_str())).map(str::to_owned),
                _ => None,
            });
            Some((path, alt))
        }
        _ => None,
    }
}

fn extract_author_from_value(
    val: &Value,
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    include_drafts: bool,
    now: DateTime<Utc>,
) -> Option<AuthorInfo> {
    if val.is_undefined() || val.is_none() {
        return None;
    }
    if val.kind() == ValueKind::Seq {
        for item in val.try_iter().ok()? {
            if let Some(found) =
                extract_author_from_value(&item, graph, site, include_drafts, now)
            {
                return Some(found);
            }
        }
        return None;
    }
    if let Some(s) = val.as_str() {
        return resolve_author_string(s, graph, site, include_drafts, now);
    }
    if val.kind() == ValueKind::Map {
        // Guard against unpublished hydrated author maps when rendering publicly.
        if !include_drafts {
            if get_string_attr(val, "status")
                .is_some_and(|s| !s.eq_ignore_ascii_case("published"))
            {
                return None;
            }
            if get_string_attr(val, "published_at")
                .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
                .is_some_and(|dt| dt.with_timezone(&Utc) > now)
            {
                return None;
            }
        }
        let name = get_string_attr(val, "name").or_else(|| get_string_attr(val, "title"))?;
        let ts = graph.map_or(stoke_core::config::TrailingSlashMode::Never, |g| {
            g.config.trailing_slash
        });
        let url = get_string_attr(val, "url")
            .and_then(|u| validate_safe_page_or_http_url(site, &u, ts))
            .or_else(|| {
                get_string_attr(val, "local_uri")
                    .map(|u| join_site_page_url_with_mode(site, &u, ts))
            })
            .or_else(|| {
                get_string_attr(val, "uri")
                    .and_then(|u| validate_safe_page_or_http_url(site, &u, ts))
            });
        return Some(AuthorInfo { name, url });
    }
    None
}

fn extract_author_from_field_value(
    fv: &FieldValue,
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    include_drafts: bool,
    now: DateTime<Utc>,
) -> Option<AuthorInfo> {
    match fv {
        FieldValue::String(s) => resolve_author_string(s, graph, site, include_drafts, now),
        FieldValue::List(items) => items.iter().find_map(|item| {
            extract_author_from_field_value(item, graph, site, include_drafts, now)
        }),
        FieldValue::Map(map) => {
            let name = map
                .get("name")
                .or_else(|| map.get("title"))
                .and_then(|v| match v {
                    FieldValue::String(s) => non_empty_trimmed(Some(s.as_str())).map(str::to_owned),
                    _ => None,
                })?;
            let ts = graph.map_or(stoke_core::config::TrailingSlashMode::Never, |g| {
                g.config.trailing_slash
            });
            let url = map
                .get("url")
                .or_else(|| map.get("uri"))
                .and_then(|v| match v {
                    FieldValue::String(s) => validate_safe_page_or_http_url(site, s, ts),
                    _ => None,
                });
            Some(AuthorInfo { name, url })
        }
        _ => None,
    }
}

fn resolve_author_string(
    raw: &str,
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    include_drafts: bool,
    now: DateTime<Utc>,
) -> Option<AuthorInfo> {
    let trimmed = non_empty_trimmed(Some(raw))?;
    if let Some(g) = graph
        && let Some(author_entry) = g.entry(trimmed)
    {
        let visible = include_drafts
            || (author_entry.status == EntryStatus::Published
                && author_entry.published_at.is_none_or(|dt| dt <= now));
        if !visible {
            // Never leak unpublished/future author entry titles, URIs, or internal IDs.
            return None;
        }
        let name =
            resolve_entry_title(g, author_entry).unwrap_or_else(|| author_entry.slug.clone());
        let url = author_entry
            .uri
            .as_deref()
            .map(|uri| join_site_page_url_with_mode(site, uri, g.config.trailing_slash));
        return Some(AuthorInfo { name, url });
    }
    Some(AuthorInfo {
        name: trimmed.to_owned(),
        url: None,
    })
}

fn parse_extra_json_ld_nodes(
    val: Option<&Value>,
) -> Result<Vec<serde_json::Value>, Error> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    if v.is_undefined() || v.is_none() {
        return Ok(Vec::new());
    }
    let json = serde_json::to_value(v).map_err(|err| {
        Error::new(
            minijinja::ErrorKind::InvalidOperation,
            format!("seo_head() 'json_ld' could not be serialized to JSON: {err}"),
        )
    })?;
    let push_object_nodes = |mut obj: serde_json::Map<String, serde_json::Value>,
                             out: &mut Vec<serde_json::Value>|
     -> Result<(), Error> {
        obj.remove("@context");
        if obj.is_empty() {
            return Err(Error::new(
                minijinja::ErrorKind::InvalidOperation,
                "seo_head() 'json_ld' object must not be empty",
            ));
        }
        // Flatten standard `{ "@context": "...", "@graph": [ ... ] }` wrappers directly into `@graph`.
        if obj.len() == 1 && obj.contains_key("@graph") {
            let graph_val = obj.remove("@graph");
            let Some(serde_json::Value::Array(items)) = graph_val else {
                return Err(Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    "seo_head() 'json_ld' '@graph' must be an array of JSON-LD objects",
                ));
            };
            if items.is_empty() {
                return Err(Error::new(
                    minijinja::ErrorKind::InvalidOperation,
                    "seo_head() 'json_ld' '@graph' must contain at least one object",
                ));
            }
            for item in items {
                match item {
                    serde_json::Value::Object(mut inner) => {
                        inner.remove("@context");
                        if inner.is_empty() {
                            return Err(Error::new(
                                minijinja::ErrorKind::InvalidOperation,
                                "every element in seo_head() 'json_ld' '@graph' must be a non-empty object",
                            ));
                        }
                        out.push(serde_json::Value::Object(inner));
                    }
                    _ => {
                        return Err(Error::new(
                            minijinja::ErrorKind::InvalidOperation,
                            "every element in seo_head() 'json_ld' '@graph' must be an object/map",
                        ));
                    }
                }
            }
            return Ok(());
        }
        out.push(serde_json::Value::Object(obj));
        Ok(())
    };
    let mut nodes = Vec::new();
    match json {
        serde_json::Value::Object(map) => {
            push_object_nodes(map, &mut nodes)?;
            Ok(nodes)
        }
        serde_json::Value::Array(items) => {
            for item in items {
                match item {
                    serde_json::Value::Object(map) => push_object_nodes(map, &mut nodes)?,
                    _ => {
                        return Err(Error::new(
                            minijinja::ErrorKind::InvalidOperation,
                            "every element in seo_head() 'json_ld' list must be a JSON-LD object/map",
                        ));
                    }
                }
            }
            Ok(nodes)
        }
        _ => Err(Error::new(
            minijinja::ErrorKind::InvalidOperation,
            "seo_head() 'json_ld' must be a JSON-LD object/map or list of objects",
        )),
    }
}

fn resolve_error_page_title(ctx: &SeoContext<'_>, translator: &dyn TemplateTranslator) -> String {
    let site_name = ctx.site.name.trim();
    let format_with_site = |label: &str| -> String {
        if site_name.is_empty() || label.contains(site_name) {
            label.to_owned()
        } else {
            format!("{label} — {site_name}")
        }
    };

    let Some(code) = ctx.http_status else {
        return ctx.site.name.clone();
    };

    // 1. Optional localized `globals.seo` key (e.g. `not_found_title` / `error_404_title`).
    let global_keys: &[&str] = match code {
        404 => &["not_found_title", "error_404_title"],
        500 => &["error_500_title"],
        _ => &[],
    };
    for key in global_keys {
        if let Some(val) = lookup_seo_global_str(
            ctx.graph(),
            &ctx.site.handle,
            ctx.state_globals.as_ref(),
            key,
        ) {
            return format_with_site(&val);
        }
    }

    // 2. Active site locale translation (`lang/<locale>.json` / `lang/<locale>/errors.json`):
    //    try `errors.{code}.title` first, then `"Page not found"` for 404.
    let err_key = format!("errors.{code}.title");
    let translated_key = translator.translate(Some(&ctx.site.locale), &err_key, &[]);
    if !translated_key.trim().is_empty() && translated_key.trim() != err_key {
        return format_with_site(translated_key.trim());
    }
    if code == 404 {
        let translated_phrase =
            translator.translate(Some(&ctx.site.locale), "Page not found", &[]);
        if !translated_phrase.trim().is_empty() && translated_phrase.trim() != "Page not found" {
            return format_with_site(translated_phrase.trim());
        }
    }

    if site_name.is_empty() {
        code.to_string()
    } else {
        format!("{code} — {site_name}")
    }
}

fn resolve_article_schema_type(ctx: &SeoContext<'_>) -> &'static str {
    match ctx.resolve_entry_seo_string("seo_schema_type").as_deref() {
        Some("Article") => "Article",
        Some("NewsArticle") => "NewsArticle",
        _ => "BlogPosting",
    }
}

fn resolve_entry_timestamp_rfc3339(
    direct: Option<DateTime<Utc>>,
    state_entry: Option<&Value>,
    field: &str,
) -> Option<String> {
    if let Some(dt) = direct {
        return Some(dt.to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    let raw = state_entry.and_then(|ev| get_string_attr(ev, field))?;
    if let Ok(dt) = DateTime::parse_from_rfc3339(&raw) {
        return Some(dt.with_timezone(&Utc).to_rfc3339_opts(SecondsFormat::Secs, true));
    }
    None
}

fn resolve_effective_site(state: &State<'_, '_>, scope: Option<&RenderScope>) -> SiteConfig {
    let mut site = scope
        .and_then(|sc| {
            sc.graph
                .config
                .site(&sc.site)
                .or_else(|| sc.graph.config.default_site())
                .or_else(|| sc.graph.config.sites.first())
                .cloned()
        })
        .unwrap_or_default();

    if let Some(site_val) = lookup_defined(state, "site") {
        if let Some(h) = get_string_attr(&site_val, "handle") {
            site.handle = h;
        }
        if let Some(n) = get_string_attr(&site_val, "name") {
            site.name = n;
        }
        if let Some(l) = get_string_attr(&site_val, "locale") {
            site.locale = l;
        }
        if let Some(og) = get_string_attr(&site_val, "og_locale") {
            site.og_locale = Some(og);
        }
        if let Some(u) = get_string_attr(&site_val, "url") {
            site.url = u;
        }
        if let Some(p) = get_string_attr(&site_val, "url_prefix") {
            site.url_prefix = p;
        }
    }

    site
}

fn lookup_defined(state: &State<'_, '_>, key: &str) -> Option<Value> {
    let val = state.lookup(key)?;
    if val.is_undefined() || val.is_none() {
        None
    } else {
        Some(val)
    }
}
