//! Zero-plugin SEO engine (`T2.7`): `seo_head()`, Open Graph, Twitter Cards, 2026-compliant
//! JSON-LD `@graph`, multi-site reciprocal `hreflang`, `/sitemap.xml`, `/robots.txt`, and RSS 2.0.
//!
//! Pure Rust module with zero dependency on `laravel-rust`. Organized into cohesive submodules:
//! - [`head`] — `seo_head()` MiniJinja global function, `seo` fieldset overrides, Open Graph,
//!   Twitter/X Cards, and RSS autodiscovery.
//! - [`json_ld`] — 2026 Google Search Central audited JSON-LD `@graph` builder.
//! - [`hreflang`] — multi-site `origin_id` reciprocal `hreflang` & `x-default` cluster resolution.
//! - [`feeds`] — `/sitemap.xml`, `/robots.txt`, and RSS 2.0 XML generators.

mod feeds;
mod head;
pub(crate) mod hreflang;
mod json_ld;

#[cfg(test)]
mod tests;

use minijinja::Value;
use serde_json::Value as JsonValue;

use stoke_core::augment::{extract_markdown_plain_text, render_markdown};
use stoke_core::config::SiteConfig;
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::FieldValue;
use stoke_core::store::{ContentGraph, normalize_uri};

use crate::cascade::prefix_site_url;
use crate::router::{normalize_host, normalize_request_path};

pub use feeds::{
    generate_robots_txt, generate_robots_txt_for_host, generate_rss_xml, generate_sitemap_xml,
    generate_sitemap_xml_for_host, next_sitemap_scheduled_publish_at,
};
pub(crate) use head::register_seo_function;

/// Maximum characters emitted for auto-generated meta descriptions and excerpts.
pub(crate) const MAX_DESCRIPTION_CHARS: usize = 160;

/// Default Open Graph image dimensions for the built-in `og` preset (`1200×630` JPEG).
pub(crate) const DEFAULT_OG_WIDTH: u32 = 1200;
pub(crate) const DEFAULT_OG_HEIGHT: u32 = 630;
pub(crate) const OG_MIME_TYPE: &str = "image/jpeg";

// =============================================================================
// Public Escaping & Locale Utilities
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

// =============================================================================
// Shared Internal Helpers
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
/// double slashes, applying `trailing_slash` policy.
///
/// Expects `raw_local_path` to be a site-local path (e.g. `"/"`, `"/support"`, or `"/en/lessons"`
/// on an `en` site whose `url_prefix` is `"/en"` -> `https://example.com/en/en/lessons`).
pub(crate) fn join_site_page_url_with_mode(
    site: &SiteConfig,
    raw_local_path: &str,
    trailing_slash: stoke_core::config::TrailingSlashMode,
) -> String {
    let origin = site_origin(site);
    let local_path = normalize_request_path(raw_local_path);
    let full_path = stoke_core::store::graph::prefix_site_url_path(&site.url_prefix, &local_path);
    let formatted_path = stoke_core::store::graph::apply_trailing_slash(&full_path, trailing_slash);

    if origin.is_empty() {
        formatted_path
    } else {
        format!("{origin}{formatted_path}")
    }
}

/// Joins a site's canonical URL + `url_prefix` + site-local path into an absolute URL without
/// double slashes or double prefixes (default `Never` trailing-slash policy).
pub(crate) fn join_site_page_url(site: &SiteConfig, raw_local_path: &str) -> String {
    join_site_page_url_with_mode(site, raw_local_path, stoke_core::config::TrailingSlashMode::Never)
}

/// Joins a root-mounted asset URL (`/img/og/...`) with the site origin, leaving already-absolute
/// `http://` / `https://` URLs untouched and rejecting protocol-relative or script schemes.
pub(crate) fn join_site_asset_url(site: &SiteConfig, raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(abs) = validate_http_url(trimmed) {
        return Some(abs);
    }
    if is_unsafe_url_scheme(trimmed) {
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

/// Validates a user-authored link URL (e.g. `author.url`): accepts absolute `http(s)://` URLs or
/// root-relative `/...` site paths, rejecting protocol-relative (`//...`) and dangerous schemes
/// (`javascript:`, `data:`, `vbscript:`, `mailto:`, etc.).
pub(crate) fn validate_safe_page_or_http_url(
    site: &SiteConfig,
    raw: &str,
    trailing_slash: stoke_core::config::TrailingSlashMode,
) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if let Some(abs) = validate_http_url(trimmed) {
        return Some(abs);
    }
    if trimmed.starts_with('/') && !trimmed.starts_with("//") && !trimmed.contains('\\') {
        let origin = site_origin(site);
        let prefix = normalize_uri(&site.url_prefix);
        let norm = normalize_request_path(trimmed);
        let full_path = if prefix != "/"
            && (norm == prefix
                || norm
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with('/')))
        {
            norm
        } else {
            prefix_site_url(&prefix, &norm)
        };
        let formatted = stoke_core::store::graph::apply_trailing_slash(&full_path, trailing_slash);
        return Some(if origin.is_empty() {
            formatted
        } else {
            format!("{origin}{formatted}")
        });
    }
    None
}

/// Returns `true` if `raw` begins with a protocol-relative `//` or dangerous inline scheme.
pub(crate) fn is_unsafe_url_scheme(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    trimmed.starts_with("//")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
}

/// Validates that `raw` is a safe absolute `http://` or `https://` URL with a non-empty host
/// and no whitespace or control characters.
pub(crate) fn validate_http_url(raw: &str) -> Option<String> {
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

/// Resolves the canonical RSS feed URL for `collection_handle` on `site`, honoring `site.url_prefix`
/// so path-prefix multi-site installs emit `https://example.com/fr/rss/articles.xml`.
pub(crate) fn rss_feed_url(site: &SiteConfig, collection_handle: &str) -> String {
    join_site_page_url(site, &format!("/rss/{collection_handle}.xml"))
}

/// Returns `true` if `site.url`'s normalized host matches `normalized_host`.
pub(crate) fn site_matches_host(site: &SiteConfig, target_host: &str) -> bool {
    let configured = normalize_host(&site.url);
    !configured.is_empty() && configured == target_host
}

pub(crate) fn collection_allows_site(col: &CollectionConfig, site_handle: &str) -> bool {
    col.sites.is_empty() || col.sites.iter().any(|s| s == site_handle)
}

pub(crate) fn static_prefix_before_placeholder(pattern: &str) -> Option<String> {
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

/// Checks whether `entry` has `seo_noindex: true`, honoring multi-site `origin_id` inheritance
/// when `graph` is available (e.g. non-localizable `seo_noindex` fields).
pub(crate) fn entry_is_seo_noindex(graph: Option<&ContentGraph>, entry: &Entry) -> bool {
    if let Some(val) = entry.data.get("seo_noindex") {
        return matches!(val, FieldValue::Bool(true));
    }
    if let Some(g) = graph {
        return matches!(
            g.resolve_entry_field(entry, "seo_noindex"),
            FieldValue::Bool(true)
        );
    }
    false
}

/// Returns the entry's own validated `seo_canonical` override (intentionally NOT inherited via
/// `origin_id`, since canonical URLs are per-locale).
pub(crate) fn entry_seo_canonical(entry: &Entry) -> Option<String> {
    match entry.data.get("seo_canonical") {
        Some(FieldValue::String(raw)) => validate_http_url(raw),
        _ => None,
    }
}

pub(crate) fn resolve_entry_title(graph: &ContentGraph, entry: &Entry) -> Option<String> {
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

pub(crate) fn lookup_global_field(
    graph: &ContentGraph,
    site_handle: &str,
    global_handle: &str,
    field_handle: &str,
) -> Option<FieldValue> {
    let site_chain = graph.global_fallback_chain(site_handle);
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

pub(crate) fn lookup_global_string(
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

pub(crate) fn lookup_seo_global_str(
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
// Plain-Text, HTML-Tag Stripping & Escaping Utilities
// =============================================================================

/// Extracts plain text from Markdown for meta descriptions (`<= max_chars`, word-boundary trimmed).
///
/// Uses `render_markdown(md).plain_text` directly without corrupting literal `<` comparisons
/// (such as `"latency < 1ms"`), falling back to stripping tags from `rendered.html` only if
/// `plain_text` is empty (e.g. raw HTML-only body).
pub(crate) fn markdown_to_meta_description(md: &str, max_chars: usize) -> String {
    if md.trim().is_empty() {
        return String::new();
    }
    let mut plain = collapse_whitespace(&extract_markdown_plain_text(md));
    if plain.is_empty() {
        let rendered = render_markdown(md);
        plain = collapse_whitespace(&strip_html_tags(&rendered.html));
    }
    truncate_at_word_boundary(&plain, max_chars)
}

/// Strips real HTML tags (`<tag ...>`, `</tag>`, `<!-- ... -->`, `<!...>`, `<?...>`) while
/// preserving literal `<` comparisons such as `"latency < 1ms"` or `"a < b and c > d"`.
pub(crate) fn strip_html_tags(input: &str) -> String {
    if !input.contains('<') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // HTML comment: `<!-- ... -->`
            if input[i..].starts_with("<!--")
                && let Some(rel_end) = input[i + 4..].find("-->")
            {
                out.push(' ');
                i += 4 + rel_end + 3;
                continue;
            }

            // Real HTML opening/closing/declaration/PI tag: `<` followed immediately by
            // ASCII letter, `/`, `!`, or `?` and closed by a matching `>`.
            if let Some(&next) = bytes.get(i + 1)
                && (next.is_ascii_alphabetic() || matches!(next, b'/' | b'!' | b'?'))
                && let Some(rel_gt) = input[i + 1..].find('>')
            {
                // Avoid eating across a nested `<` before `>` (e.g., `"<a < b>"`).
                let candidate = &input[i + 1..i + 1 + rel_gt];
                if !candidate.contains('<') {
                    out.push(' ');
                    i += 1 + rel_gt + 1;
                    continue;
                }
            }
        }

        // Advance one UTF-8 char safely.
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

pub(crate) fn collapse_whitespace(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for (idx, word) in input.split_whitespace().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

pub(crate) fn truncate_at_word_boundary(text: &str, max_chars: usize) -> String {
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
    let clean =
        trimmed.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
    format!("{clean}...")
}

pub(crate) fn push_meta_name(out: &mut String, name: &str, content: &str) {
    out.push_str("<meta name=\"");
    push_escaped_html(out, name);
    out.push_str("\" content=\"");
    push_escaped_html(out, content);
    out.push_str("\">\n");
}

pub(crate) fn push_meta_property(out: &mut String, property: &str, content: &str) {
    out.push_str("<meta property=\"");
    push_escaped_html(out, property);
    out.push_str("\" content=\"");
    push_escaped_html(out, content);
    out.push_str("\">\n");
}

pub(crate) fn push_escaped_html(out: &mut String, raw: &str) {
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

pub(crate) fn push_escaped_xml(out: &mut String, raw: &str) {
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

pub(crate) fn get_string_attr(val: &Value, attr: &str) -> Option<String> {
    let v = val.get_attr(attr).ok()?;
    if v.is_undefined() || v.is_none() {
        return None;
    }
    let s = v.as_str()?;
    non_empty_trimmed(Some(s)).map(str::to_owned)
}

pub(crate) fn non_empty_trimmed(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}
