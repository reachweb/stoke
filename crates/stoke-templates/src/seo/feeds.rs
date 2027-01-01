//! Dynamic `/sitemap.xml`, `/robots.txt`, and RSS 2.0 XML generators (`R2.2 §3.6`).

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use stoke_core::augment::{extract_markdown_plain_text, render_markdown};
use stoke_core::config::StokeConfig;
use stoke_core::models::Entry;
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::ContentGraph;

use crate::router::normalize_host;

use super::hreflang::{build_eligible_clusters, build_hreflang_links};
use super::{
    collapse_whitespace, collection_allows_site, entry_is_seo_noindex,
    join_site_page_url_with_mode, lookup_global_string, normalize_bcp47_locale, push_escaped_xml,
    resolve_entry_title, rss_feed_url, site_matches_host, site_origin,
    static_prefix_before_placeholder, strip_html_tags,
};

/// Maximum URL entries allowed in a single sitemap per the Sitemaps.org protocol.
const MAX_SITEMAP_URLS: usize = 50_000;

/// Maximum uncompressed byte size allowed for a single sitemap per Sitemaps.org (50 MiB).
const MAX_SITEMAP_BYTES: usize = 50 * 1024 * 1024;

/// Maximum items emitted in a single RSS 2.0 collection feed.
const MAX_RSS_ITEMS: usize = 50;

/// Generates a deterministic, XML-escaped `/sitemap.xml` document for all published, indexable,
/// self-canonical entries across all configured sites in `graph` at `now`.
///
/// For multi-domain installs serving per-host sitemaps compliant with the Sitemaps.org same-host
/// rule, prefer [`generate_sitemap_xml_for_host`].
#[must_use]
pub fn generate_sitemap_xml(graph: &ContentGraph, now: DateTime<Utc>) -> String {
    generate_sitemap_xml_for_host(graph, None, now)
}

/// Generates a deterministic, XML-escaped `/sitemap.xml` document scoped to sites matching `host`
/// (when `host` is `Some` and matches at least one configured site), while preserving full
/// cross-host reciprocal `<xhtml:link rel="alternate" ... />` sibling annotations per Sitemaps.org.
///
/// Enforces the Sitemaps.org 50,000 URL and 50 MiB protocol caps, logging a warning if truncated.
#[must_use]
pub fn generate_sitemap_xml_for_host(
    graph: &ContentGraph,
    host: Option<&str>,
    now: DateTime<Utc>,
) -> String {
    let multi_site = graph.config.sites.len() > 1;
    let clusters = build_eligible_clusters(graph, now);

    let normalized_host = host.map(normalize_host).filter(|h| !h.is_empty());
    let filter_by_host = normalized_host.as_deref().filter(|target| {
        graph
            .config
            .sites
            .iter()
            .any(|s| site_matches_host(s, target))
    });

    // Deduplicate by `<loc>` URL keeping the most recently updated entry (tie-break by entry ID).
    let mut by_loc: BTreeMap<String, (&Arc<Entry>, String)> = BTreeMap::new();
    for (cluster_key, members) in &clusters {
        for member in members {
            if let Some(target_host) = filter_by_host
                && !site_matches_host(&member.site, target_host)
            {
                continue;
            }
            let entry = &member.entry;
            let loc = member.url.clone();
            match by_loc.get(&loc) {
                Some((existing, _))
                    if existing.updated_at > entry.updated_at
                        || (existing.updated_at == entry.updated_at
                            && existing.id <= entry.id) => {}
                _ => {
                    by_loc.insert(loc, (entry, cluster_key.clone()));
                }
            }
        }
    }

    let total_urls = by_loc.len();
    let closing = "</urlset>\n";
    let mut xml = String::with_capacity(256 + total_urls.min(MAX_SITEMAP_URLS) * 192);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(
        "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n",
    );

    let mut emitted = 0usize;
    let mut truncated_for_size = false;

    for (loc, (entry, cluster_key)) in by_loc {
        if emitted >= MAX_SITEMAP_URLS {
            break;
        }

        let mut url_block = String::with_capacity(256);
        url_block.push_str("  <url>\n");
        url_block.push_str("    <loc>");
        push_escaped_xml(&mut url_block, &loc);
        url_block.push_str("</loc>\n");

        let lastmod = entry.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        url_block.push_str("    <lastmod>");
        url_block.push_str(&lastmod);
        url_block.push_str("</lastmod>\n");

        if multi_site && let Some(members) = clusters.get(&cluster_key) {
            for alt in build_hreflang_links(graph, &cluster_key, members) {
                url_block.push_str("    <xhtml:link rel=\"alternate\" hreflang=\"");
                push_escaped_xml(&mut url_block, &alt.hreflang);
                url_block.push_str("\" href=\"");
                push_escaped_xml(&mut url_block, &alt.href);
                url_block.push_str("\" />\n");
            }
        }

        url_block.push_str("  </url>\n");

        if xml.len() + url_block.len() + closing.len() > MAX_SITEMAP_BYTES {
            truncated_for_size = true;
            break;
        }

        xml.push_str(&url_block);
        emitted += 1;
    }

    if total_urls > MAX_SITEMAP_URLS || truncated_for_size {
        tracing::warn!(
            total_urls,
            emitted,
            bytes = xml.len() + closing.len(),
            "sitemap exceeded Sitemaps.org 50,000-URL / 50 MiB protocol limit and was truncated"
        );
    }

    xml.push_str(closing);
    xml
}

/// Returns the earliest future `published_at` timestamp (`> now`) among `EntryStatus::Published`
/// entries in `graph`.
///
/// Used by HTTP sitemap caches so scheduled entries automatically invalidate cached sitemaps as
/// soon as their publication time arrives (even without a `ContentGraph::generation` bump).
#[must_use]
pub fn next_sitemap_scheduled_publish_at(
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    // O(log K) fast path: if no published entry in the graph is scheduled in the future,
    // skip the full entry scan entirely.
    graph.next_scheduled_publish_at(now)?;
    graph
        .entries_by_id
        .values()
        .filter(|e| e.status == EntryStatus::Published && !entry_is_seo_noindex(Some(graph), e))
        .filter_map(|e| e.published_at)
        .filter(|&dt| dt > now)
        .min()
}

/// Generates `/robots.txt` dynamically from `config.brand.cp_prefix` and the default site's URL.
#[must_use]
pub fn generate_robots_txt(config: &StokeConfig) -> String {
    generate_robots_txt_for_host(config, None)
}

/// Generates `/robots.txt` dynamically from `config.brand.cp_prefix`, choosing the `Sitemap:` URL
/// matching the incoming `host` (falling back to the default site when `host` is absent or unknown).
#[must_use]
pub fn generate_robots_txt_for_host(config: &StokeConfig, host: Option<&str>) -> String {
    let cp_trimmed = config.brand.cp_prefix.trim().trim_matches('/');
    let cp_disallow = if cp_trimmed.is_empty() {
        "/cp/".to_owned()
    } else {
        format!("/{cp_trimmed}/")
    };

    let matched_site = host
        .map(normalize_host)
        .filter(|h| !h.is_empty())
        .and_then(|target| {
            let mut matches: Vec<(usize, &stoke_core::config::SiteConfig)> = config
                .sites
                .iter()
                .enumerate()
                .filter(|(_, s)| site_matches_host(s, &target))
                .collect();
            matches.sort_by_key(|(idx, s)| {
                let is_root = s.url_prefix.trim() == "/";
                (!s.default, !is_root, s.url_prefix.len(), *idx)
            });
            matches.first().map(|(_, s)| *s)
        })
        .or_else(|| config.default_site())
        .or_else(|| config.sites.first());

    let base_url = matched_site
        .map(site_origin)
        .unwrap_or_else(|| "http://127.0.0.1:8000".to_owned());

    format!(
        "User-agent: *\nDisallow: {cp_disallow}\nDisallow: /api/\nAllow: /img/\n\nSitemap: {base_url}/sitemap.xml\n"
    )
}

/// Generates an RSS 2.0 XML feed for a dated collection (`collection.dated == true`).
///
/// Returns `None` if the collection does not exist, is not dated, or is not enabled for the
/// resolved target site. Lists up to 50 published, non-`seo_noindex`, non-future entries sorted
/// by `published_at DESC` (tie-break by `slug ASC`, `id ASC`).
#[must_use]
pub fn generate_rss_xml(
    graph: &ContentGraph,
    collection_handle: &str,
    site_handle: Option<&str>,
    now: DateTime<Utc>,
) -> Option<String> {
    let collection = graph.collections.get(collection_handle)?;
    if !collection.dated {
        return None;
    }

    let site = site_handle
        .and_then(|h| graph.config.site(h))
        .or_else(|| graph.config.default_site())
        .or_else(|| graph.config.sites.first())?;

    if !collection_allows_site(collection, &site.handle) {
        return None;
    }

    let mut items: Vec<(&Arc<Entry>, DateTime<Utc>, String)> = Vec::new();
    let candidate_entries: Vec<&Arc<Entry>> =
        if let Some(ids) = graph.entries_by_collection.get(collection_handle) {
            ids.iter()
                .filter_map(|id| graph.entries_by_id.get(id))
                .collect()
        } else {
            graph
                .entries_by_id
                .values()
                .filter(|e| e.collection == collection_handle)
                .collect()
        };

    for entry in candidate_entries {
        if entry.site != site.handle {
            continue;
        }
        if entry.status != EntryStatus::Published {
            continue;
        }
        if entry.published_at.is_some_and(|dt| dt > now) {
            continue;
        }
        if entry_is_seo_noindex(Some(graph), entry) {
            continue;
        }
        let Some(uri) = entry.uri.as_deref().filter(|u| !u.trim().is_empty()) else {
            continue;
        };
        let pub_dt = entry.published_at.unwrap_or(entry.updated_at);
        let item_url = join_site_page_url_with_mode(site, uri, graph.config.trailing_slash);
        items.push((entry, pub_dt, item_url));
    }

    // Sort by `published_at DESC`, tie-breaking deterministically by `slug ASC`, `id ASC`.
    items.sort_by(|(a_entry, a_dt, _), (b_entry, b_dt, _)| {
        b_dt.cmp(a_dt)
            .then_with(|| a_entry.slug.cmp(&b_entry.slug))
            .then_with(|| a_entry.id.cmp(&b_entry.id))
    });
    items.truncate(MAX_RSS_ITEMS);

    let self_link = rss_feed_url(site, collection_handle);
    let channel_link = collection
        .route
        .as_deref()
        .and_then(static_prefix_before_placeholder)
        .map_or_else(
            || join_site_page_url_with_mode(site, "/", graph.config.trailing_slash),
            |archive_path| {
                join_site_page_url_with_mode(site, &archive_path, graph.config.trailing_slash)
            },
        );
    let channel_title = format!("{} — {}", site.name, collection.title);
    let channel_desc = lookup_global_string(graph, &site.handle, "seo", "default_description")
        .or_else(|| lookup_global_string(graph, &site.handle, "site", "description"))
        .unwrap_or_else(|| format!("Latest {} from {}", collection.title, site.name));
    let language = normalize_bcp47_locale(&site.locale);
    let last_build = items
        .first()
        .map_or(now, |(_, dt, _)| *dt)
        .to_rfc2822();

    let mut xml = String::with_capacity(512 + items.len() * 384);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\">\n");
    xml.push_str("  <channel>\n");

    xml.push_str("    <title>");
    push_escaped_xml(&mut xml, &channel_title);
    xml.push_str("</title>\n");

    xml.push_str("    <link>");
    push_escaped_xml(&mut xml, &channel_link);
    xml.push_str("</link>\n");

    xml.push_str("    <description>");
    push_escaped_xml(&mut xml, &channel_desc);
    xml.push_str("</description>\n");

    xml.push_str("    <language>");
    push_escaped_xml(&mut xml, &language);
    xml.push_str("</language>\n");

    xml.push_str("    <atom:link href=\"");
    push_escaped_xml(&mut xml, &self_link);
    xml.push_str("\" rel=\"self\" type=\"application/rss+xml\" />\n");

    xml.push_str("    <lastBuildDate>");
    push_escaped_xml(&mut xml, &last_build);
    xml.push_str("</lastBuildDate>\n");

    for (entry, pub_dt, item_url) in items {
        let title = resolve_entry_title(graph, entry).unwrap_or_else(|| entry.slug.clone());
        let description = resolve_rss_item_description(graph, entry);
        let pub_date_rfc2822 = pub_dt.to_rfc2822();

        xml.push_str("    <item>\n");
        xml.push_str("      <title>");
        push_escaped_xml(&mut xml, &title);
        xml.push_str("</title>\n");

        xml.push_str("      <link>");
        push_escaped_xml(&mut xml, &item_url);
        xml.push_str("</link>\n");

        xml.push_str("      <guid isPermaLink=\"true\">");
        push_escaped_xml(&mut xml, &item_url);
        xml.push_str("</guid>\n");

        xml.push_str("      <pubDate>");
        push_escaped_xml(&mut xml, &pub_date_rfc2822);
        xml.push_str("</pubDate>\n");

        xml.push_str("      <description>");
        push_escaped_xml(&mut xml, &description);
        xml.push_str("</description>\n");
        xml.push_str("    </item>\n");
    }

    xml.push_str("  </channel>\n");
    xml.push_str("</rss>\n");
    Some(xml)
}

fn resolve_rss_item_description(graph: &ContentGraph, entry: &Entry) -> String {
    if let Some(FieldValue::String(s)) = entry.data.get("seo_description") {
        let clean = collapse_whitespace(&strip_html_tags(s));
        if !clean.is_empty() {
            return clean;
        }
    }
    if let Some(FieldValue::String(s)) = entry.data.get("excerpt") {
        let clean = collapse_whitespace(&strip_html_tags(s));
        if !clean.is_empty() {
            return clean;
        }
    }
    if let FieldValue::String(s) = graph.resolve_entry_field(entry, "excerpt") {
        let clean = collapse_whitespace(&strip_html_tags(&s));
        if !clean.is_empty() {
            return clean;
        }
    }
    if let Some(md) = graph
        .resolve_entry_body_markdown(entry)
        .or(entry.body_markdown.as_deref())
    {
        // Fast plain-text extraction skips HTML rendering and Ammonia sanitization; fall back
        // to full rendering + tag stripping only for raw HTML-only bodies.
        let mut clean = collapse_whitespace(&extract_markdown_plain_text(md));
        if clean.is_empty() {
            let rendered = render_markdown(md);
            clean = collapse_whitespace(&strip_html_tags(&rendered.html));
        }
        if !clean.is_empty() {
            return clean;
        }
    }
    resolve_entry_title(graph, entry).unwrap_or_else(|| entry.slug.clone())
}
