//! Custom MiniJinja filters and decoupled media URL resolver (`T2.3`).
//!
//! Registers Stoke's built-in template filters:
//! - `markdown` — Markdown -> Ammonia-sanitized safe HTML (`Value::from_safe_string`)
//! - `date_format(fmt)` — formats RFC 3339, `NaiveDateTime`, or `NaiveDate` strings via `chrono`
//! - `widont` — prevents typographic orphans with Unicode `\u{00A0}` (auto-escape safe)
//! - `truncate_words(n, suffix?)` — truncates prose to at most `n` words
//! - `reading_time(wpm?)` — whole-minute reading time estimate (default 200 WPM)
//! - `slugify` — URL-safe lowercase ASCII slug
//! - `absolute_url(base_url?)` — joins relative paths with base URL from arg / context / active scope
//! - `image(preset=..., w=..., h=..., fit=..., fm=..., q=..., focal=...)` — delegates to [`MediaUrlResolver`]
//!
//! Also defines [`MediaUrlResolver`], [`ImageTransformRequest`], [`ResolvedImageMeta`], and
//! [`DefaultMediaUrlResolver`] with **zero** crate dependency on `stoke-media`.

use std::fmt::Write as _;
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use minijinja::value::{Kwargs, ValueKind};
use minijinja::{Environment, Error, ErrorKind, State, Value};
use serde::{Deserialize, Serialize};
use stoke_core::augment::{render_markdown, sanitize_html};

use crate::engine::{current_render_scope_site_prefix, current_render_scope_site_url};

/// Default reading speed in words per minute used by the `reading_time` filter.
const DEFAULT_READING_WPM: usize = 200;

/// Decoupled image transform parameters passed to [`MediaUrlResolver::resolve_url`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ImageTransformRequest {
    /// Optional target width in pixels.
    pub width: Option<u32>,
    /// Optional target height in pixels.
    pub height: Option<u32>,
    /// Optional named preset from `config/stoke.yaml` (e.g. `"hero"`, `"card"`, `"thumb"`, `"og"`).
    pub preset: Option<String>,
    /// Optional fit mode (`"cover"`, `"contain"`, `"crop"`, `"inside"`, `"scale"`).
    pub fit: Option<String>,
    /// Optional output format (`"webp"`, `"avif"`, `"jpeg"`, `"png"`).
    pub format: Option<String>,
    /// Optional encoder quality (`1..=100`).
    pub quality: Option<u8>,
    /// Optional normalized focal point `[x, y]` in `0.0..=1.0`.
    pub focal_point: Option<[f32; 2]>,
}

impl ImageTransformRequest {
    /// Returns `true` when any explicit transform override other than `preset` is specified.
    #[must_use]
    pub const fn has_custom_params(&self) -> bool {
        self.width.is_some()
            || self.height.is_some()
            || self.fit.is_some()
            || self.format.is_some()
            || self.quality.is_some()
            || self.focal_point.is_some()
    }
}

/// Optional intrinsic image metadata returned by [`MediaUrlResolver::resolve_metadata`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResolvedImageMeta {
    /// Intrinsic pixel width.
    pub width: Option<u32>,
    /// Intrinsic pixel height.
    pub height: Option<u32>,
    /// Alternative text from asset sidecar metadata (single-language or default fallback).
    pub alt: Option<String>,
    /// Optional per-site localized alt text (`alt: { el: "...", en: "..." }`) from sidecar metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt_by_site: Option<indexmap::IndexMap<String, String>>,
    /// Optional normalized focal point `[x, y]`.
    pub focal_point: Option<[f32; 2]>,
    /// Optional verified MIME type from asset sidecar metadata (e.g. `"image/svg+xml"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
}

impl ResolvedImageMeta {
    /// Resolves alt text for the given ordered `site_chain` (e.g., `["en", "el"]`),
    /// checking [`Self::alt_by_site`] first and falling back to [`Self::alt`].
    #[must_use]
    pub fn alt_for_sites(&self, site_chain: &[&str]) -> Option<&str> {
        if let Some(ref map) = self.alt_by_site {
            for site in site_chain {
                if let Some(val) = map.get(*site)
                    && !val.trim().is_empty()
                {
                    return Some(val.as_str());
                }
            }
            if let Some(first) = map.values().find(|v| !v.trim().is_empty()) {
                return Some(first.as_str());
            }
        }
        self.alt
            .as_deref()
            .filter(|s| !s.trim().is_empty())
    }
}

/// Decoupled resolver turning asset paths + [`ImageTransformRequest`] into served image URLs.
///
/// The host application (`stoke` / `stoke-media`) injects an HMAC-signing implementation via
/// [`crate::engine::TemplateEngineConfig::with_media_resolver`] without introducing a circular
/// dependency from `stoke-templates` onto `stoke-media`.
pub trait MediaUrlResolver: Send + Sync {
    /// Resolves a transform URL for `asset_path` and `request`.
    fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String;

    /// Resolves the raw public asset URL (e.g. `"/assets/icons/logo.svg"`), bypassing raster
    /// image transforms (used for SVGs, `organization_logo`, and non-raster assets).
    fn resolve_raw_url(&self, asset_path: &str) -> String {
        resolve_raw_asset_url_with_prefix(asset_path, "/assets")
    }

    /// Optionally resolves intrinsic dimensions, alt text, and focal point for `asset_path`.
    fn resolve_metadata(&self, _asset_path: &str) -> Option<ResolvedImageMeta> {
        None
    }

    /// Optionally resolves target `(width, height)` dimensions for a named preset.
    fn preset_dimensions(&self, _preset: &str) -> Option<(Option<u32>, Option<u32>)> {
        None
    }

    /// Maximum output pixel area (`width * height`) allowed for AVIF transforms
    /// (defaults to `stoke_core::config::DEFAULT_MAX_AVIF_PIXELS` = 2,073,600).
    fn max_avif_pixels(&self) -> u64 {
        stoke_core::config::DEFAULT_MAX_AVIF_PIXELS
    }
}

/// Resolves a raw public asset URL under `url_prefix` (default `"/assets"`), stripping any
/// redundant leading `url_prefix` so both `"logo.svg"` and `"/assets/logo.svg"` emit
/// `"/assets/logo.svg"`.
#[must_use]
pub fn resolve_raw_asset_url_with_prefix(asset_path: &str, url_prefix: &str) -> String {
    let trimmed = asset_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let clean_prefix = url_prefix.trim().trim_end_matches('/');
    let prefix_with_slash = if clean_prefix.is_empty() || clean_prefix == "/" {
        "/assets".to_owned()
    } else if clean_prefix.starts_with('/')
        || clean_prefix.starts_with("http://")
        || clean_prefix.starts_with("https://")
    {
        clean_prefix.to_owned()
    } else {
        format!("/{clean_prefix}")
    };

    let prefix_strip_rel = prefix_with_slash.trim_start_matches('/');
    let without_dup_prefix = if let Some(rest) = trimmed.strip_prefix(&format!("{prefix_with_slash}/")) {
        rest
    } else if !prefix_strip_rel.is_empty()
        && let Some(rest) = trimmed.strip_prefix(&format!("{prefix_strip_rel}/"))
    {
        rest
    } else {
        trimmed
    };

    let Some(clean_path) = sanitize_asset_path(without_dup_prefix) else {
        return String::new();
    };
    let encoded_path = percent_encode_path_segments(&clean_path);
    format!("{prefix_with_slash}/{encoded_path}")
}

/// Returns `true` when `url` is a safe root-relative (`/assets/...`, never `//...`, `/\...`,
/// `..` segments, or `,`) or valid `http(s)://` URL free of whitespace and control characters.
#[must_use]
pub(crate) fn is_safe_raw_asset_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.contains('\\')
        || trimmed.contains(',')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let path_only = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if trimmed.starts_with('/') {
        return !path_only.split('/').any(|seg| seg == "..");
    }
    if let Some(valid) = crate::seo::validate_http_url(trimmed) {
        let after_scheme = valid
            .split_once("://")
            .map_or("", |(_, rest)| rest);
        let path_part = after_scheme
            .find('/')
            .map_or("", |idx| &after_scheme[idx..])
            .split(['?', '#'])
            .next()
            .unwrap_or("");
        return !path_part.split('/').any(|seg| seg == "..");
    }
    false
}

/// Estimates output `(width, height)` for an image transform request mirroring
/// `stoke_media::transform::compute_geometry` across `cover`, `crop`, `contain`, and `inside`.
///
/// Used by both `picture()` and `LinkChecker` so AVIF pixel-limit checks agree with the runtime
/// encoder across aspect ratios and `fit` modes.
#[must_use]
pub(crate) fn estimate_avif_output_dims(
    req_w: Option<u32>,
    req_h: Option<u32>,
    fit: Option<&str>,
    src_dims: Option<(u32, u32)>,
    constrained_aspect: Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    let target_w = req_w.filter(|&w| w > 0);
    let target_h = req_h.filter(|&h| h > 0);
    let fit_mode = fit
        .map(str::trim)
        .unwrap_or("cover")
        .to_ascii_lowercase();

    match fit_mode.as_str() {
        "crop" => {
            if let Some((sw, sh)) = src_dims.filter(|&(w, h)| w > 0 && h > 0) {
                let dw = target_w.unwrap_or(sw).clamp(1, sw);
                let dh = target_h.unwrap_or(sh).clamp(1, sh);
                return Some((dw, dh));
            }
            match (target_w, target_h) {
                (Some(w), Some(h)) => Some((w, h)),
                (Some(w), None) => Some((w, w)),
                (None, Some(h)) => Some((h, h)),
                (None, None) => None,
            }
        }
        "contain" | "inside" => {
            if let Some((sw, sh)) = src_dims.filter(|&(w, h)| w > 0 && h > 0) {
                let sw_f = f64::from(sw);
                let sh_f = f64::from(sh);
                let scale_x = target_w.map_or(f64::INFINITY, |w| f64::from(w) / sw_f);
                let scale_y = target_h.map_or(f64::INFINITY, |h| f64::from(h) / sh_f);
                let mut scale = scale_x.min(scale_y);
                if !scale.is_finite() {
                    scale = 1.0;
                }
                if fit_mode == "inside" {
                    scale = scale.min(1.0);
                }
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let dw = (sw_f * scale).round().clamp(1.0, f64::from(u32::MAX)) as u32;
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let dh = (sh_f * scale).round().clamp(1.0, f64::from(u32::MAX)) as u32;
                return Some((dw, dh));
            }
            match (target_w, target_h) {
                (Some(w), Some(h)) => Some((w, h)),
                (Some(w), None) => Some((w, w)),
                (None, Some(h)) => Some((h, h)),
                (None, None) => None,
            }
        }
        _ => {
            // `cover` (default)
            let aspect = constrained_aspect
                .filter(|&(w, h)| w > 0 && h > 0)
                .or_else(|| src_dims.filter(|&(w, h)| w > 0 && h > 0));
            match (target_w, target_h) {
                (Some(w), Some(h)) => Some((w, h)),
                (Some(w), None) => {
                    if let Some((aw, ah)) = aspect {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let dh = ((f64::from(w) * f64::from(ah)) / f64::from(aw))
                            .round()
                            .clamp(1.0, f64::from(u32::MAX)) as u32;
                        Some((w, dh))
                    } else {
                        Some((w, w))
                    }
                }
                (None, Some(h)) => {
                    if let Some((aw, ah)) = aspect {
                        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                        let dw = ((f64::from(h) * f64::from(aw)) / f64::from(ah))
                            .round()
                            .clamp(1.0, f64::from(u32::MAX)) as u32;
                        Some((dw, h))
                    } else {
                        Some((h, h))
                    }
                }
                (None, None) => src_dims.filter(|&(w, h)| w > 0 && h > 0),
            }
        }
    }
}

/// Returns `true` when an asset is an SVG (by verified `mime_type` or `.svg` extension).
#[must_use]
pub(crate) fn is_svg_asset(asset_path: &str, mime_type: Option<&str>) -> bool {
    if mime_type.is_some_and(|m| {
        m.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("image/svg+xml")
    }) {
        return true;
    }
    let path_without_query = asset_path.split(['?', '#']).next().unwrap_or(asset_path);
    Path::new(path_without_query)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

/// Default unsigned URL resolver used when no custom HMAC signer is attached.
///
/// Emits `/img/{preset}/{clean_path}` for pure presets or `/img/custom/{clean_path}?...`
/// with deterministic query parameter ordering for custom transforms.
#[derive(Debug, Clone, Default)]
pub struct DefaultMediaUrlResolver;

impl MediaUrlResolver for DefaultMediaUrlResolver {
    fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
        let Some(clean_path) = sanitize_asset_path(asset_path) else {
            return String::new();
        };
        let encoded_path = percent_encode_path_segments(&clean_path);

        if let Some(preset) = request.preset.as_deref()
            && preset != "custom"
            && !request.has_custom_params()
            && is_safe_url_token(preset)
        {
            return format!("/img/{preset}/{encoded_path}");
        }

        let mut params: Vec<String> = Vec::new();
        if let Some(w) = request.width
            && w > 0
        {
            params.push(format!("w={w}"));
        }
        if let Some(h) = request.height
            && h > 0
        {
            params.push(format!("h={h}"));
        }
        if let Some(fit) = request.fit.as_deref()
            && is_safe_url_token(fit)
        {
            params.push(format!("fit={}", fit.to_ascii_lowercase()));
        }
        if let Some(fm) = request.format.as_deref()
            && is_safe_url_token(fm)
        {
            params.push(format!("fm={}", fm.to_ascii_lowercase()));
        }
        if let Some(q) = request.quality {
            params.push(format!("q={}", q.clamp(1, 100)));
        }
        if let Some([fx, fy]) = request.focal_point
            && fx.is_finite()
            && fy.is_finite()
            && (0.0..=1.0).contains(&fx)
            && (0.0..=1.0).contains(&fy)
        {
            params.push(format!(
                "fp={},{}",
                format_focal_coord(fx),
                format_focal_coord(fy)
            ));
        }

        if params.is_empty() {
            format!("/img/custom/{encoded_path}")
        } else {
            format!("/img/custom/{encoded_path}?{}", params.join("&"))
        }
    }
}

/// Registers all Stoke custom filters on `env`.
pub(crate) fn register_filters(
    env: &mut Environment<'static>,
    media_resolver: Arc<dyn MediaUrlResolver>,
) {
    env.add_filter("markdown", filter_markdown);
    env.add_filter("date_format", filter_date_format);
    env.add_filter("widont", filter_widont);
    env.add_filter("truncate_words", filter_truncate_words);
    env.add_filter("reading_time", filter_reading_time);
    env.add_filter("slugify", filter_slugify);
    env.add_filter("absolute_url", filter_absolute_url);

    env.add_filter("image", move |value: Value, kwargs: Kwargs| {
        filter_image(value, kwargs, media_resolver.as_ref())
    });
}

// =============================================================================
// Filter Implementations
// =============================================================================

/// Renders Markdown string to Ammonia-sanitized safe HTML (`Value::from_safe_string`).
///
/// Also safely accepts an already-augmented `RenderedMarkdown` mapping (`{ html, toc, plain_text }`)
/// by re-sanitizing its `html` field instead of stringifying the mapping to JSON.
fn filter_markdown(value: Value) -> Result<Value, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(Value::from_safe_string(String::new()));
    }
    if value.kind() == ValueKind::Map
        && let Ok(html_val) = value.get_attr("html")
        && let Some(html) = html_val.as_str()
        && value
            .get_attr("toc")
            .is_ok_and(|v| !v.is_undefined())
        && value
            .get_attr("plain_text")
            .is_ok_and(|v| !v.is_undefined())
    {
        return Ok(Value::from_safe_string(sanitize_html(html)));
    }
    let text = value_to_string(&value);
    if text.trim().is_empty() {
        return Ok(Value::from_safe_string(String::new()));
    }
    let rendered = render_markdown(&text);
    Ok(Value::from_safe_string(rendered.html))
}

/// Formats an RFC 3339 / ISO `DateTime`, `NaiveDateTime`, or `NaiveDate` string using `chrono` strftime.
fn filter_date_format(value: Value, fmt: &str) -> Result<String, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(String::new());
    }
    let raw = value_to_string(&value);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }

    // 1. RFC 3339 / ISO 8601 with timezone offset or Z.
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        let mut out = String::new();
        write!(&mut out, "{}", dt.format(fmt)).map_err(|_| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("invalid date_format specifier {fmt:?}"),
            )
        })?;
        return Ok(out);
    }

    // 2. NaiveDateTime formats.
    for pattern in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(trimmed, pattern) {
            let utc_dt = Utc.from_utc_datetime(&ndt);
            let mut out = String::new();
            write!(&mut out, "{}", utc_dt.format(fmt)).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("invalid date_format specifier {fmt:?}"),
                )
            })?;
            return Ok(out);
        }
    }

    // 3. Calendar date `YYYY-MM-DD`.
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let mut out = String::new();
        if write!(&mut out, "{}", date.format(fmt)).is_ok() {
            return Ok(out);
        }
        // Retry with midnight UTC in case `fmt` includes time specifiers like `%H:%M`.
        if let Some(ndt) = date.and_hms_opt(0, 0, 0) {
            let utc_dt = Utc.from_utc_datetime(&ndt);
            out.clear();
            write!(&mut out, "{}", utc_dt.format(fmt)).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("invalid date_format specifier {fmt:?}"),
                )
            })?;
            return Ok(out);
        }
    }

    Err(Error::new(
        ErrorKind::InvalidOperation,
        format!("unable to parse date/timestamp value {trimmed:?} for date_format"),
    ))
}

/// Replaces the final whitespace run before the last word with `\u{00A0}` (non-breaking space).
///
/// Returned as a plain (auto-escaped) string so HTML special characters remain protected.
fn filter_widont(value: Value) -> Result<String, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(String::new());
    }
    let text = value_to_string(&value);
    Ok(apply_widont(&text))
}

pub(crate) fn apply_widont(text: &str) -> String {
    let trimmed_end = text.trim_end();
    let trailing_ws = &text[trimmed_end.len()..];

    let Some(last_ws_idx) = trimmed_end.rfind(char::is_whitespace) else {
        return text.to_owned();
    };

    let Some(last_ws_char) = trimmed_end[last_ws_idx..].chars().next() else {
        return text.to_owned();
    };
    if matches!(last_ws_char, '\n' | '\r') {
        return text.to_owned();
    }

    // Slice exclusively at `last_ws_idx` (valid UTF-8 char boundary even for multi-byte NBSP/em-space).
    let before_word = &trimmed_end[..last_ws_idx];
    let last_word = &trimmed_end[last_ws_idx + last_ws_char.len_utf8()..];

    let prefix_trimmed = before_word.trim_end();
    if prefix_trimmed.is_empty() {
        // Leading whitespace before a single word — do not replace with NBSP.
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len() + 2);
    out.push_str(prefix_trimmed);
    out.push('\u{00A0}');
    out.push_str(last_word);
    out.push_str(trailing_ws);
    out
}

/// Truncates `value` to at most `n` whitespace-delimited words, appending `suffix` (default `"..."`).
fn filter_truncate_words(
    value: Value,
    n: usize,
    suffix: Option<&str>,
) -> Result<String, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(String::new());
    }
    let text = value_to_string(&value);
    if n == 0 {
        return Ok(String::new());
    }
    let mut words = text.split_whitespace();
    let mut kept = Vec::with_capacity(n.min(256));
    for _ in 0..n {
        if let Some(w) = words.next() {
            kept.push(w);
        } else {
            return Ok(text);
        }
    }
    if words.next().is_some() {
        let end = suffix.unwrap_or("...");
        Ok(format!("{}{end}", kept.join(" ")))
    } else {
        Ok(text)
    }
}

/// Computes estimated reading time in whole minutes (`0` for empty, `>= 1` for non-empty).
fn filter_reading_time(value: Value, wpm: Option<usize>) -> Result<usize, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(0);
    }
    if value.kind() == ValueKind::Map && wpm.is_none()
        && let Ok(rt) = value.get_attr("reading_time_minutes")
        && let Some(mins) = rt.as_usize()
    {
        return Ok(mins);
    }
    let text = if value.kind() == ValueKind::Map {
        value
            .get_attr("plain_text")
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| value_to_string(&value))
    } else {
        value_to_string(&value)
    };

    let words = count_plain_words(&text);
    if words == 0 {
        return Ok(0);
    }
    let rate = wpm.unwrap_or(DEFAULT_READING_WPM).max(1);
    Ok(words.div_ceil(rate))
}

fn count_plain_words(input: &str) -> usize {
    if !input.contains('<') {
        return input.split_whitespace().count();
    }
    let mut plain = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                plain.push(' ');
            }
            '>' if in_tag => {
                in_tag = false;
            }
            _ if !in_tag => plain.push(ch),
            _ => {}
        }
    }
    plain.split_whitespace().count()
}

/// Converts text into a URL-safe lowercase ASCII slug.
fn filter_slugify(value: Value) -> Result<String, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(String::new());
    }
    let text = value_to_string(&value);
    Ok(slugify_str(&text))
}

/// Converts `text` into a URL-safe lowercase ASCII slug with common Latin diacritic folding.
#[must_use]
pub(crate) fn slugify_str(text: &str) -> String {
    let mut slug = String::with_capacity(text.len());
    let mut prev_dash = false;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if let Some(folded) = fold_latin_char(ch) {
            slug.push_str(folded);
            prev_dash = false;
        } else if matches!(ch, '\'' | '\u{2018}' | '\u{2019}') {
            // Elide apostrophes (e.g. "don't" -> "dont", "Stoke's" -> "stokes").
        } else if !slug.is_empty() && !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }

    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Joins a relative path with a base URL from explicit arg, context `site.url`, or active `RenderScope`.
///
/// Absolute `http://` and `https://` URLs are returned untouched.
fn filter_absolute_url(
    state: &State<'_, '_>,
    value: Value,
    base_url: Option<&str>,
) -> Result<String, Error> {
    if value.is_undefined() || value.is_none() {
        return Ok(String::new());
    }
    let raw = value_to_string(&value);
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();

    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
    {
        return Ok(trimmed.to_owned());
    }

    if trimmed.starts_with("//")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
    {
        return Ok(String::new());
    }

    let resolved_base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            state
                .lookup("site")
                .and_then(|site| site.get_attr("url").ok())
                .and_then(|u| u.as_str().map(str::trim).map(str::to_owned))
                .filter(|s| !s.is_empty())
        })
        .or_else(current_render_scope_site_url);

    let Some(base) = resolved_base else {
        return Ok(trimmed.to_owned());
    };

    let mut base_clean = base.trim_end_matches('/');
    if base_url.is_none() && trimmed.starts_with('/') {
        let site_prefix = state
            .lookup("site")
            .and_then(|site| site.get_attr("url_prefix").ok())
            .and_then(|p| p.as_str().map(str::trim).map(str::to_owned))
            .or_else(current_render_scope_site_prefix);
        if let Some(prefix) = site_prefix {
            let clean_prefix = stoke_core::store::graph::normalize_uri(&prefix);
            if clean_prefix != "/"
                && (trimmed == clean_prefix
                    || trimmed
                        .strip_prefix(clean_prefix.as_str())
                        .is_some_and(|rest| rest.starts_with(['/', '?', '#'])))
                && let Some(origin) = base_clean.strip_suffix(clean_prefix.as_str())
                && origin.contains("://")
            {
                base_clean = origin.trim_end_matches('/');
            }
        }
    }
    if trimmed.is_empty() {
        return Ok(base_clean.to_owned());
    }
    if trimmed.starts_with('/') {
        Ok(format!("{base_clean}{trimmed}"))
    } else {
        Ok(format!("{base_clean}/{trimmed}"))
    }
}

/// Resolves an image transform URL via [`MediaUrlResolver`].
fn filter_image(
    value: Value,
    kwargs: Kwargs,
    media_resolver: &dyn MediaUrlResolver,
) -> Result<String, Error> {
    let preset: Option<String> = kwargs.get("preset")?;
    let w: Option<u32> = kwargs.get("w")?;
    let width_kw: Option<u32> = kwargs.get("width")?;
    let h: Option<u32> = kwargs.get("h")?;
    let height_kw: Option<u32> = kwargs.get("height")?;
    let fit: Option<String> = kwargs.get("fit")?;
    let fm: Option<String> = kwargs.get("fm")?;
    let format_kw: Option<String> = kwargs.get("format")?;
    let q: Option<u8> = kwargs.get("q")?;
    let quality_kw: Option<u8> = kwargs.get("quality")?;
    let focal_kw: Option<Value> = kwargs.get("focal")?;
    kwargs.assert_all_used()?;

    if value.is_undefined() || value.is_none() {
        return Ok(String::new());
    }

    let extracted = extract_asset_input(&value);
    let Some(asset_path) = extracted.path else {
        return Ok(String::new());
    };

    // SVGs cannot be raster-transformed; return the raw public asset URL directly.
    let sidecar_mime = media_resolver
        .resolve_metadata(&asset_path)
        .and_then(|m| m.mime_type);
    if is_svg_asset(
        &asset_path,
        sidecar_mime.as_deref().or(extracted.mime_type.as_deref()),
    ) {
        let resolved_raw = media_resolver.resolve_raw_url(&asset_path);
        if sanitize_asset_path(&asset_path).is_none() {
            return Ok(String::new());
        }
        return Ok(extracted
            .url
            .filter(|u| is_safe_raw_asset_url(u) && u.starts_with('/'))
            .unwrap_or(resolved_raw));
    }

    let focal_point = focal_kw
        .as_ref()
        .and_then(parse_focal_point_value)
        .or(extracted.focal_point);

    let request = ImageTransformRequest {
        width: w.or(width_kw),
        height: h.or(height_kw),
        preset,
        fit,
        format: fm.or(format_kw),
        quality: q.or(quality_kw),
        focal_point,
    };

    Ok(media_resolver.resolve_url(&asset_path, &request))
}

// =============================================================================
// Shared Asset & Value Extraction Helpers (used by filters & functions)
// =============================================================================

#[derive(Debug, Default)]
pub(crate) struct ExtractedAsset {
    pub path: Option<String>,
    pub url: Option<String>,
    pub alt: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub focal_point: Option<[f32; 2]>,
    pub mime_type: Option<String>,
}

pub(crate) fn extract_asset_input(value: &Value) -> ExtractedAsset {
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        return ExtractedAsset {
            path: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
            ..ExtractedAsset::default()
        };
    }

    if value.kind() == ValueKind::Map {
        let url = value
            .get_attr("url")
            .ok()
            .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
            .filter(|s| !s.is_empty());
        let path = value
            .get_attr("path")
            .ok()
            .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
            .filter(|s| !s.is_empty())
            .or_else(|| url.clone());
        let alt = value
            .get_attr("alt")
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned));
        let width = value
            .get_attr("width")
            .ok()
            .and_then(|v| u32::try_from(v.as_i64()?).ok());
        let height = value
            .get_attr("height")
            .ok()
            .and_then(|v| u32::try_from(v.as_i64()?).ok());
        let focal_point = value
            .get_attr("focal_point")
            .ok()
            .and_then(|v| parse_focal_point_value(&v));
        let mime_type = value
            .get_attr("mime_type")
            .ok()
            .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
            .filter(|s| !s.is_empty());

        return ExtractedAsset {
            path,
            url,
            alt,
            width,
            height,
            focal_point,
            mime_type,
        };
    }

    ExtractedAsset::default()
}

pub(crate) fn parse_focal_point_value(val: &Value) -> Option<[f32; 2]> {
    if val.is_undefined() || val.is_none() {
        return None;
    }

    let validate = |x: f32, y: f32| -> Option<[f32; 2]> {
        if x.is_finite() && y.is_finite() && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y) {
            Some([if x == 0.0 { 0.0 } else { x }, if y == 0.0 { 0.0 } else { y }])
        } else {
            None
        }
    };

    if let Some(s) = val.as_str() {
        let parts: Vec<&str> = s.split([',', '-']).collect();
        if parts.len() == 2 {
            let x = parts[0].trim().parse::<f32>().ok()?;
            let y = parts[1].trim().parse::<f32>().ok()?;
            return validate(x, y);
        }
        return None;
    }

    if val.kind() == ValueKind::Seq {
        let items: Vec<Value> = val.try_iter().ok()?.collect();
        if items.len() == 2 {
            let x = value_as_f32(&items[0])?;
            let y = value_as_f32(&items[1])?;
            return validate(x, y);
        }
        return None;
    }

    if val.kind() == ValueKind::Map {
        let x = value_as_f32(&val.get_attr("x").ok()?)?;
        let y = value_as_f32(&val.get_attr("y").ok()?)?;
        return validate(x, y);
    }

    None
}

fn value_as_f32(val: &Value) -> Option<f32> {
    if let Ok(f) = f64::try_from(val.clone()) {
        #[allow(clippy::cast_possible_truncation)]
        return Some(f as f32);
    }
    if let Some(i) = val.as_i64() {
        #[allow(clippy::cast_precision_loss)]
        return Some(i as f32);
    }
    val.as_str()?.trim().parse::<f32>().ok()
}

pub(crate) fn sanitize_asset_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }

    let mut segments = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            std::path::Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty() || s.contains(':') || s.starts_with('.') {
                    return None;
                }
                segments.push(s);
            }
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }

    if segments.is_empty() {
        None
    } else {
        Some(segments.join("/"))
    }
}

fn is_safe_url_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn percent_encode_path_segments(path: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(path.len());
    for (idx, segment) in path.split('/').enumerate() {
        if idx > 0 {
            out.push('/');
        }
        for &byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
                out.push(char::from(byte));
            } else {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

fn format_focal_coord(v: f32) -> String {
    let formatted = format!("{v:.2}");
    let trimmed = formatted.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn value_to_string(value: &Value) -> String {
    if let Some(s) = value.as_str() {
        s.to_owned()
    } else {
        value.to_string()
    }
}

fn fold_latin_char(ch: char) -> Option<&'static str> {
    match ch {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' => Some("a"),
        'æ' | 'Æ' => Some("ae"),
        'ç' | 'Ç' => Some("c"),
        'è' | 'é' | 'ê' | 'ë' | 'È' | 'É' | 'Ê' | 'Ë' => Some("e"),
        'ì' | 'í' | 'î' | 'ï' | 'Ì' | 'Í' | 'Î' | 'Ï' => Some("i"),
        'ñ' | 'Ñ' => Some("n"),
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' => Some("o"),
        'œ' | 'Œ' => Some("oe"),
        'ß' => Some("ss"),
        'ù' | 'ú' | 'û' | 'ü' | 'Ù' | 'Ú' | 'Û' | 'Ü' => Some("u"),
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => Some("y"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minijinja::{AutoEscape, context};

    struct MockSignedResolver;

    impl MediaUrlResolver for MockSignedResolver {
        fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
            let base = DefaultMediaUrlResolver.resolve_url(asset_path, request);
            if base.contains("/img/custom/") {
                let sep = if base.contains('?') { '&' } else { '?' };
                format!("{base}{sep}s=deadbeef")
            } else {
                base
            }
        }
    }

    fn test_env(resolver: Arc<dyn MediaUrlResolver>) -> Environment<'static> {
        let mut env = Environment::new();
        env.set_auto_escape_callback(|_| AutoEscape::Html);
        register_filters(&mut env, resolver);
        env
    }

    #[test]
    fn markdown_filter_sanitizes_xss_and_marks_safe() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));
        let rendered = env
            .render_str(
                "{{ md | markdown }}",
                context! { md => "**Hello** <script>alert(1)</script>" },
            )
            .unwrap();
        assert!(rendered.contains("<strong>Hello</strong>"));
        assert!(!rendered.contains("<script>"));
        assert!(!rendered.contains("&lt;strong&gt;"));
    }

    #[test]
    fn markdown_filter_handles_already_augmented_markdown_map_and_sanitizes_xss() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));
        let rendered = env
            .render_str(
                "{{ md | markdown }}",
                context! {
                    md => context! {
                        html => "<p><strong>Ready</strong></p><script>alert(1)</script>",
                        toc => Vec::<String>::new(),
                        plain_text => "Ready",
                    }
                },
            )
            .unwrap();
        assert!(
            rendered.contains("<p><strong>Ready</strong></p>"),
            "expected rendered HTML, got: {rendered}"
        );
        assert!(!rendered.contains("<script>"), "XSS must be stripped: {rendered}");
        assert!(
            !rendered.contains("plain_text") && !rendered.contains("\"html\""),
            "must not stringify augmented map as raw JSON: {rendered}"
        );
    }

    #[test]
    fn date_format_filter_supports_rfc3339_naive_datetime_and_date() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));

        let rfc = env
            .render_str(
                "{{ dt | date_format('%B %d, %Y') }}",
                context! { dt => "2026-12-09T14:30:00Z" },
            )
            .unwrap();
        assert_eq!(rfc, "December 09, 2026");

        let naive = env
            .render_str(
                "{{ dt | date_format('%Y/%m/%d %H:%M') }}",
                context! { dt => "2026-04-15 09:45:00" },
            )
            .unwrap();
        assert_eq!(naive, "2026&#x2f;04&#x2f;15 09:45");

        let date_only = env
            .render_str(
                "{{ d | date_format('%Y-%m-%d') }}",
                context! { d => "2026-01-05" },
            )
            .unwrap();
        assert_eq!(date_only, "2026-01-05");
    }

    #[test]
    fn widont_filter_inserts_nbsp_and_stays_auto_escaped() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));
        let out = env
            .render_str(
                "{{ t | widont }}",
                context! { t => "Prevent typographic <b>orphans</b>" },
            )
            .unwrap();
        assert_eq!(out, "Prevent typographic\u{00A0}&lt;b&gt;orphans&lt;&#x2f;b&gt;");

        let single = env
            .render_str("{{ t | widont }}", context! { t => "Single" })
            .unwrap();
        assert_eq!(single, "Single");
    }

    #[test]
    fn truncate_words_filter_truncates_with_default_and_custom_suffix() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));
        let truncated = env
            .render_str(
                "{{ s | truncate_words(3) }}",
                context! { s => "one two three four five" },
            )
            .unwrap();
        assert_eq!(truncated, "one two three...");

        let custom = env
            .render_str(
                "{{ s | truncate_words(2, ' [...]') }}",
                context! { s => "alpha beta gamma" },
            )
            .unwrap();
        assert_eq!(custom, "alpha beta [...]");

        let untouched = env
            .render_str(
                "{{ s | truncate_words(5) }}",
                context! { s => "short text" },
            )
            .unwrap();
        assert_eq!(untouched, "short text");
    }

    #[test]
    fn reading_time_filter_handles_empty_short_and_custom_wpm() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));
        assert_eq!(
            env.render_str("{{ '' | reading_time }}", context! {})
                .unwrap(),
            "0"
        );
        assert_eq!(
            env.render_str("{{ 'just a few words' | reading_time }}", context! {})
                .unwrap(),
            "1"
        );
        let words_401 = "word ".repeat(401);
        assert_eq!(
            env.render_str("{{ t | reading_time }}", context! { t => words_401.clone() })
                .unwrap(),
            "3"
        );
        assert_eq!(
            env.render_str("{{ t | reading_time(100) }}", context! { t => words_401 })
                .unwrap(),
            "5"
        );
    }

    #[test]
    fn slugify_filter_produces_ascii_slugs() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));
        let out = env
            .render_str(
                "{{ s | slugify }}",
                context! { s => "  Café & Résumé: Stoke's 2026 Release!  " },
            )
            .unwrap();
        assert_eq!(out, "cafe-resume-stokes-2026-release");
    }

    #[test]
    fn absolute_url_filter_resolves_explicit_and_site_context_urls() {
        let env = test_env(Arc::new(DefaultMediaUrlResolver));

        assert_eq!(
            env.render_str(
                "{{ '/articles/hello' | absolute_url }}",
                context! { site => context! { url => "https://stoke.rs/" } },
            )
            .unwrap(),
            "https:&#x2f;&#x2f;stoke.rs&#x2f;articles&#x2f;hello"
        );

        assert_eq!(
            env.render_str(
                "{{ 'about' | absolute_url('https://example.org') }}",
                context! {},
            )
            .unwrap(),
            "https:&#x2f;&#x2f;example.org&#x2f;about"
        );

        assert_eq!(
            env.render_str(
                "{{ 'https://cdn.example.com/a.png' | absolute_url('https://stoke.rs') }}",
                context! {},
            )
            .unwrap(),
            "https:&#x2f;&#x2f;cdn.example.com&#x2f;a.png"
        );
    }

    #[test]
    fn image_filter_supports_presets_custom_params_asset_refs_and_custom_resolver() {
        let default_env = test_env(Arc::new(DefaultMediaUrlResolver));
        let preset_url = default_env
            .render_str(
                "{{ 'heroes/cover.jpg' | image(preset='hero') }}",
                context! {},
            )
            .unwrap();
        assert_eq!(preset_url, "&#x2f;img&#x2f;hero&#x2f;heroes&#x2f;cover.jpg");

        let custom_url = default_env
            .render_str(
                "{{ asset | image(w=800, h=450, fit='cover', fm='webp', q=85) }}",
                context! {
                    asset => context! {
                        path => "heroes/cover.jpg",
                        focal_point => vec![0.25, 0.75],
                    }
                },
            )
            .unwrap();
        assert_eq!(
            custom_url,
            "&#x2f;img&#x2f;custom&#x2f;heroes&#x2f;cover.jpg?w=800&amp;h=450&amp;fit=cover&amp;fm=webp&amp;q=85&amp;fp=0.25,0.75"
        );

        let signed_env = test_env(Arc::new(MockSignedResolver));
        let signed = signed_env
            .render_str("{{ 'a.png' | image(w=400, fm='avif') }}", context! {})
            .unwrap();
        assert!(signed.contains("s=deadbeef"));
    }

    #[test]
    fn regression_widont_utf8_whitespace_and_filter_hardening() {
        // Multi-byte UTF-8 whitespace (NBSP, em-space, ideographic space) and double widont must never panic.
        assert_eq!(apply_widont("Bonjour\u{00A0}monde"), "Bonjour\u{00A0}monde");
        assert_eq!(apply_widont("Alpha\u{2003}Beta"), "Alpha\u{00A0}Beta");
        assert_eq!(apply_widont("日本語\u{3000}テスト"), "日本語\u{00A0}テスト");
        assert_eq!(apply_widont(&apply_widont("One two three")), "One two\u{00A0}three");
        assert_eq!(apply_widont("Line one\nWord"), "Line one\nWord");

        let env = test_env(Arc::new(DefaultMediaUrlResolver));

        // DefaultMediaUrlResolver percent-encodes spaces/commas to prevent srcset injection and drops out-of-range focal.
        let encoded = DefaultMediaUrlResolver.resolve_url(
            "heroes/my file 2x, evil.png",
            &ImageTransformRequest {
                width: Some(400),
                focal_point: Some([50.0, 50.0]),
                ..ImageTransformRequest::default()
            },
        );
        assert_eq!(
            encoded,
            "/img/custom/heroes/my%20file%202x%2C%20evil.png?w=400"
        );
        assert_eq!(
            DefaultMediaUrlResolver.resolve_url(
                "heroes/a.png",
                &ImageTransformRequest {
                    preset: Some("custom".to_owned()),
                    ..ImageTransformRequest::default()
                },
            ),
            "/img/custom/heroes/a.png"
        );

        // absolute_url handles uppercase schemes, mailto/tel, and rejects protocol-relative + javascript:.
        assert_eq!(
            env.render_str("{{ 'HTTPS://CDN.EXAMPLE/a.png' | absolute_url('https://stoke.rs') }}", context! {}).unwrap(),
            "HTTPS:&#x2f;&#x2f;CDN.EXAMPLE&#x2f;a.png"
        );
        assert_eq!(
            env.render_str("{{ 'mailto:hi@stoke.rs' | absolute_url('https://stoke.rs') }}", context! {}).unwrap(),
            "mailto:hi@stoke.rs"
        );
        assert_eq!(
            env.render_str("{{ '//evil.example/x' | absolute_url('https://stoke.rs') }}", context! {}).unwrap(),
            ""
        );
        assert_eq!(
            env.render_str("{{ 'javascript:alert(1)' | absolute_url }}", context! {}).unwrap(),
            ""
        );

        // truncate_words handles huge n safely without OOM, and reading_time ignores HTML tags.
        assert_eq!(
            env.render_str("{{ 'short text' | truncate_words(999999999) }}", context! {}).unwrap(),
            "short text"
        );
        let html_two_words = "<div class=\"a b c d e f\"><p data-x=\"1 2 3\">Hello <strong>world</strong></p></div>";
        assert_eq!(
            env.render_str("{{ h | reading_time(1) }}", context! { h => html_two_words }).unwrap(),
            "2"
        );
    }
}
