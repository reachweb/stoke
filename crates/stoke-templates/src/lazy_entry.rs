//! Memoized, cycle-safe, multi-site-aware lazy MiniJinja `Object` wrappers (`T2.2`).
//!
//! Implements the locked `R2.1` design contract:
//! - [`LazyEntry`] hydrates Markdown, Aesop, Replicator blocks, assets, links, terms, and related
//!   entries strictly on demand, memoizing results per render via [`OnceLock`] and [`RwLock`].
//! - True reference cycles (`A -> B -> A`) and depth cutoffs (`max_depth = DEFAULT_MAX_AUGMENT_DEPTH`)
//!   terminate cleanly with [`LazyEntrySummary`] (`truncated: true`), while diamond DAGs
//!   (`A -> B -> D`, `A -> C -> D`) hydrate fully along both branches.
//! - [`LazyRawEntry`] exposes unaugmented resolved fields (`entry.raw.<field>`,
//!   `entry.raw.body_markdown`, `entry.raw.body`) preserving multi-site `origin_id` inheritance
//!   with zero Markdown parsing, sanitization, or relation traversal.
//! - [`LazyCascadeContext`] promotes `entry.*` fields to top-level scope lazily while preserving
//!   Data Cascade precedence (`request` -> `entry` -> promoted entry fields -> base cascade) and
//!   avoiding MiniJinja's `#[serde(flatten)]` + `VALUE_HANDLE_MARKER` pitfall.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

use chrono::SecondsFormat;
use indexmap::IndexMap;
use minijinja::value::{Enumerator, Object, ObjectRepr, Value};
use minijinja::{Error as MiniJinjaError, ErrorKind as MiniJinjaErrorKind, State as MiniJinjaState};
use serde_json::Value as JsonValue;

use stoke_core::augment::{
    AugmentedLink, Augmenter, DEFAULT_MAX_AUGMENT_DEPTH, RenderedMarkdown, render_markdown,
    render_prose_node_to_html,
};
use stoke_core::models::{Entry, Term};
use stoke_core::schema::{
    AesopNode, BlueprintFieldEntry, EntryStatus, FieldDefinition, FieldType, FieldValue,
    ReplicatorBlock, ResolvedField,
};
use stoke_core::store::ContentGraph;

use crate::cascade::DataCascade;
use crate::engine::{
    record_referenced_entry_id, visual_edit_markers_enabled, with_optional_render_scope,
};
use crate::router::{is_entry_visible, normalize_safe_template_path};

/// Average reading speed in words per minute used for `reading_time_minutes`.
const WORDS_PER_MINUTE: usize = 200;

/// Default plain-text character limit for auto-generated excerpts before `"..."`.
const DEFAULT_EXCERPT_MAX_CHARS: usize = 160;

/// System metadata keys exposed on [`LazyEntry`].
///
/// Intentionally omits `"raw"` so `{{ entry | tojson }}` and `entry | items` do not duplicate
/// every field under `"raw"`, while `{% if entry.raw is defined %}` remains `true`.
const SYSTEM_KEYS: &[&str] = &[
    "id",
    "collection",
    "blueprint",
    "site",
    "origin_id",
    "slug",
    "uri",
    "local_uri",
    "title",
    "status",
    "published_at",
    "updated_at",
    "updated_by",
    "content_hash",
    "body_html",
    "toc",
    "word_count",
    "reading_time_minutes",
    "excerpt",
];

/// Top-level cascade namespace keys that promoted entry fields must never shadow.
const PROTECTED_NAMESPACE_KEYS: &[&str] = &[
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

/// Keys enumerated on [`LazyEntrySummary`].
const SUMMARY_KEYS: &[&str] = &[
    "id",
    "collection",
    "site",
    "slug",
    "uri",
    "local_uri",
    "title",
    "status",
    "published_at",
    "truncated",
];

#[derive(Debug, Clone)]
struct ReadingMetrics {
    word_count: usize,
    reading_time_minutes: usize,
    excerpt: String,
}

/// Memoized, cycle-safe, multi-site-aware lazy MiniJinja [`Object`] wrapper around a CMS [`Entry`].
pub struct LazyEntry {
    graph: Arc<ContentGraph>,
    entry: Arc<Entry>,
    /// Target site used when resolving related entries, links, terms, and localized asset alt text.
    /// Defaults to `entry.site`, or the active route site when rendering a fallback-site entry.
    resolve_site: String,
    depth: usize,
    max_depth: usize,
    /// Active ancestor entry IDs along the current relation path (`<= max_depth + 1` items).
    /// Enables full hydration of diamond DAGs while terminating true reference cycles.
    ancestors: Arc<Vec<String>>,
    resolved_fields: OnceLock<Arc<Vec<ResolvedField>>>,
    body_cache: OnceLock<Option<RenderedMarkdown>>,
    metrics_cache: OnceLock<ReadingMetrics>,
    /// Shared cache of rendered `FieldType::Markdown` fields so `reading_metrics()` and
    /// `entry.<md_field>` reuse a single Markdown parse (`R2.1 §2.3`).
    markdown_cache: RwLock<HashMap<String, RenderedMarkdown>>,
    field_cache: RwLock<HashMap<String, Value>>,
    raw_cache: OnceLock<Value>,
}

impl LazyEntry {
    /// Creates a root [`LazyEntry`] (`depth = 0`, `max_depth = DEFAULT_MAX_AUGMENT_DEPTH`).
    #[must_use]
    pub fn new(graph: Arc<ContentGraph>, entry: Arc<Entry>) -> Self {
        let resolve_site = entry.site.clone();
        Self::with_site_and_max_depth(graph, entry, resolve_site, DEFAULT_MAX_AUGMENT_DEPTH)
    }

    /// Creates a root [`LazyEntry`] scoped to an explicit rendering site (preserving site context
    /// when a localized route falls back to an entry from another site).
    #[must_use]
    pub fn with_site(
        graph: Arc<ContentGraph>,
        entry: Arc<Entry>,
        site: impl Into<String>,
    ) -> Self {
        Self::with_site_and_max_depth(graph, entry, site, DEFAULT_MAX_AUGMENT_DEPTH)
    }

    /// Creates a root [`LazyEntry`] (`depth = 0`) with an explicit maximum relation depth.
    #[must_use]
    pub fn with_max_depth(
        graph: Arc<ContentGraph>,
        entry: Arc<Entry>,
        max_depth: usize,
    ) -> Self {
        let resolve_site = entry.site.clone();
        Self::with_site_and_max_depth(graph, entry, resolve_site, max_depth)
    }

    /// Creates a root [`LazyEntry`] (`depth = 0`) with an explicit rendering site and relation depth.
    #[must_use]
    pub fn with_site_and_max_depth(
        graph: Arc<ContentGraph>,
        entry: Arc<Entry>,
        site: impl Into<String>,
        max_depth: usize,
    ) -> Self {
        let ancestors = Arc::new(vec![entry.id.clone()]);
        Self::child(graph, entry, site.into(), 0, max_depth, ancestors)
    }

    fn child(
        graph: Arc<ContentGraph>,
        entry: Arc<Entry>,
        resolve_site: String,
        depth: usize,
        max_depth: usize,
        ancestors: Arc<Vec<String>>,
    ) -> Self {
        Self {
            graph,
            entry,
            resolve_site,
            depth,
            max_depth,
            ancestors,
            resolved_fields: OnceLock::new(),
            body_cache: OnceLock::new(),
            metrics_cache: OnceLock::new(),
            markdown_cache: RwLock::new(HashMap::new()),
            field_cache: RwLock::new(HashMap::new()),
            raw_cache: OnceLock::new(),
        }
    }

    /// Returns the underlying immutable [`Entry`].
    #[must_use]
    pub const fn entry(&self) -> &Arc<Entry> {
        &self.entry
    }

    /// Returns the backing immutable [`ContentGraph`].
    #[must_use]
    pub const fn graph(&self) -> &Arc<ContentGraph> {
        &self.graph
    }

    /// Returns this entry's relation traversal depth (`0` for root entries).
    #[must_use]
    pub const fn depth(&self) -> usize {
        self.depth
    }

    /// Returns the maximum relation traversal depth permitted for this wrapper.
    #[must_use]
    pub const fn max_depth(&self) -> usize {
        self.max_depth
    }

    fn blueprint_fields(&self) -> &[ResolvedField] {
        self.resolved_fields
            .get_or_init(|| resolve_blueprint_fields(&self.graph, &self.entry))
            .as_slice()
    }

    fn render_body(&self) -> Option<&RenderedMarkdown> {
        self.body_cache
            .get_or_init(|| {
                self.graph
                    .resolve_entry_body_markdown(&self.entry)
                    .map(|md| {
                        if md.trim().is_empty() {
                            RenderedMarkdown {
                                html: String::new(),
                                toc: Vec::new(),
                                plain_text: String::new(),
                            }
                        } else {
                            render_markdown(md)
                        }
                    })
            })
            .as_ref()
    }

    /// Renders and memoizes a `FieldType::Markdown` field so `reading_metrics()` and
    /// `entry.<handle>` share the exact same Markdown parse (`R2.1 §2.3`).
    fn render_markdown_field(&self, handle: &str, raw_md: &str) -> RenderedMarkdown {
        if let Ok(guard) = self.markdown_cache.read()
            && let Some(cached) = guard.get(handle)
        {
            return cached.clone();
        }
        let rendered = render_markdown(raw_md);
        if let Ok(mut guard) = self.markdown_cache.write() {
            guard.insert(handle.to_owned(), rendered.clone());
        }
        rendered
    }

    fn reading_metrics(&self) -> &ReadingMetrics {
        self.metrics_cache.get_or_init(|| {
            let body_plain = self
                .render_body()
                .map(|r| r.plain_text.as_str())
                .unwrap_or("");

            let mut parts: Vec<String> = Vec::new();
            if !body_plain.trim().is_empty() {
                parts.push(body_plain.trim().to_owned());
            }

            let mut declared_handles: HashSet<&str> = HashSet::new();
            let mut fallback_strings: Vec<String> = Vec::new();

            for rf in self.blueprint_fields() {
                let handle = rf.field.handle.as_str();
                declared_handles.insert(handle);
                if matches!(handle, "title" | "slug" | "excerpt") {
                    continue;
                }
                let raw_val = self.graph.resolve_entry_field(&self.entry, handle);
                match (&rf.field.field_type, &raw_val) {
                    (FieldType::Markdown, FieldValue::String(md)) if !md.trim().is_empty() => {
                        let rendered = self.render_markdown_field(handle, md);
                        if !rendered.plain_text.is_empty() {
                            parts.push(rendered.plain_text);
                        }
                    }
                    (FieldType::Aesop, FieldValue::Aesop(nodes)) => {
                        let plain = FieldValue::Aesop(nodes.clone()).as_plain_text();
                        if !plain.is_empty() {
                            parts.push(plain);
                        }
                    }
                    (FieldType::Replicator, FieldValue::Replicator(blocks)) => {
                        self.collect_replicator_plain_text(blocks, &mut parts);
                    }
                    (_, FieldValue::String(s))
                        if !matches!(handle, "id" | "slug") && !s.trim().is_empty() =>
                    {
                        fallback_strings.push(s.trim().to_owned());
                    }
                    _ => {}
                }
            }

            // Also inspect undeclared keys in `entry.data` (e.g. Aesop/Replicator or fallback text).
            for (key, raw_val) in &self.entry.data {
                if declared_handles.contains(key.as_str())
                    || matches!(key.as_str(), "title" | "slug" | "excerpt")
                {
                    continue;
                }
                match raw_val {
                    FieldValue::Aesop(nodes) => {
                        let plain = FieldValue::Aesop(nodes.clone()).as_plain_text();
                        if !plain.is_empty() {
                            parts.push(plain);
                        }
                    }
                    FieldValue::Replicator(blocks) => {
                        self.collect_replicator_plain_text(blocks, &mut parts);
                    }
                    FieldValue::String(s)
                        if !matches!(key.as_str(), "id" | "slug") && !s.trim().is_empty() =>
                    {
                        fallback_strings.push(s.trim().to_owned());
                    }
                    _ => {}
                }
            }

            if parts.is_empty() {
                if let FieldValue::String(title) = self.graph.resolve_entry_field(&self.entry, "title")
                    && !title.trim().is_empty()
                {
                    parts.push(title.trim().to_owned());
                }
                parts.extend(fallback_strings);
            }

            let combined = normalize_whitespace(&parts.join(" "));
            let word_count = combined.split_whitespace().count();
            let reading_time_minutes = if word_count == 0 {
                0
            } else {
                word_count.div_ceil(WORDS_PER_MINUTE)
            };

            let explicit_excerpt = match self.graph.resolve_entry_field(&self.entry, "excerpt") {
                FieldValue::String(s) if !s.trim().is_empty() => Some(normalize_whitespace(&s)),
                _ => None,
            };

            let excerpt = explicit_excerpt.unwrap_or_else(|| {
                if !combined.is_empty() {
                    build_excerpt(&combined, DEFAULT_EXCERPT_MAX_CHARS)
                } else {
                    match self.graph.resolve_entry_field(&self.entry, "title") {
                        FieldValue::String(s) => build_excerpt(&s, DEFAULT_EXCERPT_MAX_CHARS),
                        _ => String::new(),
                    }
                }
            });

            ReadingMetrics {
                word_count,
                reading_time_minutes,
                excerpt,
            }
        })
    }

    fn collect_replicator_plain_text(&self, blocks: &[ReplicatorBlock], parts: &mut Vec<String>) {
        for block in blocks {
            if !block.enabled {
                continue;
            }
            let block_defs = self.block_field_defs(&block.block_type);
            let mut handled: HashSet<&str> = HashSet::new();
            for def in &block_defs {
                if let Some(val) = block.values.get(&def.handle) {
                    handled.insert(def.handle.as_str());
                    self.collect_block_value_plain_text(val, Some(def), parts);
                }
            }
            for (k, val) in &block.values {
                if !handled.contains(k.as_str()) {
                    self.collect_block_value_plain_text(val, None, parts);
                }
            }
        }
    }

    fn collect_block_value_plain_text(
        &self,
        val: &FieldValue,
        def: Option<&FieldDefinition>,
        parts: &mut Vec<String>,
    ) {
        if let Some(field_def) = def
            && field_def.field_type == FieldType::Markdown
            && let FieldValue::String(md) = val
        {
            let rendered = render_markdown(md);
            if !rendered.plain_text.is_empty() {
                parts.push(rendered.plain_text);
            }
            return;
        }
        match val {
            FieldValue::String(s) if !s.trim().is_empty() => parts.push(s.trim().to_owned()),
            FieldValue::Aesop(nodes) => {
                let plain = FieldValue::Aesop(nodes.clone()).as_plain_text();
                if !plain.is_empty() {
                    parts.push(plain);
                }
            }
            FieldValue::Replicator(blocks) => self.collect_replicator_plain_text(blocks, parts),
            FieldValue::List(items) => {
                for item in items {
                    self.collect_block_value_plain_text(item, None, parts);
                }
            }
            FieldValue::Map(map) => {
                for v in map.values() {
                    self.collect_block_value_plain_text(v, None, parts);
                }
            }
            _ => {}
        }
    }

    /// Computes a dynamic Blueprint or extra `entry.data` field.
    ///
    /// Enforces `R2.1`'s `None` vs `Undefined` contract:
    /// - Declared optional Blueprint fields that resolve to `FieldValue::Null` return
    ///   `Some(Value::from(()))` (`None`), so `UndefinedBehavior::Strict` does not false-fail.
    /// - Truly undeclared keys not present in the Blueprint or `entry.data` return `None`
    ///   (`Value::UNDEFINED`).
    fn compute_dynamic_field(&self, key: &str) -> Option<Value> {
        if let Some(rf) = self
            .blueprint_fields()
            .iter()
            .find(|rf| rf.field.handle == key)
        {
            let raw_val = self.graph.resolve_entry_field(&self.entry, key);
            return Some(self.hydrate_field_value(&raw_val, Some(&rf.field), Some(key), true));
        }

        if self.entry.data.contains_key(key) {
            let raw_val = self.graph.resolve_entry_field(&self.entry, key);
            return Some(self.hydrate_field_value(&raw_val, None, Some(key), true));
        }

        // Support undeclared fields inherited via `origin_id` (e.g. zero-config localized entries).
        if self.entry.origin_id.is_some() {
            let raw_val = self.graph.resolve_entry_field(&self.entry, key);
            if !matches!(raw_val, FieldValue::Null) {
                return Some(self.hydrate_field_value(&raw_val, None, Some(key), true));
            }
        }

        None
    }

    fn hydrate_field_value(
        &self,
        value: &FieldValue,
        field: Option<&FieldDefinition>,
        field_path: Option<&str>,
        is_top_level: bool,
    ) -> Value {
        if matches!(value, FieldValue::Null) {
            return Value::from(());
        }

        if let Some(def) = field {
            match def.field_type {
                FieldType::Markdown => {
                    if let FieldValue::String(md) = value {
                        let rendered = if is_top_level
                            && let Some(handle) = field_path
                        {
                            self.render_markdown_field(handle, md)
                        } else {
                            render_markdown(md)
                        };
                        return rendered_markdown_to_value(&rendered);
                    }
                }
                FieldType::Aesop => {
                    if let FieldValue::Aesop(nodes) = value {
                        return self.hydrate_aesop(nodes, field_path);
                    }
                }
                FieldType::Replicator => {
                    if let FieldValue::Replicator(blocks) = value {
                        return self.hydrate_replicator(blocks, field_path);
                    }
                }
                FieldType::Entries => {
                    let allowed_collections =
                        extract_string_array_config(&def.config, "collections");
                    return self.hydrate_entries_value(value, &allowed_collections);
                }
                FieldType::Terms => {
                    let allowed_taxonomies =
                        extract_string_array_config(&def.config, "taxonomies");
                    return self.hydrate_terms_value(value, &allowed_taxonomies);
                }
                FieldType::Asset => {
                    let disk = def
                        .config
                        .get("disk")
                        .and_then(JsonValue::as_str)
                        .unwrap_or(&self.graph.config.storage.default_disk);
                    let augmenter = Augmenter::new(&self.graph);
                    return match value {
                        FieldValue::String(path) => {
                            let asset_ref = augmenter.resolve_asset_for_site(
                                disk,
                                path,
                                Some(&self.resolve_site),
                            );
                            Value::from_serialize(&asset_ref)
                        }
                        FieldValue::List(items) => Value::from(
                            items
                                .iter()
                                .map(|item| match item {
                                    FieldValue::String(path) => {
                                        let asset_ref = augmenter.resolve_asset_for_site(
                                            disk,
                                            path,
                                            Some(&self.resolve_site),
                                        );
                                        Value::from_serialize(&asset_ref)
                                    }
                                    other => self.hydrate_untyped_value(other, None),
                                })
                                .collect::<Vec<Value>>(),
                        ),
                        other => self.hydrate_untyped_value(other, field_path),
                    };
                }
                FieldType::Link => {
                    if let FieldValue::Map(map) = value {
                        let allowed_collections =
                            extract_string_array_config(&def.config, "collections");
                        return self
                            .hydrate_link(map, &allowed_collections)
                            .map_or_else(|| Value::from(()), |link| Value::from_serialize(&link));
                    }
                }
                FieldType::Group => {
                    if let FieldValue::Map(map) = value {
                        let child_defs = extract_group_field_defs(def);
                        return self.hydrate_map_with_defs(map, &child_defs, field_path);
                    }
                }
                _ => {}
            }
        }

        self.hydrate_untyped_value(value, field_path)
    }

    fn hydrate_untyped_value(&self, value: &FieldValue, field_path: Option<&str>) -> Value {
        match value {
            FieldValue::Null => Value::from(()),
            FieldValue::Bool(b) => Value::from(*b),
            FieldValue::Integer(n) => Value::from(*n),
            FieldValue::Float(f) => Value::from(*f),
            FieldValue::Date(d) => Value::from(d.format("%Y-%m-%d").to_string()),
            FieldValue::DateTime(dt) => {
                Value::from(dt.to_rfc3339_opts(SecondsFormat::AutoSi, true))
            }
            FieldValue::String(s) => Value::from(s.as_str()),
            FieldValue::Aesop(nodes) => self.hydrate_aesop(nodes, field_path),
            FieldValue::Replicator(blocks) => self.hydrate_replicator(blocks, field_path),
            FieldValue::List(items) => Value::from(
                items
                    .iter()
                    .map(|item| self.hydrate_untyped_value(item, None))
                    .collect::<Vec<Value>>(),
            ),
            FieldValue::Map(map) => Value::from_iter(map.iter().map(|(k, v)| {
                let child_path = field_path.map(|p| format!("{p}.{k}"));
                (k.clone(), self.hydrate_untyped_value(v, child_path.as_deref()))
            })),
        }
    }

    fn hydrate_aesop(&self, nodes: &[AesopNode], field_path: Option<&str>) -> Value {
        let mut html = String::new();
        let mut blocks: Vec<Value> = Vec::new();

        for node in nodes {
            match node {
                AesopNode::Prose { node } => {
                    html.push_str(&render_prose_node_to_html(node));
                }
                AesopNode::Set {
                    id,
                    block_type,
                    enabled,
                    values,
                } => {
                    if !*enabled {
                        continue;
                    }
                    let block_defs = self.block_field_defs(block_type);
                    blocks.push(self.build_block_value(
                        id,
                        block_type,
                        values,
                        &block_defs,
                        field_path,
                    ));
                }
            }
        }

        let plain_text = FieldValue::Aesop(nodes.to_vec()).as_plain_text();
        Value::from_iter([
            ("html".to_owned(), Value::from_safe_string(html)),
            ("blocks".to_owned(), Value::from(blocks)),
            ("plain_text".to_owned(), Value::from(plain_text)),
        ])
    }

    fn hydrate_replicator(&self, blocks: &[ReplicatorBlock], field_path: Option<&str>) -> Value {
        let mut out: Vec<Value> = Vec::new();
        for block in blocks {
            if !block.enabled {
                continue;
            }
            let block_defs = self.block_field_defs(&block.block_type);
            out.push(self.build_block_value(
                &block.id,
                &block.block_type,
                &block.values,
                &block_defs,
                field_path,
            ));
        }
        Value::from(out)
    }

    fn build_block_value(
        &self,
        id: &str,
        block_type: &str,
        raw_values: &IndexMap<String, FieldValue>,
        defs: &[FieldDefinition],
        field_path: Option<&str>,
    ) -> Value {
        let hydrated_pairs = self.hydrate_map_pairs_with_defs(raw_values, defs, None);
        let values_map = Value::from_iter(hydrated_pairs.clone());

        let mut pairs: Vec<(String, Value)> = hydrated_pairs;
        pairs.push(("id".to_owned(), Value::from(id)));
        pairs.push(("type".to_owned(), Value::from(block_type)));
        pairs.push(("block_type".to_owned(), Value::from(block_type)));
        pairs.push(("enabled".to_owned(), Value::from(true)));
        if visual_edit_markers_enabled()
            && let Some(path) = field_path
            && !path.is_empty()
        {
            pairs.push(("_stoke_field".to_owned(), Value::from(path)));
        }
        pairs.push(("values".to_owned(), values_map));
        Value::from_iter(pairs)
    }

    fn hydrate_map_with_defs(
        &self,
        map: &IndexMap<String, FieldValue>,
        defs: &[FieldDefinition],
        parent_path: Option<&str>,
    ) -> Value {
        Value::from_iter(self.hydrate_map_pairs_with_defs(map, defs, parent_path))
    }

    fn hydrate_map_pairs_with_defs(
        &self,
        map: &IndexMap<String, FieldValue>,
        defs: &[FieldDefinition],
        parent_path: Option<&str>,
    ) -> Vec<(String, Value)> {
        let mut pairs = Vec::with_capacity(map.len());
        let mut handled: HashSet<&str> = HashSet::new();

        for def in defs {
            if let Some(raw_val) = map.get(&def.handle) {
                handled.insert(def.handle.as_str());
                let child_path = parent_path.map(|p| format!("{p}.{}", def.handle));
                let val = self.hydrate_field_value(raw_val, Some(def), child_path.as_deref(), false);
                pairs.push((def.handle.clone(), val));
            }
        }

        for (k, v) in map {
            if !handled.contains(k.as_str()) {
                let child_path = parent_path.map(|p| format!("{p}.{k}"));
                pairs.push((k.clone(), self.hydrate_untyped_value(v, child_path.as_deref())));
            }
        }

        pairs
    }

    fn block_field_defs(&self, block_type: &str) -> Vec<FieldDefinition> {
        let Some(block_bp) = self.graph.blocks.get(block_type) else {
            return Vec::new();
        };
        block_bp
            .resolve_fields(&self.graph.fieldsets, &self.graph.blocks)
            .map(|resolved| resolved.into_iter().map(|rf| rf.field).collect())
            .unwrap_or_default()
    }

    fn hydrate_entries_value(
        &self,
        value: &FieldValue,
        allowed_collections: &[String],
    ) -> Value {
        match value {
            FieldValue::String(reference) => {
                self.hydrate_single_entry_ref(reference, allowed_collections)
                    .unwrap_or_else(|| Value::from(()))
            }
            FieldValue::List(items) => Value::from(
                items
                    .iter()
                    .filter_map(|item| match item {
                        FieldValue::String(reference) => {
                            self.hydrate_single_entry_ref(reference, allowed_collections)
                        }
                        FieldValue::Null => None,
                        other => Some(self.hydrate_untyped_value(other, None)),
                    })
                    .collect::<Vec<Value>>(),
            ),
            other => self.hydrate_untyped_value(other, None),
        }
    }

    fn hydrate_single_entry_ref(
        &self,
        reference: &str,
        allowed_collections: &[String],
    ) -> Option<Value> {
        let Some(target) = self.resolve_related_entry(reference, allowed_collections) else {
            return Some(Value::from(reference));
        };

        // Enforce draft/future visibility when rendering inside a public RenderScope.
        let hidden = with_optional_render_scope(|scope| {
            !is_entry_visible(&target, scope.include_drafts, scope.effective_now())
        })
        .unwrap_or(false);
        if hidden {
            return None;
        }

        record_referenced_entry_id(&target.id);

        if self.ancestors.iter().any(|id| id == &target.id) || self.depth >= self.max_depth {
            return Some(Value::from_object(LazyEntrySummary::from_entry(
                &self.graph,
                &target,
                true,
            )));
        }

        let mut child_ancestors = Vec::with_capacity(self.ancestors.len() + 1);
        child_ancestors.extend(self.ancestors.iter().cloned());
        child_ancestors.push(target.id.clone());

        Some(Value::from_object(Self::child(
            Arc::clone(&self.graph),
            target,
            self.resolve_site.clone(),
            self.depth + 1,
            self.max_depth,
            Arc::new(child_ancestors),
        )))
    }

    fn resolve_related_entry(
        &self,
        id_or_slug: &str,
        allowed_collections: &[String],
    ) -> Option<Arc<Entry>> {
        if id_or_slug.trim().is_empty() {
            return None;
        }

        let scope_vis =
            with_optional_render_scope(|scope| (scope.include_drafts, scope.effective_now()));
        let is_acceptable = |cand: &Entry| match scope_vis {
            Some((include_drafts, now)) => is_entry_visible(cand, include_drafts, now),
            None => true,
        };

        if let Some(entry) = self.graph.entry(id_or_slug)
            && (allowed_collections.is_empty()
                || allowed_collections.iter().any(|c| c == &entry.collection))
        {
            return Some(self.graph.resolve_entry_for_site_matching(
                entry,
                &self.resolve_site,
                is_acceptable,
            ));
        }

        let site_chain = self.graph.resolve_site_fallback_chain(&self.resolve_site);
        let mut first_fallback: Option<Arc<Entry>> = None;
        for candidate_site in &site_chain {
            if !allowed_collections.is_empty() {
                for col in allowed_collections {
                    if let Some(entry) = self.graph.entry_by_slug(col, candidate_site, id_or_slug) {
                        if is_acceptable(entry) {
                            return Some(Arc::clone(entry));
                        }
                        if first_fallback.is_none() {
                            first_fallback = Some(Arc::clone(entry));
                        }
                    }
                }
            } else {
                let mut matches: Vec<&Arc<Entry>> = self
                    .graph
                    .entries_by_id
                    .values()
                    .filter(|e| &e.site == candidate_site && e.slug == id_or_slug)
                    .collect();
                matches.sort_by(|a, b| a.id.cmp(&b.id));
                if let Some(visible) = matches.iter().copied().find(|e| is_acceptable(e)) {
                    return Some(Arc::clone(visible));
                }
                if first_fallback.is_none()
                    && let Some(found) = matches.into_iter().next()
                {
                    first_fallback = Some(Arc::clone(found));
                }
            }
        }

        first_fallback
    }

    fn hydrate_terms_value(&self, value: &FieldValue, allowed_taxonomies: &[String]) -> Value {
        match value {
            FieldValue::String(reference) => {
                self.hydrate_single_term_ref(reference, allowed_taxonomies)
            }
            FieldValue::List(items) => Value::from(
                items
                    .iter()
                    .map(|item| match item {
                        FieldValue::String(reference) => {
                            self.hydrate_single_term_ref(reference, allowed_taxonomies)
                        }
                        FieldValue::Null => Value::from(()),
                        other => Value::from(other.as_plain_text()),
                    })
                    .collect::<Vec<Value>>(),
            ),
            other => Value::from(other.as_plain_text()),
        }
    }

    fn hydrate_single_term_ref(
        &self,
        slug_or_id: &str,
        allowed_taxonomies: &[String],
    ) -> Value {
        if let Some(term) = self.resolve_related_term(slug_or_id, allowed_taxonomies) {
            let active_site = with_optional_render_scope(|scope| scope.site.clone())
                .unwrap_or_else(|| self.entry.site.clone());
            term_to_value(&self.graph, Some(&active_site), &term)
        } else {
            Value::from(slug_or_id)
        }
    }

    fn resolve_related_term(
        &self,
        slug_or_id: &str,
        allowed_taxonomies: &[String],
    ) -> Option<Arc<Term>> {
        if slug_or_id.trim().is_empty() {
            return None;
        }

        if let Some(term) = self.graph.term(slug_or_id)
            && (allowed_taxonomies.is_empty()
                || allowed_taxonomies.iter().any(|t| t == &term.taxonomy))
        {
            return Some(Arc::clone(term));
        }

        let site_chain = self.graph.resolve_site_fallback_chain(&self.resolve_site);
        for candidate_site in &site_chain {
            if !allowed_taxonomies.is_empty() {
                for tax in allowed_taxonomies {
                    if let Some(term) = self.graph.term_by_slug(tax, candidate_site, slug_or_id) {
                        return Some(Arc::clone(term));
                    }
                }
            } else {
                let mut matches: Vec<&Arc<Term>> = self
                    .graph
                    .terms_by_id
                    .values()
                    .filter(|t| &t.site == candidate_site && t.slug == slug_or_id)
                    .collect();
                matches.sort_by(|a, b| a.id.cmp(&b.id));
                if let Some(found) = matches.into_iter().next() {
                    return Some(Arc::clone(found));
                }
            }
        }

        None
    }

    fn hydrate_link(
        &self,
        map: &IndexMap<String, FieldValue>,
        allowed_collections: &[String],
    ) -> Option<AugmentedLink> {
        let kind = match map.get("kind") {
            Some(FieldValue::String(s)) => s.clone(),
            _ => "url".to_owned(),
        };
        let label = match map.get("label") {
            Some(FieldValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        let new_tab = matches!(map.get("new_tab"), Some(FieldValue::Bool(true)));
        let entry_id = match map.get("entry_id") {
            Some(FieldValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        let email = match map.get("email") {
            Some(FieldValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };
        let explicit_url = match map.get("url") {
            Some(FieldValue::String(s)) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };

        let mut resolved_entry_id = entry_id;
        let url = match kind.as_str() {
            "entry" => {
                let resolved_target = resolved_entry_id
                    .as_deref()
                    .and_then(|ref_id| self.resolve_related_entry(ref_id, allowed_collections));
                if let Some(target) = resolved_target {
                    // Enforce draft/future visibility when rendering inside a public RenderScope.
                    let hidden = with_optional_render_scope(|scope| {
                        !is_entry_visible(&target, scope.include_drafts, scope.effective_now())
                    })
                    .unwrap_or(false);
                    if hidden {
                        return None;
                    }
                    resolved_entry_id = Some(target.id.clone());
                    self.graph.public_entry_uri(&target).or(explicit_url)
                } else {
                    explicit_url
                }
            }
            "email" => email
                .as_deref()
                .map(|addr| format!("mailto:{addr}"))
                .or(explicit_url),
            _ => explicit_url,
        };

        Some(AugmentedLink {
            kind,
            url,
            label,
            new_tab,
            entry_id: resolved_entry_id,
            email,
        })
    }
}

impl fmt::Debug for LazyEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // CRITICAL: Never print `self.graph` — MiniJinja DebugInfo dumps referenced locals on error.
        f.debug_struct("LazyEntry")
            .field("id", &self.entry.id)
            .field("collection", &self.entry.collection)
            .field("site", &self.entry.site)
            .field("slug", &self.entry.slug)
            .field("depth", &self.depth)
            .finish()
    }
}

impl Object for LazyEntry {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        true
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.get_value_by_str(key.as_str()?)
    }

    fn get_value_by_str(self: &Arc<Self>, key: &str) -> Option<Value> {
        match key {
            "id" => Some(Value::from(self.entry.id.as_str())),
            "collection" => Some(Value::from(self.entry.collection.as_str())),
            "blueprint" => Some(Value::from(self.entry.blueprint.as_str())),
            "site" => Some(Value::from(self.entry.site.as_str())),
            "origin_id" => Some(opt_str(self.entry.origin_id.as_deref())),
            "slug" => Some(Value::from(self.entry.slug.as_str())),
            "uri" => Some(opt_str(
                self.graph.public_entry_uri(&self.entry).as_deref(),
            )),
            "local_uri" => Some(opt_str(self.entry.uri.as_deref())),
            "status" => Some(Value::from_serialize(self.entry.status)),
            "published_at" => Some(
                self.entry
                    .published_at
                    .map(|dt| Value::from(dt.to_rfc3339_opts(SecondsFormat::AutoSi, true)))
                    .unwrap_or_else(|| Value::from(())),
            ),
            "updated_at" => Some(Value::from(
                self.entry
                    .updated_at
                    .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            )),
            "updated_by" => Some(opt_str(self.entry.updated_by.as_deref())),
            "content_hash" => Some(Value::from(self.entry.content_hash.as_str())),
            "translations" => {
                let (active_site, include_drafts, now) = with_optional_render_scope(|scope| {
                    (
                        scope.site.clone(),
                        scope.include_drafts,
                        scope.effective_now(),
                    )
                })
                .unwrap_or_else(|| (self.entry.site.clone(), false, chrono::Utc::now()));
                let cache_key =
                    format!("__translations:{active_site}:{include_drafts}:{}", now.timestamp());
                if let Ok(guard) = self.field_cache.read()
                    && let Some(cached) = guard.get(&cache_key)
                {
                    return Some(cached.clone());
                }
                let items: Vec<Value> = crate::seo::hreflang::collect_entry_translations(
                    &self.graph,
                    &self.entry,
                    &active_site,
                    include_drafts,
                    now,
                    false,
                )
                .into_iter()
                .map(crate::seo::hreflang::ResolvedTranslation::into_minijinja_value)
                .collect();
                let val = Value::from(items);
                if let Ok(mut guard) = self.field_cache.write() {
                    guard.insert(cache_key, val.clone());
                }
                Some(val)
            }
            "title" => Some(match self.graph.resolve_entry_field(&self.entry, "title") {
                FieldValue::String(s) if !s.is_empty() => Value::from(s),
                _ => Value::from(()),
            }),
            "raw" => Some(
                self.raw_cache
                    .get_or_init(|| {
                        Value::from_object(LazyRawEntry::new(
                            Arc::clone(&self.graph),
                            Arc::clone(&self.entry),
                        ))
                    })
                    .clone(),
            ),
            "body_html" => Some(
                self.render_body()
                    .map(|r| Value::from_safe_string(r.html.clone()))
                    .unwrap_or_else(|| Value::from(())),
            ),
            "toc" => Some(
                self.render_body()
                    .map(|r| Value::from_serialize(&r.toc))
                    .unwrap_or_else(|| Value::from(Vec::<Value>::new())),
            ),
            "word_count" => Some(Value::from(self.reading_metrics().word_count)),
            "reading_time_minutes" => {
                Some(Value::from(self.reading_metrics().reading_time_minutes))
            }
            "excerpt" => {
                // Fast path: when an explicit `excerpt` field is set, avoid running full
                // `reading_metrics()` (Markdown/Aesop/Replicator parsing) on archive cards.
                if let FieldValue::String(s) = self.graph.resolve_entry_field(&self.entry, "excerpt")
                    && !s.trim().is_empty()
                {
                    return Some(Value::from(normalize_whitespace(&s)));
                }
                Some(Value::from(self.reading_metrics().excerpt.as_str()))
            }
            other => {
                if let Ok(guard) = self.field_cache.read()
                    && let Some(cached) = guard.get(other)
                {
                    return Some(cached.clone());
                }
                let computed = self.compute_dynamic_field(other)?;
                if let Ok(mut guard) = self.field_cache.write() {
                    guard.insert(other.to_owned(), computed.clone());
                }
                Some(computed)
            }
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let mut keys: Vec<Value> = SYSTEM_KEYS.iter().copied().map(Value::from).collect();
        let mut seen: HashSet<&str> = SYSTEM_KEYS.iter().copied().collect();
        for rf in self.blueprint_fields() {
            if seen.insert(rf.field.handle.as_str()) {
                keys.push(Value::from(rf.field.handle.as_str()));
            }
        }
        for k in self.entry.data.keys() {
            if seen.insert(k.as_str()) {
                keys.push(Value::from(k.as_str()));
            }
        }
        Enumerator::Values(keys)
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Entry(id={}, collection={}, slug={})",
            self.entry.id, self.entry.collection, self.entry.slug
        )
    }
}

// =============================================================================
// LazyRawEntry (`entry.raw.<field>`, `entry.raw.body_markdown`, `entry.raw.body`)
// =============================================================================

/// Unaugmented raw field view exposed at `entry.raw`.
///
/// Preserves multi-site `origin_id` inheritance via [`ContentGraph::resolve_entry_field`] and
/// [`ContentGraph::resolve_entry_body_markdown`] with zero Markdown parsing, sanitization,
/// asset sidecar disk I/O, or relation hydration.
pub struct LazyRawEntry {
    graph: Arc<ContentGraph>,
    entry: Arc<Entry>,
    resolved_fields: OnceLock<Arc<Vec<ResolvedField>>>,
}

impl LazyRawEntry {
    /// Creates a new [`LazyRawEntry`] view for `entry`.
    #[must_use]
    pub fn new(graph: Arc<ContentGraph>, entry: Arc<Entry>) -> Self {
        Self {
            graph,
            entry,
            resolved_fields: OnceLock::new(),
        }
    }

    fn blueprint_fields(&self) -> &[ResolvedField] {
        self.resolved_fields
            .get_or_init(|| resolve_blueprint_fields(&self.graph, &self.entry))
            .as_slice()
    }
}

impl fmt::Debug for LazyRawEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LazyRawEntry")
            .field("id", &self.entry.id)
            .field("collection", &self.entry.collection)
            .field("site", &self.entry.site)
            .field("slug", &self.entry.slug)
            .finish()
    }
}

impl Object for LazyRawEntry {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        true
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.get_value_by_str(key.as_str()?)
    }

    fn get_value_by_str(self: &Arc<Self>, key: &str) -> Option<Value> {
        match key {
            "body_markdown" | "body" => Some(opt_str(
                self.graph.resolve_entry_body_markdown(&self.entry),
            )),
            "id" => Some(Value::from(self.entry.id.as_str())),
            "collection" => Some(Value::from(self.entry.collection.as_str())),
            "blueprint" => Some(Value::from(self.entry.blueprint.as_str())),
            "site" => Some(Value::from(self.entry.site.as_str())),
            "origin_id" => Some(opt_str(self.entry.origin_id.as_deref())),
            "slug" => Some(Value::from(self.entry.slug.as_str())),
            "uri" => Some(opt_str(
                self.graph.public_entry_uri(&self.entry).as_deref(),
            )),
            "local_uri" => Some(opt_str(self.entry.uri.as_deref())),
            "status" => Some(Value::from_serialize(self.entry.status)),
            "published_at" => Some(
                self.entry
                    .published_at
                    .map(|dt| Value::from(dt.to_rfc3339_opts(SecondsFormat::AutoSi, true)))
                    .unwrap_or_else(|| Value::from(())),
            ),
            "updated_at" => Some(Value::from(
                self.entry
                    .updated_at
                    .to_rfc3339_opts(SecondsFormat::AutoSi, true),
            )),
            "updated_by" => Some(opt_str(self.entry.updated_by.as_deref())),
            "content_hash" => Some(Value::from(self.entry.content_hash.as_str())),
            other => {
                let is_declared = other == "title"
                    || self
                        .blueprint_fields()
                        .iter()
                        .any(|rf| rf.field.handle == other)
                    || self.entry.data.contains_key(other);
                if !is_declared {
                    if self.entry.origin_id.is_some() {
                        let resolved = self.graph.resolve_entry_field(&self.entry, other);
                        if !matches!(resolved, FieldValue::Null) {
                            return Some(raw_field_value_to_minijinja(&resolved));
                        }
                    }
                    return None;
                }
                let resolved = self.graph.resolve_entry_field(&self.entry, other);
                Some(raw_field_value_to_minijinja(&resolved))
            }
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let mut keys = vec![Value::from("body_markdown")];
        let mut seen: HashSet<&str> = HashSet::from(["body_markdown"]);
        for rf in self.blueprint_fields() {
            if seen.insert(rf.field.handle.as_str()) {
                keys.push(Value::from(rf.field.handle.as_str()));
            }
        }
        for k in self.entry.data.keys() {
            if seen.insert(k.as_str()) {
                keys.push(Value::from(k.as_str()));
            }
        }
        Enumerator::Values(keys)
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RawEntry(id={}, collection={}, slug={})",
            self.entry.id, self.entry.collection, self.entry.slug
        )
    }
}

// =============================================================================
// LazyEntrySummary (cycle / depth-cutoff stub)
// =============================================================================

/// Non-recursive entry summary stub emitted when [`LazyEntry`] relation expansion encounters
/// a cycle (`A -> B -> A`) or exceeds `max_depth`.
#[derive(Debug, Clone)]
pub struct LazyEntrySummary {
    /// Entry unique ID.
    pub id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Site handle.
    pub site: String,
    /// URL slug.
    pub slug: String,
    /// Computed public entry URI (including site `url_prefix`), if routed.
    pub uri: Option<String>,
    /// Site-local entry URI (without `url_prefix`), if routed.
    pub local_uri: Option<String>,
    /// Resolved entry title (honoring multi-site inheritance).
    pub title: Option<String>,
    /// Entry lifecycle status.
    pub status: EntryStatus,
    /// Optional publication timestamp formatted as RFC 3339.
    pub published_at: Option<String>,
    /// `true` when expansion halted due to a cycle or `max_depth` cutoff.
    pub truncated: bool,
}

impl LazyEntrySummary {
    /// Constructs a [`LazyEntrySummary`] from `entry`, resolving `title` via `graph`.
    #[must_use]
    pub fn from_entry(graph: &ContentGraph, entry: &Entry, truncated: bool) -> Self {
        let title = match graph.resolve_entry_field(entry, "title") {
            FieldValue::String(s) if !s.is_empty() => Some(s),
            _ => None,
        };
        let published_at = entry
            .published_at
            .map(|dt| dt.to_rfc3339_opts(SecondsFormat::AutoSi, true));

        Self {
            id: entry.id.clone(),
            collection: entry.collection.clone(),
            site: entry.site.clone(),
            slug: entry.slug.clone(),
            uri: graph.public_entry_uri(entry),
            local_uri: entry.uri.clone(),
            title,
            status: entry.status,
            published_at,
            truncated,
        }
    }
}

impl Object for LazyEntrySummary {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        true
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.get_value_by_str(key.as_str()?)
    }

    fn get_value_by_str(self: &Arc<Self>, key: &str) -> Option<Value> {
        match key {
            "id" => Some(Value::from(self.id.as_str())),
            "collection" => Some(Value::from(self.collection.as_str())),
            "site" => Some(Value::from(self.site.as_str())),
            "slug" => Some(Value::from(self.slug.as_str())),
            "uri" => Some(opt_str(self.uri.as_deref())),
            "local_uri" => Some(opt_str(self.local_uri.as_deref())),
            "title" => Some(opt_str(self.title.as_deref())),
            "status" => Some(Value::from_serialize(self.status)),
            "published_at" => Some(opt_str(self.published_at.as_deref())),
            "truncated" => Some(Value::from(self.truncated)),
            _ => None,
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Str(SUMMARY_KEYS)
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "EntrySummary(id={}, slug={}, truncated={})",
            self.id, self.slug, self.truncated
        )
    }
}

// =============================================================================
// LazyCascadeContext (Lazy Top-Level Field Promotion)
// =============================================================================

/// Dual-purpose MiniJinja `Object` wrapping a Data Cascade namespace map (`collection`,
/// `taxonomy`, `nav`) so templates can both read its properties (`{{ collection.title }}`,
/// `{{ nav.main }}`) and call the identically named built-in global query function
/// (`collection("articles")`, `taxonomy("tags")`, `nav("main")`) without context shadowing.
#[derive(Debug)]
struct CallableCascadeMap {
    global_name: &'static str,
    inner: Value,
}

impl Object for CallableCascadeMap {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        self.inner.is_true()
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.inner
            .get_item(key)
            .ok()
            .filter(|v| !v.is_undefined())
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        match self.inner.try_iter() {
            Ok(iter) => Enumerator::Values(iter.collect()),
            Err(_) => Enumerator::Empty,
        }
    }

    fn call(
        self: &Arc<Self>,
        state: &MiniJinjaState<'_, '_>,
        args: &[Value],
    ) -> Result<Value, MiniJinjaError> {
        let Some((_, global_fn)) = state
            .env()
            .globals()
            .find(|(name, _)| *name == self.global_name)
        else {
            return Err(MiniJinjaError::new(
                MiniJinjaErrorKind::InvalidOperation,
                format!("global function '{}' is not registered", self.global_name),
            ));
        };
        global_fn.call(state, args)
    }
}

fn wrap_callable_cascade_namespaces(base: IndexMap<String, Value>) -> IndexMap<String, Value> {
    base.into_iter()
        .map(|(k, v)| {
            let wrapped = match k.as_str() {
                "collection" => Value::from_object(CallableCascadeMap {
                    global_name: "collection",
                    inner: v,
                }),
                "taxonomy" => Value::from_object(CallableCascadeMap {
                    global_name: "taxonomy",
                    inner: v,
                }),
                "nav" => Value::from_object(CallableCascadeMap {
                    global_name: "nav",
                    inner: v,
                }),
                _ => v,
            };
            (k, wrapped)
        })
        .collect()
}

/// Lazy MiniJinja root context combining a base [`IndexMap<String, Value>`] Data Cascade with
/// an optional [`Arc<LazyEntry>`] so promoted `entry.*` fields stay lazy without triggering
/// eager augmentation or MiniJinja's `#[serde(flatten)]` + `VALUE_HANDLE_MARKER` pitfall.
///
/// Lookup precedence:
/// 1. `"request"` -> `base["request"]`
/// 2. `"entry"` -> `LazyEntry` object (or `base["entry"]` when no `LazyEntry` is attached)
/// 3. Protected namespace keys (`config`, `site`, `globals`, `nav`, `navs`, `collection`,
///    `taxonomy`, `term`, `ancestors`) -> `base[key]`
/// 4. Promoted entry fields from `LazyEntry` (respecting safe relative template paths for
///    `"template"` / `"layout"` and preserving inherited cascade defaults when an optional
///    Blueprint field is unset)
/// 5. Remaining `base[key]` cascade variables
pub struct LazyCascadeContext {
    base: IndexMap<String, Value>,
    entry: Option<Arc<LazyEntry>>,
}

impl LazyCascadeContext {
    /// Creates a [`LazyCascadeContext`] wrapping base cascade variables and an optional [`LazyEntry`].
    ///
    /// Automatically wraps `"collection"`, `"taxonomy"`, and `"nav"` cascade namespaces so templates
    /// can both read their map properties (`{{ collection.title }}`) and invoke the identically
    /// named global query functions (`collection("articles")`, `taxonomy("tags")`, `nav("main")`).
    #[must_use]
    pub fn new(base: IndexMap<String, Value>, entry: Option<Arc<LazyEntry>>) -> Self {
        Self {
            base: wrap_callable_cascade_namespaces(base),
            entry,
        }
    }

    /// Creates a [`LazyCascadeContext`] from an existing [`DataCascade`] and an optional [`LazyEntry`].
    #[must_use]
    pub fn from_data_cascade(cascade: &DataCascade, entry: Option<Arc<LazyEntry>>) -> Self {
        let base: IndexMap<String, Value> = cascade
            .variables()
            .iter()
            .map(|(k, v)| (k.clone(), Value::from_serialize(v)))
            .collect();
        Self::new(base, entry)
    }

    /// Returns the base cascade variable map.
    #[must_use]
    pub const fn base(&self) -> &IndexMap<String, Value> {
        &self.base
    }

    /// Returns the attached [`LazyEntry`], if any.
    #[must_use]
    pub const fn entry(&self) -> Option<&Arc<LazyEntry>> {
        self.entry.as_ref()
    }
}

impl fmt::Debug for LazyCascadeContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LazyCascadeContext")
            .field("base_keys", &self.base.keys().collect::<Vec<_>>())
            .field("entry", &self.entry)
            .finish()
    }
}

impl Object for LazyCascadeContext {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn is_true(self: &Arc<Self>) -> bool {
        true
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.get_value_by_str(key.as_str()?)
    }

    fn get_value_by_str(self: &Arc<Self>, key: &str) -> Option<Value> {
        // 1. Layer 7: `request` always wins.
        if key == "request" {
            return self.base.get("request").cloned();
        }

        // 2. Explicit `entry` namespace returns the live `LazyEntry` handle.
        if key == "entry" {
            return self
                .entry
                .as_ref()
                .map(|e| Value::from_dyn_object(Arc::clone(e)))
                .or_else(|| self.base.get("entry").cloned());
        }

        // 3. Protected cascade namespaces are never shadowed by promoted entry fields.
        if PROTECTED_NAMESPACE_KEYS.contains(&key) {
            return self.base.get(key).cloned();
        }

        // 4. Promoted entry fields (skipping `"raw"` and `"translations"` which stay scoped on
        //    `entry.*` so the global `translations()` helper is never shadowed).
        if key != "raw"
            && key != "translations"
            && let Some(entry) = &self.entry
            && let Some(val) = entry.get_value_by_str(key)
        {
            if key == "template" || key == "layout" {
                if let Some(raw_path) = val.as_str()
                    && let Some(safe) = normalize_safe_template_path(raw_path)
                {
                    return Some(Value::from(safe));
                }
                return self.base.get(key).cloned();
            }

            // Unset optional Blueprint fields (`None` not explicitly set in `entry.data`)
            // preserve inherited cascade defaults when `base` defines the key, EXCEPT for
            // non-inheritable system metadata owned exclusively by the entry itself.
            let is_non_inheritable_system_key = matches!(
                key,
                "body_html" | "uri" | "local_uri" | "published_at" | "origin_id" | "updated_by"
            );
            if !is_non_inheritable_system_key
                && val.is_none()
                && !entry.entry.data.contains_key(key)
                && let Some(inherited) = self.base.get(key)
            {
                return Some(inherited.clone());
            }

            return Some(val);
        }

        // 5. Fallback to base cascade variables.
        self.base.get(key).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        let mut keys: Vec<Value> = Vec::with_capacity(self.base.len() + SYSTEM_KEYS.len());
        let mut seen: HashSet<String> = HashSet::new();

        for k in self.base.keys() {
            if seen.insert(k.clone()) {
                keys.push(Value::from(k.as_str()));
            }
        }

        if let Some(entry) = &self.entry {
            if seen.insert("entry".to_owned()) {
                keys.push(Value::from("entry"));
            }
            for &sys_key in SYSTEM_KEYS {
                if !PROTECTED_NAMESPACE_KEYS.contains(&sys_key)
                    && seen.insert(sys_key.to_owned())
                {
                    keys.push(Value::from(sys_key));
                }
            }
            for rf in entry.blueprint_fields() {
                let handle = rf.field.handle.as_str();
                if !PROTECTED_NAMESPACE_KEYS.contains(&handle)
                    && handle != "raw"
                    && seen.insert(handle.to_owned())
                {
                    keys.push(Value::from(handle));
                }
            }
            for k in entry.entry.data.keys() {
                if !PROTECTED_NAMESPACE_KEYS.contains(&k.as_str())
                    && k != "raw"
                    && seen.insert(k.clone())
                {
                    keys.push(Value::from(k.as_str()));
                }
            }
        }

        Enumerator::Values(keys)
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LazyCascadeContext(keys={})", self.base.len())
    }
}

// =============================================================================
// Internal Helpers
// =============================================================================

fn opt_str(s: Option<&str>) -> Value {
    s.map(Value::from).unwrap_or_else(|| Value::from(()))
}

fn resolve_blueprint_fields(graph: &ContentGraph, entry: &Entry) -> Arc<Vec<ResolvedField>> {
    graph
        .blueprint_for_entry(entry)
        .and_then(|bp| bp.resolve_fields(&graph.fieldsets, &graph.blocks).ok())
        .map(Arc::new)
        .unwrap_or_else(|| Arc::new(Vec::new()))
}

fn rendered_markdown_to_value(md: &RenderedMarkdown) -> Value {
    Value::from_iter([
        ("html".to_owned(), Value::from_safe_string(md.html.clone())),
        ("toc".to_owned(), Value::from_serialize(&md.toc)),
        ("plain_text".to_owned(), Value::from(md.plain_text.as_str())),
    ])
}

pub(crate) fn term_to_value(
    graph: &ContentGraph,
    active_site: Option<&str>,
    term: &Term,
) -> Value {
    let mut pairs: Vec<(String, Value)> = Vec::with_capacity(term.data.len() + 9);
    for (k, fv) in &term.data {
        pairs.push((k.clone(), raw_field_value_to_minijinja(fv)));
    }
    let public_uri = Some(graph.public_term_uri_for_site(
        active_site.unwrap_or(&term.site),
        term,
    ));
    pairs.push(("id".to_owned(), Value::from(term.id.as_str())));
    pairs.push(("taxonomy".to_owned(), Value::from(term.taxonomy.as_str())));
    pairs.push(("site".to_owned(), Value::from(term.site.as_str())));
    pairs.push(("slug".to_owned(), Value::from(term.slug.as_str())));
    pairs.push(("title".to_owned(), Value::from(term.title.as_str())));
    pairs.push(("blueprint".to_owned(), Value::from(term.blueprint.as_str())));
    pairs.push(("uri".to_owned(), opt_str(public_uri.as_deref())));
    pairs.push(("local_uri".to_owned(), opt_str(term.uri.as_deref())));
    pairs.push((
        "updated_at".to_owned(),
        Value::from(term.updated_at.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
    ));
    Value::from_iter(pairs)
}

/// Converts a raw [`FieldValue`] directly to a plain MiniJinja [`Value`] with zero augmentation.
pub(crate) fn raw_field_value_to_minijinja(val: &FieldValue) -> Value {
    match val {
        FieldValue::Null => Value::from(()),
        FieldValue::Bool(b) => Value::from(*b),
        FieldValue::Integer(n) => Value::from(*n),
        FieldValue::Float(f) => Value::from(*f),
        FieldValue::Date(d) => Value::from(d.format("%Y-%m-%d").to_string()),
        FieldValue::DateTime(dt) => Value::from(dt.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
        FieldValue::String(s) => Value::from(s.as_str()),
        FieldValue::List(items) => Value::from(
            items
                .iter()
                .map(raw_field_value_to_minijinja)
                .collect::<Vec<Value>>(),
        ),
        FieldValue::Map(map) => Value::from_iter(
            map.iter()
                .map(|(k, v)| (k.clone(), raw_field_value_to_minijinja(v))),
        ),
        FieldValue::Aesop(_) | FieldValue::Replicator(_) => {
            let json = val.to_json_value().unwrap_or(JsonValue::Null);
            Value::from_serialize(&json)
        }
    }
}

fn extract_string_array_config(config: &IndexMap<String, JsonValue>, key: &str) -> Vec<String> {
    config
        .get(key)
        .and_then(JsonValue::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(JsonValue::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn extract_group_field_defs(field: &FieldDefinition) -> Vec<FieldDefinition> {
    let Some(raw) = field.config.get("fields") else {
        return Vec::new();
    };
    if let Ok(defs) = serde_json::from_value::<Vec<FieldDefinition>>(raw.clone()) {
        return defs;
    }
    if let Ok(entries) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()) {
        return entries
            .into_iter()
            .filter_map(|e| match e {
                BlueprintFieldEntry::Inline(f) => Some(f),
                BlueprintFieldEntry::Import { .. } | BlueprintFieldEntry::Presentation(_) => None,
            })
            .collect();
    }
    Vec::new()
}

fn normalize_whitespace(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = true;
    for ch in raw.chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn build_excerpt(text: &str, max_chars: usize) -> String {
    let clean = normalize_whitespace(text);
    if clean.chars().count() <= max_chars {
        return clean;
    }

    let truncated: String = clean.chars().take(max_chars).collect();
    let cut = truncated
        .rfind(char::is_whitespace)
        .map(|idx| truncated[..idx].trim_end())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| truncated.trim_end());

    let trimmed = cut.trim_end_matches([',', ';', ':', '-']);
    format!("{trimmed}...")
}
