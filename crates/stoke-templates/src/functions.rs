//! Global MiniJinja query & rendering functions (`T2.3`).
//!
//! Registers Stoke's built-in template global functions:
//! - `collection(handle, sort=..., limit=..., offset=..., page=..., per_page=..., site=..., where=..., taxonomy=..., term=...)`
//! - `entry_by_id(id)`
//! - `nav(handle)`
//! - `taxonomy(handle)`
//! - `global(handle)`
//! - `picture(asset, preset=..., w=..., h=..., fit=..., q=..., sizes=..., class=..., loading=..., decoding=..., alt=..., widths=...)`
//! - `render_blocks(blocks)` — 4-layer hardened block partial dispatcher (`R2.1 §5.2–5.4`)

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use indexmap::IndexMap;
use minijinja::value::{Kwargs, ValueKind};
use minijinja::{Environment, Error, ErrorKind, State, Value};
use serde_json::Value as JsonValue;

use stoke_core::config::SiteConfig;
use stoke_core::fs::SafePath;
use stoke_core::models::{Entry, SortDirection, Term};
use stoke_core::query::EntryQuery;
use stoke_core::schema::{FieldType, FieldValue};
use stoke_core::store::ContentGraph;

use crate::cascade::{ResolvedNavNode, resolve_nav_node};
use crate::engine::{RenderScope, with_optional_render_scope, with_render_scope};
use crate::filters::{
    ImageTransformRequest, MediaUrlResolver, extract_asset_input, parse_focal_point_value,
};
use crate::lazy_entry::{LazyEntry, raw_field_value_to_minijinja, term_to_value};
use crate::router::{is_entry_visible, normalize_request_path};

/// Maximum nested `render_blocks()` recursion depth enforced across fresh MiniJinja `Vm` stacks (`R2.1 §5.2`).
pub const MAX_BLOCK_RENDER_DEPTH: usize = 8;

/// Default page size when `collection(..., page=N)` is called without `per_page`.
const DEFAULT_PER_PAGE: usize = 10;

thread_local! {
    static BLOCK_RENDER_DEPTH: Cell<usize> = const { Cell::new(0) };
}

struct BlockDepthGuard;

impl BlockDepthGuard {
    fn enter() -> Result<Self, Error> {
        BLOCK_RENDER_DEPTH.with(|depth| {
            let current = depth.get();
            if current >= MAX_BLOCK_RENDER_DEPTH {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    format!(
                        "render_blocks recursion depth limit ({MAX_BLOCK_RENDER_DEPTH}) exceeded"
                    ),
                ));
            }
            depth.set(current + 1);
            Ok(Self)
        })
    }
}

impl Drop for BlockDepthGuard {
    fn drop(&mut self) {
        BLOCK_RENDER_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Validates a Replicator/Aesop block handle against Stoke's strict `^[a-z0-9_]+$` grammar (`1..=64` ASCII bytes).
#[must_use]
pub fn is_valid_block_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Registers all Stoke global functions on `env`.
pub(crate) fn register_functions(
    env: &mut Environment<'static>,
    templates_root: PathBuf,
    strict_missing_blocks: bool,
    media_resolver: Arc<dyn MediaUrlResolver>,
) {
    env.add_function("collection", fn_collection);
    env.add_function("entry_by_id", fn_entry_by_id);
    env.add_function("nav", fn_nav);
    env.add_function("taxonomy", fn_taxonomy);
    env.add_function("global", fn_global);

    let pic_resolver = Arc::clone(&media_resolver);
    env.add_function("picture", move |state: &State<'_, '_>, asset: Value, kwargs: Kwargs| {
        fn_picture(state, asset, kwargs, pic_resolver.as_ref())
    });

    env.add_function(
        "render_blocks",
        move |state: &State<'_, '_>, blocks: Value| {
            render_blocks_impl(state, blocks, &templates_root, strict_missing_blocks)
        },
    );
}

// =============================================================================
// Query Global Functions
// =============================================================================

/// Queries a collection via [`EntryQuery`], enforcing published & `published_at <= now` visibility
/// unless the active [`RenderScope`] enables `include_drafts`.
fn fn_collection(_state: &State<'_, '_>, handle: &str, kwargs: Kwargs) -> Result<Value, Error> {
    let sort: Option<String> = kwargs.get("sort")?;
    let limit: Option<usize> = kwargs.get("limit")?;
    let offset: Option<usize> = kwargs.get("offset")?;
    let page: Option<usize> = kwargs.get("page")?;
    let per_page: Option<usize> = kwargs.get("per_page")?;
    let site_override: Option<String> = kwargs.get("site")?;
    let site_fallback: Option<bool> = kwargs.get("site_fallback")?;
    let where_map: Option<Value> = kwargs.get("where")?;
    let taxonomy: Option<String> = kwargs.get("taxonomy")?;
    let term: Option<String> = kwargs.get("term")?;
    kwargs.assert_all_used()?;

    with_render_scope(|scope| {
        let target_site = site_override.as_deref().unwrap_or(scope.site.as_str());
        let mut query = EntryQuery::new(&scope.graph)
            .collection(handle)
            .site(target_site);

        if site_fallback.unwrap_or(false) {
            query = query.with_site_fallback(true);
        }

        if scope.include_drafts {
            query = query.include_drafts().include_future();
        }

        if let Some(now) = scope.now {
            query = query.as_of(now);
        }

        if let Some(where_val) = &where_map {
            query = apply_where_clauses(query, where_val)?;
        }

        if let (Some(tax), Some(term_slug)) = (taxonomy.as_deref(), term.as_deref()) {
            query = query.where_taxonomy(tax, term_slug);
        } else if taxonomy.is_some() ^ term.is_some() {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "collection() requires both 'taxonomy' and 'term' kwargs together",
            ));
        }

        if let Some(sort_spec) = sort.as_deref()
            && let Some((field, dir)) = parse_sort_spec(sort_spec)
        {
            query = query.sort_by(field, dir);
        }

        if let Some(page_num) = page {
            let paged = query.paginate(page_num, per_page.unwrap_or(DEFAULT_PER_PAGE));
            let items: Vec<Value> = paged
                .items
                .into_iter()
                .map(|entry| Value::from_object(LazyEntry::new(Arc::clone(&scope.graph), entry)))
                .collect();
            return Ok(Value::from_iter([
                ("items".to_owned(), Value::from(items)),
                ("total".to_owned(), Value::from(paged.total)),
                ("page".to_owned(), Value::from(paged.page)),
                ("per_page".to_owned(), Value::from(paged.per_page)),
                ("total_pages".to_owned(), Value::from(paged.total_pages)),
                ("has_prev".to_owned(), Value::from(paged.has_prev)),
                ("has_next".to_owned(), Value::from(paged.has_next)),
            ]));
        }

        if let Some(off) = offset {
            query = query.offset(off);
        }
        if let Some(lim) = limit {
            query = query.limit(lim);
        }

        let items: Vec<Value> = query
            .get()
            .into_iter()
            .map(|entry| Value::from_object(LazyEntry::new(Arc::clone(&scope.graph), entry)))
            .collect();

        Ok(Value::from(items))
    })?
}

/// Looks up a single entry by ID, returning a [`LazyEntry`] if found and visible, else `None`.
fn fn_entry_by_id(_state: &State<'_, '_>, id: &str) -> Result<Value, Error> {
    with_render_scope(|scope| {
        let now = scope.effective_now();
        match scope.graph.entry(id) {
            Some(entry) if is_entry_visible(entry, scope.include_drafts, now) => {
                Value::from_object(LazyEntry::new(Arc::clone(&scope.graph), Arc::clone(entry)))
            }
            _ => Value::from(()),
        }
    })
}

/// Resolves a navigation tree by handle for the active site (with fallback chain) and sets
/// `is_current` / `is_parent` active-trail flags against `RenderScope.current_path`.
fn fn_nav(_state: &State<'_, '_>, handle: &str) -> Result<Value, Error> {
    with_render_scope(|scope| {
        let site = active_site_config(scope);
        let site_chain = scope.graph.resolve_site_fallback_chain(&site.handle);
        let now = scope.effective_now();
        let current_path = normalize_request_path(&scope.current_path);

        for candidate_site in &site_chain {
            if let Some(nav_tree) = scope
                .graph
                .navigations
                .get(&(candidate_site.clone(), handle.to_owned()))
            {
                let resolved: Vec<ResolvedNavNode> = nav_tree
                    .tree
                    .iter()
                    .filter_map(|node| {
                        resolve_nav_node(
                            &scope.graph,
                            &site,
                            node,
                            &current_path,
                            scope.include_drafts,
                            now,
                            0,
                        )
                    })
                    .collect();
                return Value::from_serialize(&resolved);
            }
        }

        Value::from(Vec::<Value>::new())
    })
}

/// Returns taxonomy metadata and terms (with visible entry counts) for the active site.
fn fn_taxonomy(_state: &State<'_, '_>, handle: &str) -> Result<Value, Error> {
    with_render_scope(|scope| {
        let Some(tax) = scope.graph.taxonomies.get(handle) else {
            return Value::from(());
        };

        let site_chain = scope.graph.resolve_site_fallback_chain(&scope.site);
        let mut terms_by_slug: BTreeMap<String, Arc<Term>> = BTreeMap::new();

        // Walk from primary site to fallback sites so local site terms win per slug.
        for candidate_site in &site_chain {
            let mut site_terms: Vec<&Arc<Term>> = scope
                .graph
                .terms_by_id
                .values()
                .filter(|t| t.taxonomy == handle && &t.site == candidate_site)
                .collect();
            site_terms.sort_by(|a, b| a.slug.cmp(&b.slug).then_with(|| a.id.cmp(&b.id)));
            for term in site_terms {
                terms_by_slug
                    .entry(term.slug.clone())
                    .or_insert_with(|| Arc::clone(term));
            }
        }

        let mut term_values: Vec<Value> = Vec::with_capacity(terms_by_slug.len());
        let counts_by_slug = count_visible_entries_by_term(scope, handle, &terms_by_slug);
        for term in terms_by_slug.values() {
            let entry_count = counts_by_slug.get(&term.slug).copied().unwrap_or(0);

            let base_term = term_to_value(term);
            let mut pairs: Vec<(String, Value)> = Vec::new();
            if let Ok(keys) = base_term.try_iter() {
                for k in keys {
                    if let Some(ks) = k.as_str()
                        && let Ok(v) = base_term.get_item(&k)
                    {
                        pairs.push((ks.to_owned(), v));
                    }
                }
            }
            pairs.push(("entry_count".to_owned(), Value::from(entry_count)));
            pairs.push(("count".to_owned(), Value::from(entry_count)));
            term_values.push(Value::from_iter(pairs));
        }

        Value::from_iter([
            ("handle".to_owned(), Value::from(tax.handle.as_str())),
            ("title".to_owned(), Value::from(tax.title.as_str())),
            (
                "route".to_owned(),
                tax.route
                    .as_deref()
                    .map(Value::from)
                    .unwrap_or_else(|| Value::from(())),
            ),
            (
                "template".to_owned(),
                tax.template
                    .as_deref()
                    .map(Value::from)
                    .unwrap_or_else(|| Value::from(())),
            ),
            (
                "layout".to_owned(),
                tax.layout
                    .as_deref()
                    .map(Value::from)
                    .unwrap_or_else(|| Value::from(())),
            ),
            (
                "sites".to_owned(),
                Value::from(
                    tax.sites
                        .iter()
                        .map(|s| Value::from(s.as_str()))
                        .collect::<Vec<Value>>(),
                ),
            ),
            ("terms".to_owned(), Value::from(term_values)),
        ])
    })
}

/// Returns merged global set fields for the active site across its fallback chain.
fn fn_global(_state: &State<'_, '_>, handle: &str) -> Result<Value, Error> {
    with_render_scope(|scope| {
        let site_chain = scope.graph.resolve_site_fallback_chain(&scope.site);
        let mut merged: IndexMap<String, Value> = IndexMap::new();
        let mut found = false;

        // Walk furthest fallback -> primary site so local site values override fallbacks.
        for candidate_site in site_chain.iter().rev() {
            if let Some(global_set) = scope
                .graph
                .globals
                .get(&(candidate_site.clone(), handle.to_owned()))
            {
                found = true;
                for (k, fv) in &global_set.data {
                    merged.insert(k.clone(), raw_field_value_to_minijinja(fv));
                }
            }
        }

        if !found {
            return Value::from(());
        }

        Value::from_iter(merged)
    })
}

// =============================================================================
// Responsive `<picture>` Helper
// =============================================================================

/// Emits a responsive `<picture>` element with AVIF and WebP `<source>` elements, a fallback
/// `<img>`, intrinsic `width`/`height`, mandatory `alt`, and strict HTML attribute escaping.
fn fn_picture(
    _state: &State<'_, '_>,
    asset: Value,
    kwargs: Kwargs,
    media_resolver: &dyn MediaUrlResolver,
) -> Result<Value, Error> {
    let preset: Option<String> = kwargs.get("preset")?;
    let w: Option<u32> = kwargs.get("w")?;
    let width_kw: Option<u32> = kwargs.get("width")?;
    let h: Option<u32> = kwargs.get("h")?;
    let height_kw: Option<u32> = kwargs.get("height")?;
    let fit: Option<String> = kwargs.get("fit")?;
    let q: Option<u8> = kwargs.get("q")?;
    let quality_kw: Option<u8> = kwargs.get("quality")?;
    let sizes: Option<String> = kwargs.get("sizes")?;
    let class: Option<String> = kwargs.get("class")?;
    let loading: Option<String> = kwargs.get("loading")?;
    let decoding: Option<String> = kwargs.get("decoding")?;
    let alt_kw: Option<String> = kwargs.get("alt")?;
    let widths_val: Option<Value> = kwargs.get("widths")?;
    let focal_kw: Option<Value> = kwargs.get("focal")?;
    kwargs.assert_all_used()?;

    if asset.is_undefined() || asset.is_none() {
        return Ok(Value::from_safe_string(String::new()));
    }

    let extracted = extract_asset_input(&asset);
    let Some(asset_path) = extracted.path else {
        return Ok(Value::from_safe_string(String::new()));
    };

    let resolved_meta = media_resolver.resolve_metadata(&asset_path);
    let preset_dims = preset.as_deref().and_then(|name| {
        media_resolver
            .preset_dimensions(name)
            .or_else(|| lookup_preset_dimensions(name))
    });

    let explicit_w = w.or(width_kw).filter(|&v| v > 0);
    let explicit_h = h.or(height_kw).filter(|&v| v > 0);

    let src_w = extracted
        .width
        .or_else(|| resolved_meta.as_ref().and_then(|m| m.width))
        .filter(|&v| v > 0);
    let src_h = extracted
        .height
        .or_else(|| resolved_meta.as_ref().and_then(|m| m.height))
        .filter(|&v| v > 0);

    let (intrinsic_width, intrinsic_height) =
        compute_picture_intrinsic_dims(explicit_w, explicit_h, preset_dims, src_w, src_h);

    let alt_text = alt_kw
        .or(extracted.alt)
        .or_else(|| resolved_meta.as_ref().and_then(|m| m.alt.clone()))
        .unwrap_or_default();

    // Only pass explicit focal point overrides (from kwarg or AssetRef) in the transform request;
    // when using a named preset without explicit overrides, let the server-side transform pipeline
    // read the live sidecar `.meta/*.yaml` focal point so pure presets stay on `/img/{preset}/...`.
    let focal_point = focal_kw
        .as_ref()
        .and_then(parse_focal_point_value)
        .or(extracted.focal_point)
        .or_else(|| {
            if preset.is_some() {
                None
            } else {
                resolved_meta.as_ref().and_then(|m| m.focal_point)
            }
        });

    let quality = q.or(quality_kw);
    let widths = parse_widths_list(widths_val.as_ref())?;
    let target_aspect = match (intrinsic_width, intrinsic_height) {
        (Some(tw), Some(th)) if tw > 0 && th > 0 => Some((tw, th)),
        _ => None,
    };

    let base_request = ImageTransformRequest {
        width: explicit_w,
        height: explicit_h,
        preset,
        fit,
        format: None,
        quality,
        focal_point,
    };

    let fallback_src = media_resolver.resolve_url(&asset_path, &base_request);
    if fallback_src.is_empty() {
        return Ok(Value::from_safe_string(String::new()));
    }

    let avif_srcset = build_srcset(
        &asset_path,
        &base_request,
        "avif",
        &widths,
        target_aspect,
        media_resolver,
    );
    let webp_srcset = build_srcset(
        &asset_path,
        &base_request,
        "webp",
        &widths,
        target_aspect,
        media_resolver,
    );
    let fallback_srcset = if widths.is_empty() {
        None
    } else {
        let s = build_srcset_unformatted(
            &asset_path,
            &base_request,
            &widths,
            target_aspect,
            media_resolver,
        );
        (!s.is_empty()).then_some(s)
    };

    let loading_attr = loading.as_deref().unwrap_or("lazy");
    let decoding_attr = decoding.as_deref().unwrap_or("async");

    let mut html = String::with_capacity(256);
    html.push_str("<picture>");

    // AVIF source
    if !avif_srcset.is_empty() {
        html.push_str("<source type=\"image/avif\" srcset=\"");
        push_escaped_attr(&mut html, &avif_srcset);
        html.push('"');
        if let Some(sizes_attr) = sizes.as_deref() {
            html.push_str(" sizes=\"");
            push_escaped_attr(&mut html, sizes_attr);
            html.push('"');
        }
        html.push('>');
    }

    // WebP source
    if !webp_srcset.is_empty() {
        html.push_str("<source type=\"image/webp\" srcset=\"");
        push_escaped_attr(&mut html, &webp_srcset);
        html.push('"');
        if let Some(sizes_attr) = sizes.as_deref() {
            html.push_str(" sizes=\"");
            push_escaped_attr(&mut html, sizes_attr);
            html.push('"');
        }
        html.push('>');
    }

    // Fallback <img>
    html.push_str("<img src=\"");
    push_escaped_attr(&mut html, &fallback_src);
    html.push('"');

    if let Some(srcset) = fallback_srcset.as_deref() {
        html.push_str(" srcset=\"");
        push_escaped_attr(&mut html, srcset);
        html.push('"');
    }
    if let Some(sizes_attr) = sizes.as_deref() {
        html.push_str(" sizes=\"");
        push_escaped_attr(&mut html, sizes_attr);
        html.push('"');
    }

    html.push_str(" alt=\"");
    push_escaped_attr(&mut html, &alt_text);
    html.push('"');

    if let Some(iw) = intrinsic_width {
        html.push_str(&format!(" width=\"{iw}\""));
    }
    if let Some(ih) = intrinsic_height {
        html.push_str(&format!(" height=\"{ih}\""));
    }
    if let Some(cls) = class.as_deref() {
        html.push_str(" class=\"");
        push_escaped_attr(&mut html, cls);
        html.push('"');
    }

    html.push_str(" loading=\"");
    push_escaped_attr(&mut html, loading_attr);
    html.push('"');

    html.push_str(" decoding=\"");
    push_escaped_attr(&mut html, decoding_attr);
    html.push_str("\"></picture>");

    Ok(Value::from_safe_string(html))
}

fn scale_proportional_dim(primary: u32, numerator: u32, denominator: u32) -> u32 {
    if denominator == 0 {
        return primary.max(1);
    }
    let scaled = (f64::from(primary) * f64::from(numerator)) / f64::from(denominator);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        scaled.round().clamp(1.0, f64::from(u32::MAX)) as u32
    }
}

fn compute_picture_intrinsic_dims(
    explicit_w: Option<u32>,
    explicit_h: Option<u32>,
    preset_dims: Option<(Option<u32>, Option<u32>)>,
    src_w: Option<u32>,
    src_h: Option<u32>,
) -> (Option<u32>, Option<u32>) {
    let derive_from_aspect = |w_opt: Option<u32>, h_opt: Option<u32>| -> (Option<u32>, Option<u32>) {
        match (w_opt, h_opt) {
            (Some(w), Some(h)) => (Some(w), Some(h)),
            (Some(w), None) => {
                if let (Some(pw), Some(ph)) = preset_dims.unwrap_or((None, None))
                    && pw > 0
                    && ph > 0
                {
                    (Some(w), Some(scale_proportional_dim(w, ph, pw)))
                } else if let (Some(sw), Some(sh)) = (src_w, src_h) {
                    (Some(w), Some(scale_proportional_dim(w, sh, sw)))
                } else {
                    (Some(w), None)
                }
            }
            (None, Some(h)) => {
                if let (Some(pw), Some(ph)) = preset_dims.unwrap_or((None, None))
                    && pw > 0
                    && ph > 0
                {
                    (Some(scale_proportional_dim(h, pw, ph)), Some(h))
                } else if let (Some(sw), Some(sh)) = (src_w, src_h) {
                    (Some(scale_proportional_dim(h, sw, sh)), Some(h))
                } else {
                    (None, Some(h))
                }
            }
            (None, None) => (None, None),
        }
    };

    if explicit_w.is_some() || explicit_h.is_some() {
        return derive_from_aspect(explicit_w, explicit_h);
    }

    if let Some((pw, ph)) = preset_dims
        && (pw.is_some() || ph.is_some())
    {
        return match (pw, ph) {
            (Some(w), Some(h)) => (Some(w), Some(h)),
            (Some(w), None) => {
                let h = match (src_w, src_h) {
                    (Some(sw), Some(sh)) => Some(scale_proportional_dim(w, sh, sw)),
                    _ => None,
                };
                (Some(w), h)
            }
            (None, Some(h)) => {
                let w = match (src_w, src_h) {
                    (Some(sw), Some(sh)) => Some(scale_proportional_dim(h, sw, sh)),
                    _ => None,
                };
                (w, Some(h))
            }
            (None, None) => (src_w, src_h),
        };
    }

    (src_w, src_h)
}

fn build_srcset_request(
    base: &ImageTransformRequest,
    width: u32,
    format: Option<&str>,
    target_aspect: Option<(u32, u32)>,
) -> ImageTransformRequest {
    let mut req = base.clone();
    req.width = Some(width);
    if base.height.is_some() || base.preset.is_some() {
        if let Some((tw, th)) = target_aspect {
            req.height = Some(scale_proportional_dim(width, th, tw));
        } else {
            req.height = None;
        }
    }
    if let Some(fmt) = format {
        req.format = Some(fmt.to_owned());
    }
    req
}

fn build_srcset(
    asset_path: &str,
    base: &ImageTransformRequest,
    format: &str,
    widths: &[u32],
    target_aspect: Option<(u32, u32)>,
    resolver: &dyn MediaUrlResolver,
) -> String {
    if widths.is_empty() {
        let mut req = base.clone();
        req.format = Some(format.to_owned());
        return resolver.resolve_url(asset_path, &req);
    }

    widths
        .iter()
        .filter_map(|&w| {
            let req = build_srcset_request(base, w, Some(format), target_aspect);
            let url = resolver.resolve_url(asset_path, &req);
            (!url.is_empty()).then(|| format!("{url} {w}w"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn build_srcset_unformatted(
    asset_path: &str,
    base: &ImageTransformRequest,
    widths: &[u32],
    target_aspect: Option<(u32, u32)>,
    resolver: &dyn MediaUrlResolver,
) -> String {
    widths
        .iter()
        .filter_map(|&w| {
            let req = build_srcset_request(base, w, None, target_aspect);
            let url = resolver.resolve_url(asset_path, &req);
            (!url.is_empty()).then(|| format!("{url} {w}w"))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_widths_list(val: Option<&Value>) -> Result<Vec<u32>, Error> {
    let Some(v) = val else {
        return Ok(Vec::new());
    };
    if v.is_undefined() || v.is_none() {
        return Ok(Vec::new());
    }
    let iter = v.try_iter().map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            "picture() 'widths' must be a sequence of positive integers",
        )
    })?;

    let mut widths = Vec::new();
    for item in iter {
        let n = item
            .as_i64()
            .and_then(|i| u32::try_from(i).ok())
            .filter(|&w| w > 0)
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    "picture() 'widths' entries must be positive integers",
                )
            })?;
        widths.push(n);
    }
    Ok(widths)
}

fn lookup_preset_dimensions(preset: &str) -> Option<(Option<u32>, Option<u32>)> {
    with_optional_render_scope(|scope| {
        scope
            .graph
            .config
            .media
            .presets
            .get(preset)
            .map(|p| (p.width, p.height))
    })
    .flatten()
    .or_else(|| {
        stoke_core::config::MediaConfig::default()
            .presets
            .get(preset)
            .map(|p| (p.width, p.height))
    })
}

fn push_escaped_attr(out: &mut String, raw: &str) {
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

// =============================================================================
// Hardened `render_blocks()` Dispatcher (R2.1 §5.2–5.4)
// =============================================================================

/// Safely renders an ordered sequence of Replicator/Aesop blocks via `templates/blocks/{block_type}.html`.
///
/// Enforces all 4 security layers from `R2.1 §5.2–5.4`:
/// 1. Strict `^[a-z0-9_]+$` handle allowlist (`is_valid_block_handle`)
/// 2. `SafePath::resolve(templates_root, &format!("blocks/{block_type}.html"))`
/// 3. Direct `state.env().get_template(&rel_template)` (bypassing relative path joining)
/// 4. Unspoofable `thread_local!` RAII `BlockDepthGuard` (`MAX_BLOCK_RENDER_DEPTH = 8`)
pub(crate) fn render_blocks_impl(
    state: &State<'_, '_>,
    blocks: Value,
    templates_root: &Path,
    strict_missing: bool,
) -> Result<Value, Error> {
    if blocks.is_undefined() || blocks.is_none() {
        return Ok(Value::from_safe_string(String::new()));
    }

    // Layer 4: Unspoofable RAII recursion depth guard across nested MiniJinja VMs.
    let _depth_guard = BlockDepthGuard::enter()?;

    let iter = blocks.try_iter().map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            "render_blocks() expects a sequence of blocks",
        )
    })?;

    let mut html = String::new();
    for block in iter {
        // Skip explicitly disabled blocks (`enabled: false`).
        if let Ok(enabled) = block.get_attr("enabled")
            && enabled.kind() == ValueKind::Bool
            && !enabled.is_true()
        {
            continue;
        }

        let block_type_val = block
            .get_attr("block_type")
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_none())
            .or_else(|| block.get_attr("type").ok())
            .unwrap_or(Value::UNDEFINED);

        let Some(block_type) = block_type_val.as_str() else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "render_blocks() block missing string 'type'/'block_type'",
            ));
        };

        // Layer 1: Strict block handle allowlist (`^[a-z0-9_]+$`, 1..=64).
        if !is_valid_block_handle(block_type) {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("unsafe block handle {block_type:?}: must match ^[a-z0-9_]+$"),
            ));
        }

        // Layer 2: Defense-in-depth `SafePath::resolve` inside `templates_root`.
        let rel_template = format!("blocks/{block_type}.html");
        SafePath::resolve(templates_root, &rel_template).map_err(|err| {
            Error::new(
                ErrorKind::InvalidOperation,
                format!("unsafe block template path {rel_template:?}: {err}"),
            )
        })?;

        // Layer 3: Direct `state.env().get_template(...)` (NEVER `state.get_template(...)`).
        let tmpl = match state.env().get_template(&rel_template) {
            Ok(t) => t,
            Err(err) if err.kind() == ErrorKind::TemplateNotFound && !strict_missing => {
                tracing::warn!(
                    block_type,
                    template = %rel_template,
                    "missing block template partial"
                );
                // Safe: `block_type` has already passed `is_valid_block_handle` (`^[a-z0-9_]+$`).
                html.push_str(&format!("<!-- unknown block: {block_type} -->"));
                continue;
            }
            Err(err) => return Err(err),
        };

        let values = block
            .get_attr("values")
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_none())
            .unwrap_or_else(|| block.clone());

        // Forward parent Data Cascade namespaces so block partials can access `site`, `globals`,
        // `nav`, `entry`, `request`, etc. cleanly under both `Chainable` and `Strict` modes.
        const CASCADE_NAMESPACES: &[&str] = &[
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
        let mut ctx_pairs: Vec<(String, Value)> = Vec::with_capacity(CASCADE_NAMESPACES.len() + 2);
        for &ns in CASCADE_NAMESPACES {
            if let Some(v) = state.lookup(ns)
                && !v.is_undefined()
            {
                ctx_pairs.push((ns.to_owned(), v));
            }
        }
        ctx_pairs.push(("block".to_owned(), block));
        ctx_pairs.push(("values".to_owned(), values));

        let rendered = tmpl.render(Value::from_iter(ctx_pairs))?;
        html.push_str(&rendered);
    }

    Ok(Value::from_safe_string(html))
}

// =============================================================================
// Query & Navigation Helpers
// =============================================================================

fn parse_sort_spec(raw: &str) -> Option<(String, SortDirection)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(field) = trimmed.strip_prefix('-') {
        let f = field.trim();
        return (!f.is_empty()).then(|| (f.to_owned(), SortDirection::Desc));
    }

    if let Some((field, dir_str)) = trimmed
        .rsplit_once(':')
        .or_else(|| trimmed.rsplit_once(char::is_whitespace))
    {
        let f = field.trim();
        let d = dir_str.trim().to_ascii_lowercase();
        if !f.is_empty() {
            let dir = match d.as_str() {
                "desc" | "descending" => SortDirection::Desc,
                "asc" | "ascending" => SortDirection::Asc,
                _ => return Some((trimmed.to_owned(), SortDirection::Asc)),
            };
            return Some((f.to_owned(), dir));
        }
    }

    Some((trimmed.to_owned(), SortDirection::Asc))
}

fn apply_where_clauses<'a>(
    mut query: EntryQuery<'a>,
    where_val: &Value,
) -> Result<EntryQuery<'a>, Error> {
    if where_val.is_undefined() || where_val.is_none() {
        return Ok(query);
    }
    if where_val.kind() != ValueKind::Map {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "collection() 'where' argument must be a mapping of field predicates",
        ));
    }

    let keys = where_val.try_iter().map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            "collection() 'where' mapping is not iterable",
        )
    })?;

    for key in keys {
        let Some(field) = key.as_str() else {
            continue;
        };
        let predicate = where_val.get_item(&key)?;

        // Optional operator map support: `{ "views": { "gte": 10 } }`.
        if predicate.kind() == ValueKind::Map
            && let Some(applied) = try_apply_operator_map(query.clone(), field, &predicate)?
        {
            query = applied;
            continue;
        }

        let fv = minijinja_value_to_field_value(&predicate)?;
        query = query.where_eq(field, fv);
    }

    Ok(query)
}

fn try_apply_operator_map<'a>(
    mut query: EntryQuery<'a>,
    field: &str,
    map: &Value,
) -> Result<Option<EntryQuery<'a>>, Error> {
    let keys: Vec<String> = map
        .try_iter()
        .map_err(|_| Error::new(ErrorKind::InvalidOperation, "invalid where predicate map"))?
        .filter_map(|k| k.as_str().map(str::to_owned))
        .collect();

    if keys.is_empty()
        || !keys
            .iter()
            .all(|k| matches!(k.as_str(), "eq" | "neq" | "contains" | "in" | "gt" | "gte" | "lt" | "lte"))
    {
        return Ok(None);
    }

    for op in keys {
        let rhs = map.get_attr(&op)?;
        match op.as_str() {
            "eq" => query = query.where_eq(field, minijinja_value_to_field_value(&rhs)?),
            "neq" => query = query.where_neq(field, minijinja_value_to_field_value(&rhs)?),
            "contains" => {
                query = query.where_contains(field, minijinja_value_to_field_value(&rhs)?);
            }
            "in" => {
                let iter = rhs.try_iter().map_err(|_| {
                    Error::new(
                        ErrorKind::InvalidOperation,
                        "where 'in' operator expects a list",
                    )
                })?;
                let mut vals = Vec::new();
                for item in iter {
                    vals.push(minijinja_value_to_field_value(&item)?);
                }
                query = query.where_in(field, vals);
            }
            "gt" => query = query.where_gt(field, minijinja_value_to_field_value(&rhs)?),
            "gte" => query = query.where_gte(field, minijinja_value_to_field_value(&rhs)?),
            "lt" => query = query.where_lt(field, minijinja_value_to_field_value(&rhs)?),
            "lte" => query = query.where_lte(field, minijinja_value_to_field_value(&rhs)?),
            _ => {}
        }
    }

    Ok(Some(query))
}

fn minijinja_value_to_field_value(value: &Value) -> Result<FieldValue, Error> {
    let json = serde_json::to_value(value).map_err(|err| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("unable to convert template value for query filter: {err}"),
        )
    })?;
    FieldValue::from_json_value(&json).map_err(|err| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("invalid query filter value: {err}"),
        )
    })
}

fn active_site_config(scope: &RenderScope) -> SiteConfig {
    scope
        .graph
        .config
        .site(&scope.site)
        .or_else(|| scope.graph.config.default_site())
        .or_else(|| scope.graph.config.sites.first())
        .cloned()
        .unwrap_or_default()
}

fn count_visible_entries_by_term(
    scope: &RenderScope,
    taxonomy: &str,
    terms_by_slug: &BTreeMap<String, Arc<Term>>,
) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(terms_by_slug.len());
    if terms_by_slug.is_empty() {
        return counts;
    }

    // Build reverse token -> canonical slug lookup (matching slug and all site-chain term IDs).
    let mut token_to_slug: HashMap<String, String> = HashMap::new();
    let site_chain = scope.graph.resolve_site_fallback_chain(&scope.site);
    for (slug, term) in terms_by_slug {
        token_to_slug.insert(slug.clone(), slug.clone());
        token_to_slug.insert(term.id.clone(), slug.clone());
        for candidate_site in &site_chain {
            if let Some(site_term) = scope.graph.term_by_slug(taxonomy, candidate_site, slug) {
                token_to_slug.insert(site_term.id.clone(), slug.clone());
            }
        }
    }

    let mut base_query = EntryQuery::new(&scope.graph).site(&scope.site);
    if scope.include_drafts {
        base_query = base_query.include_drafts().include_future();
    }
    if let Some(now) = scope.now {
        base_query = base_query.as_of(now);
    }

    for entry in base_query.get() {
        let handles = taxonomy_field_handles_for_entry(&scope.graph, &entry, taxonomy);
        if handles.is_empty() {
            continue;
        }
        let mut matched_slugs: HashSet<String> = HashSet::new();
        for field_handle in handles {
            let val = scope.graph.resolve_entry_field(&entry, &field_handle);
            collect_term_matches(&val, &scope.graph, taxonomy, &token_to_slug, &mut matched_slugs);
        }
        for slug in matched_slugs {
            *counts.entry(slug).or_insert(0) += 1;
        }
    }

    counts
}

fn taxonomy_field_handles_for_entry(
    graph: &ContentGraph,
    entry: &Entry,
    taxonomy: &str,
) -> Vec<String> {
    let mut handles: Vec<String> = Vec::new();
    if let Some(bp) = graph.blueprint_for_entry(entry)
        && let Ok(fields) = bp.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for rf in fields {
            if rf.field.field_type != FieldType::Terms {
                continue;
            }
            let allowed: Vec<&str> = rf
                .field
                .config
                .get("taxonomies")
                .and_then(JsonValue::as_array)
                .map(|arr| arr.iter().filter_map(JsonValue::as_str).collect())
                .unwrap_or_default();
            if allowed.is_empty() || allowed.contains(&taxonomy) {
                handles.push(rf.field.handle);
            }
        }
    }
    if !handles.iter().any(|h| h == taxonomy) {
        handles.push(taxonomy.to_owned());
    }
    handles
}

fn collect_term_matches(
    val: &FieldValue,
    graph: &ContentGraph,
    taxonomy: &str,
    token_to_slug: &HashMap<String, String>,
    matched: &mut HashSet<String>,
) {
    let mut check_ref = |raw_ref: &str| {
        if let Some(slug) = token_to_slug.get(raw_ref) {
            matched.insert(slug.clone());
        } else if let Some(term) = graph.term(raw_ref)
            && term.taxonomy == taxonomy
            && let Some(slug) = token_to_slug.get(&term.slug)
        {
            matched.insert(slug.clone());
        }
    };

    match val {
        FieldValue::String(s) => check_ref(s),
        FieldValue::List(items) => {
            for item in items {
                if let FieldValue::String(s) = item {
                    check_ref(s);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;

    use chrono::{DateTime, TimeZone, Utc};
    use indexmap::IndexMap;
    use minijinja::{Value, context};
    use stoke_core::config::{SiteConfig, StokeConfig};
    use stoke_core::models::{
        CollectionConfig, Entry, GlobalSet, NavNode, NavTree, SortDirection, TaxonomyConfig, Term,
    };
    use stoke_core::schema::{EntryStatus, FieldValue};
    use stoke_core::store::ContentGraph;
    use tempfile::TempDir;

    use crate::engine::{RenderScope, TemplateEngine, TemplateEngineConfig};
    use crate::filters::{ImageTransformRequest, MediaUrlResolver, ResolvedImageMeta};
    use crate::functions::is_valid_block_handle;

    struct MetaStubResolver;

    impl MediaUrlResolver for MetaStubResolver {
        fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
            crate::filters::DefaultMediaUrlResolver.resolve_url(asset_path, request)
        }

        fn resolve_metadata(&self, asset_path: &str) -> Option<ResolvedImageMeta> {
            if asset_path == "heroes/meta.jpg" {
                Some(ResolvedImageMeta {
                    width: Some(1600),
                    height: Some(900),
                    alt: Some("Meta \"quoted\" <alt>".to_owned()),
                    focal_point: Some([0.4, 0.6]),
                })
            } else {
                None
            }
        }
    }

    async fn build_fixture_graph(root: &std::path::Path) -> Arc<ContentGraph> {
        let config = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "Français".to_owned(),
                    locale: "fr".to_owned(),
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let mut graph = ContentGraph::build(root, config).await.unwrap();

        graph.collections.insert(
            "articles".to_owned(),
            Arc::new(CollectionConfig {
                handle: "articles".to_owned(),
                title: "Articles".to_owned(),
                route: Some("/articles/{slug}".to_owned()),
                template: Some("articles/show.html".to_owned()),
                layout: None,
                dated: true,
                structured: false,
                default_blueprint: Some("article".to_owned()),
                sort_field: Some("published_at".to_owned()),
                sort_dir: SortDirection::Desc,
                taxonomies: vec!["tags".to_owned()],
                sites: vec!["en".to_owned(), "fr".to_owned()],
                revisions: false,
            }),
        );

        graph.taxonomies.insert(
            "tags".to_owned(),
            Arc::new(TaxonomyConfig {
                handle: "tags".to_owned(),
                title: "Tags".to_owned(),
                route: Some("/tags/{slug}".to_owned()),
                template: None,
                layout: None,
                default_blueprint: None,
                sites: vec!["en".to_owned(), "fr".to_owned()],
            }),
        );

        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();

        let make_entry = |id: &str,
                          slug: &str,
                          title: &str,
                          status: EntryStatus,
                          pub_at: DateTime<Utc>,
                          featured: bool,
                          tags: Vec<&str>| {
            let mut data = IndexMap::new();
            data.insert("title".to_owned(), FieldValue::String(title.to_owned()));
            data.insert("featured".to_owned(), FieldValue::Bool(featured));
            data.insert(
                "tags".to_owned(),
                FieldValue::List(
                    tags.into_iter()
                        .map(|t| FieldValue::String(t.to_owned()))
                        .collect(),
                ),
            );
            Arc::new(Entry {
                id: id.to_owned(),
                collection: "articles".to_owned(),
                blueprint: "article".to_owned(),
                site: "en".to_owned(),
                origin_id: None,
                slug: slug.to_owned(),
                uri: Some(format!("/articles/{slug}")),
                status,
                published_at: Some(pub_at),
                updated_at: now,
                updated_by: None,
                data,
                body_markdown: Some(format!("# {title}\n\nBody text.")),
                source_path: PathBuf::from(format!("content/collections/articles/{slug}.md")),
                content_hash: id.to_owned(),
            })
        };

        let e1 = make_entry(
            "e1",
            "alpha",
            "Alpha Post",
            EntryStatus::Published,
            Utc.with_ymd_and_hms(2026, 5, 1, 0, 0, 0).unwrap(),
            true,
            vec!["rust", "cms"],
        );
        let e2 = make_entry(
            "e2",
            "beta",
            "Beta Post",
            EntryStatus::Published,
            Utc.with_ymd_and_hms(2026, 5, 20, 0, 0, 0).unwrap(),
            false,
            vec!["rust"],
        );
        let e_draft = make_entry(
            "e3",
            "secret-draft",
            "Secret Draft",
            EntryStatus::Draft,
            Utc.with_ymd_and_hms(2026, 5, 10, 0, 0, 0).unwrap(),
            true,
            vec!["rust"],
        );
        let e_future = make_entry(
            "e4",
            "future-post",
            "Future Post",
            EntryStatus::Published,
            Utc.with_ymd_and_hms(2026, 7, 1, 0, 0, 0).unwrap(),
            true,
            vec!["rust"],
        );

        for entry in [e1, e2, e_draft, e_future] {
            graph.entries_by_id.insert(entry.id.clone(), entry);
        }

        let term_rust = Arc::new(Term {
            id: "term_rust".to_owned(),
            taxonomy: "tags".to_owned(),
            site: "en".to_owned(),
            slug: "rust".to_owned(),
            title: "Rust".to_owned(),
            blueprint: "tag".to_owned(),
            uri: Some("/tags/rust".to_owned()),
            data: IndexMap::new(),
            updated_at: now,
            source_path: PathBuf::from("content/taxonomies/tags/rust.yaml"),
            content_hash: "tr".to_owned(),
        });
        let term_cms = Arc::new(Term {
            id: "term_cms".to_owned(),
            taxonomy: "tags".to_owned(),
            site: "en".to_owned(),
            slug: "cms".to_owned(),
            title: "CMS".to_owned(),
            blueprint: "tag".to_owned(),
            uri: Some("/tags/cms".to_owned()),
            data: IndexMap::new(),
            updated_at: now,
            source_path: PathBuf::from("content/taxonomies/tags/cms.yaml"),
            content_hash: "tc".to_owned(),
        });
        graph.terms_by_id.insert(term_rust.id.clone(), term_rust);
        graph.terms_by_id.insert(term_cms.id.clone(), term_cms);

        let mut en_brand = IndexMap::new();
        en_brand.insert(
            "tagline".to_owned(),
            FieldValue::String("English Tagline".to_owned()),
        );
        en_brand.insert(
            "copyright".to_owned(),
            FieldValue::String("2026 Stoke".to_owned()),
        );
        graph.globals.insert(
            ("en".to_owned(), "brand".to_owned()),
            Arc::new(GlobalSet {
                handle: "brand".to_owned(),
                title: Some("Brand".to_owned()),
                site: "en".to_owned(),
                blueprint: "brand".to_owned(),
                data: en_brand,
                updated_at: now,
                source_path: PathBuf::from("content/globals/brand.yaml"),
                content_hash: "gb_en".to_owned(),
            }),
        );

        let mut fr_brand = IndexMap::new();
        fr_brand.insert(
            "tagline".to_owned(),
            FieldValue::String("Slogan Français".to_owned()),
        );
        graph.globals.insert(
            ("fr".to_owned(), "brand".to_owned()),
            Arc::new(GlobalSet {
                handle: "brand".to_owned(),
                title: Some("Brand".to_owned()),
                site: "fr".to_owned(),
                blueprint: "brand".to_owned(),
                data: fr_brand,
                updated_at: now,
                source_path: PathBuf::from("content/globals/fr/brand.yaml"),
                content_hash: "gb_fr".to_owned(),
            }),
        );

        graph.navigations.insert(
            ("en".to_owned(), "main".to_owned()),
            Arc::new(NavTree {
                handle: "main".to_owned(),
                title: Some("Main".to_owned()),
                site: "en".to_owned(),
                max_depth: None,
                tree: vec![
                    NavNode {
                        id: Some("n1".to_owned()),
                        title: "Articles".to_owned(),
                        url: Some("/articles".to_owned()),
                        entry_id: None,
                        target: None,
                        data: IndexMap::new(),
                        children: vec![
                            NavNode {
                                id: Some("n1a".to_owned()),
                                title: "Alpha".to_owned(),
                                url: None,
                                entry_id: Some("e1".to_owned()),
                                target: None,
                                data: IndexMap::new(),
                                children: Vec::new(),
                            },
                            NavNode {
                                id: Some("n1b".to_owned()),
                                title: "Hidden Draft".to_owned(),
                                url: None,
                                entry_id: Some("e3".to_owned()),
                                target: None,
                                data: IndexMap::new(),
                                children: Vec::new(),
                            },
                        ],
                    },
                ],
                source_path: PathBuf::from("content/trees/navigation/main.yaml"),
                content_hash: "nav_en".to_owned(),
            }),
        );

        graph.rebuild_indexes_and_validation();
        Arc::new(graph)
    }

    #[tokio::test]
    async fn collection_entry_by_id_nav_taxonomy_and_global_functions_work() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();

        fs::write(
            tpl_dir.join("page.html"),
            r#"
{%- set all = collection('articles', sort='-published_at') -%}
ALL:{% for e in all %}{{ e.slug }},{% endfor %}|
{%- set feat = collection('articles', where={'featured': true}) -%}
FEAT:{% for e in feat %}{{ e.slug }},{% endfor %}|
{%- set tagged = collection('articles', taxonomy='tags', term='cms') -%}
TAG:{% for e in tagged %}{{ e.slug }},{% endfor %}|
{%- set paged = collection('articles', sort='-published_at', page=1, per_page=1) -%}
PAGE:{{ paged.total }}/{{ paged.total_pages }}/{{ paged.has_next }}/{{ paged.items[0].slug }}|
{%- set found = entry_by_id('e1') -%}
{%- set hidden = entry_by_id('e3') -%}
BYID:{{ found.title }}/{{ hidden is none }}|
{%- set items = nav('main') -%}
NAV:{{ items[0].title }}:{{ items[0].is_parent }}:{{ items[0].children | length }}:{{ items[0].children[0].is_current }}|
{%- set t = taxonomy('tags') -%}
TAX:{% for term in t.terms %}{{ term.slug }}={{ term.entry_count }},{% endfor %}|
{%- set g = global('brand') -%}
GLOB:{{ g.tagline }}/{{ g.copyright }}
"#,
        )
        .unwrap();

        let graph = build_fixture_graph(dir.path()).await;
        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();

        let scope = RenderScope::new(Arc::clone(&graph), "en", "/articles/alpha")
            .with_now(now);
        let out = engine
            .render_with_graph("page.html", Value::from(BTreeMap::<String, Value>::new()), scope)
            .unwrap();

        assert!(out.contains("ALL:beta,alpha,|"), "got: {out}");
        assert!(out.contains("FEAT:alpha,|"), "got: {out}");
        assert!(out.contains("TAG:alpha,|"), "got: {out}");
        assert!(out.contains("PAGE:2/2/True/beta|"), "got: {out}");
        assert!(out.contains("BYID:Alpha Post/True|"), "got: {out}");
        assert!(out.contains("NAV:Articles:True:1:True|"), "got: {out}");
        assert!(out.contains("TAX:cms=1,rust=2,|"), "got: {out}");
        assert!(out.contains("GLOB:English Tagline/2026 Stoke"), "got: {out}");

        // Verify French fallback merges globals and inherits nav.
        let fr_scope = RenderScope::new(Arc::clone(&graph), "fr", "/articles/alpha")
            .with_now(now);
        let fr_out = engine
            .render_with_graph("page.html", Value::from(BTreeMap::<String, Value>::new()), fr_scope)
            .unwrap();
        assert!(fr_out.contains("GLOB:Slogan Français/2026 Stoke"), "got: {fr_out}");

        // Verify include_drafts exposes draft & future entries.
        let draft_scope = RenderScope::new(Arc::clone(&graph), "en", "/articles/alpha")
            .with_include_drafts(true)
            .with_now(now);
        let draft_out = engine
            .render_with_graph(
                "page.html",
                Value::from(BTreeMap::<String, Value>::new()),
                draft_scope,
            )
            .unwrap();
        assert!(draft_out.contains("ALL:future-post,beta,secret-draft,alpha,|"), "got: {draft_out}");
    }

    #[test]
    fn picture_function_emits_avif_webp_img_with_dims_and_escaped_attrs() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("pic.html"),
            "{{ picture('heroes/meta.jpg', preset='hero', sizes='100vw', widths=[400, 800], class='hero-img \"x\"') }}",
        )
        .unwrap();

        let cfg = TemplateEngineConfig::default().with_media_resolver(Arc::new(MetaStubResolver));
        let engine = TemplateEngine::with_config(&tpl_dir, cfg).unwrap();
        let html = engine.render_template("pic.html", context! {}).unwrap();

        assert!(html.starts_with("<picture>"), "got: {html}");
        assert!(html.contains("<source type=\"image/avif\""), "got: {html}");
        assert!(html.contains("<source type=\"image/webp\""), "got: {html}");
        assert!(html.contains("400w"), "got: {html}");
        assert!(html.contains("800w"), "got: {html}");
        assert!(html.contains("width=\"1920\""), "got: {html}");
        assert!(html.contains("height=\"1080\""), "got: {html}");
        assert!(html.contains("src=\"/img/hero/heroes/meta.jpg\""), "got: {html}");
        assert!(
            html.contains("alt=\"Meta &quot;quoted&quot; &lt;alt&gt;\""),
            "got: {html}"
        );
        assert!(
            html.contains("class=\"hero-img &quot;x&quot;\""),
            "got: {html}"
        );
        assert!(html.ends_with("</picture>"), "got: {html}");
    }

    #[test]
    fn render_blocks_enforces_all_four_security_layers() {
        assert!(is_valid_block_handle("hero"));
        assert!(is_valid_block_handle("cta_banner_2"));
        assert!(!is_valid_block_handle(""));
        assert!(!is_valid_block_handle("../layouts/base"));
        assert!(!is_valid_block_handle("HERO"));
        assert!(!is_valid_block_handle("hero-block"));
        assert!(!is_valid_block_handle("hero.html"));
        assert!(!is_valid_block_handle("hero\0.txt"));
        assert!(!is_valid_block_handle(&"a".repeat(65)));

        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(tpl_dir.join("blocks")).unwrap();
        fs::write(
            tpl_dir.join("blocks/hero.html"),
            "<section class=\"hero\"><h2>{{ values.heading }}</h2></section>",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("blocks/recurse.html"),
            "<div class=\"r\">{{ render_blocks(values.children) }}</div>",
        )
        .unwrap();
        fs::write(tpl_dir.join("page.html"), "{{ render_blocks(blocks) }}").unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();

        // Valid block + disabled block + missing block in non-strict runtime mode.
        let rendered = engine
            .render_template(
                "page.html",
                context! {
                    blocks => vec![
                        context! { block_type => "hero", enabled => true, values => context! { heading => "Hello <World>" } },
                        context! { block_type => "hero", enabled => false, values => context! { heading => "Disabled" } },
                        context! { block_type => "unknown_widget", enabled => true, values => context! {} },
                    ]
                },
            )
            .unwrap();
        assert_eq!(
            rendered,
            "<section class=\"hero\"><h2>Hello &lt;World&gt;</h2></section><!-- unknown block: unknown_widget -->"
        );

        // Strict mode errors on missing block partial.
        let strict_engine = TemplateEngine::with_config(
            &tpl_dir,
            TemplateEngineConfig::default().with_strict_missing_blocks(true),
        )
        .unwrap();
        let strict_err = strict_engine.render_template(
            "page.html",
            context! { blocks => vec![context! { block_type => "unknown_widget", values => context! {} }] },
        );
        assert!(strict_err.is_err());

        // Traversal / unsafe handles rejected across all attack vectors from R2.1 §5.4.
        let attack_handles = [
            "../layouts/base",
            "../../etc/passwd",
            "../blocks/hero",
            "/etc/passwd",
            "foo/bar",
            "foo\\bar",
            "hero\0.txt",
            ".hidden",
            "",
            "HERO",
            "hero.html",
            "hero-block",
            "hero%2f..%2flayouts",
        ];
        for handle in attack_handles {
            let err = engine.render_template(
                "page.html",
                context! { blocks => vec![context! { block_type => handle, values => context! {} }] },
            );
            assert!(
                err.is_err(),
                "expected attack handle {handle:?} to be rejected"
            );
        }

        // Recursive block rendering > MAX_BLOCK_RENDER_DEPTH (8) rejected cleanly.
        let mut nested = Value::from(Vec::<Value>::new());
        for _ in 0..=crate::functions::MAX_BLOCK_RENDER_DEPTH {
            nested = Value::from(vec![context! {
                block_type => "recurse",
                values => context! { children => nested },
            }]);
        }
        let rec_err = engine.render_template("page.html", context! { blocks => nested });
        assert!(rec_err.is_err(), "expected deep render_blocks recursion to fail");
        assert!(
            rec_err
                .unwrap_err()
                .to_string()
                .contains("render_blocks recursion depth limit"),
            "expected explicit depth-limit error"
        );
    }

    #[test]
    fn picture_proportional_dims_preset_precedence_empty_rejection_and_render_blocks_cascade() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        let blocks_dir = tpl_dir.join("blocks");
        fs::create_dir_all(&blocks_dir).unwrap();

        fs::write(
            blocks_dir.join("banner.html"),
            "<div data-site=\"{{ site.name }}\">{{ values.label }}</div>",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("check.html"),
            "SINGLE={{ picture('heroes/meta.jpg', w=400) }}\nPRESET={{ picture('heroes/meta.jpg', preset='thumb') }}\nWIDTHS={{ picture('heroes/meta.jpg', preset='card', widths=[400, 800]) }}\nBAD={{ picture('../secret.jpg') }}\nBLK={{ render_blocks(blocks) }}",
        )
        .unwrap();

        let cfg = TemplateEngineConfig::default().with_media_resolver(Arc::new(MetaStubResolver));
        let engine = TemplateEngine::with_config(&tpl_dir, cfg).unwrap();
        let out = engine
            .render_template(
                "check.html",
                context! {
                    site => context! { name => "Stoke Journal" },
                    blocks => vec![context! {
                        block_type => "banner",
                        values => context! { label => "Launch" }
                    }],
                },
            )
            .unwrap();

        // Single-axis w=400 on 1600x900 derives proportional height 225 (not 900).
        assert!(
            out.contains(r#"SINGLE=<picture>"#)
                && out.contains(r#"width="400" height="225""#),
            "expected 400x225 single-axis dims: {out}"
        );
        // Named preset `thumb` (320x320) wins over source 1600x900 dims.
        assert!(
            out.contains(r#"PRESET=<picture>"#)
                && out.contains(r#"width="320" height="320""#),
            "expected preset 320x320 dims: {out}"
        );
        // `widths=[400, 800]` on `card` (800x600 -> 4:3) scales height proportionally per candidate (`h=300`, `h=600`).
        assert!(
            out.contains("w=400&amp;h=300&amp;fm=avif 400w, /img/custom/heroes/meta.jpg?w=800&amp;h=600&amp;fm=avif 800w")
                || out.contains("w=400&h=300&fm=avif 400w, /img/custom/heroes/meta.jpg?w=800&h=600&fm=avif 800w"),
            "expected proportional srcset heights: {out}"
        );
        // Rejected path emits empty string (no broken `<img src="">`).
        assert!(out.contains("BAD=\n"), "expected empty BAD output: {out}");
        // `render_blocks` forwards parent `site` cascade namespace.
        assert!(
            out.contains(r#"BLK=<div data-site="Stoke Journal">Launch</div>"#),
            "expected forwarded site namespace in block: {out}"
        );
    }
}
