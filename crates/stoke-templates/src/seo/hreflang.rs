//! Multi-site reciprocal `hreflang` and `x-default` translation cluster resolution (`R2.2 §3.6`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use stoke_core::config::SiteConfig;
use stoke_core::models::Entry;
use stoke_core::schema::EntryStatus;
use stoke_core::store::{ContentGraph, MAX_LINEAGE_HOPS};

use super::{
    collection_allows_site, entry_is_seo_noindex, entry_seo_canonical, join_site_page_url,
    normalize_bcp47_locale,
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

/// Computes the deterministic translation cluster root key for `entry`, walking `origin_id`
/// with cycle protection (`MAX_LINEAGE_HOPS`).
pub(crate) fn cluster_root_key(graph: &ContentGraph, entry: &Entry) -> String {
    let Some(mut next_origin) = entry.origin_id.as_deref() else {
        return entry.id.clone();
    };

    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(entry.id.as_str());
    let mut current_id = entry.id.as_str();

    for _ in 0..MAX_LINEAGE_HOPS {
        if !visited.insert(next_origin) {
            break;
        }
        if let Some(parent) = graph.entries_by_id.get(next_origin) {
            current_id = parent.id.as_str();
            match parent.origin_id.as_deref() {
                Some(oid) => next_origin = oid,
                None => return current_id.to_owned(),
            }
        } else {
            return next_origin.to_owned();
        }
    }

    current_id.to_owned()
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
    let self_url = join_site_page_url(site, uri);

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
    for entry in graph.entries_by_id.values() {
        if cluster_root_key(graph, entry) != target_cluster_key {
            continue;
        }
        let Some((site, url)) = is_entry_indexable_for_cluster(graph, entry, now) else {
            continue;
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
