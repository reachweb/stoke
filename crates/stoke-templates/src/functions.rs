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
//! - `stoke_field(path, label=none)` — preview-only visual click-to-edit field marker helper
//! - `stoke_block(block, field=none)` — preview-only visual click-to-edit block marker helper
//! - `stoke_entry(entry, label=none)` — preview-only visual click-to-edit entry marker helper
//! - `__(text, ...)` — locale-aware translation with `:name` / `:Name` / `:NAME` placeholder substitution
//! - `trans_choice(count, singular, plural, ...)` — locale-aware pluralization with `:count` and placeholder substitution

use std::borrow::Cow;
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
use crate::engine::{
    RenderScope, current_render_scope_site_locale, record_explicit_referenced_entry_id,
    record_referenced_entry_id, visual_edit_markers_enabled, with_optional_render_scope,
    with_render_scope,
};
use crate::filters::{
    ImageTransformRequest, MediaUrlResolver, extract_asset_input, is_safe_raw_asset_url,
    parse_focal_point_value,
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

/// Maximum byte length allowed for `stoke_field(path)` field paths and `stoke_block` IDs.
const MAX_VISUAL_MARKER_TOKEN_LEN: usize = 128;

/// Maximum character length allowed for optional `stoke_field(path, label=...)` labels.
const MAX_VISUAL_MARKER_LABEL_CHARS: usize = 160;

/// Validates a `stoke_field(path)` field path strictly: non-empty, `<= 128` bytes, ASCII
/// alphanumeric + `_` + `.` + `-`, no leading/trailing `.`, and no empty (`..`) segments.
#[must_use]
pub fn is_valid_stoke_field_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= MAX_VISUAL_MARKER_TOKEN_LEN
        && !path.starts_with('.')
        && !path.ends_with('.')
        && !path.contains("..")
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Validates a `data-stoke-block` ID strictly: non-empty, `<= 128` bytes, ASCII alphanumeric +
/// `_` + `-` (zero quotes, brackets, whitespace, or control chars).
#[must_use]
pub fn is_valid_stoke_block_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_VISUAL_MARKER_TOKEN_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// Validates a `data-stoke-entry` ID strictly: non-empty, `<= 128` bytes, ASCII alphanumeric +
/// `_` + `-` (zero quotes, brackets, whitespace, or control chars).
#[must_use]
pub fn is_valid_stoke_entry_id(id: &str) -> bool {
    is_valid_stoke_block_id(id)
}

fn is_valid_stoke_collection_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= MAX_VISUAL_MARKER_TOKEN_LEN
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

/// Context-free translation hook bridging public MiniJinja `__(...)` and `trans_choice(...)`
/// functions to an application localization backend (such as `laravel::lang`) without coupling
/// `stoke-templates` to `laravel-rust`.
pub trait TemplateTranslator: Send + Sync {
    /// Translates `text` into `locale` (when provided by an active [`RenderScope`]) or the
    /// application's current locale, filling `:name` / `:Name` / `:NAME` placeholders.
    fn translate(&self, locale: Option<&str>, text: &str, args: &[(&str, String)]) -> String;

    /// Selects the singular or plural form for numeric string `count` (e.g. `"1"`, `"3"`, `"1.5"`)
    /// in `locale` (when provided by an active [`RenderScope`]) or the application's current
    /// locale, filling `:count` plus any additional `args` placeholders.
    fn choice(
        &self,
        locale: Option<&str>,
        count: &str,
        singular: &str,
        plural: &str,
        args: &[(&str, String)],
    ) -> String;
}

/// Default English passthrough [`TemplateTranslator`] used by standalone [`crate::TemplateEngine`]
/// instances (unit tests and standalone `stoke mcp` outside an application context).
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultTemplateTranslator;

impl TemplateTranslator for DefaultTemplateTranslator {
    fn translate(&self, _locale: Option<&str>, text: &str, args: &[(&str, String)]) -> String {
        replace_translation_placeholders(text, args)
    }

    fn choice(
        &self,
        _locale: Option<&str>,
        count: &str,
        singular: &str,
        plural: &str,
        args: &[(&str, String)],
    ) -> String {
        let chosen = if count == "1" { singular } else { plural };
        let mut all_args = Vec::with_capacity(args.len() + 1);
        all_args.extend_from_slice(args);
        all_args.push(("count", count.to_owned()));
        replace_translation_placeholders(chosen, &all_args)
    }
}

/// Fills `:name`, `:Name` (capitalized first letter), and `:NAME` (all uppercase) placeholders in
/// `template` in a single pass, matching `laravel::lang` placeholder semantics.
///
/// Placeholders without a matching entry in `replacements` stay verbatim.
#[must_use]
pub fn replace_translation_placeholders(template: &str, replacements: &[(&str, String)]) -> String {
    if replacements.is_empty() || !template.contains(':') {
        return template.to_owned();
    }

    let mut output = String::with_capacity(template.len());
    let mut rest = template;

    while let Some(start) = rest.find(':') {
        output.push_str(&rest[..start]);
        rest = &rest[start + 1..];

        let end = rest
            .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .unwrap_or(rest.len());
        let (placeholder, after) = rest.split_at(end);
        if !placeholder.is_empty()
            && let Some(value) = resolve_placeholder_value(placeholder, replacements)
        {
            output.push_str(&value);
        } else {
            output.push(':');
            output.push_str(placeholder);
        }
        rest = after;
    }
    output.push_str(rest);
    output
}

fn upper_first_char(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().chain(chars).collect(),
    }
}

fn resolve_placeholder_value<'a>(
    placeholder: &str,
    replacements: &'a [(&str, String)],
) -> Option<Cow<'a, str>> {
    if let Some((_, value)) = replacements.iter().find(|(name, _)| *name == placeholder) {
        return Some(Cow::Borrowed(value));
    }

    replacements.iter().find_map(|(name, value)| {
        if placeholder == upper_first_char(name) {
            Some(Cow::Owned(upper_first_char(value)))
        } else if placeholder == name.to_uppercase() {
            Some(Cow::Owned(value.to_uppercase()))
        } else {
            None
        }
    })
}

fn collect_translation_kwargs(values: &Kwargs) -> Result<Vec<(&str, String)>, Error> {
    values
        .args()
        .map(|name| {
            let value = values.get::<Value>(name)?;
            let text = if value.is_none() || value.is_undefined() {
                String::new()
            } else {
                value.to_string()
            };
            Ok((name, text))
        })
        .collect()
}

/// Registers all Stoke global functions on `env`.
pub(crate) fn register_functions(
    env: &mut Environment<'static>,
    templates_root: PathBuf,
    known_templates: Arc<HashSet<String>>,
    strict_missing_blocks: bool,
    media_resolver: Arc<dyn MediaUrlResolver>,
    translator: Arc<dyn TemplateTranslator>,
) {
    env.add_function("collection", fn_collection);
    env.add_function("entry_by_id", fn_entry_by_id);
    env.add_function("nav", fn_nav);
    env.add_function("taxonomy", fn_taxonomy);
    env.add_function("global", fn_global);
    env.add_function("translations", fn_translations);
    env.add_function("stoke_field", fn_stoke_field);
    env.add_function("stoke_block", fn_stoke_block);
    env.add_function("stoke_entry", fn_stoke_entry);

    let translate_impl = Arc::clone(&translator);
    env.add_function(
        "__",
        move |text: &str, values: Kwargs| -> Result<String, Error> {
            let replacements = collect_translation_kwargs(&values)?;
            let locale = current_render_scope_site_locale();
            Ok(translate_impl.translate(locale.as_deref(), text, &replacements))
        },
    );

    env.add_function(
        "trans_choice",
        move |count: Value,
              singular: &str,
              plural: &str,
              values: Kwargs|
              -> Result<String, Error> {
            if !count.is_number() {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    format!(
                        "`trans_choice` needs a number to count by, not {}",
                        count.kind()
                    ),
                ));
            }
            let replacements = collect_translation_kwargs(&values)?;
            let locale = current_render_scope_site_locale();
            Ok(translator.choice(
                locale.as_deref(),
                &count.to_string(),
                singular,
                plural,
                &replacements,
            ))
        },
    );

    let pic_resolver = Arc::clone(&media_resolver);
    env.add_function(
        "picture",
        move |state: &State<'_, '_>, asset: Value, kwargs: Kwargs| {
            fn_picture(state, asset, kwargs, pic_resolver.as_ref())
        },
    );

    env.add_function(
        "render_blocks",
        move |state: &State<'_, '_>, blocks: Value| {
            render_blocks_impl(
                state,
                blocks,
                &templates_root,
                &known_templates,
                strict_missing_blocks,
            )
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
                .map(|entry| {
                    record_referenced_entry_id(&entry.id);
                    Value::from_object(LazyEntry::with_site(
                        Arc::clone(&scope.graph),
                        entry,
                        target_site,
                    ))
                })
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
            .map(|entry| {
                record_referenced_entry_id(&entry.id);
                Value::from_object(LazyEntry::with_site(
                    Arc::clone(&scope.graph),
                    entry,
                    target_site,
                ))
            })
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
                record_referenced_entry_id(&entry.id);
                Value::from_object(LazyEntry::with_site(
                    Arc::clone(&scope.graph),
                    Arc::clone(entry),
                    &scope.site,
                ))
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

            let base_term = term_to_value(&scope.graph, Some(&scope.site), term);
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

/// Returns a deterministic list of localized links for the current page (or an explicit `entry`),
/// ordered by `config.sites`.
///
/// Supports optional `entry=...` and `fallback="home"` (include sites lacking a translation by
/// linking to their site home with `is_fallback: true` and `exists: false`).
fn fn_translations(state: &State<'_, '_>, kwargs: Kwargs) -> Result<Value, Error> {
    let explicit_entry: Option<Value> = kwargs.get("entry")?;
    let fallback: Option<String> = kwargs.get("fallback")?;
    kwargs.assert_all_used()?;

    let fallback_home = match fallback.as_deref().map(str::trim) {
        None | Some("") => false,
        Some(mode) if mode.eq_ignore_ascii_case("home") => true,
        Some(other) => {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("unsupported translations() fallback `{other}` (expected `\"home\"`)"),
            ));
        }
    };

    with_render_scope(|scope| {
        let now = scope.effective_now();
        let active_site = scope.site.as_str();

        // 1. Explicit `entry` kwarg takes precedence.
        if let Some(ref ev) = explicit_entry
            && !ev.is_undefined()
            && !ev.is_none()
        {
            if let Some(id) = ev
                .get_attr("id")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                && let Some(entry) = scope.graph.entry(&id)
            {
                let items: Vec<Value> = crate::seo::hreflang::collect_entry_translations(
                    &scope.graph,
                    entry,
                    active_site,
                    scope.include_drafts,
                    now,
                    fallback_home,
                )
                .into_iter()
                .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
                .collect();
                return Value::from(items);
            }
            return Value::from(Vec::<Value>::new());
        }

        // 2. Current page entry from template state.
        if let Some(ev) = state.lookup("entry")
            && !ev.is_undefined()
            && !ev.is_none()
            && let Some(id) = ev
                .get_attr("id")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
            && let Some(entry) = scope.graph.entry(&id)
        {
            let items: Vec<Value> = crate::seo::hreflang::collect_entry_translations(
                &scope.graph,
                entry,
                active_site,
                scope.include_drafts,
                now,
                fallback_home,
            )
            .into_iter()
            .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
            .collect();
            return Value::from(items);
        }

        // 3. Taxonomy term archive page.
        if let Some(tv) = state.lookup("term")
            && !tv.is_undefined()
            && !tv.is_none()
            && let (Some(tax_handle), Some(slug)) = (
                tv.get_attr("taxonomy")
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned)),
                tv.get_attr("slug")
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned)),
            )
        {
            let items: Vec<Value> = crate::seo::hreflang::collect_term_translations(
                &scope.graph,
                &tax_handle,
                &slug,
                active_site,
                fallback_home,
            )
            .into_iter()
            .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
            .collect();
            return Value::from(items);
        }

        // 4. Collection archive page.
        if let Some(cv) = state.lookup("collection")
            && !cv.is_undefined()
            && !cv.is_none()
            && let Some(col_handle) = cv
                .get_attr("handle")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        {
            let items: Vec<Value> = crate::seo::hreflang::collect_collection_archive_translations(
                &scope.graph,
                &col_handle,
                active_site,
                fallback_home,
            )
            .into_iter()
            .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
            .collect();
            return Value::from(items);
        }

        // 5. Taxonomy index page.
        if let Some(tv) = state.lookup("taxonomy")
            && !tv.is_undefined()
            && !tv.is_none()
            && let Some(tax_handle) = tv
                .get_attr("handle")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        {
            let items: Vec<Value> = crate::seo::hreflang::collect_taxonomy_index_translations(
                &scope.graph,
                &tax_handle,
                active_site,
                fallback_home,
            )
            .into_iter()
            .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
            .collect();
            return Value::from(items);
        }

        // 6. Error / custom page without a matched CMS resource.
        if fallback_home {
            let items: Vec<Value> =
                crate::seo::hreflang::collect_site_home_translations(&scope.graph, active_site)
                    .into_iter()
                    .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
                    .collect();
            Value::from(items)
        } else {
            Value::from(Vec::<Value>::new())
        }
    })
}

/// Returns merged global set fields for the active site across its fallback chain.
fn fn_global(_state: &State<'_, '_>, handle: &str) -> Result<Value, Error> {
    with_render_scope(|scope| {
        let Some(effective) = scope.graph.merged_global_data(&scope.site, handle) else {
            return Value::from(());
        };
        let merged: IndexMap<String, Value> = effective
            .iter()
            .map(|(k, fv)| (k.clone(), raw_field_value_to_minijinja(fv)))
            .collect();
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
    let style: Option<String> = kwargs.get("style")?;
    let picture_class: Option<String> = kwargs.get("picture_class")?;
    let loading: Option<String> = kwargs.get("loading")?;
    let decoding: Option<String> = kwargs.get("decoding")?;
    let fetchpriority: Option<String> = kwargs.get("fetchpriority")?;
    let alt_kw: Option<String> = kwargs.get("alt")?;
    let widths_val: Option<Value> = kwargs.get("widths")?;
    let focal_kw: Option<Value> = kwargs.get("focal")?;
    let sources_val: Option<Value> = kwargs.get("sources")?;
    kwargs.assert_all_used()?;

    if let Some(ref fp) = fetchpriority
        && !matches!(
            fp.trim().to_ascii_lowercase().as_str(),
            "high" | "low" | "auto"
        )
    {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "picture() 'fetchpriority' must be \"high\", \"low\", or \"auto\" (got `{fp}`)"
            ),
        ));
    }

    if asset.is_undefined() || asset.is_none() {
        return Ok(Value::from_safe_string(String::new()));
    }

    let extracted = extract_asset_input(&asset);
    let Some(asset_path) = extracted.path else {
        return Ok(Value::from_safe_string(String::new()));
    };

    let resolved_meta = media_resolver.resolve_metadata(&asset_path);
    let site_chain_owned: Vec<String> =
        with_optional_render_scope(|sc| sc.graph.global_fallback_chain(&sc.site))
            .unwrap_or_default();
    let site_chain_refs: Vec<&str> = site_chain_owned.iter().map(String::as_str).collect();
    let sidecar_alt = resolved_meta
        .as_ref()
        .and_then(|m| m.alt_for_sites(&site_chain_refs))
        .map(str::to_owned);
    let loading_attr = loading.as_deref().unwrap_or("lazy");
    let decoding_attr = decoding.as_deref().unwrap_or("async");

    // SVG assets cannot be raster-transformed to AVIF/WebP; emit a plain `<img>` (or `<picture>`
    // when art-direction `sources` are provided) pointing to the raw public asset URL instead of
    // broken `/img/*` `<source>` elements.
    if crate::filters::is_svg_asset(
        &asset_path,
        resolved_meta
            .as_ref()
            .and_then(|m| m.mime_type.as_deref())
            .or(extracted.mime_type.as_deref()),
    ) {
        if crate::filters::sanitize_asset_path(&asset_path).is_none() {
            return Ok(Value::from_safe_string(String::new()));
        }
        let raw_src = extracted
            .url
            .filter(|u| is_safe_raw_asset_url(u) && u.starts_with('/'))
            .unwrap_or_else(|| media_resolver.resolve_raw_url(&asset_path));
        if raw_src.is_empty() {
            return Ok(Value::from_safe_string(String::new()));
        }
        let base_for_art = ImageTransformRequest {
            width: w.or(width_kw).filter(|&v| v > 0),
            height: h.or(height_kw).filter(|&v| v > 0),
            preset,
            fit,
            format: None,
            quality: q.or(quality_kw),
            focal_point: focal_kw
                .as_ref()
                .and_then(parse_focal_point_value)
                .or(extracted.focal_point),
        };
        let art_sources = parse_art_direction_sources(
            sources_val.as_ref(),
            &asset_path,
            &base_for_art,
            sizes.as_deref(),
            media_resolver,
        )?;
        let alt_text = alt_kw
            .or(extracted.alt)
            .or(sidecar_alt)
            .unwrap_or_default();
        let svg_w = w
            .or(width_kw)
            .or(extracted.width)
            .or_else(|| resolved_meta.as_ref().and_then(|m| m.width))
            .filter(|&v| v > 0);
        let svg_h = h
            .or(height_kw)
            .or(extracted.height)
            .or_else(|| resolved_meta.as_ref().and_then(|m| m.height))
            .filter(|&v| v > 0);

        let mut html = String::with_capacity(128);
        if !art_sources.is_empty() {
            html.push_str("<picture");
            if let Some(pcls) = picture_class.as_deref().filter(|s| !s.trim().is_empty()) {
                html.push_str(" class=\"");
                push_escaped_attr(&mut html, pcls);
                html.push('"');
            }
            html.push('>');
            for src_tag in &art_sources {
                html.push_str("<source media=\"");
                push_escaped_attr(&mut html, &src_tag.media);
                html.push_str("\" type=\"");
                push_escaped_attr(&mut html, src_tag.mime_type);
                html.push_str("\" srcset=\"");
                push_escaped_attr(&mut html, &src_tag.srcset);
                html.push('"');
                if let Some(sz) = src_tag.sizes.as_deref() {
                    html.push_str(" sizes=\"");
                    push_escaped_attr(&mut html, sz);
                    html.push('"');
                }
                html.push('>');
            }
        }
        html.push_str("<img src=\"");
        push_escaped_attr(&mut html, &raw_src);
        html.push_str("\" alt=\"");
        push_escaped_attr(&mut html, &alt_text);
        html.push('"');
        if let Some(iw) = svg_w {
            html.push_str(&format!(" width=\"{iw}\""));
        }
        if let Some(ih) = svg_h {
            html.push_str(&format!(" height=\"{ih}\""));
        }
        if let Some(cls) = class.as_deref() {
            html.push_str(" class=\"");
            push_escaped_attr(&mut html, cls);
            html.push('"');
        }
        if let Some(st) = style.as_deref().filter(|s| !s.trim().is_empty()) {
            html.push_str(" style=\"");
            push_escaped_attr(&mut html, st);
            html.push('"');
        }
        if let Some(fp) = fetchpriority.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            html.push_str(" fetchpriority=\"");
            push_escaped_attr(&mut html, &fp.to_ascii_lowercase());
            html.push('"');
        }
        html.push_str(" loading=\"");
        push_escaped_attr(&mut html, loading_attr);
        html.push_str("\" decoding=\"");
        push_escaped_attr(&mut html, decoding_attr);
        html.push_str("\">");
        if !art_sources.is_empty() {
            html.push_str("</picture>");
        }
        return Ok(Value::from_safe_string(html));
    }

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

    let widths = parse_widths_list(widths_val.as_ref())?;
    // When called without a preset and without explicit width/height, constrain the fallback
    // `<img src>` to a sensible width (largest requested width <= 1600px, or smallest requested
    // width, or 1600px if the known source exceeds 1600px) so legacy browsers never download a
    // full-size 3200px original.
    let fallback_width = if preset.is_none() && explicit_w.is_none() && explicit_h.is_none() {
        if !widths.is_empty() {
            widths
                .iter()
                .copied()
                .filter(|&cw| cw <= 1600)
                .max()
                .or_else(|| widths.iter().copied().min())
        } else {
            src_w.filter(|&sw| sw > 1600).map(|_| 1600)
        }
    } else {
        None
    };

    let (intrinsic_width, intrinsic_height) = compute_picture_intrinsic_dims(
        explicit_w.or(fallback_width),
        explicit_h,
        preset_dims,
        src_w,
        src_h,
    );

    let alt_text = alt_kw
        .or(extracted.alt)
        .or(sidecar_alt)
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

    let mut fallback_request = base_request.clone();
    if let Some(fw) = fallback_width {
        fallback_request.width = Some(fw);
    }

    let fallback_src = media_resolver.resolve_url(&asset_path, &fallback_request);
    if fallback_src.is_empty() {
        return Ok(Value::from_safe_string(String::new()));
    }

    let src_dims = match (src_w, src_h) {
        (Some(sw), Some(sh)) => Some((sw, sh)),
        _ => None,
    };
    let art_sources = parse_art_direction_sources(
        sources_val.as_ref(),
        &asset_path,
        &base_request,
        sizes.as_deref(),
        media_resolver,
    )?;

    let avif_srcset = build_srcset(
        &asset_path,
        &fallback_request,
        "avif",
        &widths,
        target_aspect,
        src_dims,
        media_resolver,
    );
    let webp_srcset = build_srcset(
        &asset_path,
        &fallback_request,
        "webp",
        &widths,
        target_aspect,
        src_dims,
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

    let mut html = String::with_capacity(256);
    html.push_str("<picture");
    if let Some(pcls) = picture_class.as_deref().filter(|s| !s.trim().is_empty()) {
        html.push_str(" class=\"");
        push_escaped_attr(&mut html, pcls);
        html.push('"');
    }
    html.push('>');

    // Art-direction `<source media="...">` elements first (HTML matches top-to-bottom).
    for src_tag in &art_sources {
        html.push_str("<source media=\"");
        push_escaped_attr(&mut html, &src_tag.media);
        html.push_str("\" type=\"");
        push_escaped_attr(&mut html, src_tag.mime_type);
        html.push_str("\" srcset=\"");
        push_escaped_attr(&mut html, &src_tag.srcset);
        html.push('"');
        if let Some(sz) = src_tag.sizes.as_deref() {
            html.push_str(" sizes=\"");
            push_escaped_attr(&mut html, sz);
            html.push('"');
        }
        html.push('>');
    }

    // AVIF source
    if !avif_srcset.is_empty() {
        html.push_str("<source type=\"image/avif\" srcset=\"");
        push_escaped_attr(&mut html, &avif_srcset);
        html.push('"');
        if !widths.is_empty()
            && let Some(sizes_attr) = sizes.as_deref()
        {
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
        if !widths.is_empty()
            && let Some(sizes_attr) = sizes.as_deref()
        {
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
        if let Some(sizes_attr) = sizes.as_deref() {
            html.push_str(" sizes=\"");
            push_escaped_attr(&mut html, sizes_attr);
            html.push('"');
        }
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
    if let Some(st) = style.as_deref().filter(|s| !s.trim().is_empty()) {
        html.push_str(" style=\"");
        push_escaped_attr(&mut html, st);
        html.push('"');
    }
    if let Some(fp) = fetchpriority.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        html.push_str(" fetchpriority=\"");
        push_escaped_attr(&mut html, &fp.to_ascii_lowercase());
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
    let derive_from_aspect =
        |w_opt: Option<u32>, h_opt: Option<u32>| -> (Option<u32>, Option<u32>) {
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

fn avif_request_within_pixel_limit(
    req: &ImageTransformRequest,
    target_aspect: Option<(u32, u32)>,
    src_dims: Option<(u32, u32)>,
    resolver: &dyn MediaUrlResolver,
) -> bool {
    let max_pixels = resolver
        .max_avif_pixels()
        .clamp(1, stoke_core::config::HARD_MAX_AVIF_PIXELS);
    let preset_dims = req
        .preset
        .as_deref()
        .and_then(|name| resolver.preset_dimensions(name).or_else(|| lookup_preset_dimensions(name)));
    let eff_w = req.width.or_else(|| preset_dims.and_then(|(pw, _)| pw));
    let eff_h = req.height.or_else(|| preset_dims.and_then(|(_, ph)| ph));

    // Only use `target_aspect` when explicit height or a named preset constrains the aspect ratio;
    // otherwise use exact `src_dims` so intermediate `fallback_width` rounding cannot underestimate
    // output dimensions and emit an AVIF URL that fails runtime/export encoding.
    let constrained_aspect = if req.height.is_some() || req.preset.is_some() {
        target_aspect
    } else {
        None
    };

    let Some((est_w, est_h)) = crate::filters::estimate_avif_output_dims(
        eff_w,
        eff_h,
        req.fit.as_deref(),
        src_dims,
        constrained_aspect,
    ) else {
        return true;
    };

    u64::from(est_w).saturating_mul(u64::from(est_h)) <= max_pixels
}

fn build_srcset(
    asset_path: &str,
    base: &ImageTransformRequest,
    format: &str,
    widths: &[u32],
    target_aspect: Option<(u32, u32)>,
    src_dims: Option<(u32, u32)>,
    resolver: &dyn MediaUrlResolver,
) -> String {
    let check_avif = format.eq_ignore_ascii_case("avif");
    if widths.is_empty() {
        let mut req = base.clone();
        req.format = Some(format.to_owned());
        if check_avif && !avif_request_within_pixel_limit(&req, target_aspect, src_dims, resolver) {
            return String::new();
        }
        return resolver.resolve_url(asset_path, &req);
    }

    widths
        .iter()
        .filter_map(|&w| {
            let req = build_srcset_request(base, w, Some(format), target_aspect);
            if check_avif
                && !avif_request_within_pixel_limit(&req, target_aspect, src_dims, resolver)
            {
                return None;
            }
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

struct ArtDirectionSourceTag {
    media: String,
    mime_type: &'static str,
    srcset: String,
    sizes: Option<String>,
}

fn parse_art_direction_sources(
    sources_val: Option<&Value>,
    default_asset_path: &str,
    outer_base: &ImageTransformRequest,
    outer_sizes: Option<&str>,
    media_resolver: &dyn MediaUrlResolver,
) -> Result<Vec<ArtDirectionSourceTag>, Error> {
    let Some(v) = sources_val else {
        return Ok(Vec::new());
    };
    if v.is_undefined() || v.is_none() {
        return Ok(Vec::new());
    }
    let iter = v.try_iter().map_err(|_| {
        Error::new(
            ErrorKind::InvalidOperation,
            "picture() 'sources' must be a sequence of source objects with 'media'",
        )
    })?;

    let mut out = Vec::new();
    for item in iter {
        if item.kind() != ValueKind::Map {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "each entry in picture() 'sources' must be a map/object",
            ));
        }
        let media = item
            .get_attr("media")
            .ok()
            .and_then(|m| m.as_str().map(str::trim).map(str::to_owned))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    "each entry in picture() 'sources' requires a non-empty 'media' query",
                )
            })?;

        let src_val = item.get_attr("src").ok().filter(|s| !s.is_undefined() && !s.is_none());
        let (src_path, extracted_opt) = if let Some(ref sv) = src_val {
            let ext = extract_asset_input(sv);
            let Some(p) = ext.path.clone() else {
                continue;
            };
            (p, Some(ext))
        } else {
            (default_asset_path.to_owned(), None)
        };

        let resolved_meta = media_resolver.resolve_metadata(&src_path);
        let src_mime = resolved_meta
            .as_ref()
            .and_then(|m| m.mime_type.as_deref())
            .or_else(|| extracted_opt.as_ref().and_then(|e| e.mime_type.as_deref()));

        if crate::filters::is_svg_asset(&src_path, src_mime) {
            if crate::filters::sanitize_asset_path(&src_path).is_none() {
                continue;
            }
            let raw_url = extracted_opt
                .as_ref()
                .and_then(|e| e.url.clone())
                .filter(|u| is_safe_raw_asset_url(u) && u.starts_with('/'))
                .unwrap_or_else(|| media_resolver.resolve_raw_url(&src_path));
            if !raw_url.is_empty() {
                out.push(ArtDirectionSourceTag {
                    media,
                    mime_type: "image/svg+xml",
                    srcset: raw_url.replace(',', "%2C"),
                    sizes: None,
                });
            }
            continue;
        }

        let str_attr = |k: &str| -> Option<String> {
            item.get_attr(k)
                .ok()
                .and_then(|v| v.as_str().map(str::trim).map(str::to_owned))
                .filter(|s| !s.is_empty())
        };
        let u32_attr = |k: &str| -> Option<u32> {
            item.get_attr(k)
                .ok()
                .and_then(|v| v.as_i64())
                .and_then(|n| u32::try_from(n).ok())
                .filter(|&v| v > 0)
        };
        let u8_attr = |k: &str| -> Option<u8> {
            item.get_attr(k)
                .ok()
                .and_then(|v| v.as_i64())
                .and_then(|n| u8::try_from(n).ok())
        };

        let preset = str_attr("preset").or_else(|| {
            if src_val.is_none() {
                outer_base.preset.clone()
            } else {
                None
            }
        });
        let w = u32_attr("w").or_else(|| u32_attr("width"));
        let h = u32_attr("h").or_else(|| u32_attr("height"));
        let fit = str_attr("fit").or_else(|| outer_base.fit.clone());
        let quality = u8_attr("q")
            .or_else(|| u8_attr("quality"))
            .or(outer_base.quality);
        let sizes = str_attr("sizes").or_else(|| outer_sizes.map(str::to_owned));
        let focal = item
            .get_attr("focal")
            .ok()
            .and_then(|v| parse_focal_point_value(&v))
            .or_else(|| extracted_opt.as_ref().and_then(|e| e.focal_point))
            .or_else(|| {
                if preset.is_some() {
                    None
                } else {
                    resolved_meta.as_ref().and_then(|m| m.focal_point)
                }
            });
        let widths_v = item
            .get_attr("widths")
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_none());
        let widths = parse_widths_list(widths_v.as_ref())?;

        let preset_dims = preset.as_deref().and_then(|name| {
            media_resolver
                .preset_dimensions(name)
                .or_else(|| lookup_preset_dimensions(name))
        });
        let src_w = extracted_opt
            .as_ref()
            .and_then(|e| e.width)
            .or_else(|| resolved_meta.as_ref().and_then(|m| m.width))
            .filter(|&v| v > 0);
        let src_h = extracted_opt
            .as_ref()
            .and_then(|e| e.height)
            .or_else(|| resolved_meta.as_ref().and_then(|m| m.height))
            .filter(|&v| v > 0);
        let (iw, ih) = compute_picture_intrinsic_dims(w, h, preset_dims, src_w, src_h);
        let target_aspect = match (iw, ih) {
            (Some(tw), Some(th)) if tw > 0 && th > 0 => Some((tw, th)),
            _ => None,
        };
        let src_dims = match (src_w, src_h) {
            (Some(sw), Some(sh)) => Some((sw, sh)),
            _ => None,
        };

        let req = ImageTransformRequest {
            width: w,
            height: h,
            preset,
            fit,
            format: None,
            quality,
            focal_point: focal,
        };

        let source_sizes = (!widths.is_empty()).then_some(sizes).flatten();
        let avif_srcset = build_srcset(
            &src_path,
            &req,
            "avif",
            &widths,
            target_aspect,
            src_dims,
            media_resolver,
        );
        if !avif_srcset.is_empty() {
            out.push(ArtDirectionSourceTag {
                media: media.clone(),
                mime_type: "image/avif",
                srcset: avif_srcset,
                sizes: source_sizes.clone(),
            });
        }
        let webp_srcset = build_srcset(
            &src_path,
            &req,
            "webp",
            &widths,
            target_aspect,
            src_dims,
            media_resolver,
        );
        if !webp_srcset.is_empty() {
            out.push(ArtDirectionSourceTag {
                media,
                mime_type: "image/webp",
                srcset: webp_srcset,
                sizes: source_sizes,
            });
        }
    }
    Ok(out)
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
    known_templates: &HashSet<String>,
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
        // Templates already verified during `discover_template_names` (which skips symlinks and
        // enforces `validate_template_name`) skip redundant per-block disk canonicalization while
        // still enforcing `SafePath::resolve` inside the loader and for any unknown path.
        let rel_template = format!("blocks/{block_type}.html");
        if !known_templates.contains(&rel_template) {
            SafePath::resolve(templates_root, &rel_template).map_err(|err| {
                Error::new(
                    ErrorKind::InvalidOperation,
                    format!("unsafe block template path {rel_template:?}: {err}"),
                )
            })?;
        }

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

        let block_id_attr = block
            .get_attr("id")
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_none())
            .and_then(|v| v.as_str().map(str::to_owned));
        let block_field_attr = block
            .get_attr("_stoke_field")
            .ok()
            .filter(|v| !v.is_undefined() && !v.is_none())
            .and_then(|v| v.as_str().map(str::to_owned));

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

        if visual_edit_markers_enabled()
            && let Some(block_id) = block_id_attr.as_deref()
            && !block_id.is_empty()
        {
            let marker_attrs =
                build_block_marker_attrs(block_id, block_type, block_field_attr.as_deref())?;
            let instrumented = inject_block_markers_into_html(&rendered, block_id, &marker_attrs);
            html.push_str(&instrumented);
        } else {
            html.push_str(&rendered);
        }
    }

    Ok(Value::from_safe_string(html))
}

// =============================================================================
// Visual Click-to-Edit Helpers (`stoke_field`, `stoke_block`, Auto-Injection)
// =============================================================================

/// Emits preview-only `data-stoke-field="<path>"` (and optional HTML-escaped
/// `data-stoke-label="<label>"`) attributes strictly when `RenderScope.visual_edit_markers` is
/// `true`. Returns an empty safe string on all public SSR, static export, and default renders.
fn fn_stoke_field(
    _state: &State<'_, '_>,
    path: String,
    positional_label: Option<Value>,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let kw_label: Option<Value> = kwargs.get("label")?;
    kwargs.assert_all_used()?;

    if !visual_edit_markers_enabled() {
        return Ok(Value::from_safe_string(String::new()));
    }

    if !is_valid_stoke_field_path(&path) {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "unsafe stoke_field() path {path:?}: expected 1..={MAX_VISUAL_MARKER_TOKEN_LEN} ASCII alphanumeric, '_', '.', or '-' characters without leading/trailing/consecutive dots"
            ),
        ));
    }

    let label_val = match (positional_label, kw_label) {
        (Some(pos), Some(kw))
            if !pos.is_undefined() && !pos.is_none() && !kw.is_undefined() && !kw.is_none() =>
        {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_field() received 'label' both positionally and as a keyword argument",
            ));
        }
        (Some(v), _) if !v.is_undefined() && !v.is_none() => Some(v),
        (_, Some(v)) if !v.is_undefined() && !v.is_none() => Some(v),
        _ => None,
    };

    let mut out = String::with_capacity(path.len() + 32);
    out.push_str("data-stoke-field=\"");
    out.push_str(&path);
    out.push('"');

    if let Some(lv) = label_val {
        let Some(raw_label) = lv.as_str() else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_field() 'label' must be a string",
            ));
        };
        if raw_label.chars().any(char::is_control) {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_field() 'label' must not contain control characters",
            ));
        }
        let cleaned = raw_label.trim();
        if !cleaned.is_empty() {
            let bounded: String = cleaned
                .chars()
                .take(MAX_VISUAL_MARKER_LABEL_CHARS)
                .collect();
            out.push_str(" data-stoke-label=\"");
            push_escaped_attr(&mut out, &bounded);
            out.push('"');
        }
    }

    Ok(Value::from_safe_string(out))
}

/// Emits preview-only `data-stoke-block="<id>" data-stoke-block-type="<type>"` (plus optional
/// `data-stoke-block-field="<field>"`) attributes strictly when `RenderScope.visual_edit_markers`
/// is `true`. Returns an empty safe string on all public SSR, static export, and default renders.
fn fn_stoke_block(
    _state: &State<'_, '_>,
    block: Value,
    positional_field: Option<Value>,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let kw_field: Option<Value> = kwargs.get("field")?;
    kwargs.assert_all_used()?;

    if !visual_edit_markers_enabled() {
        return Ok(Value::from_safe_string(String::new()));
    }

    if block.is_undefined() || block.is_none() {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "stoke_block() expects a block mapping with 'id' and 'type'/'block_type'",
        ));
    }

    let id_val = block
        .get_attr("id")
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_none())
        .unwrap_or(Value::UNDEFINED);
    let Some(block_id) = id_val.as_str() else {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "stoke_block() block is missing string 'id'",
        ));
    };

    let type_val = block
        .get_attr("block_type")
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_none())
        .or_else(|| block.get_attr("type").ok())
        .unwrap_or(Value::UNDEFINED);
    let Some(block_type) = type_val.as_str() else {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "stoke_block() block is missing string 'type'/'block_type'",
        ));
    };

    let explicit_field_val = match (positional_field, kw_field) {
        (Some(pos), Some(kw))
            if !pos.is_undefined() && !pos.is_none() && !kw.is_undefined() && !kw.is_none() =>
        {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_block() received 'field' both positionally and as a keyword argument",
            ));
        }
        (Some(v), _) if !v.is_undefined() && !v.is_none() => Some(v),
        (_, Some(v)) if !v.is_undefined() && !v.is_none() => Some(v),
        _ => None,
    };

    let hydrated_field = block
        .get_attr("_stoke_field")
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_none())
        .and_then(|v| v.as_str().map(str::to_owned));

    let effective_field = match explicit_field_val {
        Some(fv) => {
            let Some(s) = fv.as_str() else {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    "stoke_block() 'field' must be a string",
                ));
            };
            (!s.is_empty()).then(|| s.to_owned())
        }
        None => hydrated_field,
    };

    let attrs = build_block_marker_attrs(block_id, block_type, effective_field.as_deref())?;
    Ok(Value::from_safe_string(attrs))
}

/// Emits preview-only `data-stoke-entry="<id>" data-stoke-entry-collection="<collection>"`
/// (plus optional HTML-escaped `data-stoke-label="<label>"`) attributes strictly when
/// `RenderScope.visual_edit_markers` is `true`, allowing Live Preview click-through to entries
/// rendered from `collection()` loops, `entries` relation fields, or `entry_by_id()`.
/// Returns an empty safe string on all public SSR, static export, and default renders.
fn fn_stoke_entry(
    _state: &State<'_, '_>,
    entry: Value,
    positional_label: Option<Value>,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let kw_label: Option<Value> = kwargs.get("label")?;
    kwargs.assert_all_used()?;

    if !visual_edit_markers_enabled() {
        return Ok(Value::from_safe_string(String::new()));
    }

    if entry.is_undefined() || entry.is_none() {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "stoke_entry() expects an entry object with 'id' and 'collection'",
        ));
    }

    let id_val = entry
        .get_attr("id")
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_none())
        .unwrap_or(Value::UNDEFINED);
    let Some(entry_id) = id_val.as_str() else {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "stoke_entry() entry is missing string 'id'",
        ));
    };
    if !is_valid_stoke_entry_id(entry_id) {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "unsafe stoke_entry() id {entry_id:?}: expected 1..={MAX_VISUAL_MARKER_TOKEN_LEN} ASCII alphanumeric, '_', or '-' characters"
            ),
        ));
    }

    let col_val = entry
        .get_attr("collection")
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_none())
        .unwrap_or(Value::UNDEFINED);
    let Some(collection_handle) = col_val.as_str() else {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "stoke_entry() entry is missing string 'collection'",
        ));
    };
    if !is_valid_stoke_collection_handle(collection_handle) {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "unsafe stoke_entry() collection handle {collection_handle:?}: must match ^[a-z0-9_-]+$"
            ),
        ));
    }

    let label_val = match (positional_label, kw_label) {
        (Some(pos), Some(kw))
            if !pos.is_undefined() && !pos.is_none() && !kw.is_undefined() && !kw.is_none() =>
        {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_entry() received 'label' both positionally and as a keyword argument",
            ));
        }
        (Some(v), _) if !v.is_undefined() && !v.is_none() => Some(v),
        (_, Some(v)) if !v.is_undefined() && !v.is_none() => Some(v),
        _ => None,
    };

    record_explicit_referenced_entry_id(entry_id);

    let mut out = String::with_capacity(entry_id.len() + collection_handle.len() + 56);
    out.push_str("data-stoke-entry=\"");
    out.push_str(entry_id);
    out.push_str("\" data-stoke-entry-collection=\"");
    out.push_str(collection_handle);
    out.push('"');

    if let Some(lv) = label_val {
        let Some(raw_label) = lv.as_str() else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_entry() 'label' must be a string",
            ));
        };
        if raw_label.chars().any(char::is_control) {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "stoke_entry() 'label' must not contain control characters",
            ));
        }
        let cleaned = raw_label.trim();
        if !cleaned.is_empty() {
            let bounded: String = cleaned
                .chars()
                .take(MAX_VISUAL_MARKER_LABEL_CHARS)
                .collect();
            out.push_str(" data-stoke-label=\"");
            push_escaped_attr(&mut out, &bounded);
            out.push('"');
        }
    }

    Ok(Value::from_safe_string(out))
}

fn build_block_marker_attrs(
    block_id: &str,
    block_type: &str,
    field: Option<&str>,
) -> Result<String, Error> {
    if !is_valid_stoke_block_id(block_id) {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "unsafe block id {block_id:?}: expected 1..={MAX_VISUAL_MARKER_TOKEN_LEN} ASCII alphanumeric, '_', or '-' characters"
            ),
        ));
    }

    if !is_valid_block_handle(block_type) {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!("unsafe block handle {block_type:?}: must match ^[a-z0-9_]+$"),
        ));
    }

    let mut out = String::with_capacity(block_id.len() + block_type.len() + 48);
    out.push_str("data-stoke-block=\"");
    out.push_str(block_id);
    out.push_str("\" data-stoke-block-type=\"");
    out.push_str(block_type);
    out.push('"');

    if let Some(raw_field) = field
        && !raw_field.is_empty()
    {
        if !is_valid_stoke_field_path(raw_field) {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!("unsafe stoke_block() field path {raw_field:?}: expected valid field path"),
            ));
        }
        out.push_str(" data-stoke-block-field=\"");
        out.push_str(raw_field);
        out.push('"');
    }

    Ok(out)
}

/// Injects `marker_attrs` directly onto a rendered block partial's single root opening HTML tag
/// (preserving CSS Grid/Flex layouts with zero extra wrapper `<div>`s), skipping injection if
/// that root tag already carries `data-stoke-block`. Falls back cleanly to a `<div>` wrapper
/// only when the partial has bare text or multiple sibling top-level elements.
fn inject_block_markers_into_html(rendered: &str, block_id: &str, marker_attrs: &str) -> String {
    if rendered.trim().is_empty() {
        return rendered.to_owned();
    }

    if let Some(root) = find_single_root_opening_tag(rendered) {
        if root.has_block_marker {
            return rendered.to_owned();
        }
        let mut out = String::with_capacity(rendered.len() + marker_attrs.len() + 2);
        out.push_str(&rendered[..root.insert_pos]);
        if root.insert_pos > 0 && !rendered.as_bytes()[root.insert_pos - 1].is_ascii_whitespace() {
            out.push(' ');
        }
        out.push_str(marker_attrs);
        if root.is_self_closing
            && root.insert_pos > 0
            && rendered.as_bytes()[root.insert_pos - 1].is_ascii_whitespace()
        {
            out.push(' ');
        }
        out.push_str(&rendered[root.insert_pos..]);
        return out;
    }

    // If a multi-root partial already explicitly placed `{{ stoke_block(block) }}` for this exact
    // block ID, avoid double-wrapping it in a fallback `<div>`.
    let own_marker = format!("data-stoke-block=\"{block_id}\"");
    if rendered.contains(&own_marker) {
        return rendered.to_owned();
    }

    let mut wrapped = String::with_capacity(rendered.len() + marker_attrs.len() + 16);
    wrapped.push_str("<div ");
    wrapped.push_str(marker_attrs);
    wrapped.push('>');
    wrapped.push_str(rendered);
    wrapped.push_str("</div>");
    wrapped
}

struct SingleRootTag {
    insert_pos: usize,
    is_self_closing: bool,
    has_block_marker: bool,
}

fn find_single_root_opening_tag(html: &str) -> Option<SingleRootTag> {
    let bytes = html.as_bytes();
    let start = skip_ws_and_comments(bytes, 0);
    if start >= bytes.len() || bytes[start] != b'<' {
        return None;
    }

    let (tag_name, name_end) = parse_opening_tag_name(html, start)?;
    if tag_name.eq_ignore_ascii_case("script") || tag_name.eq_ignore_ascii_case("style") {
        return None;
    }
    let (gt_pos, slash_pos) = find_tag_end(bytes, name_end)?;
    let is_self_closing = slash_pos.is_some();
    let insert_pos = slash_pos.unwrap_or(gt_pos);
    let has_block_marker = tag_has_attribute(&html[name_end..insert_pos], "data-stoke-block");

    if is_self_closing || is_void_html_tag(tag_name) {
        let after = skip_ws_and_comments(bytes, gt_pos + 1);
        return (after == bytes.len()).then_some(SingleRootTag {
            insert_pos,
            is_self_closing,
            has_block_marker,
        });
    }

    // Scan forward counting nested occurrences of `tag_name` to verify there is only ONE root element.
    let mut depth = 1usize;
    let mut cursor = gt_pos + 1;
    while cursor < bytes.len() {
        let rel_lt = bytes[cursor..].iter().position(|&b| b == b'<')?;
        let lt = cursor + rel_lt;

        if bytes[lt..].starts_with(b"<!--") {
            cursor = skip_html_comment(bytes, lt);
            continue;
        }
        if bytes[lt..].starts_with(b"</") {
            let close_start = lt + 2;
            let mut close_end = close_start;
            while close_end < bytes.len()
                && (bytes[close_end].is_ascii_alphanumeric()
                    || matches!(bytes[close_end], b'-' | b':' | b'_'))
            {
                close_end += 1;
            }
            let (close_gt, _) = find_tag_end(bytes, close_end)?;
            let close_name = &html[close_start..close_end];
            if close_name.eq_ignore_ascii_case(tag_name) {
                depth -= 1;
                if depth == 0 {
                    let after = skip_ws_and_comments(bytes, close_gt + 1);
                    return (after == bytes.len()).then_some(SingleRootTag {
                        insert_pos,
                        is_self_closing,
                        has_block_marker,
                    });
                }
            }
            cursor = close_gt + 1;
            continue;
        }
        if bytes[lt..].starts_with(b"<!") || bytes[lt..].starts_with(b"<?") {
            let (end_gt, _) = find_tag_end(bytes, lt + 2)?;
            cursor = end_gt + 1;
            continue;
        }

        if let Some((inner_name, inner_name_end)) = parse_opening_tag_name(html, lt) {
            let (inner_gt, inner_slash) = find_tag_end(bytes, inner_name_end)?;
            let inner_self_closing = inner_slash.is_some();
            if !inner_self_closing
                && (inner_name.eq_ignore_ascii_case("script")
                    || inner_name.eq_ignore_ascii_case("style"))
            {
                cursor = skip_raw_text_element(html, inner_gt + 1, inner_name);
                continue;
            }
            if !inner_self_closing
                && !is_void_html_tag(inner_name)
                && inner_name.eq_ignore_ascii_case(tag_name)
            {
                depth += 1;
            }
            cursor = inner_gt + 1;
        } else {
            cursor = lt + 1;
        }
    }

    None
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    loop {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes[i..].starts_with(b"<!--") {
            i = skip_html_comment(bytes, i);
        } else {
            return i;
        }
    }
}

fn skip_html_comment(bytes: &[u8], start: usize) -> usize {
    let search_from = start + 4;
    if search_from >= bytes.len() {
        return bytes.len();
    }
    if let Some(pos) = bytes[search_from..].windows(3).position(|w| w == b"-->") {
        search_from + pos + 3
    } else {
        bytes.len()
    }
}

fn skip_raw_text_element(html: &str, start: usize, tag_name: &str) -> usize {
    let bytes = html.as_bytes();
    let needle_len = tag_name.len();
    let mut cursor = start;
    while cursor < bytes.len() {
        let Some(rel_lt) = bytes[cursor..].iter().position(|&b| b == b'<') else {
            return bytes.len();
        };
        let lt = cursor + rel_lt;
        if bytes[lt..].starts_with(b"</") {
            let name_start = lt + 2;
            let name_end = name_start + needle_len;
            if name_end <= bytes.len()
                && bytes[name_start..name_end].eq_ignore_ascii_case(tag_name.as_bytes())
                && (name_end == bytes.len()
                    || bytes[name_end].is_ascii_whitespace()
                    || bytes[name_end] == b'>')
                && let Some((gt, _)) = find_tag_end(bytes, name_end)
            {
                return gt + 1;
            }
        }
        cursor = lt + 1;
    }
    bytes.len()
}

fn parse_opening_tag_name(html: &str, lt_pos: usize) -> Option<(&str, usize)> {
    let bytes = html.as_bytes();
    let name_start = lt_pos + 1;
    if name_start >= bytes.len() || !bytes[name_start].is_ascii_alphabetic() {
        return None;
    }
    let mut name_end = name_start + 1;
    while name_end < bytes.len()
        && (bytes[name_end].is_ascii_alphanumeric()
            || matches!(bytes[name_end], b'-' | b':' | b'_'))
    {
        name_end += 1;
    }
    if name_end >= bytes.len()
        || !(bytes[name_end].is_ascii_whitespace()
            || bytes[name_end] == b'>'
            || bytes[name_end] == b'/')
    {
        return None;
    }
    Some((&html[name_start..name_end], name_end))
}

/// Finds the closing `>` of an HTML tag respecting single-/double-quoted and unquoted attribute
/// values so a trailing `/` inside an unquoted value (e.g. `<a href=https://example.com/>`) is
/// never misclassified as a self-closing tag slash.
/// Returns `(gt_pos, self_closing_slash_pos)`.
fn find_tag_end(bytes: &[u8], start: usize) -> Option<(usize, Option<usize>)> {
    #[derive(Clone, Copy)]
    enum AttrState {
        TagSpace,
        AttrName,
        AfterAttrName,
        BeforeAttrValue,
        QuotedValue(u8),
        UnquotedValue,
    }

    let mut i = start;
    let mut state = AttrState::TagSpace;
    let mut standalone_slash: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        match state {
            AttrState::TagSpace => match b {
                b'>' => return Some((i, standalone_slash)),
                b'/' => {
                    standalone_slash = Some(i);
                }
                _ if b.is_ascii_whitespace() => {}
                _ => {
                    standalone_slash = None;
                    state = AttrState::AttrName;
                }
            },
            AttrState::AttrName => match b {
                b'>' => return Some((i, None)),
                b'=' => {
                    standalone_slash = None;
                    state = AttrState::BeforeAttrValue;
                }
                b'/' => {
                    standalone_slash = Some(i);
                    state = AttrState::TagSpace;
                }
                _ if b.is_ascii_whitespace() => {
                    state = AttrState::AfterAttrName;
                }
                _ => {}
            },
            AttrState::AfterAttrName => match b {
                b'>' => return Some((i, None)),
                b'=' => {
                    standalone_slash = None;
                    state = AttrState::BeforeAttrValue;
                }
                b'/' => {
                    standalone_slash = Some(i);
                    state = AttrState::TagSpace;
                }
                _ if b.is_ascii_whitespace() => {}
                _ => {
                    standalone_slash = None;
                    state = AttrState::AttrName;
                }
            },
            AttrState::BeforeAttrValue => match b {
                b'>' => return Some((i, None)),
                b'"' | b'\'' => {
                    state = AttrState::QuotedValue(b);
                }
                _ if b.is_ascii_whitespace() => {}
                _ => {
                    state = AttrState::UnquotedValue;
                }
            },
            AttrState::QuotedValue(q) => {
                if b == q {
                    state = AttrState::TagSpace;
                }
            }
            AttrState::UnquotedValue => match b {
                b'>' => return Some((i, None)),
                _ if b.is_ascii_whitespace() => {
                    state = AttrState::TagSpace;
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

fn tag_has_attribute(attr_slice: &str, target_attr: &str) -> bool {
    let bytes = attr_slice.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'/' || bytes[i] == b'>' {
            break;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && !matches!(bytes[i], b'=' | b'/' | b'>')
        {
            i += 1;
        }
        if bytes[name_start..i].eq_ignore_ascii_case(target_attr.as_bytes()) {
            return true;
        }
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && matches!(bytes[i], b'"' | b'\'') {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else {
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' {
                    i += 1;
                }
            }
        }
    }
    false
}

fn is_void_html_tag(tag_name: &str) -> bool {
    matches!(
        tag_name.to_ascii_lowercase().as_str(),
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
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
        || !keys.iter().all(|k| {
            matches!(
                k.as_str(),
                "eq" | "neq" | "contains" | "in" | "gt" | "gte" | "lt" | "lte"
            )
        })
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
            collect_term_matches(
                &val,
                &scope.graph,
                taxonomy,
                &token_to_slug,
                &mut matched_slugs,
            );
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
        && let Some(fields) = graph.resolved_fields_for_blueprint(bp)
    {
        for rf in fields.iter() {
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
                handles.push(rf.field.handle.clone());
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
                    alt_by_site: None,
                    focal_point: Some([0.4, 0.6]),
                    mime_type: Some("image/jpeg".to_owned()),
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
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "Français".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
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
                tree: vec![NavNode {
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
                }],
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

        let scope = RenderScope::new(Arc::clone(&graph), "en", "/articles/alpha").with_now(now);
        let out = engine
            .render_with_graph(
                "page.html",
                Value::from(BTreeMap::<String, Value>::new()),
                scope,
            )
            .unwrap();

        assert!(out.contains("ALL:beta,alpha,|"), "got: {out}");
        assert!(out.contains("FEAT:alpha,|"), "got: {out}");
        assert!(out.contains("TAG:alpha,|"), "got: {out}");
        assert!(out.contains("PAGE:2/2/True/beta|"), "got: {out}");
        assert!(out.contains("BYID:Alpha Post/True|"), "got: {out}");
        assert!(out.contains("NAV:Articles:True:1:True|"), "got: {out}");
        assert!(out.contains("TAX:cms=1,rust=2,|"), "got: {out}");
        assert!(
            out.contains("GLOB:English Tagline/2026 Stoke"),
            "got: {out}"
        );

        // Verify French fallback merges globals and inherits nav.
        let fr_scope = RenderScope::new(Arc::clone(&graph), "fr", "/articles/alpha").with_now(now);
        let fr_out = engine
            .render_with_graph(
                "page.html",
                Value::from(BTreeMap::<String, Value>::new()),
                fr_scope,
            )
            .unwrap();
        assert!(
            fr_out.contains("GLOB:Slogan Français/2026 Stoke"),
            "got: {fr_out}"
        );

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
        assert!(
            draft_out.contains("ALL:future-post,beta,secret-draft,alpha,|"),
            "got: {draft_out}"
        );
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
        assert!(
            html.contains("src=\"/img/hero/heroes/meta.jpg\""),
            "got: {html}"
        );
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
        assert!(
            rec_err.is_err(),
            "expected deep render_blocks recursion to fail"
        );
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
            out.contains(r#"SINGLE=<picture>"#) && out.contains(r#"width="400" height="225""#),
            "expected 400x225 single-axis dims: {out}"
        );
        // Named preset `thumb` (320x320) wins over source 1600x900 dims.
        assert!(
            out.contains(r#"PRESET=<picture>"#) && out.contains(r#"width="320" height="320""#),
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

    #[tokio::test]
    async fn visual_edit_markers_emit_strictly_when_enabled_and_zero_bytes_on_public_renders() {
        use crate::lazy_entry::LazyEntry;
        use stoke_core::schema::{AesopNode, ReplicatorBlock};

        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        let blocks_dir = tpl_dir.join("blocks");
        fs::create_dir_all(&blocks_dir).unwrap();

        fs::write(
            blocks_dir.join("callout.html"),
            "<!-- callout partial -->\n<aside class=\"note\" data-cond=\"a > b\"><h2>{{ values.heading }}</h2></aside>",
        )
        .unwrap();
        fs::write(
            blocks_dir.join("manual.html"),
            "<section class=\"manual\" {{ stoke_block(block) }}><h3>{{ values.heading }}</h3></section>",
        )
        .unwrap();
        fs::write(
            blocks_dir.join("multi.html"),
            "<h2>{{ values.heading }}</h2><p>Sibling</p>",
        )
        .unwrap();
        fs::write(
            blocks_dir.join("container.html"),
            "<div class=\"grid\">{{ render_blocks(values.children) }}</div>",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("article.html"),
            r#"<h1 {{ stoke_field('title') }}>{{ entry.title }}</h1>
<span {{ stoke_field('author', label='By "Hugo" <script>') }}>Hugo</span>
<p {{ stoke_field('seo.meta_title', 'SEO Title') }}>Meta</p>
<div class="rep">{{ render_blocks(entry.blocks) }}</div>
<div class="aesop">{{ render_blocks(entry.story.blocks) }}</div>
<div class="nested">{{ render_blocks(nested_blocks) }}</div>
<pre class="json">{{ entry.blocks | tojson }}</pre>"#,
        )
        .unwrap();

        let graph = build_fixture_graph(dir.path()).await;
        let mut graph_mut = (*graph).clone();
        let mut entry = (*graph_mut.entries_by_id["e1"]).clone();
        entry.data.insert(
            "blocks".to_owned(),
            FieldValue::Replicator(vec![
                ReplicatorBlock {
                    id: "blk_callout_1".to_owned(),
                    block_type: "callout".to_owned(),
                    enabled: true,
                    values: IndexMap::from([(
                        "heading".to_owned(),
                        FieldValue::String("Start small".to_owned()),
                    )]),
                },
                ReplicatorBlock {
                    id: "blk_manual_2".to_owned(),
                    block_type: "manual".to_owned(),
                    enabled: true,
                    values: IndexMap::from([(
                        "heading".to_owned(),
                        FieldValue::String("Explicit".to_owned()),
                    )]),
                },
                ReplicatorBlock {
                    id: "blk_multi_3".to_owned(),
                    block_type: "multi".to_owned(),
                    enabled: true,
                    values: IndexMap::from([(
                        "heading".to_owned(),
                        FieldValue::String("Two roots".to_owned()),
                    )]),
                },
            ]),
        );
        entry.data.insert(
            "story".to_owned(),
            FieldValue::Aesop(vec![AesopNode::Set {
                id: "set_inline_9".to_owned(),
                block_type: "callout".to_owned(),
                enabled: true,
                values: IndexMap::from([(
                    "heading".to_owned(),
                    FieldValue::String("Inline set".to_owned()),
                )]),
            }]),
        );
        let entry_arc = Arc::new(entry);
        graph_mut
            .entries_by_id
            .insert("e1".to_owned(), Arc::clone(&entry_arc));
        let graph = Arc::new(graph_mut);

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).unwrap();

        let make_ctx = || {
            let lazy =
                Value::from_object(LazyEntry::new(Arc::clone(&graph), Arc::clone(&entry_arc)));
            let nested = Value::from(vec![context! {
                id => "blk_outer",
                block_type => "container",
                values => context! {
                    children => vec![context! {
                        id => "blk_inner",
                        block_type => "callout",
                        values => context! { heading => "Nested child" }
                    }]
                }
            }]);
            context! { entry => lazy, nested_blocks => nested }
        };

        // 1. Default RenderScope (public SSR) & draft scope without markers -> ZERO data-stoke-* bytes!
        for include_drafts in [false, true] {
            let public_scope = RenderScope::new(Arc::clone(&graph), "en", "/articles/alpha")
                .with_include_drafts(include_drafts)
                .with_now(now);
            let html = engine
                .render_with_graph("article.html", make_ctx(), public_scope)
                .unwrap();
            assert!(
                !html.contains("data-stoke-"),
                "public/non-visual render leaked marker: {html}"
            );
            assert!(
                !html.contains("_stoke_field"),
                "public JSON leaked internal _stoke_field: {html}"
            );
        }

        // 2. Render without any RenderScope -> ZERO data-stoke-* bytes!
        let bare_html = engine.render_template("article.html", make_ctx()).unwrap();
        assert!(
            !bare_html.contains("data-stoke-"),
            "bare render leaked marker: {bare_html}"
        );

        // 3. CP Live Preview RenderScope with `visual_edit_markers = true` -> emits exact safe markers!
        let preview_scope = RenderScope::new(Arc::clone(&graph), "en", "/articles/alpha")
            .with_include_drafts(true)
            .with_visual_edit_markers(true)
            .with_now(now);
        let preview_html = engine
            .render_with_graph("article.html", make_ctx(), preview_scope)
            .unwrap();

        assert!(
            preview_html.contains(r#"<h1 data-stoke-field="title">Alpha Post</h1>"#),
            "{preview_html}"
        );
        assert!(
            preview_html.contains(r#"<span data-stoke-field="author" data-stoke-label="By &quot;Hugo&quot; &lt;script&gt;">Hugo</span>"#),
            "{preview_html}"
        );
        assert!(
            preview_html.contains(
                r#"<p data-stoke-field="seo.meta_title" data-stoke-label="SEO Title">Meta</p>"#
            ),
            "{preview_html}"
        );
        // Single-root callout partial: injected onto <aside> directly with zero wrapper <div>!
        assert!(
            preview_html.contains(
                r#"<aside class="note" data-cond="a > b" data-stoke-block="blk_callout_1" data-stoke-block-type="callout" data-stoke-block-field="blocks"><h2>Start small</h2></aside>"#
            ),
            "expected direct root-tag injection without wrapper div: {preview_html}"
        );
        // Manual `stoke_block(block)` partial: no duplicate `data-stoke-block` attribute!
        let manual_tag = preview_html
            .split("<section class=\"manual\" ")
            .nth(1)
            .and_then(|rest| rest.split('>').next())
            .expect("manual section opening tag");
        assert_eq!(
            manual_tag.matches("data-stoke-block=").count(),
            1,
            "manual partial must not receive duplicate data-stoke-block: {manual_tag}"
        );
        assert!(manual_tag.contains(r#"data-stoke-block="blk_manual_2""#));
        assert!(manual_tag.contains(r#"data-stoke-block-field="blocks""#));
        // Multi-root partial falls back cleanly to wrapping <div>.
        assert!(
            preview_html.contains(
                r#"<div data-stoke-block="blk_multi_3" data-stoke-block-type="multi" data-stoke-block-field="blocks"><h2>Two roots</h2><p>Sibling</p></div>"#
            ),
            "expected multi-root fallback wrapper: {preview_html}"
        );
        // Aesop inline set carries owning field `story`.
        assert!(
            preview_html.contains(
                r#"data-stoke-block="set_inline_9" data-stoke-block-type="callout" data-stoke-block-field="story""#
            ),
            "expected Aesop block field attribution: {preview_html}"
        );
        // Nested render_blocks instruments BOTH outer container and inner child!
        assert!(
            preview_html.contains(r#"<div class="grid" data-stoke-block="blk_outer" data-stoke-block-type="container">"#),
            "expected outer nested block marker: {preview_html}"
        );
        assert!(
            preview_html.contains(r#"<aside class="note" data-cond="a > b" data-stoke-block="blk_inner" data-stoke-block-type="callout">"#),
            "expected inner nested block marker without misleading field attr: {preview_html}"
        );

        // Unquoted HTML5 attribute ending in `/` must NOT be split as a self-closing slash.
        let unquoted_link = super::inject_block_markers_into_html(
            "<a href=https://example.com/>Read more</a>",
            "blk_link_1",
            r#"data-stoke-block="blk_link_1" data-stoke-block-type="cta""#,
        );
        assert_eq!(
            unquoted_link,
            r#"<a href=https://example.com/ data-stoke-block="blk_link_1" data-stoke-block-type="cta">Read more</a>"#
        );

        // True self-closing tags still inject cleanly before `/>`.
        let self_closing = super::inject_block_markers_into_html(
            r#"<img src="/hero.jpg" />"#,
            "blk_img_1",
            r#"data-stoke-block="blk_img_1" data-stoke-block-type="image""#,
        );
        assert_eq!(
            self_closing,
            r#"<img src="/hero.jpg" data-stoke-block="blk_img_1" data-stoke-block-type="image" />"#
        );
    }

    #[tokio::test]
    async fn visual_edit_helpers_reject_malformed_paths_control_chars_and_malicious_block_ids() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        let blocks_dir = tpl_dir.join("blocks");
        fs::create_dir_all(&blocks_dir).unwrap();
        fs::write(blocks_dir.join("hero.html"), "<section>Hi</section>").unwrap();
        fs::write(
            tpl_dir.join("field.html"),
            "<h1 {{ stoke_field(p, label=l) }}>X</h1>",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("block.html"),
            "<div {{ stoke_block(b, field=f) }}>X</div>",
        )
        .unwrap();
        fs::write(tpl_dir.join("render.html"), "{{ render_blocks(blocks) }}").unwrap();

        let graph = build_fixture_graph(dir.path()).await;
        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let scope = RenderScope::new(Arc::clone(&graph), "en", "/").with_visual_edit_markers(true);

        let long_path = "a".repeat(129);
        let bad_paths = [
            "",
            "title\" onclick=\"alert(1)",
            "title' onmouseover='x",
            "<script>",
            "seo..title",
            ".title",
            "title.",
            "foo/bar",
            "title\n",
            "title\0",
            "with space",
            long_path.as_str(),
        ];
        for bad in bad_paths {
            let err = engine.render_with_graph(
                "field.html",
                context! { p => bad, l => Value::from(()) },
                scope.clone(),
            );
            assert!(
                err.is_err(),
                "expected stoke_field path {bad:?} to be rejected"
            );
        }

        // Control chars in label rejected.
        let ctrl_err = engine.render_with_graph(
            "field.html",
            context! { p => "title", l => "Line1\nLine2" },
            scope.clone(),
        );
        assert!(
            ctrl_err.is_err(),
            "expected control character in label to be rejected"
        );

        // Malicious block IDs rejected in both `stoke_block` and `render_blocks`.
        for bad_id in ["", "blk\" onclick=\"x", "<svg>", "blk id", "blk\0", "../x"] {
            let err_direct = engine.render_with_graph(
                "block.html",
                context! { b => context! { id => bad_id, type => "hero" }, f => Value::from(()) },
                scope.clone(),
            );
            assert!(
                err_direct.is_err(),
                "expected stoke_block id {bad_id:?} to be rejected"
            );

            if !bad_id.is_empty() {
                let err_auto = engine.render_with_graph(
                    "render.html",
                    context! { blocks => vec![context! { id => bad_id, type => "hero" }] },
                    scope.clone(),
                );
                assert!(
                    err_auto.is_err(),
                    "expected render_blocks id {bad_id:?} to be rejected"
                );
            }
        }

        // Invalid block type and invalid field path rejected in `stoke_block`.
        assert!(
            engine
                .render_with_graph(
                    "block.html",
                    context! { b => context! { id => "blk_1", type => "../evil" }, f => Value::from(()) },
                    scope.clone(),
                )
                .is_err()
        );
        assert!(
            engine
                .render_with_graph(
                    "block.html",
                    context! { b => context! { id => "blk_1", type => "hero" }, f => "bad\"field" },
                    scope.clone(),
                )
                .is_err()
        );
    }

    #[test]
    fn translation_helpers_support_passthrough_placeholders_auto_escape_and_custom_translator() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("i18n.html"),
            r#"<p>{{ __("Welcome back, :Name (:NAME, :name) — :missing at 10:30", name=user_name) }}</p>
<p>{{ trans_choice(one, ":count article", ":count articles") }}</p>
<p>{{ trans_choice(many, ":count article", ":count articles", count="1,204") }}</p>
<p>{{ trans_choice(zero, ":name wrote :count post", ":name wrote :count posts", name=user_name) }}</p>"#,
        )
        .unwrap();
        fs::write(
            tpl_dir.join("bad_choice.html"),
            r#"{{ trans_choice("not-a-number", ":count item", ":count items") }}"#,
        )
        .unwrap();

        // 1. Default context-free English passthrough + HTML auto-escaping of placeholder values.
        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let rendered = engine
            .render_template(
                "i18n.html",
                context! { user_name => "<script>ada</script>", one => 1, many => 1204, zero => 0 },
            )
            .unwrap();
        assert!(
            rendered.contains("&lt;script&gt;ada&lt;/script&gt;")
                && rendered.contains("&lt;SCRIPT&gt;ADA&lt;/SCRIPT&gt;")
                && !rendered.contains("<script>"),
            "translated output must remain HTML auto-escaped: {rendered}"
        );
        assert!(rendered.contains(":missing at 10:30"), "got: {rendered}");
        assert!(rendered.contains("<p>1 article</p>"), "got: {rendered}");
        assert!(
            rendered.contains("<p>1,204 articles</p>"),
            "got: {rendered}"
        );
        assert!(rendered.contains("wrote 0 posts</p>"), "got: {rendered}");

        // Non-numeric count fails cleanly.
        let err = engine
            .render_template("bad_choice.html", context! {})
            .unwrap_err();
        assert!(
            err.to_string().contains("needs a number"),
            "expected numeric count error, got: {err}"
        );

        // 2. Custom `TemplateTranslator` injected via `TemplateEngineConfig::with_translator`
        //    (verifying both direct render without scope and active `RenderScope` site locale).
        struct MockLocaleTranslator;
        impl super::TemplateTranslator for MockLocaleTranslator {
            fn translate(
                &self,
                locale: Option<&str>,
                text: &str,
                args: &[(&str, String)],
            ) -> String {
                let localized = match (locale, text) {
                    (Some("fr") | None, "Read more, :Name") => "Lire la suite, :Name",
                    _ => text,
                };
                super::replace_translation_placeholders(localized, args)
            }

            fn choice(
                &self,
                locale: Option<&str>,
                count: &str,
                singular: &str,
                plural: &str,
                args: &[(&str, String)],
            ) -> String {
                let localized =
                    if matches!(locale, Some("fr") | None) && plural == ":count articles" {
                        if count == "0" || count == "1" {
                            ":count article"
                        } else {
                            ":count articles (FR)"
                        }
                    } else if count == "1" {
                        singular
                    } else {
                        plural
                    };
                let mut all = args.to_vec();
                all.push(("count", count.to_owned()));
                super::replace_translation_placeholders(localized, &all)
            }
        }

        fs::write(
            tpl_dir.join("fr.html"),
            r#"{{ __("Read more, :Name", name="ada") }} | {{ trans_choice(0, ":count article", ":count articles") }} | {{ trans_choice(3, ":count article", ":count articles") }}"#,
        )
        .unwrap();
        let fr_engine = TemplateEngine::with_config(
            &tpl_dir,
            crate::TemplateEngineConfig::default().with_translator(Arc::new(MockLocaleTranslator)),
        )
        .unwrap();
        let fr_out = fr_engine.render_template("fr.html", context! {}).unwrap();
        assert_eq!(fr_out, "Lire la suite, Ada | 0 article | 3 articles (FR)");

        // 3. `None` / undefined placeholders render empty string (matching `laravel-rust v0.7.0` #1586).
        fs::write(
            tpl_dir.join("none_placeholder.html"),
            r#"{{ __("Hello :name!", name=missing_var) }}|{{ __("By :author.", author=none) }}"#,
        )
        .unwrap();
        let none_out = engine
            .render_template("none_placeholder.html", context! {})
            .unwrap();
        assert_eq!(none_out, "Hello !|By .");
    }

    #[tokio::test]
    async fn multisite_entry_uri_includes_site_prefix_across_templates_and_helpers() {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, body: &str| {
            let p = dir.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };

        write(
            "blueprints/collections/home/home.yaml",
            r#"
handle: home
namespace: collections/home
title: Home
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
"#,
        );
        write(
            "blueprints/collections/pages/page.yaml",
            r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
      - handle: cta
        display: CTA
        type: link
        localizable: true
"#,
        );
        write(
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\ntemplate: page.html\ndefault_blueprint: collections/home/home\n",
        );
        write(
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ntemplate: page.html\ndefault_blueprint: collections/pages/page\n",
        );
        write(
            "content/collections/home/el/home.md",
            "---\nid: home_el\nblueprint: collections/home/home\ntitle: Αρχική\nslug: home\nstatus: published\n---\n",
        );
        write(
            "content/collections/home/en/home.md",
            "---\nid: home_en\norigin_id: home_el\nblueprint: collections/home/home\ntitle: Home\nslug: home\nstatus: published\n---\n",
        );
        write(
            "content/collections/pages/el/support.md",
            "---\nid: sup_el\nblueprint: collections/pages/page\ntitle: Υποστήριξη\nslug: support\nstatus: published\n---\n",
        );
        write(
            "content/collections/pages/en/support.md",
            "---\nid: sup_en\norigin_id: sup_el\nblueprint: collections/pages/page\ntitle: Support\nslug: support\nstatus: published\ncta:\n  kind: entry\n  entry_id: home_en\n  label: Back\n---\n",
        );
        write(
            "templates/page.html",
            "URI={{ entry.uri }}|LOCAL={{ entry.local_uri }}|BYID={{ entry_by_id('home_en').uri }}|SUP={{ collection('pages')[0].uri }}|ABS={{ entry.uri | absolute_url }}|CTA={{ entry.cta.url }}|SEO={{ seo_head() }}",
        );

        let cfg = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "el".to_owned(),
                    name: "Ελληνικά".to_owned(),
                    locale: "el".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://syllaboom.example".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/en".to_owned(),
                    url: "https://syllaboom.example".to_owned(),
                    default: false,
                    fallback_site: Some("el".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let graph = Arc::new(ContentGraph::build(dir.path(), cfg).await.unwrap());
        let engine = TemplateEngine::new(dir.path().join("templates")).unwrap();
        let router = crate::SiteRouter::new();

        let render_page = |path: &str, local_path: &str| -> String {
            let resolved = router.resolve_request(&graph, "syllaboom.example", path, false);
            let req = crate::CascadeRequest::from_uri("syllaboom.example", path);
            let cascade = crate::DataCascade::assemble(&graph, &resolved, &req);
            let mut base = IndexMap::new();
            for (k, v) in cascade.variables() {
                base.insert(k.clone(), Value::from_serialize(v));
            }
            let lazy_entry = match &resolved {
                crate::RouteMatch::Entry { entry, .. } => Some(Arc::new(
                    crate::lazy_entry::LazyEntry::new(Arc::clone(&graph), Arc::clone(entry)),
                )),
                _ => None,
            };
            let ctx = Value::from_object(crate::LazyCascadeContext::new(base, lazy_entry));
            engine
                .render_with_graph(
                    "page.html",
                    ctx,
                    RenderScope::new(Arc::clone(&graph), "en", local_path),
                )
                .unwrap()
        };

        let en_home_html = render_page("/en", "/");
        assert!(en_home_html.contains("URI=/en|"), "got: {en_home_html}");
        assert!(en_home_html.contains("LOCAL=/|"), "got: {en_home_html}");
        assert!(en_home_html.contains("BYID=/en|"), "got: {en_home_html}");
        assert!(en_home_html.contains("SUP=/en/support|"), "got: {en_home_html}");
        assert!(
            en_home_html.contains("ABS=https://syllaboom.example/en|"),
            "got: {en_home_html}"
        );
        assert!(
            en_home_html.contains(r#"<link rel="canonical" href="https://syllaboom.example/en">"#),
            "canonical must not double-prefix: {en_home_html}"
        );

        let en_sup_html = render_page("/en/support", "/support");
        assert!(en_sup_html.contains("URI=/en/support|"), "got: {en_sup_html}");
        assert!(en_sup_html.contains("LOCAL=/support|"), "got: {en_sup_html}");
        assert!(en_sup_html.contains("CTA=/en|"), "got: {en_sup_html}");
        assert!(
            en_sup_html
                .contains(r#"<link rel="canonical" href="https://syllaboom.example/en/support">"#),
            "got: {en_sup_html}"
        );
    }

    #[tokio::test]
    async fn entry_translations_and_translations_helper_support_different_slugs_and_fallbacks() {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, body: &str| {
            let p = dir.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };

        write(
            "blueprints/collections/pages/page.yaml",
            r#"
handle: page
namespace: collections/pages
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
"#,
        );
        write(
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ntemplate: page.html\ndefault_blueprint: collections/pages/page\n",
        );
        write(
            "content/collections/pages/el/ypostirixi.md",
            "---\nid: sup_el\nblueprint: collections/pages/page\ntitle: Υποστήριξη\nslug: ypostirixi\nstatus: published\n---\n",
        );
        write(
            "content/collections/pages/en/support.md",
            "---\nid: sup_en\norigin_id: sup_el\nblueprint: collections/pages/page\ntitle: Support\nslug: support\nstatus: published\n---\n",
        );
        // Untranslated Greek-only page + draft English sibling (must stay hidden on public requests).
        write(
            "content/collections/pages/el/only-el.md",
            "---\nid: only_el\nblueprint: collections/pages/page\ntitle: Μόνο Ελληνικά\nslug: only-el\nstatus: published\n---\n",
        );
        write(
            "content/collections/pages/en/only-en-draft.md",
            "---\nid: only_en_draft\norigin_id: only_el\nblueprint: collections/pages/page\ntitle: English Draft\nslug: only-en-draft\nstatus: draft\n---\n",
        );
        write(
            "templates/page.html",
            concat!(
                "ENTRY=[{% for t in entry.translations %}{{ t.site }}:{{ t.locale }}:{{ t.uri }}:{{ t.is_current }}:{{ t.exists }}:{{ t.title }};{% endfor %}]|",
                "FN=[{% for t in translations() %}{{ t.site }}:{{ t.uri }}:{{ t.is_current }};{% endfor %}]|",
                "FB=[{% for t in translations(fallback='home') %}{{ t.site }}:{{ t.uri }}:{{ t.exists }}:{{ t.is_fallback }};{% endfor %}]"
            ),
        );
        write(
            "templates/errors/404.html",
            "NF=[{% for t in translations(fallback='home') %}{{ t.site }}:{{ t.uri }}:{{ t.is_current }}:{{ t.is_fallback }};{% endfor %}]",
        );

        let cfg = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "el".to_owned(),
                    name: "Ελληνικά".to_owned(),
                    locale: "el".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://syllaboom.example".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/en".to_owned(),
                    url: "https://syllaboom.example".to_owned(),
                    default: false,
                    fallback_site: Some("el".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let graph = Arc::new(ContentGraph::build(dir.path(), cfg).await.unwrap());
        let engine = TemplateEngine::new(dir.path().join("templates")).unwrap();
        let router = crate::SiteRouter::new();

        let render = |path: &str, site: &str, local: &str, tpl: &str| -> String {
            let resolved = router.resolve_request(&graph, "syllaboom.example", path, false);
            let req = crate::CascadeRequest::from_uri("syllaboom.example", path);
            let cascade = crate::DataCascade::assemble(&graph, &resolved, &req);
            let mut base = IndexMap::new();
            for (k, v) in cascade.variables() {
                base.insert(k.clone(), Value::from_serialize(v));
            }
            let lazy_entry = match &resolved {
                crate::RouteMatch::Entry { entry, .. } => Some(Arc::new(
                    crate::lazy_entry::LazyEntry::new(Arc::clone(&graph), Arc::clone(entry)),
                )),
                _ => None,
            };
            let ctx = Value::from_object(crate::LazyCascadeContext::new(base, lazy_entry));
            engine
                .render_with_graph(tpl, ctx, RenderScope::new(Arc::clone(&graph), site, local))
                .unwrap()
        };

        // 1. Translated page with different slugs across el (`/ypostirixi`) and en (`/en/support`).
        let en_html = render("/en/support", "en", "/support", "page.html");
        assert!(
            en_html.contains(
                "ENTRY=[el:el:/ypostirixi:False:True:Υποστήριξη;en:en:/en/support:True:True:Support;]"
            ),
            "got: {en_html}"
        );
        assert!(
            en_html.contains("FN=[el:/ypostirixi:False;en:/en/support:True;]"),
            "got: {en_html}"
        );

        // 2. Untranslated entry (draft English sibling hidden on public render); fallback='home' links `/en`.
        let only_el_html = render("/only-el", "el", "/only-el", "page.html");
        assert!(
            only_el_html.contains("FN=[el:/only-el:True;]"),
            "draft sibling must not appear in public translations(): {only_el_html}"
        );
        assert!(
            only_el_html.contains("FB=[el:/only-el:True:False;en:/en:False:True;]"),
            "fallback='home' should fall back to /en: {only_el_html}"
        );

        // 3. 404 page with fallback='home' returns site home links.
        let nf_html = render("/en/nope", "en", "/nope", "errors/404.html");
        assert_eq!(nf_html, "NF=[el:/:False:True;en:/en:True:True;]");
    }

    #[test]
    fn svg_in_picture_emits_plain_img_and_image_filter_returns_raw_asset_url() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("svg.html"),
            concat!(
                "PIC={{ picture('icons/logo.svg', class='brand', alt='Brand Logo', widths=[200, 400]) }}|",
                "FILT={{ 'icons/logo.svg' | image(preset='card') }}"
            ),
        )
        .unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let out = engine.render_template("svg.html", context! {}).unwrap();
        assert_eq!(
            out,
            r#"PIC=<img src="/assets/icons/logo.svg" alt="Brand Logo" class="brand" loading="lazy" decoding="async">|FILT=/assets/icons/logo.svg"#
        );
        assert!(!out.contains("<picture>"));
        assert!(!out.contains("image/avif"));
        assert!(!out.contains("image/webp"));
    }

    #[test]
    fn picture_skips_avif_widths_exceeding_max_avif_pixels() {
        struct WideHeroResolver {
            max_avif: u64,
        }
        impl MediaUrlResolver for WideHeroResolver {
            fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
                crate::filters::DefaultMediaUrlResolver.resolve_url(asset_path, request)
            }
            fn resolve_metadata(&self, _asset_path: &str) -> Option<ResolvedImageMeta> {
                // Exact Syllaboom dimensions: 2640x1088 = 2,872,320 px (> 2,073,600 default cap).
                Some(ResolvedImageMeta {
                    width: Some(2640),
                    height: Some(1088),
                    alt: Some("Wide banner".to_owned()),
                    alt_by_site: None,
                    focal_point: None,
                    mime_type: Some("image/png".to_owned()),
                })
            }
            fn max_avif_pixels(&self) -> u64 {
                self.max_avif
            }
        }

        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("wide.html"),
            "{{ picture('hero.png', widths=[800, 1600, 2640]) }}",
        )
        .unwrap();
        fs::write(
            tpl_dir.join("too_wide_all.html"),
            "{{ picture('hero.png', widths=[2640]) }}",
        )
        .unwrap();

        let engine_default = TemplateEngine::with_config(
            &tpl_dir,
            crate::TemplateEngineConfig::default().with_media_resolver(Arc::new(WideHeroResolver {
                max_avif: stoke_core::config::DEFAULT_MAX_AVIF_PIXELS,
            })),
        )
        .unwrap();
        let html = engine_default.render_template("wide.html", context! {}).unwrap();
        // AVIF keeps 800w and 1600w (1600*659 = 1,054,400 <= 2,073,600), skips 2640w (2,872,320 > 2,073,600).
        let avif_end = html.find("<source type=\"image/webp\"").expect("webp source");
        let avif_section = &html[..avif_end];
        assert!(avif_section.contains("800w"), "got: {avif_section}");
        assert!(avif_section.contains("1600w"), "got: {avif_section}");
        assert!(
            !avif_section.contains("2640w"),
            "2640w must be skipped for AVIF: {avif_section}"
        );
        // WebP still includes all widths including 2640w.
        let webp_section = &html[avif_end..];
        assert!(webp_section.contains("2640w"), "got: {webp_section}");

        // When every width exceeds the AVIF cap, omit <source type="image/avif"> cleanly.
        let html_no_avif = engine_default
            .render_template("too_wide_all.html", context! {})
            .unwrap();
        assert!(
            !html_no_avif.contains("image/avif"),
            "expected no AVIF source: {html_no_avif}"
        );
        assert!(html_no_avif.contains("image/webp"));

        // Raising `media.max_avif_pixels` allows 2640w AVIF.
        let engine_high = TemplateEngine::with_config(
            &tpl_dir,
            crate::TemplateEngineConfig::default().with_media_resolver(Arc::new(WideHeroResolver {
                max_avif: 4_000_000,
            })),
        )
        .unwrap();
        let html_high = engine_high.render_template("wide.html", context! {}).unwrap();
        let avif_end_high = html_high.find("<source type=\"image/webp\"").unwrap();
        assert!(html_high[..avif_end_high].contains("2640w"));
    }

    #[test]
    fn picture_caps_fallback_src_width_and_supports_style_fetchpriority_and_art_direction() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("art.html"),
            r#"{{ picture('hero-desktop.jpg', widths=[800, 1400, 2400], sizes='100vw', q=88, style='object-position: top', fetchpriority='high', picture_class='hero-wrap', sources=[{'media': '(max-width: 767px)', 'src': 'hero-mobile.jpg', 'widths': [400, 760], 'sizes': '100vw'}]) }}"#,
        )
        .unwrap();

        let engine = TemplateEngine::new(&tpl_dir).unwrap();
        let html = engine.render_template("art.html", context! {}).unwrap();

        // Fallback `<img src>` without preset uses largest width <= 1600 (1400), NOT unconstrained original!
        assert!(
            html.contains(r#"<img src="/img/custom/hero-desktop.jpg?w=1400&amp;q=88""#),
            "expected constrained fallback width 1400 with q=88: {html}"
        );
        assert!(html.contains(r#"<picture class="hero-wrap">"#), "got: {html}");
        assert!(html.contains(r#"style="object-position: top""#), "got: {html}");
        assert!(html.contains(r#"fetchpriority="high""#), "got: {html}");

        // Art-direction mobile `<source media="(max-width: 767px)">` appears BEFORE desktop sources.
        let mobile_avif = html
            .find(r#"<source media="(max-width: 767px)" type="image/avif""#)
            .expect("mobile avif source");
        let desktop_webp = html
            .find(r#"<source type="image/webp""#)
            .expect("desktop webp source");
        assert!(mobile_avif < desktop_webp, "mobile art direction must precede desktop: {html}");
        assert!(html.contains("hero-mobile.jpg?w=400&amp;fm=avif&amp;q=88 400w"));
    }

    #[tokio::test]
    async fn stoke_entry_and_collection_loops_collect_referenced_entries_only_in_preview() {
        let dir = TempDir::new().unwrap();
        let tpl_dir = dir.path().join("templates");
        fs::create_dir_all(&tpl_dir).unwrap();
        fs::write(
            tpl_dir.join("home.html"),
            r#"{% for g in collection('articles', sort='title:asc') %}<article {{ stoke_entry(g) }}><a href="{{ g.uri }}">{{ g.title }}</a></article>{% endfor %}{% set solo = entry_by_id('e1') %}{% if solo %}<div {{ stoke_entry(solo, label='Featured "Alpha" <tag>') }}>{{ solo.title }}</div>{% endif %}"#,
        )
        .unwrap();
        fs::write(
            tpl_dir.join("bad_entry.html"),
            r#"<article {{ stoke_entry(bad) }}>X</article>"#,
        )
        .unwrap();

        let graph = build_fixture_graph(dir.path()).await;
        let engine = TemplateEngine::new(&tpl_dir).unwrap();

        // 1. Public render (`visual_edit_markers = false`): emits zero `data-stoke-entry` bytes and records nothing.
        let public_collector = Arc::new(crate::PreviewEntryCollector::new());
        let public_scope = RenderScope::new(Arc::clone(&graph), "en", "/")
            .with_now(Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap())
            .with_referenced_entries_collector(Arc::clone(&public_collector));
        let public_html = engine
            .render_with_graph("home.html", context! {}, public_scope)
            .unwrap();
        assert!(!public_html.contains("data-stoke-entry"), "{public_html}");
        assert!(public_collector.snapshot_ids().is_empty());

        // 2. Preview render (`visual_edit_markers = true`): emits `data-stoke-entry`, escapes label, and collects unique IDs.
        let preview_collector = Arc::new(crate::PreviewEntryCollector::new());
        let preview_scope = RenderScope::new(Arc::clone(&graph), "en", "/")
            .with_now(Utc.with_ymd_and_hms(2026, 6, 1, 0, 0, 0).unwrap())
            .with_visual_edit_markers(true)
            .with_referenced_entries_collector(Arc::clone(&preview_collector));
        let preview_html = engine
            .render_with_graph("home.html", context! {}, preview_scope)
            .unwrap();
        assert!(
            preview_html.contains(
                r#"<article data-stoke-entry="e1" data-stoke-entry-collection="articles">"#
            ),
            "{preview_html}"
        );
        assert!(
            preview_html.contains(
                r#"<div data-stoke-entry="e1" data-stoke-entry-collection="articles" data-stoke-label="Featured &quot;Alpha&quot; &lt;tag&gt;">"#
            ),
            "{preview_html}"
        );
        let collected = preview_collector.snapshot_ids();
        assert!(collected.contains(&"e1".to_owned()), "{collected:?}");
        assert_eq!(
            collected.iter().filter(|id| *id == "e1").count(),
            1,
            "collector must deduplicate entry IDs: {collected:?}"
        );

        // 2b. Explicit `stoke_entry()` markers are never starved by a saturated implicit bucket,
        //     and the excluded current entry ID never consumes capacity.
        let saturated = crate::PreviewEntryCollector::with_excluded_entry("self_entry");
        saturated.record_implicit("self_entry");
        saturated.record_explicit("self_entry");
        for i in 0..(crate::MAX_RECORDED_PREVIEW_ENTRIES + 32) {
            saturated.record_implicit(&format!("bulk_{i}"));
        }
        saturated.record_explicit("explicit_card");
        let snap = saturated.snapshot_ids();
        assert_eq!(snap.len(), crate::MAX_RECORDED_PREVIEW_ENTRIES);
        assert_eq!(snap.first().map(String::as_str), Some("explicit_card"));
        assert!(!snap.iter().any(|id| id == "self_entry"));

        // 3. Rejects malicious `id` and `collection` tokens in preview mode (fail-closed).
        for bad_entry in [
            Value::from_iter([
                ("id", Value::from("bad\" onclick=\"evil()")),
                ("collection", Value::from("articles")),
            ]),
            Value::from_iter([
                ("id", Value::from("good_id")),
                ("collection", Value::from("Bad/Collection")),
            ]),
            Value::from(()),
        ] {
            let err_scope = RenderScope::new(Arc::clone(&graph), "en", "/")
                .with_visual_edit_markers(true);
            let res = engine.render_with_graph(
                "bad_entry.html",
                context! { bad => bad_entry },
                err_scope,
            );
            assert!(res.is_err(), "expected unsafe stoke_entry() input to fail");
        }
    }
}
