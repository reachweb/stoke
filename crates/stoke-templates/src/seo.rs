//! Zero-plugin SEO engine (`T2.7`): `seo_head()`, Open Graph, Twitter Cards, 2026-compliant
//! JSON-LD `@graph`, multi-site reciprocal `hreflang`, `/sitemap.xml`, `/robots.txt`, and RSS 2.0.
//!
//! Pure Rust module with zero dependency on `laravel-rust`. Implements every locked rule from
//! `R2.2 §3`:
//! - Mandatory JSON-LD XSS escaping (`</script>`, `<!--`, `&`, U+2028, U+2029) via
//!   [`serialize_json_ld_safe`].
//! - Built-in `seo` fieldset overrides (`seo_title`, `seo_description`, `seo_image`,
//!   `seo_noindex`, `seo_canonical`) with automatic `noindex, nofollow` on drafts, scheduled
//!   future entries, previews, and HTTP error responses.
//! - Open Graph (`og` preset `1200×630` JPEG absolute URLs) and Twitter/X Cards.
//! - Multi-site reciprocal `hreflang` + `x-default` resolved from `Entry.origin_id` translation
//!   clusters and mirrored identically in [`generate_sitemap_xml`].
//! - 2026 Google Search Central audited JSON-LD `@graph` (`Organization`, `WebSite`, `WebPage`,
//!   `CollectionPage`, `BlogPosting`, `BreadcrumbList`) strictly omitting all retired schemas.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use minijinja::value::{Kwargs, ValueKind};
use minijinja::{Environment, Error, State, Value};
use serde_json::{Map, Value as JsonValue, json};

use stoke_core::augment::render_markdown;
use stoke_core::config::{SiteConfig, StokeConfig};
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::{ContentGraph, MAX_LINEAGE_HOPS, normalize_uri};

use crate::cascade::prefix_site_url;
use crate::engine::{RenderScope, with_optional_render_scope};
use crate::filters::{ImageTransformRequest, MediaUrlResolver, extract_asset_input};
use crate::router::normalize_request_path;

/// Maximum characters emitted for auto-generated meta descriptions.
const MAX_DESCRIPTION_CHARS: usize = 160;

/// Maximum URL entries allowed in a single sitemap per the Sitemaps.org protocol.
const MAX_SITEMAP_URLS: usize = 50_000;

/// Maximum items emitted in a single RSS 2.0 collection feed.
const MAX_RSS_ITEMS: usize = 50;

/// Default Open Graph image dimensions for the built-in `og` preset (`1200×630` JPEG).
const DEFAULT_OG_WIDTH: u32 = 1200;
const DEFAULT_OG_HEIGHT: u32 = 630;
const OG_MIME_TYPE: &str = "image/jpeg";

// =============================================================================
// Public JSON-LD, XML, and Robots Generators
// =============================================================================

/// Serializes a JSON-LD value so it can be embedded safely inside
/// `<script type="application/ld+json">...</script>` with zero risk of
/// `</script>` breakout, HTML comment injection (`<!--`), or JS line-separator errors (`R2.2 §3.4`).
pub fn serialize_json_ld_safe(value: &JsonValue) -> Result<String, serde_json::Error> {
    let raw = serde_json::to_string(value)?;
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(ch),
        }
    }
    Ok(out)
}

/// Normalizes a locale string into canonical BCP 47 form (`en_us` -> `en-US`, `fr` -> `fr`,
/// `zh_hans_cn` -> `zh-Hans-CN`).
#[must_use]
pub fn normalize_bcp47_locale(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "en".to_owned();
    }
    let parts: Vec<&str> = trimmed
        .split(['-', '_'])
        .filter(|seg| !seg.is_empty())
        .collect();
    if parts.is_empty() {
        return "en".to_owned();
    }

    let mut normalized = Vec::with_capacity(parts.len());
    for (idx, part) in parts.iter().enumerate() {
        if idx == 0 {
            normalized.push(part.to_ascii_lowercase());
        } else if part.len() == 4 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            // ISO 15924 script subtag (Title Case, e.g. "Hans")
            let mut chars = part.chars();
            let mut s = String::with_capacity(4);
            if let Some(first) = chars.next() {
                s.push(first.to_ascii_uppercase());
            }
            for c in chars {
                s.push(c.to_ascii_lowercase());
            }
            normalized.push(s);
        } else if part.len() == 2 && part.chars().all(|c| c.is_ascii_alphabetic()) {
            // ISO 3166-1 Alpha-2 region subtag (UPPERCASE, e.g. "US")
            normalized.push(part.to_ascii_uppercase());
        } else {
            normalized.push(part.to_ascii_lowercase());
        }
    }
    normalized.join("-")
}

/// Formats a locale string for Open Graph `og:locale` / `og:locale:alternate` (`en-US` -> `en_US`).
#[must_use]
pub fn format_og_locale(raw: &str) -> String {
    normalize_bcp47_locale(raw).replace('-', "_")
}

/// Escapes `&`, `<`, `>`, `"`, and `'` for HTML attribute values and text content.
#[must_use]
pub fn escape_html_attr(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    push_escaped_html(&mut out, raw);
    out
}

/// Escapes `&`, `<`, `>`, `"`, and `'` for XML text nodes and attributes.
#[must_use]
pub fn escape_xml(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    push_escaped_xml(&mut out, raw);
    out
}

/// Generates a deterministic, XML-escaped `/sitemap.xml` document for all published, indexable,
/// self-canonical entries across all configured sites in `graph` at `now`.
///
/// - Includes `xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"` and
///   `xmlns:xhtml="http://www.w3.org/1999/xhtml"`.
/// - Excludes drafts, future-scheduled entries, `seo_noindex: true` entries, and entries whose
///   `seo_canonical` points to a different URL.
/// - Emits `<lastmod>` in RFC 3339 (no deprecated `<priority>` or `<changefreq>`).
/// - Emits reciprocal `<xhtml:link rel="alternate" hreflang="..." href="..." />` + `x-default`
///   for multi-site translation clusters.
#[must_use]
pub fn generate_sitemap_xml(graph: &ContentGraph, now: DateTime<Utc>) -> String {
    let multi_site = graph.config.sites.len() > 1;
    let clusters = build_eligible_clusters(graph, now);

    // Deduplicate by `<loc>` URL keeping the most recently updated entry (tie-break by entry ID).
    let mut by_loc: BTreeMap<String, (&Arc<Entry>, String)> = BTreeMap::new();
    for (cluster_key, members) in &clusters {
        for member in members {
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

    let mut xml = String::with_capacity(256 + by_loc.len() * 192);
    xml.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str(
        "<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\">\n",
    );

    for (loc, (entry, cluster_key)) in by_loc.into_iter().take(MAX_SITEMAP_URLS) {
        xml.push_str("  <url>\n");
        xml.push_str("    <loc>");
        push_escaped_xml(&mut xml, &loc);
        xml.push_str("</loc>\n");

        let lastmod = entry.updated_at.to_rfc3339_opts(SecondsFormat::Secs, true);
        xml.push_str("    <lastmod>");
        xml.push_str(&lastmod);
        xml.push_str("</lastmod>\n");

        if multi_site && let Some(members) = clusters.get(&cluster_key) {
            for alt in build_hreflang_links(graph, &cluster_key, members) {
                xml.push_str("    <xhtml:link rel=\"alternate\" hreflang=\"");
                push_escaped_xml(&mut xml, &alt.hreflang);
                xml.push_str("\" href=\"");
                push_escaped_xml(&mut xml, &alt.href);
                xml.push_str("\" />\n");
            }
        }

        xml.push_str("  </url>\n");
    }

    xml.push_str("</urlset>\n");
    xml
}

/// Generates `/robots.txt` dynamically from `config.brand.cp_prefix` and the default site's URL.
#[must_use]
pub fn generate_robots_txt(config: &StokeConfig) -> String {
    let cp_trimmed = config.brand.cp_prefix.trim().trim_matches('/');
    let cp_disallow = if cp_trimmed.is_empty() {
        "/cp/".to_owned()
    } else {
        format!("/{cp_trimmed}/")
    };

    let default_site = config
        .default_site()
        .or_else(|| config.sites.first());
    let base_url = default_site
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
        if entry_is_seo_noindex(entry) {
            continue;
        }
        let Some(uri) = entry.uri.as_deref().filter(|u| !u.trim().is_empty()) else {
            continue;
        };
        let pub_dt = entry.published_at.unwrap_or(entry.updated_at);
        let item_url = join_site_page_url(site, uri);
        items.push((entry, pub_dt, item_url));
    }

    // Sort by `published_at DESC`, tie-breaking deterministically by `slug ASC`, `id ASC`.
    items.sort_by(|(a_entry, a_dt, _), (b_entry, b_dt, _)| {
        b_dt.cmp(a_dt)
            .then_with(|| a_entry.slug.cmp(&b_entry.slug))
            .then_with(|| a_entry.id.cmp(&b_entry.id))
    });
    items.truncate(MAX_RSS_ITEMS);

    let site_base = site_origin(site);
    let self_link = format!("{site_base}/rss/{collection_handle}.xml");
    let channel_link = collection
        .route
        .as_deref()
        .and_then(static_prefix_before_placeholder)
        .map_or_else(
            || join_site_page_url(site, "/"),
            |archive_path| join_site_page_url(site, &archive_path),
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

// =============================================================================
// MiniJinja Global Function Registration (`seo_head()`)
// =============================================================================

/// Registers the `seo_head(...)` global template function on `env`.
pub(crate) fn register_seo_function(
    env: &mut Environment<'static>,
    media_resolver: Arc<dyn MediaUrlResolver>,
) {
    env.add_function("seo_head", move |state: &State<'_, '_>, kwargs: Kwargs| {
        fn_seo_head(state, kwargs, media_resolver.as_ref())
    });
}

#[derive(Debug, Clone)]
struct ResolvedSeoImage {
    url: String,
    alt: String,
    width: Option<u32>,
    height: Option<u32>,
    mime_type: Option<&'static str>,
}

#[derive(Debug, Clone)]
struct BreadcrumbItem {
    name: String,
    url: Option<String>,
}

#[derive(Debug, Clone)]
struct AuthorInfo {
    name: String,
    url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageKind {
    Error,
    Homepage,
    DatedEntry,
    InnerPage,
    CollectionArchive,
    TaxonomyIndex,
    TaxonomyTerm,
}

fn fn_seo_head(
    state: &State<'_, '_>,
    kwargs: Kwargs,
    media_resolver: &dyn MediaUrlResolver,
) -> Result<Value, Error> {
    let kw_title: Option<String> = kwargs.get("title")?;
    let kw_description: Option<String> = kwargs.get("description")?;
    let kw_image: Option<Value> = kwargs.get("image")?;
    let kw_noindex: Option<bool> = kwargs.get("noindex")?;
    let kw_canonical: Option<String> = kwargs.get("canonical")?;
    kwargs.assert_all_used()?;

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

    let is_preview = state
        .lookup("is_preview")
        .is_some_and(|v| v.is_true());
    let state_seo_noindex = state
        .lookup("seo_noindex")
        .is_some_and(|v| v.is_true());
    let http_status = state
        .lookup("http_status")
        .and_then(|v| v.as_i64())
        .filter(|&code| code > 0);
    let is_error_page = http_status.is_some_and(|code| code >= 400);

    // Resolve backing `Arc<Entry>` from the active ContentGraph when available.
    let graph_entry: Option<Arc<Entry>> = scope.as_ref().and_then(|sc| {
        state_entry
            .as_ref()
            .and_then(|ev| get_string_attr(ev, "id"))
            .and_then(|id| sc.graph.entry(&id).cloned())
    });

    // Resolve owning `CollectionConfig` from graph or state.
    let graph_collection: Option<Arc<CollectionConfig>> = scope.as_ref().and_then(|sc| {
        if let Some(ref e) = graph_entry {
            sc.graph.collections.get(&e.collection).cloned()
        } else {
            state_collection
                .as_ref()
                .and_then(|cv| get_string_attr(cv, "handle"))
                .and_then(|h| sc.graph.collections.get(&h).cloned())
        }
    });

    let collection_dated = graph_collection
        .as_ref()
        .map(|c| c.dated)
        .or_else(|| {
            state_collection
                .as_ref()
                .and_then(|cv| cv.get_attr("dated").ok())
                .map(|v| v.is_true())
        })
        .unwrap_or(false);

    let collection_title = graph_collection
        .as_ref()
        .map(|c| c.title.clone())
        .or_else(|| state_collection.as_ref().and_then(|cv| get_string_attr(cv, "title")));

    let collection_route = graph_collection
        .as_ref()
        .and_then(|c| c.route.clone())
        .or_else(|| state_collection.as_ref().and_then(|cv| get_string_attr(cv, "route")));

    let taxonomy_title = state_taxonomy
        .as_ref()
        .and_then(|tv| get_string_attr(tv, "title"));
    let taxonomy_handle = state_taxonomy
        .as_ref()
        .and_then(|tv| get_string_attr(tv, "handle"));
    let taxonomy_route = state_taxonomy
        .as_ref()
        .and_then(|tv| get_string_attr(tv, "route"));

    let term_title = state_term
        .as_ref()
        .and_then(|tv| get_string_attr(tv, "title").or_else(|| get_string_attr(tv, "slug")));

    // Determine site-local normalized route path.
    let local_path = resolve_local_path(
        graph_entry.as_deref(),
        state_entry.as_ref(),
        state_term.as_ref(),
        state_request.as_ref(),
        scope.as_ref(),
    );

    let has_entry = graph_entry.is_some() || state_entry.is_some();
    let page_kind = if is_error_page {
        PageKind::Error
    } else if has_entry {
        if local_path == "/" {
            PageKind::Homepage
        } else if collection_dated {
            PageKind::DatedEntry
        } else {
            PageKind::InnerPage
        }
    } else if state_term.is_some() {
        PageKind::TaxonomyTerm
    } else if state_taxonomy.is_some() {
        PageKind::TaxonomyIndex
    } else if state_collection.is_some() || graph_collection.is_some() {
        PageKind::CollectionArchive
    } else if local_path == "/" {
        PageKind::Homepage
    } else {
        PageKind::InnerPage
    };

    // -------------------------------------------------------------------------
    // Title resolution
    // -------------------------------------------------------------------------
    let entry_raw_title = resolve_entry_title_from_sources(
        scope.as_ref().map(|s| s.graph.as_ref()),
        graph_entry.as_deref(),
        state_entry.as_ref(),
    );
    let entry_seo_title = resolve_entry_seo_string(
        graph_entry.as_deref(),
        state_entry.as_ref(),
        "seo_title",
    );

    let explicit_title = non_empty_trimmed(kw_title.as_deref())
        .map(str::to_owned)
        .or(entry_seo_title);

    let resolved_title = if let Some(override_title) = explicit_title {
        override_title
    } else {
        match page_kind {
            PageKind::Homepage => match entry_raw_title.as_deref() {
                Some(t) if !t.is_empty() && !t.eq_ignore_ascii_case(&site.name) => {
                    format!("{t} — {}", site.name)
                }
                _ => site.name.clone(),
            },
            PageKind::DatedEntry | PageKind::InnerPage => match entry_raw_title.as_deref() {
                Some(t) if !t.is_empty() => {
                    if site.name.is_empty() {
                        t.to_owned()
                    } else {
                        format!("{t} — {}", site.name)
                    }
                }
                _ => site.name.clone(),
            },
            PageKind::CollectionArchive => match collection_title.as_deref() {
                Some(t) if !t.is_empty() => format!("{t} — {}", site.name),
                _ => site.name.clone(),
            },
            PageKind::TaxonomyTerm => match term_title.as_deref() {
                Some(t) if !t.is_empty() => format!("{t} — {}", site.name),
                _ => site.name.clone(),
            },
            PageKind::TaxonomyIndex => match taxonomy_title.as_deref() {
                Some(t) if !t.is_empty() => format!("{t} — {}", site.name),
                _ => site.name.clone(),
            },
            PageKind::Error => {
                if let Some(code) = http_status {
                    format!("{code} — {}", site.name)
                } else {
                    site.name.clone()
                }
            }
        }
    };

    let headline_for_article = entry_raw_title
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| resolved_title.clone());

    // -------------------------------------------------------------------------
    // Description resolution
    // -------------------------------------------------------------------------
    let description = resolve_description(
        kw_description.as_deref(),
        scope.as_ref().map(|s| s.graph.as_ref()),
        &site.handle,
        graph_entry.as_deref(),
        state_entry.as_ref(),
        state_term.as_ref(),
        state_globals.as_ref(),
        state,
    );

    // -------------------------------------------------------------------------
    // Canonical URL resolution (always absolute http(s)://, never relative)
    // -------------------------------------------------------------------------
    let self_url = join_site_page_url(&site, &local_path);
    let kw_canonical_valid = kw_canonical
        .as_deref()
        .and_then(validate_http_url);
    let entry_canonical_valid = resolve_entry_seo_string(
        graph_entry.as_deref(),
        state_entry.as_ref(),
        "seo_canonical",
    )
    .and_then(|raw| validate_http_url(&raw));

    let explicit_canonical = kw_canonical_valid.or(entry_canonical_valid);
    let has_external_canonical = explicit_canonical
        .as_deref()
        .is_some_and(|c| c != self_url);
    let canonical_url = explicit_canonical.unwrap_or_else(|| self_url.clone());

    // -------------------------------------------------------------------------
    // Robots noindex policy (automatic safety locks + explicit overrides)
    // -------------------------------------------------------------------------
    let entry_noindex_flag = graph_entry
        .as_deref()
        .is_some_and(entry_is_seo_noindex)
        || state_entry
            .as_ref()
            .and_then(|ev| ev.get_attr("seo_noindex").ok())
            .is_some_and(|v| v.is_true());

    let entry_unpublished_or_future = if let Some(ref e) = graph_entry {
        e.status != EntryStatus::Published || e.published_at.is_some_and(|dt| dt > now)
    } else if let Some(ref ev) = state_entry {
        let status_not_pub = get_string_attr(ev, "status")
            .is_some_and(|s| !s.eq_ignore_ascii_case("published"));
        let future_pub = get_string_attr(ev, "published_at")
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .is_some_and(|dt| dt.with_timezone(&Utc) > now);
        status_not_pub || future_pub
    } else {
        false
    };

    let scope_include_drafts = scope.as_ref().is_some_and(|s| s.include_drafts);

    let is_noindex = kw_noindex == Some(true)
        || entry_noindex_flag
        || state_seo_noindex
        || entry_unpublished_or_future
        || scope_include_drafts
        || is_preview
        || is_error_page;

    // -------------------------------------------------------------------------
    // Image resolution (`og` preset 1200x630 JPEG absolute URL)
    // -------------------------------------------------------------------------
    let fallback_alt = entry_raw_title
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or(&resolved_title);
    let resolved_image = resolve_seo_image(
        kw_image.as_ref(),
        scope.as_ref().map(|s| s.graph.as_ref()),
        &site,
        graph_entry.as_deref(),
        state_entry.as_ref(),
        state_globals.as_ref(),
        media_resolver,
        fallback_alt,
    );

    // -------------------------------------------------------------------------
    // Multi-site reciprocal hreflang & og:locale:alternate
    // -------------------------------------------------------------------------
    let mut hreflang_links: Vec<HreflangLink> = Vec::new();
    let mut og_locale_alternates: Vec<String> = Vec::new();

    if !is_noindex
        && !has_external_canonical
        && let (Some(sc), Some(entry)) = (scope.as_ref(), graph_entry.as_deref())
        && sc.graph.config.sites.len() > 1
        && is_entry_indexable_for_cluster(&sc.graph, entry, now).is_some()
    {
        let cluster_key = cluster_root_key(&sc.graph, entry);
        let members = collect_eligible_cluster_members(&sc.graph, &cluster_key, now);
        if !members.is_empty() {
            hreflang_links = build_hreflang_links(&sc.graph, &cluster_key, &members);

            let current_og_locale = format_og_locale(&site.locale);
            let mut seen_alt_locales: HashSet<String> = HashSet::new();
            seen_alt_locales.insert(current_og_locale);
            for member in &members {
                if member.site.handle != site.handle {
                    let alt_locale = format_og_locale(&member.site.locale);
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
        graph_entry.as_deref().and_then(|e| e.published_at),
        state_entry.as_ref(),
        "published_at",
    );
    let modified_time = resolve_entry_timestamp_rfc3339(
        graph_entry.as_deref().map(|e| e.updated_at),
        state_entry.as_ref(),
        "updated_at",
    );
    let article_tags = if page_kind == PageKind::DatedEntry {
        resolve_article_tags(
            scope.as_ref().map(|s| s.graph.as_ref()),
            graph_entry.as_deref(),
            state_entry.as_ref(),
        )
    } else {
        Vec::new()
    };

    // -------------------------------------------------------------------------
    // Emit HTML Head Block
    // -------------------------------------------------------------------------
    let mut html = String::with_capacity(1536);

    // <title>
    html.push_str("<title>");
    push_escaped_html(&mut html, &resolved_title);
    html.push_str("</title>\n");

    // <meta name="description">
    if let Some(ref desc) = description {
        push_meta_name(&mut html, "description", desc);
    }

    // <meta name="robots" content="noindex, nofollow">
    if is_noindex {
        push_meta_name(&mut html, "robots", "noindex, nofollow");
    }

    // <link rel="canonical"> (omitted on 404/500 error pages unless explicitly overridden)
    if !is_error_page || kw_canonical.is_some() {
        html.push_str("<link rel=\"canonical\" href=\"");
        push_escaped_html(&mut html, &canonical_url);
        html.push_str("\">\n");
    }

    // Multi-site reciprocal <link rel="alternate" hreflang="...">
    for alt in &hreflang_links {
        html.push_str("<link rel=\"alternate\" hreflang=\"");
        push_escaped_html(&mut html, &alt.hreflang);
        html.push_str("\" href=\"");
        push_escaped_html(&mut html, &alt.href);
        html.push_str("\">\n");
    }

    // Open Graph
    if !site.name.is_empty() {
        push_meta_property(&mut html, "og:site_name", &site.name);
    }
    push_meta_property(&mut html, "og:locale", &format_og_locale(&site.locale));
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
    if !is_error_page || kw_canonical.is_some() {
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
        scope.as_ref().map(|s| s.graph.as_ref()),
        &site.handle,
        state_globals.as_ref(),
        "twitter_site",
    ) {
        push_meta_name(&mut html, "twitter:site", &tw_site);
    }
    if let Some(tw_creator) = lookup_seo_global_str(
        scope.as_ref().map(|s| s.graph.as_ref()),
        &site.handle,
        state_globals.as_ref(),
        "twitter_creator",
    ) {
        push_meta_name(&mut html, "twitter:creator", &tw_creator);
    }

    // RSS Feed Autodiscovery for dated collections enabled on the active site
    if let Some(ref sc) = scope {
        let mut dated_cols: Vec<&Arc<CollectionConfig>> = sc
            .graph
            .collections
            .values()
            .filter(|c| c.dated && collection_allows_site(c, &site.handle))
            .collect();
        dated_cols.sort_by(|a, b| a.handle.cmp(&b.handle));

        let site_base = site_origin(&site);
        for col in dated_cols {
            let feed_title = format!("{} — {}", site.name, col.title);
            let feed_href = format!("{site_base}/rss/{}.xml", col.handle);
            html.push_str("<link rel=\"alternate\" type=\"application/rss+xml\" title=\"");
            push_escaped_html(&mut html, &feed_title);
            html.push_str("\" href=\"");
            push_escaped_html(&mut html, &feed_href);
            html.push_str("\">\n");
        }
    }

    // 2026-Compliant JSON-LD `@graph` (omitted on 404/500 error pages)
    if page_kind != PageKind::Error {
        let breadcrumbs = build_breadcrumbs(
            page_kind,
            &site,
            state_ancestors.as_ref(),
            collection_title.as_deref(),
            collection_route.as_deref(),
            taxonomy_title.as_deref(),
            taxonomy_handle.as_deref(),
            taxonomy_route.as_deref(),
            term_title.as_deref(),
            entry_raw_title.as_deref().unwrap_or(&resolved_title),
        );
        let author = if page_kind == PageKind::DatedEntry {
            resolve_entry_author(
                scope.as_ref().map(|s| s.graph.as_ref()),
                &site,
                graph_entry.as_deref(),
                state_entry.as_ref(),
            )
        } else {
            None
        };
        let article_schema_type = resolve_article_schema_type(
            graph_entry.as_deref(),
            state_entry.as_ref(),
        );

        let json_ld = build_json_ld_graph(JsonLdInput {
            page_kind,
            site: &site,
            graph: scope.as_ref().map(|s| s.graph.as_ref()),
            state_globals: state_globals.as_ref(),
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
        });

        if let Ok(safe_json) = serialize_json_ld_safe(&json_ld) {
            html.push_str("<script type=\"application/ld+json\">");
            html.push_str(&safe_json);
            html.push_str("</script>\n");
        }
    }

    Ok(Value::from_safe_string(html))
}

// =============================================================================
// JSON-LD `@graph` Builder (`R2.2 §3.2–§3.3`)
// =============================================================================

struct JsonLdInput<'a> {
    page_kind: PageKind,
    site: &'a SiteConfig,
    graph: Option<&'a ContentGraph>,
    state_globals: Option<&'a Value>,
    media_resolver: &'a dyn MediaUrlResolver,
    canonical_url: &'a str,
    page_title: &'a str,
    article_headline: &'a str,
    description: Option<&'a str>,
    image: Option<&'a ResolvedSeoImage>,
    published_time: Option<&'a str>,
    modified_time: Option<&'a str>,
    breadcrumbs: &'a [BreadcrumbItem],
    author: Option<&'a AuthorInfo>,
    article_schema_type: &'static str,
}

fn build_json_ld_graph(input: JsonLdInput<'_>) -> JsonValue {
    let site_home_url = join_site_page_url(input.site, "/");
    let site_id_base = site_home_url.trim_end_matches('/');
    let org_id = format!("{site_id_base}/#organization");
    let website_id = format!("{site_id_base}/#website");
    let in_language = normalize_bcp47_locale(&input.site.locale);

    let mut nodes: Vec<JsonValue> = Vec::with_capacity(5);

    // Organization node (included on Homepage, DatedEntry, and InnerPage)
    let include_org = matches!(
        input.page_kind,
        PageKind::Homepage | PageKind::DatedEntry | PageKind::InnerPage
    );
    if include_org {
        let mut org = Map::new();
        org.insert("@type".to_owned(), json!("Organization"));
        org.insert("@id".to_owned(), json!(org_id));
        org.insert("name".to_owned(), json!(input.site.name));
        org.insert("url".to_owned(), json!(site_home_url));

        if let Some(logo_url) = resolve_org_logo_url(
            input.graph,
            input.site,
            input.state_globals,
            input.media_resolver,
        ) {
            org.insert(
                "logo".to_owned(),
                json!({
                    "@type": "ImageObject",
                    "@id": format!("{site_id_base}/#logo"),
                    "url": logo_url,
                }),
            );
        }

        let same_as = resolve_org_same_as(input.graph, &input.site.handle, input.state_globals);
        if !same_as.is_empty() {
            org.insert("sameAs".to_owned(), json!(same_as));
        }

        nodes.push(JsonValue::Object(org));
    }

    // WebSite node (strictly NO `potentialAction` / `SearchAction` per 2026 audit)
    let mut website = Map::new();
    website.insert("@type".to_owned(), json!("WebSite"));
    website.insert("@id".to_owned(), json!(website_id));
    website.insert("url".to_owned(), json!(site_home_url));
    website.insert("name".to_owned(), json!(input.site.name));
    website.insert("inLanguage".to_owned(), json!(in_language));
    if include_org {
        website.insert("publisher".to_owned(), json!({ "@id": org_id }));
    }
    nodes.push(JsonValue::Object(website));

    let webpage_id = if input.page_kind == PageKind::Homepage {
        format!("{site_id_base}/#webpage")
    } else {
        format!("{}#webpage", input.canonical_url)
    };
    let breadcrumb_id = format!("{}#breadcrumb", input.canonical_url);

    // BreadcrumbList (all non-homepage pages with >= 2 items)
    let has_breadcrumbs = input.page_kind != PageKind::Homepage && input.breadcrumbs.len() >= 2;
    if has_breadcrumbs {
        let list_elements: Vec<JsonValue> = input
            .breadcrumbs
            .iter()
            .enumerate()
            .map(|(idx, crumb)| {
                let mut item = Map::new();
                item.insert("@type".to_owned(), json!("ListItem"));
                item.insert("position".to_owned(), json!(idx + 1));
                item.insert("name".to_owned(), json!(crumb.name));
                if let Some(ref url) = crumb.url {
                    item.insert("item".to_owned(), json!(url));
                }
                JsonValue::Object(item)
            })
            .collect();

        nodes.push(json!({
            "@type": "BreadcrumbList",
            "@id": breadcrumb_id,
            "itemListElement": list_elements,
        }));
    }

    match input.page_kind {
        PageKind::Homepage => {
            let mut webpage = Map::new();
            webpage.insert("@type".to_owned(), json!("WebPage"));
            webpage.insert("@id".to_owned(), json!(webpage_id));
            webpage.insert("url".to_owned(), json!(input.canonical_url));
            webpage.insert("name".to_owned(), json!(input.page_title));
            if let Some(desc) = input.description {
                webpage.insert("description".to_owned(), json!(desc));
            }
            webpage.insert("inLanguage".to_owned(), json!(in_language));
            webpage.insert("isPartOf".to_owned(), json!({ "@id": website_id }));
            webpage.insert("about".to_owned(), json!({ "@id": org_id }));
            if let Some(mod_ts) = input.modified_time {
                webpage.insert("dateModified".to_owned(), json!(mod_ts));
            }
            nodes.push(JsonValue::Object(webpage));
        }
        PageKind::DatedEntry => {
            let mut webpage = Map::new();
            webpage.insert("@type".to_owned(), json!("WebPage"));
            webpage.insert("@id".to_owned(), json!(webpage_id));
            webpage.insert("url".to_owned(), json!(input.canonical_url));
            webpage.insert("name".to_owned(), json!(input.page_title));
            if let Some(desc) = input.description {
                webpage.insert("description".to_owned(), json!(desc));
            }
            webpage.insert("inLanguage".to_owned(), json!(in_language));
            webpage.insert("isPartOf".to_owned(), json!({ "@id": website_id }));
            if has_breadcrumbs {
                webpage.insert("breadcrumb".to_owned(), json!({ "@id": breadcrumb_id }));
            }
            if let Some(pub_ts) = input.published_time {
                webpage.insert("datePublished".to_owned(), json!(pub_ts));
            }
            if let Some(mod_ts) = input.modified_time {
                webpage.insert("dateModified".to_owned(), json!(mod_ts));
            }
            nodes.push(JsonValue::Object(webpage));

            let article_id = format!("{}#article", input.canonical_url);
            let mut article = Map::new();
            article.insert("@type".to_owned(), json!(input.article_schema_type));
            article.insert("@id".to_owned(), json!(article_id));
            article.insert("isPartOf".to_owned(), json!({ "@id": webpage_id }));
            article.insert("mainEntityOfPage".to_owned(), json!({ "@id": webpage_id }));
            article.insert("headline".to_owned(), json!(input.article_headline));
            if let Some(desc) = input.description {
                article.insert("description".to_owned(), json!(desc));
            }
            if let Some(img) = input.image {
                let mut img_obj = Map::new();
                img_obj.insert("@type".to_owned(), json!("ImageObject"));
                img_obj.insert("url".to_owned(), json!(img.url));
                if let Some(w) = img.width {
                    img_obj.insert("width".to_owned(), json!(w));
                }
                if let Some(h) = img.height {
                    img_obj.insert("height".to_owned(), json!(h));
                }
                article.insert("image".to_owned(), JsonValue::Object(img_obj));
            }
            if let Some(pub_ts) = input.published_time {
                article.insert("datePublished".to_owned(), json!(pub_ts));
            }
            if let Some(mod_ts) = input.modified_time {
                article.insert("dateModified".to_owned(), json!(mod_ts));
            }
            article.insert("inLanguage".to_owned(), json!(in_language));
            if let Some(author) = input.author {
                let mut author_obj = Map::new();
                author_obj.insert("@type".to_owned(), json!("Person"));
                author_obj.insert("name".to_owned(), json!(author.name));
                if let Some(ref url) = author.url {
                    author_obj.insert("url".to_owned(), json!(url));
                }
                article.insert("author".to_owned(), JsonValue::Object(author_obj));
            }
            article.insert("publisher".to_owned(), json!({ "@id": org_id }));
            nodes.push(JsonValue::Object(article));
        }
        PageKind::InnerPage => {
            let mut webpage = Map::new();
            webpage.insert("@type".to_owned(), json!("WebPage"));
            webpage.insert("@id".to_owned(), json!(webpage_id));
            webpage.insert("url".to_owned(), json!(input.canonical_url));
            webpage.insert("name".to_owned(), json!(input.page_title));
            if let Some(desc) = input.description {
                webpage.insert("description".to_owned(), json!(desc));
            }
            webpage.insert("inLanguage".to_owned(), json!(in_language));
            webpage.insert("isPartOf".to_owned(), json!({ "@id": website_id }));
            if has_breadcrumbs {
                webpage.insert("breadcrumb".to_owned(), json!({ "@id": breadcrumb_id }));
            }
            if let Some(mod_ts) = input.modified_time {
                webpage.insert("dateModified".to_owned(), json!(mod_ts));
            }
            nodes.push(JsonValue::Object(webpage));
        }
        PageKind::CollectionArchive | PageKind::TaxonomyIndex | PageKind::TaxonomyTerm => {
            let mut page = Map::new();
            page.insert("@type".to_owned(), json!("CollectionPage"));
            page.insert("@id".to_owned(), json!(webpage_id));
            page.insert("url".to_owned(), json!(input.canonical_url));
            page.insert("name".to_owned(), json!(input.page_title));
            if let Some(desc) = input.description {
                page.insert("description".to_owned(), json!(desc));
            }
            page.insert("inLanguage".to_owned(), json!(in_language));
            page.insert("isPartOf".to_owned(), json!({ "@id": website_id }));
            if has_breadcrumbs {
                page.insert("breadcrumb".to_owned(), json!({ "@id": breadcrumb_id }));
            }
            nodes.push(JsonValue::Object(page));
        }
        PageKind::Error => {}
    }

    json!({
        "@context": "https://schema.org",
        "@graph": nodes,
    })
}

// =============================================================================
// Multi-Site Reciprocal `hreflang` Cluster Resolution (`R2.2 §3.6`)
// =============================================================================

#[derive(Debug, Clone)]
struct EligibleClusterMember {
    entry: Arc<Entry>,
    site: SiteConfig,
    url: String,
    bcp47: String,
    site_order: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HreflangLink {
    hreflang: String,
    href: String,
}

/// Computes the deterministic translation cluster root key for `entry`, walking `origin_id`
/// with cycle protection (`MAX_LINEAGE_HOPS`).
fn cluster_root_key(graph: &ContentGraph, entry: &Entry) -> String {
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
/// - `!seo_noindex`
/// - Valid non-empty `uri`
/// - No external/different `seo_canonical` override
fn is_entry_indexable_for_cluster(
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
    if entry_is_seo_noindex(entry) {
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

fn build_eligible_clusters(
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

fn collect_eligible_cluster_members(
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

fn build_hreflang_links(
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

// =============================================================================
// URL, Field, Description, Image, Breadcrumb, and Author Helpers
// =============================================================================

/// Extracts the site's origin URL without trailing slash or duplicate `url_prefix` suffix.
pub(crate) fn site_origin(site: &SiteConfig) -> String {
    let trimmed = site.url.trim().trim_end_matches('/');
    let prefix = normalize_uri(&site.url_prefix);
    if prefix != "/"
        && let Some(stripped) = trimmed.strip_suffix(&prefix)
        && stripped.contains("://")
    {
        return stripped.trim_end_matches('/').to_owned();
    }
    trimmed.to_owned()
}

/// Joins a site's canonical URL + `url_prefix` + site-local path into an absolute URL without
/// double slashes or double prefixes.
pub(crate) fn join_site_page_url(site: &SiteConfig, raw_local_path: &str) -> String {
    let origin = site_origin(site);
    let local_path = normalize_request_path(raw_local_path);
    let prefix = normalize_uri(&site.url_prefix);

    let full_path = if prefix == "/"
        || local_path == prefix
        || local_path.starts_with(&format!("{prefix}/"))
    {
        local_path
    } else {
        prefix_site_url(&prefix, &local_path)
    };

    if origin.is_empty() {
        full_path
    } else {
        format!("{origin}{full_path}")
    }
}

/// Joins a root-mounted asset URL (`/img/og/...`) with the site origin, leaving already-absolute
/// `http://` / `https://` URLs untouched.
fn join_site_asset_url(site: &SiteConfig, raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(abs) = validate_http_url(trimmed) {
        return Some(abs);
    }
    // Reject protocol-relative and dangerous schemes.
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with("//")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return None;
    }
    let origin = site_origin(site);
    if origin.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        Some(format!("{origin}{trimmed}"))
    } else {
        Some(format!("{origin}/{trimmed}"))
    }
}

/// Validates that `raw` is a safe absolute `http://` or `https://` URL with a non-empty host
/// and no whitespace or control characters.
fn validate_http_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let rest = trimmed
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|_| &trimmed[8..])
        .or_else(|| {
            trimmed
                .get(..7)
                .filter(|s| s.eq_ignore_ascii_case("http://"))
                .map(|_| &trimmed[7..])
        })?;

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.starts_with('.') || authority.contains('@') {
        return None;
    }
    Some(trimmed.to_owned())
}

fn collection_allows_site(col: &CollectionConfig, site_handle: &str) -> bool {
    col.sites.is_empty() || col.sites.iter().any(|s| s == site_handle)
}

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

fn entry_is_seo_noindex(entry: &Entry) -> bool {
    matches!(entry.data.get("seo_noindex"), Some(FieldValue::Bool(true)))
}

fn entry_seo_canonical(entry: &Entry) -> Option<String> {
    match entry.data.get("seo_canonical") {
        Some(FieldValue::String(raw)) => validate_http_url(raw),
        _ => None,
    }
}

fn resolve_entry_title(graph: &ContentGraph, entry: &Entry) -> Option<String> {
    if let Some(FieldValue::String(s)) = entry.data.get("title")
        && let Some(clean) = non_empty_trimmed(Some(s.as_str()))
    {
        return Some(clean.to_owned());
    }
    if let FieldValue::String(s) = graph.resolve_entry_field(entry, "title")
        && let Some(clean) = non_empty_trimmed(Some(s.as_str()))
    {
        return Some(clean.to_owned());
    }
    None
}

fn resolve_entry_title_from_sources(
    graph: Option<&ContentGraph>,
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
) -> Option<String> {
    if let (Some(g), Some(e)) = (graph, entry)
        && let Some(t) = resolve_entry_title(g, e)
    {
        return Some(t);
    }
    if let Some(e) = entry
        && let Some(FieldValue::String(s)) = e.data.get("title")
        && let Some(clean) = non_empty_trimmed(Some(s.as_str()))
    {
        return Some(clean.to_owned());
    }
    if let Some(ev) = state_entry
        && let Some(t) = get_string_attr(ev, "title")
    {
        return Some(t);
    }
    entry
        .map(|e| e.slug.clone())
        .or_else(|| state_entry.and_then(|ev| get_string_attr(ev, "slug")))
}

fn resolve_entry_seo_string(
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
    field: &str,
) -> Option<String> {
    if let Some(e) = entry
        && let Some(FieldValue::String(s)) = e.data.get(field)
        && let Some(clean) = non_empty_trimmed(Some(s.as_str()))
    {
        return Some(clean.to_owned());
    }
    state_entry.and_then(|ev| get_string_attr(ev, field))
}

#[allow(clippy::too_many_arguments)]
fn resolve_description(
    kw_description: Option<&str>,
    graph: Option<&ContentGraph>,
    site_handle: &str,
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
    state_term: Option<&Value>,
    state_globals: Option<&Value>,
    state: &State<'_, '_>,
) -> Option<String> {
    // 1. Explicit kwarg override
    if let Some(desc) = non_empty_trimmed(kw_description) {
        return Some(collapse_whitespace(&strip_html_tags(desc)));
    }

    // 2. Entry `seo_description`
    if let Some(desc) = resolve_entry_seo_string(entry, state_entry, "seo_description") {
        let clean = collapse_whitespace(&strip_html_tags(&desc));
        if !clean.is_empty() {
            return Some(clean);
        }
    }

    // 3. Entry `excerpt` (explicit field on entry)
    if let Some(e) = entry {
        if let Some(FieldValue::String(raw)) = e.data.get("excerpt") {
            let clean = collapse_whitespace(&strip_html_tags(raw));
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        if let Some(g) = graph
            && let FieldValue::String(raw) = g.resolve_entry_field(e, "excerpt")
        {
            let clean = collapse_whitespace(&strip_html_tags(&raw));
            if !clean.is_empty() {
                return Some(clean);
            }
        }

        // 4. Stripped plain-text first 160 chars of `body_markdown`
        let body_md = graph
            .and_then(|g| g.resolve_entry_body_markdown(e))
            .or(e.body_markdown.as_deref());
        if let Some(md) = body_md {
            let summary = markdown_to_meta_description(md, MAX_DESCRIPTION_CHARS);
            if !summary.is_empty() {
                return Some(summary);
            }
        }
    } else if let Some(ev) = state_entry {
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
    if let Some(tv) = state_term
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
    if let Some(desc) = lookup_seo_global_str(graph, site_handle, state_globals, "default_description") {
        let clean = collapse_whitespace(&strip_html_tags(&desc));
        if !clean.is_empty() {
            return Some(clean);
        }
    }

    // 7. `site.description` (from state or `globals.site.description`)
    if let Some(site_val) = lookup_defined(state, "site")
        && let Some(desc) = get_string_attr(&site_val, "description")
    {
        let clean = collapse_whitespace(&strip_html_tags(&desc));
        if !clean.is_empty() {
            return Some(clean);
        }
    }
    if let Some(g) = graph
        && let Some(desc) = lookup_global_string(g, site_handle, "site", "description")
    {
        let clean = collapse_whitespace(&strip_html_tags(&desc));
        if !clean.is_empty() {
            return Some(clean);
        }
    }

    None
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
        let rendered = render_markdown(md);
        let mut clean = collapse_whitespace(&strip_html_tags(&rendered.plain_text));
        if clean.is_empty() {
            clean = collapse_whitespace(&strip_html_tags(&rendered.html));
        }
        if !clean.is_empty() {
            return clean;
        }
    }
    resolve_entry_title(graph, entry).unwrap_or_else(|| entry.slug.clone())
}

#[allow(clippy::too_many_arguments)]
fn resolve_seo_image(
    kw_image: Option<&Value>,
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
    state_globals: Option<&Value>,
    media_resolver: &dyn MediaUrlResolver,
    fallback_alt: &str,
) -> Option<ResolvedSeoImage> {
    let mut candidates: Vec<(String, Option<String>)> = Vec::new();

    // 1. Explicit kwarg
    if let Some(v) = kw_image
        && let Some(c) = extract_image_candidate_from_value(v)
    {
        candidates.push(c);
    }

    // 2. Entry fields: `seo_image` -> `featured_image` -> `image`
    for field in ["seo_image", "featured_image", "image"] {
        if let Some(e) = entry {
            if let Some(fv) = e.data.get(field)
                && let Some(c) = extract_image_candidate_from_field_value(fv)
            {
                candidates.push(c);
            } else if let Some(g) = graph {
                let resolved = g.resolve_entry_field(e, field);
                if let Some(c) = extract_image_candidate_from_field_value(&resolved) {
                    candidates.push(c);
                }
            }
        }
        if let Some(ev) = state_entry
            && let Ok(val) = ev.get_attr(field)
            && let Some(c) = extract_image_candidate_from_value(&val)
        {
            candidates.push(c);
        }
    }

    // 3. Global fallback: `globals.seo.default_og_image`
    if let Some(g) = graph
        && let Some(fv) = lookup_global_field(g, &site.handle, "seo", "default_og_image")
        && let Some(c) = extract_image_candidate_from_field_value(&fv)
    {
        candidates.push(c);
    }
    if let Some(gv) = state_globals
        && let Ok(seo_ns) = gv.get_attr("seo")
        && let Ok(val) = seo_ns.get_attr("default_og_image")
        && let Some(c) = extract_image_candidate_from_value(&val)
    {
        candidates.push(c);
    }

    for (raw_path, inline_alt) in candidates {
        if let Some(resolved) =
            resolve_single_og_image(&raw_path, inline_alt, site, media_resolver, fallback_alt)
        {
            return Some(resolved);
        }
    }

    None
}

fn resolve_single_og_image(
    raw_path: &str,
    inline_alt: Option<String>,
    site: &SiteConfig,
    media_resolver: &dyn MediaUrlResolver,
    fallback_alt: &str,
) -> Option<ResolvedSeoImage> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Reject dangerous schemes outright.
    let lower = trimmed.to_ascii_lowercase();
    if trimmed.starts_with("//")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return None;
    }

    // Already an absolute `http(s)://` URL: emit directly without double-prefixing.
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

    // Local asset path: route through `media_resolver` with `preset: Some("og")`.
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
        .and_then(|m| m.alt)
        .and_then(|s| non_empty_trimmed(Some(&s)).map(str::to_owned));

    let alt = inline_alt
        .and_then(|s| non_empty_trimmed(Some(&s)).map(str::to_owned))
        .or(sidecar_alt)
        .unwrap_or_else(|| fallback_alt.to_owned());

    let (width, height) = media_resolver
        .preset_dimensions("og")
        .map_or((Some(DEFAULT_OG_WIDTH), Some(DEFAULT_OG_HEIGHT)), |(w, h)| {
            (w.or(Some(DEFAULT_OG_WIDTH)), h.or(Some(DEFAULT_OG_HEIGHT)))
        });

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
                    FieldValue::String(s) => non_empty_trimmed(Some(s.as_str())).map(str::to_owned),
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

fn resolve_org_logo_url(
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    state_globals: Option<&Value>,
    media_resolver: &dyn MediaUrlResolver,
) -> Option<String> {
    let raw = lookup_seo_global_str(graph, &site.handle, state_globals, "organization_logo")
        .or_else(|| {
            graph.and_then(|g| lookup_global_string(g, &site.handle, "site", "logo"))
        })
        .or_else(|| {
            state_globals
                .and_then(|gv| gv.get_attr("site").ok())
                .and_then(|sv| get_string_attr(&sv, "logo"))
        })?;

    if let Some(abs) = validate_http_url(&raw) {
        return Some(abs);
    }

    let req = ImageTransformRequest {
        preset: Some("og".to_owned()),
        ..ImageTransformRequest::default()
    };
    let resolved = media_resolver.resolve_url(&raw, &req);
    if resolved.is_empty() {
        return None;
    }
    join_site_asset_url(site, &resolved)
}

fn resolve_org_same_as(
    graph: Option<&ContentGraph>,
    site_handle: &str,
    state_globals: Option<&Value>,
) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(g) = graph
        && let Some(FieldValue::List(items)) = lookup_global_field(g, site_handle, "seo", "same_as")
    {
        for item in items {
            if let FieldValue::String(s) = item
                && let Some(valid) = validate_http_url(&s)
            {
                urls.push(valid);
            }
        }
        return urls;
    }

    if let Some(gv) = state_globals
        && let Ok(seo_ns) = gv.get_attr("seo")
        && let Ok(list) = seo_ns.get_attr("same_as")
        && let Ok(iter) = list.try_iter()
    {
        for item in iter {
            if let Some(s) = item.as_str()
                && let Some(valid) = validate_http_url(s)
            {
                urls.push(valid);
            }
        }
    }
    urls
}

#[allow(clippy::too_many_arguments)]
fn build_breadcrumbs(
    page_kind: PageKind,
    site: &SiteConfig,
    state_ancestors: Option<&Value>,
    collection_title: Option<&str>,
    collection_route: Option<&str>,
    taxonomy_title: Option<&str>,
    taxonomy_handle: Option<&str>,
    taxonomy_route: Option<&str>,
    term_title: Option<&str>,
    current_label: &str,
) -> Vec<BreadcrumbItem> {
    if matches!(page_kind, PageKind::Homepage | PageKind::Error) {
        return Vec::new();
    }

    let mut crumbs = vec![BreadcrumbItem {
        name: "Home".to_owned(),
        url: Some(join_site_page_url(site, "/")),
    }];

    match page_kind {
        PageKind::DatedEntry | PageKind::InnerPage => {
            let mut added_ancestors = false;
            if let Some(anc_val) = state_ancestors
                && anc_val.kind() == ValueKind::Seq
                && let Ok(iter) = anc_val.try_iter()
            {
                for anc in iter {
                    let anc_title = get_string_attr(&anc, "title")
                        .or_else(|| get_string_attr(&anc, "slug"));
                    let anc_uri = get_string_attr(&anc, "uri");
                    if let Some(name) = anc_title {
                        if anc_uri.as_deref().map(normalize_uri).as_deref() == Some("/") {
                            continue;
                        }
                        crumbs.push(BreadcrumbItem {
                            name,
                            url: anc_uri.map(|u| join_site_page_url(site, &u)),
                        });
                        added_ancestors = true;
                    }
                }
            }

            if !added_ancestors
                && let (Some(col_title), Some(route)) = (collection_title, collection_route)
                && let Some(archive_path) = static_prefix_before_placeholder(route)
            {
                crumbs.push(BreadcrumbItem {
                    name: col_title.to_owned(),
                    url: Some(join_site_page_url(site, &archive_path)),
                });
            }

            crumbs.push(BreadcrumbItem {
                name: current_label.to_owned(),
                url: None,
            });
        }
        PageKind::CollectionArchive => {
            crumbs.push(BreadcrumbItem {
                name: collection_title.unwrap_or(current_label).to_owned(),
                url: None,
            });
        }
        PageKind::TaxonomyIndex => {
            crumbs.push(BreadcrumbItem {
                name: taxonomy_title.unwrap_or(current_label).to_owned(),
                url: None,
            });
        }
        PageKind::TaxonomyTerm => {
            if let Some(tax_title) = taxonomy_title {
                let tax_index_path = taxonomy_route
                    .and_then(|r| {
                        let expanded = taxonomy_handle
                            .map_or_else(|| r.to_owned(), |h| r.replace("{taxonomy}", h));
                        static_prefix_before_placeholder(&expanded)
                    })
                    .or_else(|| taxonomy_handle.map(|h| format!("/{h}")));
                crumbs.push(BreadcrumbItem {
                    name: tax_title.to_owned(),
                    url: tax_index_path.map(|p| join_site_page_url(site, &p)),
                });
            }
            crumbs.push(BreadcrumbItem {
                name: term_title.unwrap_or(current_label).to_owned(),
                url: None,
            });
        }
        PageKind::Homepage | PageKind::Error => {}
    }

    crumbs
}

fn resolve_entry_author(
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
) -> Option<AuthorInfo> {
    if let Some(ev) = state_entry
        && let Ok(author_val) = ev.get_attr("author")
        && let Some(info) = extract_author_from_value(&author_val, graph, site)
    {
        return Some(info);
    }

    if let Some(e) = entry {
        let fv = e.data.get("author").cloned().or_else(|| {
            graph.map(|g| g.resolve_entry_field(e, "author"))
        });
        if let Some(val) = fv
            && let Some(info) = extract_author_from_field_value(&val, graph, site)
        {
            return Some(info);
        }
    }

    None
}

fn extract_author_from_value(
    val: &Value,
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
) -> Option<AuthorInfo> {
    if val.is_undefined() || val.is_none() {
        return None;
    }
    if val.kind() == ValueKind::Seq {
        for item in val.try_iter().ok()? {
            if let Some(found) = extract_author_from_value(&item, graph, site) {
                return Some(found);
            }
        }
        return None;
    }
    if let Some(s) = val.as_str() {
        return resolve_author_string(s, graph, site);
    }
    if val.kind() == ValueKind::Map {
        let name = get_string_attr(val, "name").or_else(|| get_string_attr(val, "title"))?;
        let url = get_string_attr(val, "url")
            .and_then(|u| validate_http_url(&u).or_else(|| Some(join_site_page_url(site, &u))))
            .or_else(|| get_string_attr(val, "uri").map(|u| join_site_page_url(site, &u)));
        return Some(AuthorInfo { name, url });
    }
    None
}

fn extract_author_from_field_value(
    fv: &FieldValue,
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
) -> Option<AuthorInfo> {
    match fv {
        FieldValue::String(s) => resolve_author_string(s, graph, site),
        FieldValue::List(items) => items
            .iter()
            .find_map(|item| extract_author_from_field_value(item, graph, site)),
        FieldValue::Map(map) => {
            let name = map
                .get("name")
                .or_else(|| map.get("title"))
                .and_then(|v| match v {
                    FieldValue::String(s) => non_empty_trimmed(Some(s.as_str())).map(str::to_owned),
                    _ => None,
                })?;
            let url = map
                .get("url")
                .or_else(|| map.get("uri"))
                .and_then(|v| match v {
                    FieldValue::String(s) => non_empty_trimmed(Some(s.as_str())).map(|u| {
                        validate_http_url(u).unwrap_or_else(|| join_site_page_url(site, u))
                    }),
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
) -> Option<AuthorInfo> {
    let trimmed = non_empty_trimmed(Some(raw))?;
    if let Some(g) = graph
        && let Some(author_entry) = g.entry(trimmed)
    {
        let name = resolve_entry_title(g, author_entry)
            .unwrap_or_else(|| author_entry.slug.clone());
        let url = author_entry
            .uri
            .as_deref()
            .map(|uri| join_site_page_url(site, uri));
        return Some(AuthorInfo { name, url });
    }
    Some(AuthorInfo {
        name: trimmed.to_owned(),
        url: None,
    })
}

fn resolve_article_schema_type(
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
) -> &'static str {
    let raw = resolve_entry_seo_string(entry, state_entry, "seo_schema_type");
    match raw.as_deref() {
        Some("Article") => "Article",
        Some("NewsArticle") => "NewsArticle",
        _ => "BlogPosting",
    }
}

fn resolve_article_tags(
    graph: Option<&ContentGraph>,
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    if let Some(e) = entry {
        let fv = e
            .data
            .get("tags")
            .cloned()
            .or_else(|| graph.map(|g| g.resolve_entry_field(e, "tags")));
        if let Some(FieldValue::List(items)) = fv {
            for item in items {
                if let FieldValue::String(raw) = item
                    && let Some(clean) = non_empty_trimmed(Some(&raw))
                {
                    let label = graph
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

    if let Some(ev) = state_entry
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
        if let Some(u) = get_string_attr(&site_val, "url") {
            site.url = u;
        }
        if let Some(p) = get_string_attr(&site_val, "url_prefix") {
            site.url_prefix = p;
        }
    }

    site
}

fn resolve_local_path(
    entry: Option<&Entry>,
    state_entry: Option<&Value>,
    state_term: Option<&Value>,
    state_request: Option<&Value>,
    scope: Option<&RenderScope>,
) -> String {
    if let Some(uri) = entry.and_then(|e| e.uri.as_deref())
        && !uri.trim().is_empty()
    {
        return normalize_request_path(uri);
    }
    if let Some(uri) = state_entry.and_then(|ev| get_string_attr(ev, "uri")) {
        return normalize_request_path(&uri);
    }
    if let Some(uri) = state_term.and_then(|tv| get_string_attr(tv, "uri")) {
        return normalize_request_path(&uri);
    }
    if let Some(mp) = state_request.and_then(|rv| get_string_attr(rv, "matched_path")) {
        return normalize_request_path(&mp);
    }
    if let Some(sc) = scope
        && !sc.current_path.trim().is_empty()
    {
        return normalize_request_path(&sc.current_path);
    }
    if let Some(p) = state_request.and_then(|rv| get_string_attr(rv, "path")) {
        return normalize_request_path(&p);
    }
    "/".to_owned()
}

fn lookup_global_field(
    graph: &ContentGraph,
    site_handle: &str,
    global_handle: &str,
    field_handle: &str,
) -> Option<FieldValue> {
    let site_chain = graph.resolve_site_fallback_chain(site_handle);
    for candidate_site in &site_chain {
        if let Some(global_set) = graph
            .globals
            .get(&(candidate_site.clone(), global_handle.to_owned()))
            && let Some(val) = global_set.data.get(field_handle)
            && !matches!(val, FieldValue::Null)
        {
            return Some(val.clone());
        }
    }
    None
}

fn lookup_global_string(
    graph: &ContentGraph,
    site_handle: &str,
    global_handle: &str,
    field_handle: &str,
) -> Option<String> {
    match lookup_global_field(graph, site_handle, global_handle, field_handle) {
        Some(FieldValue::String(s)) => non_empty_trimmed(Some(&s)).map(str::to_owned),
        _ => None,
    }
}

fn lookup_seo_global_str(
    graph: Option<&ContentGraph>,
    site_handle: &str,
    state_globals: Option<&Value>,
    field_handle: &str,
) -> Option<String> {
    if let Some(g) = graph
        && let Some(val) = lookup_global_string(g, site_handle, "seo", field_handle)
    {
        return Some(val);
    }
    state_globals
        .and_then(|gv| gv.get_attr("seo").ok())
        .and_then(|seo_ns| get_string_attr(&seo_ns, field_handle))
}

// =============================================================================
// Plain-Text & Escaping Utilities
// =============================================================================

fn markdown_to_meta_description(md: &str, max_chars: usize) -> String {
    if md.trim().is_empty() {
        return String::new();
    }
    let rendered = render_markdown(md);
    let mut plain = collapse_whitespace(&strip_html_tags(&rendered.plain_text));
    if plain.is_empty() {
        plain = collapse_whitespace(&strip_html_tags(&rendered.html));
    }
    truncate_at_word_boundary(&plain, max_chars)
}

fn strip_html_tags(input: &str) -> String {
    if !input.contains('<') {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => {
                in_tag = false;
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (idx, word) in input.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn truncate_at_word_boundary(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let budget = max_chars.saturating_sub(3);
    if budget == 0 {
        return String::new();
    }
    let prefix: String = text.chars().take(budget).collect();
    let trimmed = if let Some(last_space) = prefix.rfind(' ') {
        if last_space > 0 {
            &prefix[..last_space]
        } else {
            prefix.as_str()
        }
    } else {
        prefix.as_str()
    };
    let clean = trimmed.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
    format!("{clean}...")
}

fn push_meta_name(out: &mut String, name: &str, content: &str) {
    out.push_str("<meta name=\"");
    push_escaped_html(out, name);
    out.push_str("\" content=\"");
    push_escaped_html(out, content);
    out.push_str("\">\n");
}

fn push_meta_property(out: &mut String, property: &str, content: &str) {
    out.push_str("<meta property=\"");
    push_escaped_html(out, property);
    out.push_str("\" content=\"");
    push_escaped_html(out, content);
    out.push_str("\">\n");
}

fn push_escaped_html(out: &mut String, raw: &str) {
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
}

fn push_escaped_xml(out: &mut String, raw: &str) {
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if is_valid_xml_char(c) => out.push(c),
            _ => {}
        }
    }
}

const fn is_valid_xml_char(c: char) -> bool {
    matches!(
        c as u32,
        0x9 | 0xA | 0xD | 0x20..=0xD7FF | 0xE000..=0xFFFD | 0x10000..=0x10FFFF
    )
}

fn lookup_defined(state: &State<'_, '_>, key: &str) -> Option<Value> {
    let val = state.lookup(key)?;
    if val.is_undefined() || val.is_none() {
        None
    } else {
        Some(val)
    }
}

fn get_string_attr(val: &Value, attr: &str) -> Option<String> {
    let v = val.get_attr(attr).ok()?;
    if v.is_undefined() || v.is_none() {
        return None;
    }
    let s = v.as_str()?;
    non_empty_trimmed(Some(s)).map(str::to_owned)
}

fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chrono::TimeZone;
    use tempfile::TempDir;

    use super::*;
    use crate::cascade::{CascadeRequest, DataCascade};
    use crate::engine::{TemplateEngine, TemplateEngineConfig};
    use crate::filters::ResolvedImageMeta;
    use crate::router::SiteRouter;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    struct MockMetaResolver;

    impl MediaUrlResolver for MockMetaResolver {
        fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
            crate::filters::DefaultMediaUrlResolver.resolve_url(asset_path, request)
        }

        fn resolve_metadata(&self, asset_path: &str) -> Option<ResolvedImageMeta> {
            if asset_path.contains("hero.jpg") {
                Some(ResolvedImageMeta {
                    width: Some(1920),
                    height: Some(1080),
                    alt: Some("Diagram of linear sRGB image pipeline".to_owned()),
                    focal_point: Some([0.5, 0.5]),
                })
            } else {
                None
            }
        }

        fn preset_dimensions(&self, preset: &str) -> Option<(Option<u32>, Option<u32>)> {
            if preset == "og" {
                Some((Some(1200), Some(630)))
            } else {
                None
            }
        }
    }

    fn extract_json_ld(html: &str) -> JsonValue {
        let start_tag = "<script type=\"application/ld+json\">";
        let end_tag = "</script>";
        let start = html
            .find(start_tag)
            .expect("expected JSON-LD <script> tag")
            + start_tag.len();
        let end = html[start..]
            .find(end_tag)
            .expect("expected closing </script> tag")
            + start;
        let json_str = &html[start..end];
        serde_json::from_str(json_str).expect("JSON-LD must be valid JSON")
    }

    fn fixed_now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap()
    }

    async fn build_single_site_fixture(dir: &TempDir) -> (Arc<ContentGraph>, TemplateEngine) {
        let config_yaml = r#"
brand:
  name: Stoke Journal
  cp_prefix: /admin
sites:
  - handle: default
    name: Stoke Journal
    locale: en-US
    url_prefix: /
    url: https://example.com
    default: true
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        write_file(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ndated: false\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndated: true\ntaxonomies:\n  - tags\n",
        );
        write_file(
            dir.path(),
            "content/collections/authors/collection.yaml",
            "title: Authors\nroute: /authors/{slug}\ndated: false\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            dir.path(),
            "content/taxonomies/tags/rust.yaml",
            "id: tag-rust\nslug: rust\ntitle: Rust\n",
        );
        write_file(
            dir.path(),
            "content/globals/seo.yaml",
            "default_description: Fast, flat-file publishing built in Rust.\ndefault_og_image: brand/default-og.jpg\n",
        );
        write_file(
            dir.path(),
            "content/collections/authors/ada.md",
            "---\nid: author-ada\nslug: ada\ntitle: Ada Lovelace\nstatus: published\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/home.md",
            "---\nid: page-home\nslug: home\ntitle: Stoke Journal\nstatus: published\nupdated_at: 2026-12-07T14:30:00Z\n---\n",
        );
        write_file(
            dir.path(),
            "content/collections/pages/about.md",
            "---\nid: page-about\nslug: about\ntitle: About Us\nstatus: published\nupdated_at: 2026-12-07T14:30:00Z\n---\nWe build **fast** flat-file publishing tools in pure Rust for independent teams.\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-01.pure-rust-images.md",
            r#"---
id: art-1
slug: pure-rust-images
title: Pure-Rust Image Pipelines
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-07T14:30:00Z
featured_image: articles/hero.jpg
author: author-ada
tags:
  - rust
---
Color-correct linear resizing and AVIF/WebP delivery without C FFI.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-05.draft-post.md",
            r#"---
id: art-draft
slug: draft-post
title: Secret Draft
status: draft
published_at: 2026-12-05T09:00:00Z
updated_at: 2026-12-05T09:00:00Z
---
Draft content should never be indexed.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-20.future-post.md",
            r#"---
id: art-future
slug: future-post
title: Scheduled Future Post
status: published
published_at: 2026-12-20T09:00:00Z
updated_at: 2026-12-05T09:00:00Z
---
Future content should not be indexed yet.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-02.hidden-post.md",
            r#"---
id: art-noindex
slug: hidden-post
title: Hidden Post
status: published
published_at: 2026-12-02T09:00:00Z
updated_at: 2026-12-02T09:00:00Z
seo_noindex: true
---
Noindex post.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/2026-12-03.syndicated.md",
            r#"---
id: art-syndicated
slug: syndicated
title: Syndicated Article
status: published
published_at: 2026-12-03T09:00:00Z
updated_at: 2026-12-03T09:00:00Z
seo_title: Custom SEO Title
seo_description: Custom SEO description override.
seo_canonical: https://partner.example.org/original-post
---
Body text.
"#,
        );

        let mut graph = ContentGraph::build(dir.path(), config).await.unwrap();
        // Map `home` entry to `/` as a typical homepage entry.
        if let Some(home_arc) = graph.entries_by_id.get_mut("page-home") {
            Arc::make_mut(home_arc).uri = Some("/".to_owned());
        }
        graph
            .entries_by_uri
            .insert(("default".to_owned(), "/".to_owned()), "page-home".to_owned());

        write_file(dir.path(), "templates/head.html", "{{ seo_head() }}");
        write_file(
            dir.path(),
            "templates/head_override.html",
            "{{ seo_head(title='Override Title', description='Override Desc', noindex=true) }}",
        );

        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default().with_media_resolver(Arc::new(MockMetaResolver)),
        )
        .unwrap();

        (Arc::new(graph), engine)
    }

    async fn build_multi_site_fixture(dir: &TempDir) -> (Arc<ContentGraph>, TemplateEngine) {
        let config_yaml = r#"
sites:
  - handle: en
    name: Stoke Journal
    locale: en_us
    url_prefix: /
    url: https://example.com
    default: true
  - handle: fr
    name: Journal Stoke
    locale: fr_fr
    url_prefix: /fr
    url: https://example.com
    fallback_site: en
  - handle: de
    name: Stoke Magazin
    locale: de
    url_prefix: /
    url: https://de.example.com
    fallback_site: en
"#;
        let config = StokeConfig::load_from_str(config_yaml).unwrap();

        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndated: true\nsites:\n  - en\n  - fr\n  - de\n",
        );
        write_file(
            dir.path(),
            "content/collections/articles/en/2026-12-01.rust-seo.md",
            r#"---
id: art-en
slug: rust-seo
title: Rust SEO Guide
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-07T14:30:00Z
---
English guide.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/fr/2026-12-01.guide-seo-rust.md",
            r#"---
id: art-fr
origin_id: art-en
slug: guide-seo-rust
title: Guide SEO Rust
status: published
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-08T10:00:00Z
---
Guide français.
"#,
        );
        write_file(
            dir.path(),
            "content/collections/articles/de/2026-12-01.rust-seo-de.md",
            r#"---
id: art-de
origin_id: art-en
slug: rust-seo-de
title: Rust SEO Leitfaden
status: draft
published_at: 2026-12-01T09:00:00Z
updated_at: 2026-12-08T10:00:00Z
---
German draft must be excluded from hreflang and sitemap.
"#,
        );

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        write_file(dir.path(), "templates/head.html", "{{ seo_head() }}");
        let engine = TemplateEngine::with_config(
            dir.path().join("templates"),
            TemplateEngineConfig::default().with_media_resolver(Arc::new(MockMetaResolver)),
        )
        .unwrap();

        (Arc::new(graph), engine)
    }

    #[test]
    fn serialize_json_ld_safe_neutralizes_script_breakout_and_comment_injection() {
        let payload = json!({
            "headline": "Hello </script><script>alert(1)</script> <!-- comment --> & \u{2028}\u{2029}"
        });
        let safe = serialize_json_ld_safe(&payload).unwrap();
        assert!(!safe.contains("</script>"));
        assert!(!safe.contains("<!--"));
        assert!(!safe.contains('<'));
        assert!(!safe.contains('>'));
        assert!(!safe.contains('&'));
        assert!(!safe.contains('\u{2028}'));
        assert!(!safe.contains('\u{2029}'));
        assert!(safe.contains("\\u003c/script\\u003e"));
        assert!(safe.contains("\\u003c!--"));
        assert!(safe.contains("\\u0026"));
        assert!(safe.contains("\\u2028"));
        assert!(safe.contains("\\u2029"));

        // Must round-trip back to the exact original string through any RFC 8259 JSON parser.
        let decoded: JsonValue = serde_json::from_str(&safe).unwrap();
        assert_eq!(decoded, payload);
    }

    #[test]
    fn bcp47_and_og_locale_normalization_handles_underscores_and_scripts() {
        assert_eq!(normalize_bcp47_locale("en_us"), "en-US");
        assert_eq!(normalize_bcp47_locale("EN-gb"), "en-GB");
        assert_eq!(normalize_bcp47_locale("fr"), "fr");
        assert_eq!(normalize_bcp47_locale("zh_hans_cn"), "zh-Hans-CN");
        assert_eq!(format_og_locale("en-US"), "en_US");
        assert_eq!(format_og_locale("fr"), "fr");
    }

    #[tokio::test]
    async fn dated_entry_emits_full_og_twitter_rss_and_2026_blogposting_json_ld() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(
            &graph,
            "example.com",
            "/articles/pure-rust-images",
            false,
            now,
        );
        let req = CascadeRequest::from_uri("example.com", "/articles/pure-rust-images?utm_source=x");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let scope = RenderScope::new(Arc::clone(&graph), "default", "/articles/pure-rust-images")
            .with_now(now);

        let html = engine
            .render_with_graph("head.html", cascade.to_minijinja_value(), scope)
            .unwrap();

        // Title, description, canonical (query params stripped), NO robots noindex, NO hreflang (single site)
        assert!(html.contains("<title>Pure-Rust Image Pipelines — Stoke Journal</title>"));
        assert!(html.contains(
            "<meta name=\"description\" content=\"Color-correct linear resizing and AVIF/WebP delivery without C FFI.\">"
        ));
        assert!(html.contains(
            "<link rel=\"canonical\" href=\"https://example.com/articles/pure-rust-images\">"
        ));
        assert!(!html.contains("noindex"));
        assert!(!html.contains("hreflang"));

        // Open Graph + og:image 1200x630 JPEG + article metadata
        assert!(html.contains("<meta property=\"og:site_name\" content=\"Stoke Journal\">"));
        assert!(html.contains("<meta property=\"og:locale\" content=\"en_US\">"));
        assert!(html.contains("<meta property=\"og:type\" content=\"article\">"));
        assert!(html.contains(
            "<meta property=\"og:image\" content=\"https://example.com/img/og/articles/hero.jpg\">"
        ));
        assert!(html.contains("<meta property=\"og:image:type\" content=\"image/jpeg\">"));
        assert!(html.contains("<meta property=\"og:image:width\" content=\"1200\">"));
        assert!(html.contains("<meta property=\"og:image:height\" content=\"630\">"));
        assert!(html.contains(
            "<meta property=\"og:image:alt\" content=\"Diagram of linear sRGB image pipeline\">"
        ));
        assert!(html.contains(
            "<meta property=\"article:published_time\" content=\"2026-12-01T09:00:00Z\">"
        ));
        assert!(html.contains(
            "<meta property=\"article:modified_time\" content=\"2026-12-07T14:30:00Z\">"
        ));
        assert!(html.contains("<meta property=\"article:tag\" content=\"Rust\">"));

        // Twitter summary_large_image
        assert!(html.contains("<meta name=\"twitter:card\" content=\"summary_large_image\">"));
        assert!(html.contains(
            "<meta name=\"twitter:image\" content=\"https://example.com/img/og/articles/hero.jpg\">"
        ));

        // RSS autodiscovery (only dated collection `articles`, NOT `pages` or `authors`)
        assert!(html.contains(
            "<link rel=\"alternate\" type=\"application/rss+xml\" title=\"Stoke Journal — Articles\" href=\"https://example.com/rss/articles.xml\">"
        ));
        assert!(!html.contains("/rss/pages.xml"));

        // JSON-LD 2026 @graph validation
        let ld = extract_json_ld(&html);
        assert_eq!(ld["@context"], "https://schema.org");
        let graph_nodes = ld["@graph"].as_array().unwrap();
        let types: Vec<&str> = graph_nodes
            .iter()
            .filter_map(|n| n["@type"].as_str())
            .collect();
        assert_eq!(
            types,
            vec!["Organization", "WebSite", "BreadcrumbList", "WebPage", "BlogPosting"]
        );

        // Ensure zero deprecated 2023-2026 schema types or SearchAction
        let ld_raw = serde_json::to_string(&ld).unwrap();
        for forbidden in [
            "SearchAction",
            "potentialAction",
            "FAQPage",
            "HowTo",
            "SpecialAnnouncement",
            "ClaimReview",
            "CourseInfo",
            "BookActions",
            "EstimatedSalary",
            "LearningVideo",
            "VehicleListing",
            "PracticeProblems",
        ] {
            assert!(!ld_raw.contains(forbidden), "forbidden schema {forbidden} found");
        }

        let article_node = &graph_nodes[4];
        assert_eq!(article_node["headline"], "Pure-Rust Image Pipelines");
        assert_eq!(article_node["image"]["width"], 1200);
        assert_eq!(article_node["image"]["height"], 630);
        assert_eq!(article_node["author"]["name"], "Ada Lovelace");
        assert_eq!(article_node["author"]["url"], "https://example.com/authors/ada");
    }

    #[tokio::test]
    async fn homepage_omits_duplicate_site_suffix_and_emits_website_org_webpage() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/", false, now);
        let req = CascadeRequest::from_uri("example.com", "/");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let scope = RenderScope::new(Arc::clone(&graph), "default", "/").with_now(now);

        let html = engine
            .render_with_graph("head.html", cascade.to_minijinja_value(), scope)
            .unwrap();

        assert!(html.contains("<title>Stoke Journal</title>"));
        assert!(!html.contains("Stoke Journal — Stoke Journal"));
        assert!(html.contains("<meta property=\"og:type\" content=\"website\">"));

        let ld = extract_json_ld(&html);
        let types: Vec<&str> = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["@type"].as_str())
            .collect();
        assert_eq!(types, vec!["Organization", "WebSite", "WebPage"]);
    }

    #[tokio::test]
    async fn seo_fieldset_overrides_and_unsafe_canonical_rejection() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/articles/syndicated", false, now);
        let req = CascadeRequest::from_uri("example.com", "/articles/syndicated");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let scope = RenderScope::new(Arc::clone(&graph), "default", "/articles/syndicated").with_now(now);

        let html = engine
            .render_with_graph("head.html", cascade.to_minijinja_value(), scope)
            .unwrap();

        assert!(html.contains("<title>Custom SEO Title</title>"));
        assert!(html.contains("<meta property=\"og:title\" content=\"Custom SEO Title\">"));
        assert!(html.contains("<meta name=\"twitter:title\" content=\"Custom SEO Title\">"));
        assert!(html.contains("<meta name=\"description\" content=\"Custom SEO description override.\">"));
        assert!(html.contains(
            "<link rel=\"canonical\" href=\"https://partner.example.org/original-post\">"
        ));

        // Unsafe `javascript:` canonical passed via kwargs must be ignored, falling back to absolute self URL.
        write_file(
            dir.path(),
            "templates/unsafe_canon.html",
            "{{ seo_head(canonical='javascript:alert(1)') }}",
        );
        engine.reload().unwrap();
        let unsafe_html = engine
            .render_with_graph(
                "unsafe_canon.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    request => minijinja::context! { matched_path => "/safe-page" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/safe-page").with_now(now),
            )
            .unwrap();
        assert!(!unsafe_html.contains("javascript:"));
        assert!(unsafe_html.contains("<link rel=\"canonical\" href=\"https://example.com/safe-page\">"));
    }

    #[tokio::test]
    async fn draft_preview_noindex_future_and_error_pages_emit_robots_noindex() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        // 1. Draft entry rendered with include_drafts=true
        let draft_match = SiteRouter::resolve_at(&graph, "example.com", "/articles/draft-post", true, now);
        let req = CascadeRequest::from_uri("example.com", "/articles/draft-post");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &draft_match,
            &req,
            true,
            now,
        );
        let draft_html = engine
            .render_with_graph(
                "head.html",
                cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/articles/draft-post")
                    .with_include_drafts(true)
                    .with_now(now),
            )
            .unwrap();
        assert!(draft_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        // 2. Entry with `seo_noindex: true`
        let hidden_match = SiteRouter::resolve_at(&graph, "example.com", "/articles/hidden-post", false, now);
        let hidden_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &hidden_match,
            &CascadeRequest::from_uri("example.com", "/articles/hidden-post"),
            false,
            now,
        );
        let hidden_html = engine
            .render_with_graph(
                "head.html",
                hidden_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/articles/hidden-post").with_now(now),
            )
            .unwrap();
        assert!(hidden_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        // 3. Preview state (`is_preview: true`) and 404 error (`http_status: 404`)
        let preview_html = engine
            .render_template(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    is_preview => true,
                },
            )
            .unwrap();
        assert!(preview_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));

        let err_html = engine
            .render_template(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    http_status => 404,
                },
            )
            .unwrap();
        assert!(err_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
        assert!(!err_html.contains("application/ld+json"));

        // 4. Twitter card downgrades to `summary` when no image exists
        assert!(err_html.contains("<meta name=\"twitter:card\" content=\"summary\">"));
        assert!(!err_html.contains("og:image"));
    }

    #[tokio::test]
    async fn taxonomy_and_collection_archives_emit_collection_page_json_ld() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let resolved = SiteRouter::resolve_at(&graph, "example.com", "/tags/rust", false, now);
        let req = CascadeRequest::from_uri("example.com", "/tags/rust");
        let cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &resolved,
            &req,
            false,
            now,
        );
        let html = engine
            .render_with_graph(
                "head.html",
                cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "default", "/tags/rust").with_now(now),
            )
            .unwrap();

        assert!(html.contains("<title>Rust — Stoke Journal</title>"));
        let ld = extract_json_ld(&html);
        let types: Vec<&str> = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|n| n["@type"].as_str())
            .collect();
        assert_eq!(types, vec!["WebSite", "BreadcrumbList", "CollectionPage"]);
    }

    #[tokio::test]
    async fn multi_site_reciprocal_hreflang_and_sitemap_exclude_draft_siblings() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_multi_site_fixture(&dir).await;
        let now = fixed_now();

        // EN page: emits en-US, fr-FR, x-default (pointing to en), og:locale:alternate fr_FR, and excludes draft DE
        let en_match = SiteRouter::resolve_at(&graph, "example.com", "/articles/rust-seo", false, now);
        let en_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &en_match,
            &CascadeRequest::from_uri("example.com", "/articles/rust-seo"),
            false,
            now,
        );
        let en_html = engine
            .render_with_graph(
                "head.html",
                en_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "en", "/articles/rust-seo").with_now(now),
            )
            .unwrap();

        assert!(en_html.contains(
            "<link rel=\"alternate\" hreflang=\"en-US\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(en_html.contains(
            "<link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/guide-seo-rust\">"
        ));
        assert!(en_html.contains(
            "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(en_html.contains("<meta property=\"og:locale:alternate\" content=\"fr_FR\">"));
        assert!(!en_html.contains("de.example.com"));

        // FR page: exact reciprocal links back to EN + self FR + x-default EN
        let fr_match = SiteRouter::resolve_at(&graph, "example.com", "/fr/articles/guide-seo-rust", false, now);
        let fr_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &fr_match,
            &CascadeRequest::from_uri("example.com", "/fr/articles/guide-seo-rust"),
            false,
            now,
        );
        let fr_html = engine
            .render_with_graph(
                "head.html",
                fr_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "fr", "/articles/guide-seo-rust").with_now(now),
            )
            .unwrap();

        assert!(fr_html.contains(
            "<link rel=\"alternate\" hreflang=\"en-US\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(fr_html.contains(
            "<link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/guide-seo-rust\">"
        ));
        assert!(fr_html.contains(
            "<link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-seo\">"
        ));
        assert!(fr_html.contains("<meta property=\"og:locale:alternate\" content=\"en_US\">"));
        assert!(!fr_html.contains("de.example.com"));

        // Draft DE preview page: emits ZERO hreflang links + noindex
        let de_match = SiteRouter::resolve_at(&graph, "de.example.com", "/articles/rust-seo-de", true, now);
        let de_cascade = DataCascade::assemble_with_options(
            &stoke_core::augment::Augmenter::new(&graph),
            &de_match,
            &CascadeRequest::from_uri("de.example.com", "/articles/rust-seo-de"),
            true,
            now,
        );
        let de_html = engine
            .render_with_graph(
                "head.html",
                de_cascade.to_minijinja_value(),
                RenderScope::new(Arc::clone(&graph), "de", "/articles/rust-seo-de")
                    .with_include_drafts(true)
                    .with_now(now),
            )
            .unwrap();
        assert!(de_html.contains("<meta name=\"robots\" content=\"noindex, nofollow\">"));
        assert!(!de_html.contains("rel=\"alternate\" hreflang="));

        // Sitemap mirrors exact reciprocal xhtml:link alternates and omits draft DE
        let sitemap = generate_sitemap_xml(&graph, now);
        assert!(sitemap.contains("xmlns:xhtml=\"http://www.w3.org/1999/xhtml\""));
        assert!(sitemap.contains("<loc>https://example.com/articles/rust-seo</loc>"));
        assert!(sitemap.contains("<loc>https://example.com/fr/articles/guide-seo-rust</loc>"));
        assert!(sitemap.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"fr-FR\" href=\"https://example.com/fr/articles/guide-seo-rust\" />"
        ));
        assert!(sitemap.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"https://example.com/articles/rust-seo\" />"
        ));
        assert!(!sitemap.contains("rust-seo-de"));
        assert!(!sitemap.contains("<priority>"));
        assert!(!sitemap.contains("<changefreq>"));
    }

    #[tokio::test]
    async fn sitemap_robots_and_rss_generators_enforce_visibility_and_ordering() {
        let dir = TempDir::new().unwrap();
        let (graph, _) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        // Sitemap excludes draft, future, seo_noindex, and external seo_canonical
        let sitemap = generate_sitemap_xml(&graph, now);
        assert!(sitemap.contains("<loc>https://example.com/articles/pure-rust-images</loc>"));
        assert!(sitemap.contains("<loc>https://example.com/about</loc>"));
        assert!(!sitemap.contains("draft-post"));
        assert!(!sitemap.contains("future-post"));
        assert!(!sitemap.contains("hidden-post"));
        assert!(!sitemap.contains("syndicated"));
        assert!(!sitemap.contains("<priority>"));
        assert!(!sitemap.contains("<changefreq>"));
        assert!(!sitemap.contains("xhtml:link"));

        // Robots reflects custom `cp_prefix: /admin`
        let robots = generate_robots_txt(&graph.config);
        assert!(robots.contains("Disallow: /admin/\n"));
        assert!(robots.contains("Disallow: /api/\n"));
        assert!(robots.contains("Allow: /img/\n"));
        assert!(robots.contains("Sitemap: https://example.com/sitemap.xml\n"));

        // RSS returns None for non-dated or unknown collections
        assert!(generate_rss_xml(&graph, "pages", None, now).is_none());
        assert!(generate_rss_xml(&graph, "nonexistent", None, now).is_none());

        // RSS for dated `articles` includes published non-noindex items in published_at DESC order
        let rss = generate_rss_xml(&graph, "articles", None, now).unwrap();
        assert!(rss.contains("xmlns:atom=\"http://www.w3.org/2005/Atom\""));
        assert!(rss.contains(
            "<atom:link href=\"https://example.com/rss/articles.xml\" rel=\"self\" type=\"application/rss+xml\" />"
        ));
        assert!(rss.contains("<title>Syndicated Article</title>"));
        assert!(rss.contains("<title>Pure-Rust Image Pipelines</title>"));
        assert!(!rss.contains("Secret Draft"));
        assert!(!rss.contains("Scheduled Future Post"));
        assert!(!rss.contains("Hidden Post"));

        // Verify newest (`syndicated`, 2026-12-03) appears before older (`pure-rust-images`, 2026-12-01)
        let pos_new = rss.find("Syndicated Article").unwrap();
        let pos_old = rss.find("Pure-Rust Image Pipelines").unwrap();
        assert!(pos_new < pos_old);
    }

    #[tokio::test]
    async fn xss_in_entry_title_and_description_is_escaped_in_attrs_and_json_ld() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let malicious_title = r#"XSS "quote" </script><script>alert(1)</script>"#;
        let html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    entry => minijinja::context! {
                        id => "xss-1",
                        slug => "xss",
                        uri => "/xss",
                        title => malicious_title,
                        status => "published",
                        seo_description => "Desc <!-- comment --> & \"quotes\"",
                    },
                    request => minijinja::context! { matched_path => "/xss" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/xss").with_now(now),
            )
            .unwrap();

        assert!(!html.contains("<script>alert(1)</script>"));
        assert!(html.contains("&lt;/script&gt;&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("&quot;quote&quot;"));

        let ld = extract_json_ld(&html);
        let webpage = ld["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["@type"] == "WebPage")
            .unwrap();
        assert!(webpage["name"].as_str().unwrap().contains(malicious_title));
    }

    #[tokio::test]
    async fn image_fallback_precedence_external_url_and_no_double_prefix() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        // 1. Explicit `seo_image` beats `featured_image`, `image`, and `globals.seo.default_og_image`.
        let local_html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    entry => minijinja::context! {
                        id => "img-local",
                        slug => "img-local",
                        uri => "/img-local",
                        title => "Local Image Test",
                        status => "published",
                        seo_image => "articles/hero.jpg",
                        featured_image => "other/featured.jpg",
                    },
                    request => minijinja::context! { matched_path => "/img-local" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/img-local").with_now(now),
            )
            .unwrap();
        assert!(local_html.contains(
            "<meta property=\"og:image\" content=\"https://example.com/img/og/articles/hero.jpg\">"
        ));
        assert!(local_html.contains("<meta property=\"og:image:type\" content=\"image/jpeg\">"));
        assert!(local_html.contains("<meta property=\"og:image:width\" content=\"1200\">"));
        assert!(local_html.contains("<meta property=\"og:image:height\" content=\"630\">"));

        // 2. External `https://` URL is emitted directly without double-prefixing.
        let ext_html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke", url => "https://example.com", locale => "en", url_prefix => "/" },
                    entry => minijinja::context! {
                        id => "img-ext",
                        slug => "img-ext",
                        uri => "/img-ext",
                        title => "External Image Test",
                        status => "published",
                        seo_image => "https://cdn.example.net/social/banner.jpg",
                    },
                    request => minijinja::context! { matched_path => "/img-ext" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/img-ext").with_now(now),
            )
            .unwrap();
        assert!(ext_html.contains(
            "<meta property=\"og:image\" content=\"https://cdn.example.net/social/banner.jpg\">"
        ));
        assert!(!ext_html.contains("example.comhttps://"));
        assert!(ext_html.contains("<meta name=\"twitter:card\" content=\"summary_large_image\">"));
    }

    #[tokio::test]
    async fn non_dated_inner_page_uses_structured_ancestors_and_truncates_long_body_to_160_chars() {
        let dir = TempDir::new().unwrap();
        let (graph, engine) = build_single_site_fixture(&dir).await;
        let now = fixed_now();

        let long_body = "<p>Rust is a systems programming language focused on safety, speed, and concurrency. It achieves memory safety without garbage collection and empowers developers to build reliable and efficient software at scale across web backends and embedded devices.</p>";
        let html = engine
            .render_with_graph(
                "head.html",
                minijinja::context! {
                    site => minijinja::context! { name => "Stoke Journal", url => "https://example.com", locale => "en", url_prefix => "/" },
                    ancestors => vec![
                        minijinja::context! { title => "Docs", uri => "/docs" },
                        minijinja::context! { title => "Guides", uri => "/docs/guides" },
                    ],
                    entry => minijinja::context! {
                        id => "doc-1",
                        slug => "getting-started",
                        uri => "/docs/guides/getting-started",
                        title => "Getting Started",
                        status => "published",
                        body_markdown => long_body,
                    },
                    request => minijinja::context! { matched_path => "/docs/guides/getting-started" },
                },
                RenderScope::new(Arc::clone(&graph), "default", "/docs/guides/getting-started")
                    .with_now(now),
            )
            .unwrap();

        let ld = extract_json_ld(&html);
        let nodes = ld["@graph"].as_array().unwrap();
        let types: Vec<&str> = nodes.iter().filter_map(|n| n["@type"].as_str()).collect();
        assert_eq!(types, vec!["Organization", "WebSite", "BreadcrumbList", "WebPage"]);

        let crumbs = nodes[2]["itemListElement"].as_array().unwrap();
        assert_eq!(crumbs.len(), 4);
        assert_eq!(crumbs[0]["name"], "Home");
        assert_eq!(crumbs[1]["name"], "Docs");
        assert_eq!(crumbs[1]["item"], "https://example.com/docs");
        assert_eq!(crumbs[2]["name"], "Guides");
        assert_eq!(crumbs[2]["item"], "https://example.com/docs/guides");
        assert_eq!(crumbs[3]["name"], "Getting Started");
        assert!(crumbs[3].get("item").is_none());

        let desc = nodes[3]["description"].as_str().unwrap();
        assert!(desc.chars().count() <= 160, "description too long: {}", desc.chars().count());
        assert!(desc.ends_with("..."));
        assert!(!desc.contains("<p>"));
    }

    #[tokio::test]
    async fn rss_escapes_cdata_end_sequence_and_caps_at_50_items() {
        let dir = TempDir::new().unwrap();
        let config = StokeConfig::load_from_str(
            r#"
sites:
  - handle: default
    name: Stoke Blog
    locale: en
    url_prefix: /
    url: https://blog.example.com
    default: true
"#,
        )
        .unwrap();
        write_file(
            dir.path(),
            "content/collections/posts/collection.yaml",
            "title: Posts\nroute: /posts/{slug}\ndated: true\n",
        );

        for i in 1..=55 {
            let day = (i % 28) + 1;
            let month = if i <= 28 { 10 } else { 11 };
            write_file(
                dir.path(),
                &format!("content/collections/posts/2026-{month:02}-{day:02}.post-{i:02}.md"),
                &format!(
                    "---\nid: post-{i:02}\nslug: post-{i:02}\ntitle: Post {i:02} & <News>\nstatus: published\npublished_at: 2026-{month:02}-{day:02}T10:00:00Z\nupdated_at: 2026-{month:02}-{day:02}T10:00:00Z\n---\nSummary with ]]> sequence and <script>alert(1)</script>.\n"
                ),
            );
        }

        let graph = ContentGraph::build(dir.path(), config).await.unwrap();
        let rss = generate_rss_xml(&graph, "posts", None, fixed_now()).unwrap();
        assert_eq!(rss.matches("<item>").count(), 50);
        assert!(!rss.contains("]]>"));
        assert!(!rss.contains("<script>"));
        assert!(rss.contains("&amp; &lt;News&gt;"));
    }
}
