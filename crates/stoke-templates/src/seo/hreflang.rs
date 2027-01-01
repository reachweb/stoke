//! Multi-site reciprocal `hreflang` and `x-default` translation cluster resolution (`R2.2 §3.6`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use stoke_core::config::SiteConfig;
use stoke_core::models::Entry;
use stoke_core::schema::EntryStatus;
use stoke_core::store::ContentGraph;

use super::{
    collection_allows_site, entry_is_seo_noindex, entry_seo_canonical,
    join_site_page_url_with_mode, normalize_bcp47_locale,
};

#[derive(Debug, Clone)]
pub(crate) struct EligibleClusterMember {
    pub(crate) entry: Arc<Entry>,
    pub(crate) site: SiteConfig,
    pub(crate) url: String,
    pub(crate) bcp47: String,
    pub(crate) site_order: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HreflangLink {
    pub(crate) hreflang: String,
    pub(crate) href: String,
}

/// Computes the deterministic translation cluster root key for `entry`, delegating to
/// [`ContentGraph::lineage_root_id`].
pub(crate) fn cluster_root_key(graph: &ContentGraph, entry: &Entry) -> String {
    graph.lineage_root_id(entry)
}

/// Strict cluster eligibility filter shared identically between `seo_head()` and `/sitemap.xml`:
/// - Configured site exists and collection allows that site
/// - `status == Published` and `published_at <= now`
/// - `!seo_noindex` (honoring multi-site `origin_id` inheritance)
/// - Valid non-empty `uri`
/// - No external/different `seo_canonical` override
pub(crate) fn is_entry_indexable_for_cluster(
    graph: &ContentGraph,
    entry: &Entry,
    now: DateTime<Utc>,
) -> Option<(SiteConfig, String)> {
    let site = graph.config.site(&entry.site)?;
    if let Some(col) = graph.collections.get(&entry.collection)
        && !collection_allows_site(col, &site.handle)
    {
        return None;
    }
    if entry.status != EntryStatus::Published {
        return None;
    }
    if entry.published_at.is_some_and(|dt| dt > now) {
        return None;
    }
    if entry_is_seo_noindex(Some(graph), entry) {
        return None;
    }
    let uri = entry.uri.as_deref().filter(|u| !u.trim().is_empty())?;
    let self_url = join_site_page_url_with_mode(site, uri, graph.config.trailing_slash);

    // Exclude entries with a valid `seo_canonical` pointing to a different URL.
    if let Some(override_url) = entry_seo_canonical(entry)
        && override_url != self_url
    {
        return None;
    }

    Some((site.clone(), self_url))
}

pub(crate) fn build_eligible_clusters(
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> HashMap<String, Vec<EligibleClusterMember>> {
    let site_order_map: HashMap<&str, usize> = graph
        .config
        .sites
        .iter()
        .enumerate()
        .map(|(i, s)| (s.handle.as_str(), i))
        .collect();

    let mut clusters: HashMap<String, Vec<EligibleClusterMember>> = HashMap::new();
    for entry in graph.entries_by_id.values() {
        let Some((site, url)) = is_entry_indexable_for_cluster(graph, entry, now) else {
            continue;
        };
        let bcp47 = normalize_bcp47_locale(&site.locale);
        let site_order = site_order_map
            .get(site.handle.as_str())
            .copied()
            .unwrap_or(usize::MAX);
        let key = cluster_root_key(graph, entry);
        clusters.entry(key).or_default().push(EligibleClusterMember {
            entry: Arc::clone(entry),
            site,
            url,
            bcp47,
            site_order,
        });
    }

    for members in clusters.values_mut() {
        members.sort_by(|a, b| {
            a.site_order
                .cmp(&b.site_order)
                .then_with(|| a.bcp47.cmp(&b.bcp47))
                .then_with(|| a.url.cmp(&b.url))
                .then_with(|| a.entry.id.cmp(&b.entry.id))
        });
    }

    clusters
}

pub(crate) fn collect_eligible_cluster_members(
    graph: &ContentGraph,
    target_cluster_key: &str,
    now: DateTime<Utc>,
) -> Vec<EligibleClusterMember> {
    let site_order_map: HashMap<&str, usize> = graph
        .config
        .sites
        .iter()
        .enumerate()
        .map(|(i, s)| (s.handle.as_str(), i))
        .collect();

    let mut members = Vec::new();
    let mut push_if_eligible = |entry: &Arc<Entry>| {
        let Some((site, url)) = is_entry_indexable_for_cluster(graph, entry, now) else {
            return;
        };
        let bcp47 = normalize_bcp47_locale(&site.locale);
        let site_order = site_order_map
            .get(site.handle.as_str())
            .copied()
            .unwrap_or(usize::MAX);
        members.push(EligibleClusterMember {
            entry: Arc::clone(entry),
            site,
            url,
            bcp47,
            site_order,
        });
    };

    // O(cluster_size) lookup via the precomputed translation-cluster index when the cluster root
    // entry exists in `graph`; fall back to a full scan only for orphan cluster keys.
    if let Some(root_entry) = graph.entry(target_cluster_key)
        && let Some(cluster_ids) = graph.translation_cluster_ids(root_entry)
    {
        for id in cluster_ids {
            if let Some(entry) = graph.entry(id) {
                push_if_eligible(entry);
            }
        }
    } else {
        for entry in graph.entries_by_id.values() {
            if cluster_root_key(graph, entry) != target_cluster_key {
                continue;
            }
            push_if_eligible(entry);
        }
    }

    members.sort_by(|a, b| {
        a.site_order
            .cmp(&b.site_order)
            .then_with(|| a.bcp47.cmp(&b.bcp47))
            .then_with(|| a.url.cmp(&b.url))
            .then_with(|| a.entry.id.cmp(&b.entry.id))
    });
    members
}

pub(crate) fn build_hreflang_links(
    graph: &ContentGraph,
    cluster_key: &str,
    members: &[EligibleClusterMember],
) -> Vec<HreflangLink> {
    if members.is_empty() {
        return Vec::new();
    }

    let mut links: Vec<HreflangLink> = Vec::with_capacity(members.len() + 1);
    let mut seen_locales: HashSet<String> = HashSet::new();

    for member in members {
        if seen_locales.insert(member.bcp47.clone()) {
            links.push(HreflangLink {
                hreflang: member.bcp47.clone(),
                href: member.url.clone(),
            });
        }
    }

    // `x-default`: eligible sibling in the default site (`SiteConfig::default == true`),
    // else the eligible cluster root entry's site, else the first eligible sibling.
    let default_site_handle = graph.config.default_site().map(|s| s.handle.as_str());
    let x_default_member = members
        .iter()
        .find(|m| m.site.default || Some(m.site.handle.as_str()) == default_site_handle)
        .or_else(|| members.iter().find(|m| m.entry.id == cluster_key))
        .or_else(|| members.first());

    if let Some(default_member) = x_default_member {
        links.push(HreflangLink {
            hreflang: "x-default".to_owned(),
            href: default_member.url.clone(),
        });
    }

    links
}

/// Template-facing translation link returned by `entry.translations` and `translations()`.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedTranslation {
    pub(crate) site: String,
    pub(crate) locale: String,
    pub(crate) name: String,
    pub(crate) uri: String,
    pub(crate) local_uri: String,
    pub(crate) url: String,
    pub(crate) is_current: bool,
    pub(crate) is_default: bool,
    pub(crate) is_fallback: bool,
    pub(crate) exists: bool,
    pub(crate) id: Option<String>,
    pub(crate) slug: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) status: Option<EntryStatus>,
}

impl ResolvedTranslation {
    pub(crate) fn into_minijinja_value(self) -> minijinja::Value {
        use minijinja::Value;
        Value::from_iter([
            ("site".to_owned(), Value::from(self.site)),
            ("locale".to_owned(), Value::from(self.locale)),
            ("name".to_owned(), Value::from(self.name)),
            ("uri".to_owned(), Value::from(self.uri)),
            ("local_uri".to_owned(), Value::from(self.local_uri)),
            ("url".to_owned(), Value::from(self.url)),
            ("is_current".to_owned(), Value::from(self.is_current)),
            ("is_default".to_owned(), Value::from(self.is_default)),
            ("is_fallback".to_owned(), Value::from(self.is_fallback)),
            ("exists".to_owned(), Value::from(self.exists)),
            (
                "id".to_owned(),
                self.id.map(Value::from).unwrap_or_else(|| Value::from(())),
            ),
            (
                "slug".to_owned(),
                self.slug
                    .map(Value::from)
                    .unwrap_or_else(|| Value::from(())),
            ),
            (
                "title".to_owned(),
                self.title
                    .map(Value::from)
                    .unwrap_or_else(|| Value::from(())),
            ),
            (
                "status".to_owned(),
                self.status
                    .map(Value::from_serialize)
                    .unwrap_or_else(|| Value::from(())),
            ),
        ])
    }
}

fn site_home_fallback(
    graph: &ContentGraph,
    site: &SiteConfig,
    active_site: &str,
) -> ResolvedTranslation {
    ResolvedTranslation {
        site: site.handle.clone(),
        locale: normalize_bcp47_locale(&site.locale),
        name: site.name.clone(),
        uri: graph.public_uri_for_site(&site.handle, "/"),
        local_uri: "/".to_owned(),
        url: join_site_page_url_with_mode(site, "/", graph.config.trailing_slash),
        is_current: site.handle == active_site,
        is_default: site.default,
        is_fallback: true,
        exists: false,
        id: None,
        slug: None,
        title: Some(site.name.clone()),
        status: None,
    }
}

/// Collects visible sibling translations for `entry` in configured `config.sites` order.
pub(crate) fn collect_entry_translations(
    graph: &ContentGraph,
    entry: &Entry,
    active_site: &str,
    include_drafts: bool,
    now: DateTime<Utc>,
    fallback_home: bool,
) -> Vec<ResolvedTranslation> {
    let target_cluster = cluster_root_key(graph, entry);
    let mut by_site: HashMap<&str, &Arc<Entry>> = HashMap::new();

    // Use the precomputed lineage-cluster index when available (O(cluster_size)), falling back to
    // the collection index / full graph only if an entry was not indexed.
    let candidates: Box<dyn Iterator<Item = &Arc<Entry>> + '_> =
        if let Some(cluster_ids) = graph.translation_cluster_ids(entry) {
            Box::new(cluster_ids.iter().filter_map(|id| graph.entries_by_id.get(id)))
        } else if let Some(col_ids) = graph.entries_by_collection.get(&entry.collection) {
            Box::new(col_ids.iter().filter_map(|id| graph.entries_by_id.get(id)))
        } else {
            Box::new(graph.entries_by_id.values())
        };

    for candidate in candidates {
        if cluster_root_key(graph, candidate) != target_cluster {
            continue;
        }
        if graph.config.site(&candidate.site).is_none() {
            continue;
        }
        if let Some(col) = graph.collections.get(&candidate.collection)
            && !collection_allows_site(col, &candidate.site)
        {
            continue;
        }
        if !crate::router::is_entry_visible(candidate, include_drafts, now) {
            continue;
        }
        if candidate
            .uri
            .as_deref()
            .is_none_or(|u| u.trim().is_empty())
        {
            continue;
        }
        by_site
            .entry(candidate.site.as_str())
            .and_modify(|existing| {
                if candidate.id < existing.id {
                    *existing = candidate;
                }
            })
            .or_insert(candidate);
    }

    let mut out = Vec::with_capacity(graph.config.sites.len());
    for site in &graph.config.sites {
        if let Some(member) = by_site.get(site.handle.as_str()) {
            let local_uri = member.uri.clone().unwrap_or_else(|| "/".to_owned());
            let uri = graph.public_uri_for_site(&site.handle, &local_uri);
            let url = join_site_page_url_with_mode(site, &local_uri, graph.config.trailing_slash);
            let title = match graph.resolve_entry_field(member, "title") {
                stoke_core::schema::FieldValue::String(s) if !s.is_empty() => Some(s),
                _ => None,
            };
            out.push(ResolvedTranslation {
                site: site.handle.clone(),
                locale: normalize_bcp47_locale(&site.locale),
                name: site.name.clone(),
                uri,
                local_uri,
                url,
                is_current: site.handle == active_site,
                is_default: site.default,
                is_fallback: false,
                exists: true,
                id: Some(member.id.clone()),
                slug: Some(member.slug.clone()),
                title,
                status: Some(member.status),
            });
        } else if fallback_home {
            out.push(site_home_fallback(graph, site, active_site));
        }
    }
    out
}

/// Collects matching taxonomy term URLs across configured sites (matched by slug).
pub(crate) fn collect_term_translations(
    graph: &ContentGraph,
    taxonomy_handle: &str,
    term_slug: &str,
    active_site: &str,
    fallback_home: bool,
) -> Vec<ResolvedTranslation> {
    let Some(tax) = graph.taxonomies.get(taxonomy_handle) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(graph.config.sites.len());
    for site in &graph.config.sites {
        let allowed = tax.sites.is_empty() || tax.sites.iter().any(|s| s == &site.handle);
        let matched_term = if allowed {
            // Only link sites that define this term directly (matching `StaticExporter` routes)
            // using O(1) deterministic `term_by_slug`; sites without a local term fall back to
            // `site_home_fallback` when `fallback_home` is enabled.
            graph.term_by_slug(taxonomy_handle, &site.handle, term_slug)
        } else {
            None
        };

        if let Some(term) = matched_term {
            let local_uri = term.uri.clone().unwrap_or_else(|| {
                stoke_core::store::graph::normalize_uri(&format!(
                    "/{taxonomy_handle}/{}",
                    term.slug.trim_matches('/')
                ))
            });
            let uri = graph.public_uri_for_site(&site.handle, &local_uri);
            let url = join_site_page_url_with_mode(site, &local_uri, graph.config.trailing_slash);
            out.push(ResolvedTranslation {
                site: site.handle.clone(),
                locale: normalize_bcp47_locale(&site.locale),
                name: site.name.clone(),
                uri,
                local_uri,
                url,
                is_current: site.handle == active_site,
                is_default: site.default,
                is_fallback: false,
                exists: true,
                id: Some(term.id.clone()),
                slug: Some(term.slug.clone()),
                title: Some(term.title.clone()),
                status: None,
            });
        } else if fallback_home {
            out.push(site_home_fallback(graph, site, active_site));
        }
    }
    out
}

/// Collects collection archive URLs across sites that allow `collection_handle`.
pub(crate) fn collect_collection_archive_translations(
    graph: &ContentGraph,
    collection_handle: &str,
    active_site: &str,
    fallback_home: bool,
) -> Vec<ResolvedTranslation> {
    let Some(col) = graph.collections.get(collection_handle) else {
        return Vec::new();
    };
    let local_uri = col
        .route
        .as_deref()
        .and_then(super::static_prefix_before_placeholder)
        .unwrap_or_else(|| format!("/{collection_handle}"));

    let mut out = Vec::with_capacity(graph.config.sites.len());
    for site in &graph.config.sites {
        if collection_allows_site(col, &site.handle) {
            out.push(ResolvedTranslation {
                site: site.handle.clone(),
                locale: normalize_bcp47_locale(&site.locale),
                name: site.name.clone(),
                uri: graph.public_uri_for_site(&site.handle, &local_uri),
                local_uri: local_uri.clone(),
                url: join_site_page_url_with_mode(site, &local_uri, graph.config.trailing_slash),
                is_current: site.handle == active_site,
                is_default: site.default,
                is_fallback: false,
                exists: true,
                id: None,
                slug: None,
                title: Some(col.title.clone()),
                status: None,
            });
        } else if fallback_home {
            out.push(site_home_fallback(graph, site, active_site));
        }
    }
    out
}

/// Collects taxonomy index URLs across sites that allow `taxonomy_handle`.
pub(crate) fn collect_taxonomy_index_translations(
    graph: &ContentGraph,
    taxonomy_handle: &str,
    active_site: &str,
    fallback_home: bool,
) -> Vec<ResolvedTranslation> {
    let Some(tax) = graph.taxonomies.get(taxonomy_handle) else {
        return Vec::new();
    };
    let local_uri = tax
        .route
        .as_deref()
        .and_then(|pattern| {
            let expanded = pattern.replace("{taxonomy}", &tax.handle);
            super::static_prefix_before_placeholder(&expanded)
        })
        .unwrap_or_else(|| format!("/{taxonomy_handle}"));

    let mut out = Vec::with_capacity(graph.config.sites.len());
    for site in &graph.config.sites {
        let allowed = tax.sites.is_empty() || tax.sites.iter().any(|s| s == &site.handle);
        if allowed {
            out.push(ResolvedTranslation {
                site: site.handle.clone(),
                locale: normalize_bcp47_locale(&site.locale),
                name: site.name.clone(),
                uri: graph.public_uri_for_site(&site.handle, &local_uri),
                local_uri: local_uri.clone(),
                url: join_site_page_url_with_mode(site, &local_uri, graph.config.trailing_slash),
                is_current: site.handle == active_site,
                is_default: site.default,
                is_fallback: false,
                exists: true,
                id: None,
                slug: None,
                title: Some(tax.title.clone()),
                status: None,
            });
        } else if fallback_home {
            out.push(site_home_fallback(graph, site, active_site));
        }
    }
    out
}

/// Emits site homepage links for every configured site (used by `translations(fallback='home')`
/// on error or non-localized pages).
pub(crate) fn collect_site_home_translations(
    graph: &ContentGraph,
    active_site: &str,
) -> Vec<ResolvedTranslation> {
    graph
        .config
        .sites
        .iter()
        .map(|site| site_home_fallback(graph, site, active_site))
        .collect()
}
