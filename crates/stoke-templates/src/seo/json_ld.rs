//! 2026 Google Search Central audited JSON-LD `@graph` builder (`R2.2 §3.2–§3.3`).
//!
//! Emits only actively supported rich-result schemas (`Organization`, `WebSite` without retired
//! `SearchAction`, `WebPage`, `CollectionPage`, `BlogPosting`/`Article`/`NewsArticle`, and
//! `BreadcrumbList`), strictly omitting all deprecated 2023–2026 schema types.

use minijinja::Value;
use serde_json::{Map, Value as JsonValue, json};
use stoke_core::config::SiteConfig;
use stoke_core::schema::FieldValue;
use stoke_core::store::ContentGraph;

use crate::filters::MediaUrlResolver;

use super::head::{AuthorInfo, BreadcrumbItem, PageKind, ResolvedSeoImage};
use super::{
    get_string_attr, join_site_asset_url, join_site_page_url_with_mode, lookup_global_field,
    lookup_global_string, lookup_seo_global_str, normalize_bcp47_locale, site_origin,
    validate_http_url,
};

pub(crate) struct JsonLdInput<'a> {
    pub(crate) page_kind: PageKind,
    pub(crate) site: &'a SiteConfig,
    pub(crate) graph: Option<&'a ContentGraph>,
    pub(crate) state_globals: Option<&'a Value>,
    pub(crate) media_resolver: &'a dyn MediaUrlResolver,
    pub(crate) canonical_url: &'a str,
    pub(crate) page_title: &'a str,
    pub(crate) article_headline: &'a str,
    pub(crate) description: Option<&'a str>,
    pub(crate) image: Option<&'a ResolvedSeoImage>,
    pub(crate) published_time: Option<&'a str>,
    pub(crate) modified_time: Option<&'a str>,
    pub(crate) breadcrumbs: &'a [BreadcrumbItem],
    pub(crate) author: Option<&'a AuthorInfo>,
    pub(crate) article_schema_type: &'static str,
    pub(crate) extra_nodes: &'a [JsonValue],
}

pub(crate) fn build_json_ld_graph(input: JsonLdInput<'_>) -> JsonValue {
    let trailing_slash = input
        .graph
        .map_or(stoke_core::config::TrailingSlashMode::Never, |g| {
            g.config.trailing_slash
        });
    let site_home_url = join_site_page_url_with_mode(input.site, "/", trailing_slash);
    let current_origin = site_origin(input.site);
    let default_site = input.graph.and_then(|g| g.config.default_site());

    // Canonical single-entity `@id` anchoring:
    // - `Organization` anchors to the default site's origin (`https://example.com/#organization`)
    //   so multi-language path-prefixed sites (`/`, `/en`) describe ONE company, not N duplicates.
    // - `WebSite` anchors to the current site's origin (`https://example.com/#website`), sharing
    //   one `WebSite` across languages on the same domain (with `inLanguage` listing all locales
    //   on that origin) while keeping distinct domains separate.
    let org_origin = default_site
        .map(site_origin)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| current_origin.clone());
    let org_base = if org_origin.is_empty() {
        site_home_url.trim_end_matches('/').to_owned()
    } else {
        org_origin.trim_end_matches('/').to_owned()
    };
    let org_url = if org_origin.is_empty() {
        site_home_url.clone()
    } else {
        format!("{org_base}/")
    };
    let org_id = format!("{org_base}/#organization");
    let logo_id = format!("{org_base}/#logo");

    let website_base = if current_origin.is_empty() {
        site_home_url.trim_end_matches('/').to_owned()
    } else {
        current_origin.trim_end_matches('/').to_owned()
    };
    let website_url = if current_origin.is_empty() {
        site_home_url.clone()
    } else {
        format!("{website_base}/")
    };
    let website_id = format!("{website_base}/#website");

    let in_language = normalize_bcp47_locale(&input.site.locale);
    let origin_languages: Vec<String> = if let Some(g) = input.graph
        && !current_origin.is_empty()
    {
        let mut langs = Vec::new();
        for s in &g.config.sites {
            if site_origin(s).eq_ignore_ascii_case(&current_origin) {
                let lang = normalize_bcp47_locale(&s.locale);
                if !langs.contains(&lang) {
                    langs.push(lang);
                }
            }
        }
        langs
    } else {
        Vec::new()
    };

    let org_name = lookup_seo_global_str(
        input.graph,
        &input.site.handle,
        input.state_globals,
        "organization_name",
    )
    .unwrap_or_else(|| {
        default_site
            .filter(|ds| {
                !current_origin.is_empty()
                    && site_origin(ds).eq_ignore_ascii_case(&current_origin)
                    && ds.handle != input.site.handle
            })
            .map(|ds| ds.name.clone())
            .unwrap_or_else(|| input.site.name.clone())
    });

    let mut nodes: Vec<JsonValue> = Vec::with_capacity(5 + input.extra_nodes.len());

    // Organization node (included on Homepage, DatedEntry, and InnerPage)
    let include_org = matches!(
        input.page_kind,
        PageKind::Homepage | PageKind::DatedEntry | PageKind::InnerPage
    );
    if include_org {
        let mut org = Map::new();
        org.insert("@type".to_owned(), json!("Organization"));
        org.insert("@id".to_owned(), json!(org_id));
        org.insert("name".to_owned(), json!(org_name));
        org.insert("url".to_owned(), json!(org_url));

        if let Some(logo) = resolve_org_logo(
            input.graph,
            input.site,
            input.state_globals,
            input.media_resolver,
        ) {
            let mut logo_obj = Map::new();
            logo_obj.insert("@type".to_owned(), json!("ImageObject"));
            logo_obj.insert("@id".to_owned(), json!(logo_id));
            logo_obj.insert("url".to_owned(), json!(logo.url));
            if let Some(w) = logo.width {
                logo_obj.insert("width".to_owned(), json!(w));
            }
            if let Some(h) = logo.height {
                logo_obj.insert("height".to_owned(), json!(h));
            }
            org.insert("logo".to_owned(), JsonValue::Object(logo_obj));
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
    website.insert("url".to_owned(), json!(website_url));
    website.insert("name".to_owned(), json!(org_name));
    if origin_languages.len() > 1 {
        website.insert("inLanguage".to_owned(), json!(origin_languages));
    } else {
        website.insert("inLanguage".to_owned(), json!(in_language));
    }
    if include_org {
        website.insert("publisher".to_owned(), json!({ "@id": org_id }));
    }
    nodes.push(JsonValue::Object(website));

    let site_home_base = site_home_url.trim_end_matches('/');
    let webpage_id = if input.page_kind == PageKind::Homepage {
        format!("{site_home_base}/#webpage")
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

    // Append any caller-supplied JSON-LD nodes (e.g. `MobileApplication`, `Product`, `SoftwareApplication`)
    // directly into `@graph` so pages still emit one unified `<script type="application/ld+json">` tag.
    for extra in input.extra_nodes {
        nodes.push(extra.clone());
    }

    json!({
        "@context": "https://schema.org",
        "@graph": nodes,
    })
}

struct ResolvedOrgLogo {
    url: String,
    width: Option<u32>,
    height: Option<u32>,
}

/// Resolves `globals.seo.organization_logo` (or `globals.site.logo`) directly to its raw public
/// asset URL — never cropping through the 1200x630 `og` preset so square/transparent PNG, WebP,
/// and SVG logos retain their true aspect ratio and alpha channel.
fn resolve_org_logo(
    graph: Option<&ContentGraph>,
    site: &SiteConfig,
    state_globals: Option<&Value>,
    media_resolver: &dyn MediaUrlResolver,
) -> Option<ResolvedOrgLogo> {
    let raw = lookup_seo_global_str(graph, &site.handle, state_globals, "organization_logo")
        .or_else(|| graph.and_then(|g| lookup_global_string(g, &site.handle, "site", "logo")))
        .or_else(|| {
            state_globals
                .and_then(|gv| gv.get_attr("site").ok())
                .and_then(|sv| get_string_attr(&sv, "logo"))
        })?;

    let trimmed = raw.trim();
    if trimmed.is_empty() || super::is_unsafe_url_scheme(trimmed) || trimmed.contains('\\') {
        return None;
    }

    if let Some(abs) = validate_http_url(trimmed) {
        return Some(ResolvedOrgLogo {
            url: abs,
            width: None,
            height: None,
        });
    }

    // Preserve root-relative `public/` paths (e.g. `globals.site.logo: "/favicon.svg"`) that do
    // not target the configured local asset prefix so static export never invents `/assets/favicon.svg`.
    let asset_prefix = graph
        .and_then(|g| g.config.storage.active_local_public_url_prefix())
        .unwrap_or_else(|| "/assets".to_owned());
    let prefix_with_slash = format!("{}/", asset_prefix.trim_end_matches('/'));
    if trimmed.starts_with('/') && !trimmed.starts_with(&prefix_with_slash) {
        if trimmed.split('/').any(|seg| seg == "..") {
            return None;
        }
        let abs_url = join_site_asset_url(site, trimmed)?;
        return Some(ResolvedOrgLogo {
            url: abs_url,
            width: None,
            height: None,
        });
    }

    let raw_asset_url = media_resolver.resolve_raw_url(trimmed);
    if raw_asset_url.is_empty() {
        return None;
    }
    let abs_url = join_site_asset_url(site, &raw_asset_url)?;
    let meta_key = trimmed
        .strip_prefix(&prefix_with_slash)
        .unwrap_or(trimmed);
    let meta = media_resolver.resolve_metadata(meta_key);
    Some(ResolvedOrgLogo {
        url: abs_url,
        width: meta.as_ref().and_then(|m| m.width),
        height: meta.as_ref().and_then(|m| m.height),
    })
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
