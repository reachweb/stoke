//! Content augmentation pipeline (`T1.10`): transforms raw [`Entry`] values into
//! template- and API-ready [`AugmentedEntry`] trees with Markdown rendering, TOC extraction,
//! Aesop/Replicator block hydration, asset sidecar metadata, cycle-safe relation expansion,
//! multi-site field inheritance, reading time, word count, and plain-text excerpts.

pub mod markdown;

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, RwLock};

use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fs::SafePath;
use crate::models::{Entry, Term, model_yaml_options};
use crate::schema::{
    AesopNode, BlueprintFieldEntry, EntryStatus, FieldDefinition, FieldType, FieldValue,
};
use crate::store::ContentGraph;

pub use markdown::{
    RenderedMarkdown, TocHeading, extract_markdown_plain_text, render_markdown,
    render_prose_node_to_html, sanitize_html, slugify_heading,
};

/// Default maximum relation traversal depth during [`Augmenter`] expansion.
pub const DEFAULT_MAX_AUGMENT_DEPTH: usize = 3;

/// Maximum plain-text character length for auto-generated excerpts before `"..."`.
const DEFAULT_EXCERPT_MAX_CHARS: usize = 160;

/// Average adult reading speed (words per minute) used for `reading_time_minutes`.
const WORDS_PER_MINUTE: usize = 200;

/// Maximum sidecar YAML byte budget read for asset metadata (64 KiB).
const MAX_ASSET_SIDECAR_BYTES: usize = 64 * 1024;

/// Enriched media asset reference hydrated from storage disk configuration and optional
/// `.meta/<filename>.yaml` sidecar files.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetRef {
    /// Configured storage disk handle (e.g. `"public"`).
    pub disk: String,
    /// Normalized disk-relative POSIX path (e.g. `"heroes/cover.jpg"`).
    pub path: String,
    /// Public URL path or full URL for serving this asset.
    pub url: String,
    /// Optional alternative text from asset sidecar metadata.
    pub alt: Option<String>,
    /// Optional editorial caption from asset sidecar metadata.
    pub caption: Option<String>,
    /// Optional pixel width from asset sidecar metadata.
    pub width: Option<u32>,
    /// Optional pixel height from asset sidecar metadata.
    pub height: Option<u32>,
    /// Resolved MIME type (from sidecar or file extension fallback).
    pub mime_type: Option<String>,
    /// Optional focal point `(x, y)` coordinates from asset sidecar metadata.
    pub focal_point: Option<(f64, f64)>,
}

/// Augmented structured link value (`url`, `entry`, or `email`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AugmentedLink {
    /// Link discriminator (`"url"`, `"entry"`, `"email"`, etc.).
    pub kind: String,
    /// Resolved target URL (entry URI for `entry` links, `mailto:` for `email` links).
    pub url: Option<String>,
    /// Optional display label.
    pub label: Option<String>,
    /// Whether the link opens in a new browser tab.
    pub new_tab: bool,
    /// Referenced entry ID for `kind == "entry"` links.
    pub entry_id: Option<String>,
    /// Target email address for `kind == "email"` links.
    pub email: Option<String>,
}

/// An enabled, augmented modular block (from `Replicator` or `Aesop` sets).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AugmentedBlock {
    /// Unique block identifier (ULID).
    pub id: String,
    /// Block schema handle (e.g. `"hero"`, `"callout"`).
    pub block_type: String,
    /// Augmented block field values in deterministic key order.
    pub values: IndexMap<String, AugmentedValue>,
}

/// Augmented [`FieldValue::Aesop`] rich-text document with sanitized HTML, enabled structured
/// blocks, and normalized plain text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderedAesop {
    /// Sanitized HTML rendered from all `AesopNode::Prose` nodes in document order.
    pub html: String,
    /// Ordered list of enabled `AesopNode::Set` blocks with augmented values.
    pub blocks: Vec<AugmentedBlock>,
    /// Normalized plain-text representation (excluding disabled sets per R1.1 §4.3).
    pub plain_text: String,
}

/// Lightweight non-recursive entry stub emitted when relation augmentation hits a cycle
/// (`visited.contains(&id)`) or reaches `max_depth`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AugmentedEntrySummary {
    /// Entry unique ID.
    pub id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Site handle.
    pub site: String,
    /// Entry slug.
    pub slug: String,
    /// Computed entry URI, if routed.
    pub uri: Option<String>,
    /// Resolved entry title (with multi-site inheritance).
    pub title: Option<String>,
    /// Publication status.
    pub status: EntryStatus,
    /// Optional publication timestamp.
    pub published_at: Option<DateTime<Utc>>,
    /// `true` when expansion was halted due to a reference cycle or `max_depth` cutoff.
    pub truncated: bool,
}

/// Fully augmented representation of a CMS [`Entry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AugmentedEntry {
    /// Entry unique ID.
    pub id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Resolved Blueprint key.
    pub blueprint: String,
    /// Site / locale handle.
    pub site: String,
    /// Optional multi-site origin entry ID.
    pub origin_id: Option<String>,
    /// URL slug.
    pub slug: String,
    /// Computed URI, if routed.
    pub uri: Option<String>,
    /// Resolved display title (honoring multi-site inheritance).
    pub title: Option<String>,
    /// Publication lifecycle status.
    pub status: EntryStatus,
    /// Optional publication timestamp.
    pub published_at: Option<DateTime<Utc>>,
    /// Last updated timestamp.
    pub updated_at: DateTime<Utc>,
    /// Optional editor / agent identifier.
    pub updated_by: Option<String>,
    /// BLAKE3 digest of raw source bytes.
    pub content_hash: String,
    /// Augmented Blueprint fields (in deterministic Blueprint order) plus any extra keys.
    pub fields: IndexMap<String, AugmentedValue>,
    /// Sanitized HTML rendered from resolved `body_markdown`, if present.
    pub body_html: Option<String>,
    /// Extracted Table of Contents headings from `body_markdown`.
    pub toc: Vec<TocHeading>,
    /// Total word count across body and rich-content fields.
    pub word_count: usize,
    /// Estimated reading time in minutes (`word_count.div_ceil(200)` when `word_count > 0`, else `0`).
    pub reading_time_minutes: usize,
    /// Clean plain-text excerpt (explicit `excerpt` field if populated, else word-boundary summary).
    pub excerpt: String,
}

/// Typed value produced by [`Augmenter`] for Blueprint fields.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AugmentedValue {
    /// Null / unset value.
    Null,
    /// Boolean scalar.
    Bool(bool),
    /// Signed 64-bit integer scalar.
    Integer(i64),
    /// Finite floating-point scalar.
    Float(f64),
    /// ISO calendar date.
    Date(NaiveDate),
    /// UTC timestamp.
    DateTime(DateTime<Utc>),
    /// Plain string value.
    String(String),
    /// Rendered & sanitized Markdown field with TOC and plain text.
    Markdown(RenderedMarkdown),
    /// Rendered Aesop rich-text document with enabled inline blocks.
    Aesop(RenderedAesop),
    /// Ordered enabled Replicator blocks.
    Replicator(Vec<AugmentedBlock>),
    /// Hydrated related entry.
    Entry(Box<AugmentedEntry>),
    /// Lightweight summary stub emitted on cycle detection or `max_depth` cutoff.
    EntrySummary(AugmentedEntrySummary),
    /// Hydrated taxonomy term.
    Term(Box<Term>),
    /// Enriched media asset reference.
    Asset(AssetRef),
    /// Resolved structured link.
    Link(AugmentedLink),
    /// Ordered list of augmented values.
    List(Vec<AugmentedValue>),
    /// Nested group / map of augmented values.
    Map(IndexMap<String, AugmentedValue>),
}

/// Entry augmentation engine over an immutable [`ContentGraph`] snapshot.
#[derive(Debug, Clone)]
pub struct Augmenter<'a> {
    /// Backing immutable content graph.
    pub graph: &'a ContentGraph,
    /// Maximum recursive entry-relation expansion depth (defaults to [`DEFAULT_MAX_AUGMENT_DEPTH`]).
    pub max_depth: usize,
    /// Optional publication visibility cutoff used when resolving localized related entries so
    /// public renders skip draft/future translations and fall back cleanly to published origins.
    published_as_of: Option<DateTime<Utc>>,
}

impl<'a> Augmenter<'a> {
    /// Creates an [`Augmenter`] with [`DEFAULT_MAX_AUGMENT_DEPTH`] (`3`).
    #[must_use]
    pub const fn new(graph: &'a ContentGraph) -> Self {
        Self {
            graph,
            max_depth: DEFAULT_MAX_AUGMENT_DEPTH,
            published_as_of: None,
        }
    }

    /// Overrides the maximum recursive entry-relation traversal depth.
    #[must_use]
    pub const fn with_max_depth(mut self, max_depth: usize) -> Self {
        self.max_depth = max_depth;
        self
    }

    /// Restricts localized relation resolution to published entries with `published_at <= now`,
    /// falling back to the original referenced entry when no visible translation exists.
    #[must_use]
    pub const fn with_published_as_of(mut self, now: DateTime<Utc>) -> Self {
        self.published_as_of = Some(now);
        self
    }

    /// Augments `entry` starting at depth `0` with a fresh cycle-tracking stack.
    #[must_use]
    pub fn augment(&self, entry: &Entry) -> AugmentedEntry {
        self.augment_for_site(entry, &entry.site)
    }

    /// Augments `entry` starting at depth `0`, resolving related entries, terms, links, and
    /// localized asset alt text for `target_site` (falling back along its site chain and then
    /// to original referenced entries).
    #[must_use]
    pub fn augment_for_site(&self, entry: &Entry, target_site: &str) -> AugmentedEntry {
        let mut visited = HashSet::new();
        self.augment_entry_for_site(entry, target_site, 0, &mut visited)
    }

    /// Augments `entry` at recursion `depth` using `visited` as the active recursion stack.
    ///
    /// Inserts `entry.id` into `visited` for the duration of this entry's augmentation and removes
    /// it upon return so diamond DAG references (`A -> B -> D`, `A -> C -> D`) hydrate cleanly
    /// while true cycles (`A -> B -> A`) terminate immediately with
    /// [`AugmentedValue::EntrySummary`] (`truncated: true`).
    #[must_use]
    pub fn augment_entry(
        &self,
        entry: &Entry,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> AugmentedEntry {
        self.augment_entry_for_site(entry, &entry.site, depth, visited)
    }

    fn augment_entry_for_site(
        &self,
        entry: &Entry,
        target_site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> AugmentedEntry {
        let inserted = visited.insert(entry.id.clone());

        let mut fields = IndexMap::new();
        let mut declared_handles: HashSet<&str> = HashSet::new();

        let cached_resolved = self
            .graph
            .blueprint_for_entry(entry)
            .and_then(|bp| self.graph.resolved_fields_for_blueprint(bp));
        if let Some(ref resolved) = cached_resolved {
            for rf in resolved.iter() {
                let handle = rf.field.handle.as_str();
                declared_handles.insert(handle);
                let raw_val = self.graph.resolve_entry_field_ref(entry, handle);
                let augmented = self.augment_field_value(
                    &raw_val,
                    Some(&rf.field),
                    target_site,
                    depth,
                    visited,
                );
                fields.insert(rf.field.handle.clone(), augmented);
            }
        }

        // Preserve any extra keys present on `entry.data` that are not declared in a blueprint.
        for key in entry.data.keys() {
            if !declared_handles.contains(key.as_str()) {
                let raw_val = self.graph.resolve_entry_field_ref(entry, key);
                let augmented =
                    self.augment_field_value(&raw_val, None, target_site, depth, visited);
                fields.insert(key.clone(), augmented);
            }
        }

        let (body_html, toc, body_plain) = match self.graph.resolve_entry_body_markdown(entry) {
            Some(md) if !md.trim().is_empty() => {
                let rendered = render_markdown(md);
                (Some(rendered.html), rendered.toc, rendered.plain_text)
            }
            Some(_) => (Some(String::new()), Vec::new(), String::new()),
            None => (None, Vec::new(), String::new()),
        };

        let title = match self.graph.resolve_entry_field_ref(entry, "title").as_ref() {
            FieldValue::String(s) if !s.is_empty() => Some(s.clone()),
            _ => None,
        };

        let explicit_excerpt = match self.graph.resolve_entry_field_ref(entry, "excerpt").as_ref() {
            FieldValue::String(s) if !s.trim().is_empty() => {
                Some(markdown::normalize_whitespace(s))
            }
            _ => None,
        };

        let combined_content_text = collect_entry_reading_text(&body_plain, &fields);
        let word_count = combined_content_text.split_whitespace().count();
        let reading_time_minutes = if word_count == 0 {
            0
        } else {
            word_count.div_ceil(WORDS_PER_MINUTE)
        };

        let excerpt = explicit_excerpt.unwrap_or_else(|| {
            let source = if !combined_content_text.is_empty() {
                combined_content_text.as_str()
            } else {
                title.as_deref().unwrap_or("")
            };
            build_excerpt(source, DEFAULT_EXCERPT_MAX_CHARS)
        });

        if inserted {
            visited.remove(&entry.id);
        }

        AugmentedEntry {
            id: entry.id.clone(),
            collection: entry.collection.clone(),
            blueprint: entry.blueprint.clone(),
            site: entry.site.clone(),
            origin_id: entry.origin_id.clone(),
            slug: entry.slug.clone(),
            uri: self.graph.public_entry_uri(entry),
            title,
            status: entry.status,
            published_at: entry.published_at,
            updated_at: entry.updated_at,
            updated_by: entry.updated_by.clone(),
            content_hash: entry.content_hash.clone(),
            fields,
            body_html,
            toc,
            word_count,
            reading_time_minutes,
            excerpt,
        }
    }

    /// Builds a lightweight non-recursive [`AugmentedEntrySummary`] for `entry`.
    #[must_use]
    pub fn entry_summary(&self, entry: &Entry, truncated: bool) -> AugmentedEntrySummary {
        let title = match self.graph.resolve_entry_field(entry, "title") {
            FieldValue::String(s) if !s.is_empty() => Some(s),
            _ => None,
        };
        AugmentedEntrySummary {
            id: entry.id.clone(),
            collection: entry.collection.clone(),
            site: entry.site.clone(),
            slug: entry.slug.clone(),
            uri: self.graph.public_entry_uri(entry),
            title,
            status: entry.status,
            published_at: entry.published_at,
            truncated,
        }
    }

    /// Hydrates an [`AssetRef`] for `raw_path` on `disk`, safely reading optional
    /// `.meta/<filename>.yaml` sidecar metadata via [`SafePath`].
    ///
    /// Rejects path traversal (`..`), leading `/`, backslashes, Windows drive prefixes,
    /// control characters, and escaping symlinks before constructing `AssetRef.url`.
    #[must_use]
    pub fn resolve_asset(&self, disk: &str, raw_path: &str) -> AssetRef {
        self.resolve_asset_for_site(disk, raw_path, None)
    }

    /// Hydrates an [`AssetRef`] for `raw_path` on `disk`, resolving localized sidecar `alt` maps
    /// (`alt: { el: "...", en: "..." }`) along `site`'s fallback chain (or the default site when
    /// `site` is `None`).
    #[must_use]
    pub fn resolve_asset_for_site(
        &self,
        disk: &str,
        raw_path: &str,
        site: Option<&str>,
    ) -> AssetRef {
        let disk_settings = self.graph.config.storage.disks.get(disk);
        let url_prefix = disk_settings
            .and_then(|d| d.url.as_deref())
            .unwrap_or("/assets")
            .trim_end_matches('/');

        let disk_root_rel = self.graph.config.storage.local_disk_root(disk);

        let Some(safe_rel_path) = sanitize_asset_relative_path(raw_path) else {
            return empty_asset_ref(disk);
        };

        // Validate configured local disk roots through `SafePath` so escaping roots are always
        // rejected, while caching parsed sidecars by `(root, root_rel, safe_rel_path)` validated
        // against `symlink_metadata` (1 stat syscall, 0 symlink risk, 0 staleness, 0 YAML re-parse).
        let mut sidecar = AssetSidecarMeta::default();
        if let Some(root_rel) = disk_root_rel {
            match resolve_cached_local_asset_sidecar(&self.graph.root, root_rel, &safe_rel_path) {
                LocalAssetLookup::InvalidPath => return empty_asset_ref(disk),
                LocalAssetLookup::Ok(meta) => {
                    if let Some(m) = meta {
                        sidecar = m;
                    }
                }
            }
        }

        let url = format!("{url_prefix}/{safe_rel_path}");
        let mime_type = sidecar
            .mime_type
            .or_else(|| infer_mime_from_extension(Path::new(&safe_rel_path)));

        let site_chain_owned: Vec<String> = match site {
            Some(s) => self.graph.global_fallback_chain(s),
            None => self
                .graph
                .config
                .default_site()
                .map(|s| vec![s.handle.clone()])
                .unwrap_or_default(),
        };
        let site_chain_refs: Vec<&str> = site_chain_owned.iter().map(String::as_str).collect();
        let alt = sidecar
            .alt
            .as_ref()
            .and_then(|a| a.resolve(&site_chain_refs))
            .map(str::to_owned);

        AssetRef {
            disk: disk.to_owned(),
            path: safe_rel_path,
            url,
            alt,
            caption: sidecar.caption,
            width: sidecar.width,
            height: sidecar.height,
            mime_type,
            focal_point: sidecar.focal_point,
        }
    }

    // =========================================================================
    // Internal Recursive Field Hydration Helpers
    // =========================================================================

    fn augment_field_value(
        &self,
        value: &FieldValue,
        field: Option<&FieldDefinition>,
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> AugmentedValue {
        if matches!(value, FieldValue::Null) {
            return AugmentedValue::Null;
        }

        if let Some(def) = field {
            match def.field_type {
                FieldType::Markdown => {
                    if let FieldValue::String(md) = value {
                        return AugmentedValue::Markdown(render_markdown(md));
                    }
                }
                FieldType::Aesop => {
                    if let FieldValue::Aesop(nodes) = value {
                        return AugmentedValue::Aesop(
                            self.augment_aesop(nodes, site, depth, visited),
                        );
                    }
                }
                FieldType::Replicator => {
                    if let FieldValue::Replicator(blocks) = value {
                        return AugmentedValue::Replicator(
                            self.augment_replicator(blocks, site, depth, visited),
                        );
                    }
                }
                FieldType::Entries => {
                    let allowed_collections = extract_string_array_config(&def.config, "collections");
                    return self.augment_entries_value(
                        value,
                        &allowed_collections,
                        site,
                        depth,
                        visited,
                    );
                }
                FieldType::Terms => {
                    let allowed_taxonomies = extract_string_array_config(&def.config, "taxonomies");
                    return self.augment_terms_value(value, &allowed_taxonomies, site);
                }
                FieldType::Asset => {
                    let disk = def
                        .config
                        .get("disk")
                        .and_then(Value::as_str)
                        .unwrap_or(&self.graph.config.storage.default_disk);
                    return match value {
                        FieldValue::String(path) => {
                            AugmentedValue::Asset(self.resolve_asset_for_site(disk, path, Some(site)))
                        }
                        FieldValue::List(items) => AugmentedValue::List(
                            items
                                .iter()
                                .map(|item| match item {
                                    FieldValue::String(path) => AugmentedValue::Asset(
                                        self.resolve_asset_for_site(disk, path, Some(site)),
                                    ),
                                    other => self.augment_untyped_value(other, site, depth, visited),
                                })
                                .collect(),
                        ),
                        other => self.augment_untyped_value(other, site, depth, visited),
                    };
                }
                FieldType::Link => {
                    if let FieldValue::Map(map) = value {
                        let allowed_collections =
                            extract_string_array_config(&def.config, "collections");
                        return AugmentedValue::Link(self.augment_link(
                            map,
                            &allowed_collections,
                            site,
                        ));
                    }
                }
                FieldType::Group => {
                    if let FieldValue::Map(map) = value {
                        let child_defs = extract_group_field_defs(def);
                        return AugmentedValue::Map(self.augment_map_with_defs(
                            map,
                            &child_defs,
                            site,
                            depth,
                            visited,
                        ));
                    }
                }
                _ => {}
            }
        }

        self.augment_untyped_value(value, site, depth, visited)
    }

    fn augment_untyped_value(
        &self,
        value: &FieldValue,
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> AugmentedValue {
        match value {
            FieldValue::Null => AugmentedValue::Null,
            FieldValue::Bool(b) => AugmentedValue::Bool(*b),
            FieldValue::Integer(n) => AugmentedValue::Integer(*n),
            FieldValue::Float(f) => AugmentedValue::Float(*f),
            FieldValue::Date(d) => AugmentedValue::Date(*d),
            FieldValue::DateTime(dt) => AugmentedValue::DateTime(*dt),
            FieldValue::String(s) => AugmentedValue::String(s.clone()),
            FieldValue::Aesop(nodes) => {
                AugmentedValue::Aesop(self.augment_aesop(nodes, site, depth, visited))
            }
            FieldValue::Replicator(blocks) => {
                AugmentedValue::Replicator(self.augment_replicator(blocks, site, depth, visited))
            }
            FieldValue::List(items) => AugmentedValue::List(
                items
                    .iter()
                    .map(|item| self.augment_untyped_value(item, site, depth, visited))
                    .collect(),
            ),
            FieldValue::Map(map) => {
                let mut out = IndexMap::with_capacity(map.len());
                for (k, v) in map {
                    out.insert(k.clone(), self.augment_untyped_value(v, site, depth, visited));
                }
                AugmentedValue::Map(out)
            }
        }
    }

    fn augment_aesop(
        &self,
        nodes: &[AesopNode],
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> RenderedAesop {
        let mut html = String::new();
        let mut blocks = Vec::new();

        for node in nodes {
            match node {
                AesopNode::Prose { node } => {
                    let rendered = render_prose_node_to_html(node);
                    html.push_str(&rendered);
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
                    let augmented_values =
                        self.augment_map_with_defs(values, &block_defs, site, depth, visited);
                    blocks.push(AugmentedBlock {
                        id: id.clone(),
                        block_type: block_type.clone(),
                        values: augmented_values,
                    });
                }
            }
        }

        let plain_text = crate::schema::aesop_nodes_plain_text(nodes);
        RenderedAesop {
            html,
            blocks,
            plain_text,
        }
    }

    fn augment_replicator(
        &self,
        blocks: &[crate::schema::ReplicatorBlock],
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> Vec<AugmentedBlock> {
        let mut out = Vec::new();
        for block in blocks {
            if !block.enabled {
                continue;
            }
            let block_defs = self.graph.resolved_fields_for_block(&block.block_type);
            let augmented_values = self.augment_map_with_resolved(
                &block.values,
                block_defs.as_deref().map(Vec::as_slice).unwrap_or(&[]),
                site,
                depth,
                visited,
            );
            out.push(AugmentedBlock {
                id: block.id.clone(),
                block_type: block.block_type.clone(),
                values: augmented_values,
            });
        }
        out
    }

    fn augment_map_with_resolved(
        &self,
        map: &IndexMap<String, FieldValue>,
        defs: &[crate::schema::ResolvedField],
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> IndexMap<String, AugmentedValue> {
        let mut out = IndexMap::with_capacity(map.len());
        let mut handled: HashSet<&str> = HashSet::new();

        for rf in defs {
            if let Some(raw_val) = map.get(&rf.field.handle) {
                handled.insert(rf.field.handle.as_str());
                let aug = self.augment_field_value(raw_val, Some(&rf.field), site, depth, visited);
                out.insert(rf.field.handle.clone(), aug);
            }
        }

        for (k, v) in map {
            if !handled.contains(k.as_str()) {
                out.insert(k.clone(), self.augment_untyped_value(v, site, depth, visited));
            }
        }

        out
    }

    fn augment_map_with_defs(
        &self,
        map: &IndexMap<String, FieldValue>,
        defs: &[FieldDefinition],
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> IndexMap<String, AugmentedValue> {
        let mut out = IndexMap::with_capacity(map.len());
        let mut handled: HashSet<&str> = HashSet::new();

        for def in defs {
            if let Some(raw_val) = map.get(&def.handle) {
                handled.insert(def.handle.as_str());
                let aug = self.augment_field_value(raw_val, Some(def), site, depth, visited);
                out.insert(def.handle.clone(), aug);
            }
        }

        for (k, v) in map {
            if !handled.contains(k.as_str()) {
                out.insert(k.clone(), self.augment_untyped_value(v, site, depth, visited));
            }
        }

        out
    }

    fn block_field_defs(&self, block_type: &str) -> Vec<FieldDefinition> {
        self.graph
            .resolved_fields_for_block(block_type)
            .map(|resolved| resolved.iter().map(|rf| rf.field.clone()).collect())
            .unwrap_or_default()
    }

    fn augment_entries_value(
        &self,
        value: &FieldValue,
        allowed_collections: &[String],
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> AugmentedValue {
        match value {
            FieldValue::String(reference) => {
                self.hydrate_single_entry_ref(reference, allowed_collections, site, depth, visited)
            }
            FieldValue::List(items) => AugmentedValue::List(
                items
                    .iter()
                    .map(|item| match item {
                        FieldValue::String(reference) => self.hydrate_single_entry_ref(
                            reference,
                            allowed_collections,
                            site,
                            depth,
                            visited,
                        ),
                        other => self.augment_untyped_value(other, site, depth, visited),
                    })
                    .collect(),
            ),
            other => self.augment_untyped_value(other, site, depth, visited),
        }
    }

    fn hydrate_single_entry_ref(
        &self,
        reference: &str,
        allowed_collections: &[String],
        site: &str,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> AugmentedValue {
        let Some(target) = self.resolve_related_entry(reference, allowed_collections, site) else {
            return AugmentedValue::String(reference.to_owned());
        };

        if visited.contains(&target.id) || depth >= self.max_depth {
            return AugmentedValue::EntrySummary(self.entry_summary(&target, true));
        }

        AugmentedValue::Entry(Box::new(self.augment_entry_for_site(
            &target,
            site,
            depth + 1,
            visited,
        )))
    }

    fn is_entry_acceptable(&self, candidate: &Entry) -> bool {
        let Some(now) = self.published_as_of else {
            return true;
        };
        candidate.status == EntryStatus::Published
            && candidate.published_at.is_none_or(|dt| dt <= now)
    }

    fn resolve_related_entry(
        &self,
        id_or_slug: &str,
        allowed_collections: &[String],
        site: &str,
    ) -> Option<Arc<Entry>> {
        self.graph
            .resolve_entry_reference_matching(id_or_slug, allowed_collections, site, |cand| {
                self.is_entry_acceptable(cand)
            })
    }

    fn augment_terms_value(
        &self,
        value: &FieldValue,
        allowed_taxonomies: &[String],
        site: &str,
    ) -> AugmentedValue {
        match value {
            FieldValue::String(reference) => {
                self.hydrate_single_term_ref(reference, allowed_taxonomies, site)
            }
            FieldValue::List(items) => AugmentedValue::List(
                items
                    .iter()
                    .map(|item| match item {
                        FieldValue::String(reference) => {
                            self.hydrate_single_term_ref(reference, allowed_taxonomies, site)
                        }
                        FieldValue::Null => AugmentedValue::Null,
                        other => AugmentedValue::String(other.as_plain_text()),
                    })
                    .collect(),
            ),
            other => AugmentedValue::String(other.as_plain_text()),
        }
    }

    fn hydrate_single_term_ref(
        &self,
        slug_or_id: &str,
        allowed_taxonomies: &[String],
        site: &str,
    ) -> AugmentedValue {
        if let Some(term) = self.resolve_related_term(slug_or_id, allowed_taxonomies, site) {
            let mut hydrated = (*term).clone();
            hydrated.uri = Some(self.graph.public_term_uri_for_site(site, &term));
            AugmentedValue::Term(Box::new(hydrated))
        } else {
            AugmentedValue::String(slug_or_id.to_owned())
        }
    }

    fn resolve_related_term(
        &self,
        slug_or_id: &str,
        allowed_taxonomies: &[String],
        site: &str,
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

        let site_chain = self.graph.resolve_site_fallback_chain(site);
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

    fn augment_link(
        &self,
        map: &IndexMap<String, FieldValue>,
        allowed_collections: &[String],
        site: &str,
    ) -> AugmentedLink {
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
                if let Some(target) = resolved_entry_id
                    .as_deref()
                    .and_then(|ref_id| self.resolve_related_entry(ref_id, allowed_collections, site))
                {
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

        AugmentedLink {
            kind,
            url,
            label,
            new_tab,
            entry_id: resolved_entry_id,
            email,
        }
    }
}

// =============================================================================
// Sidecar Metadata, Excerpt & Plain-Text Helpers
// =============================================================================

#[derive(Debug, Default, Clone)]
struct AssetSidecarMeta {
    alt: Option<crate::media::LocalizedText>,
    caption: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    mime_type: Option<String>,
    focal_point: Option<(f64, f64)>,
}

fn empty_asset_ref(disk: &str) -> AssetRef {
    AssetRef {
        disk: disk.to_owned(),
        path: String::new(),
        url: String::new(),
        alt: None,
        caption: None,
        width: None,
        height: None,
        mime_type: None,
        focal_point: None,
    }
}

/// Validates and normalizes an untrusted asset path into safe POSIX relative segments.
///
/// Rejects empty paths, control characters, backslashes, leading `/`, absolute paths,
/// parent traversal (`..`), and Windows drive/ADS `:` characters.
fn sanitize_asset_relative_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || Path::new(trimmed).is_absolute()
    {
        return None;
    }

    let mut segments = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            std::path::Component::Normal(seg) => {
                let s = seg.to_str()?;
                if s.is_empty() || s.contains(':') {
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
        return None;
    }

    Some(segments.join("/"))
}

const MAX_LOCAL_SIDECAR_CACHE_ENTRIES: usize = 4_096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SidecarFileFingerprint {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: i64,
}

impl SidecarFileFingerprint {
    fn from_metadata(meta: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let (ino, ctime_secs, ctime_nanos) = {
            use std::os::unix::fs::MetadataExt;
            (meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            ino,
            #[cfg(unix)]
            ctime_secs,
            #[cfg(unix)]
            ctime_nanos,
        }
    }
}

/// Verifies that `base` itself and every directory component from `base` through `target_dir`
/// (inclusive) are real non-symlink directories.
fn dirs_are_real_inclusive(base: &Path, target_dir: &Path) -> bool {
    let Ok(rel) = target_dir.strip_prefix(base) else {
        return false;
    };
    match std::fs::symlink_metadata(base) {
        Ok(meta) if meta.file_type().is_dir() && !meta.file_type().is_symlink() => {}
        _ => return false,
    }
    let mut cursor = base.to_path_buf();
    for comp in rel.components() {
        cursor.push(comp);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) if meta.file_type().is_dir() && !meta.file_type().is_symlink() => {}
            _ => return false,
        }
    }
    true
}

#[derive(Debug, Clone)]
struct CachedLocalSidecarEntry {
    canonical_graph_root: PathBuf,
    disk_root: PathBuf,
    asset_path: PathBuf,
    sidecar_path: PathBuf,
    fingerprint: Option<SidecarFileFingerprint>,
    meta: Option<AssetSidecarMeta>,
}

enum LocalAssetLookup {
    InvalidPath,
    Ok(Option<AssetSidecarMeta>),
}

type LocalSidecarCacheKey = (PathBuf, String, String);
type LocalSidecarCacheMap = HashMap<LocalSidecarCacheKey, CachedLocalSidecarEntry>;

static LOCAL_ASSET_SIDECAR_CACHE: LazyLock<RwLock<LocalSidecarCacheMap>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// Invalidates all entries in the local augmenter sidecar metadata cache.
pub fn invalidate_local_asset_sidecar_cache() {
    if let Ok(mut guard) = LOCAL_ASSET_SIDECAR_CACHE.write() {
        guard.clear();
    }
}

fn resolve_cached_local_asset_sidecar(
    graph_root: &Path,
    root_rel: &str,
    safe_rel_path: &str,
) -> LocalAssetLookup {
    let cache_key = (
        graph_root.to_path_buf(),
        root_rel.to_owned(),
        safe_rel_path.to_owned(),
    );

    // Clone out of the global RwLock and drop the guard BEFORE performing filesystem syscalls.
    let cached_entry = LOCAL_ASSET_SIDECAR_CACHE
        .read()
        .ok()
        .and_then(|guard| guard.get(&cache_key).cloned());

    if let Some(entry) = cached_entry {
        // Fast verification via `symlink_metadata` (never follows symlinks):
        // - Verify every directory component from `canonical_graph_root` through `disk_root`
        //   (inclusive) down to the asset parent directory is still a real non-symlink directory.
        // - If the cached asset itself became a symlink or disappeared, fall through to full `SafePath::resolve`.
        // - For absent sidecars (`fingerprint: None`), a missing `.meta/` directory is a valid
        //   negative cache hit (avoiding repeated SafePath + write-lock thrashing).
        let asset_parent_ok = entry.asset_path.parent().is_some_and(|asset_parent| {
            dirs_are_real_inclusive(&entry.canonical_graph_root, &entry.disk_root)
                && dirs_are_real_inclusive(&entry.disk_root, asset_parent)
        });
        let asset_ok = asset_parent_ok
            && match std::fs::symlink_metadata(&entry.asset_path) {
                Ok(m) => !m.file_type().is_symlink(),
                Err(_) => false,
            };
        if asset_ok {
            let meta_dir = entry.sidecar_path.parent();
            match entry.fingerprint {
                Some(fp) => {
                    let meta_dir_ok = meta_dir.is_some_and(|dir| {
                        std::fs::symlink_metadata(dir).is_ok_and(|m| {
                            m.file_type().is_dir() && !m.file_type().is_symlink()
                        })
                    });
                    if meta_dir_ok
                        && let Ok(sm) = std::fs::symlink_metadata(&entry.sidecar_path)
                        && !sm.file_type().is_symlink()
                        && SidecarFileFingerprint::from_metadata(&sm) == fp
                    {
                        return LocalAssetLookup::Ok(entry.meta);
                    }
                }
                None => match meta_dir.map(std::fs::symlink_metadata) {
                    Some(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                        return LocalAssetLookup::Ok(None);
                    }
                    Some(Ok(m)) if m.file_type().is_dir() && !m.file_type().is_symlink() => {
                        if let Err(err) = std::fs::symlink_metadata(&entry.sidecar_path)
                            && err.kind() == std::io::ErrorKind::NotFound
                        {
                            return LocalAssetLookup::Ok(None);
                        }
                    }
                    _ => {}
                },
            }
        }
    }

    let Ok(disk_safe) = SafePath::resolve(graph_root, root_rel) else {
        return LocalAssetLookup::InvalidPath;
    };
    let canonical_graph_root = std::fs::canonicalize(graph_root).ok();
    match disk_safe.as_path().try_exists() {
        Ok(true) => match SafePath::resolve(disk_safe.as_path(), safe_rel_path) {
            Ok(asset_safe) => {
                let (sidecar_path, fingerprint, meta) =
                    read_asset_sidecar_with_fingerprint(&disk_safe, &asset_safe);
                if let (Some(sc_path), Some(canon_root)) = (sidecar_path, canonical_graph_root)
                    && disk_safe.as_path().starts_with(&canon_root)
                    && let Ok(mut guard) = LOCAL_ASSET_SIDECAR_CACHE.write()
                {
                    if guard.len() >= MAX_LOCAL_SIDECAR_CACHE_ENTRIES {
                        guard.clear();
                    }
                    guard.insert(
                        cache_key,
                        CachedLocalSidecarEntry {
                            canonical_graph_root: canon_root,
                            disk_root: disk_safe.as_path().to_path_buf(),
                            asset_path: asset_safe.as_path().to_path_buf(),
                            sidecar_path: sc_path,
                            fingerprint,
                            meta: meta.clone(),
                        },
                    );
                }
                LocalAssetLookup::Ok(meta)
            }
            Err(_) => LocalAssetLookup::InvalidPath,
        },
        Ok(false) => LocalAssetLookup::Ok(None),
        Err(_) => LocalAssetLookup::InvalidPath,
    }
}

fn read_asset_sidecar_with_fingerprint(
    disk_safe: &SafePath,
    asset_safe: &SafePath,
) -> (
    Option<PathBuf>,
    Option<SidecarFileFingerprint>,
    Option<AssetSidecarMeta>,
) {
    let rel = asset_safe.relative();
    let Some(file_name) = rel.file_name().and_then(|n| n.to_str()) else {
        return (None, None, None);
    };

    let sidecar_rel = match rel.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            let parent_posix = parent
                .components()
                .filter_map(|c| match c {
                    std::path::Component::Normal(seg) => Some(seg.to_string_lossy().into_owned()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("/");
            format!("{parent_posix}/.meta/{file_name}.yaml")
        }
        _ => format!(".meta/{file_name}.yaml"),
    };

    let Ok(sidecar_safe) = SafePath::resolve(disk_safe.as_path(), &sidecar_rel) else {
        return (None, None, None);
    };
    let sc_path = sidecar_safe.as_path().to_path_buf();
    let Ok(sm) = std::fs::symlink_metadata(&sc_path) else {
        return (Some(sc_path), None, None);
    };
    if sm.file_type().is_symlink() {
        return (None, None, None);
    }
    let fp = SidecarFileFingerprint::from_metadata(&sm);
    let meta = parse_sidecar_file(&sc_path);
    (Some(sc_path), Some(fp), meta)
}

fn parse_sidecar_file(sidecar_path: &Path) -> Option<AssetSidecarMeta> {
    let file = std::fs::File::open(sidecar_path).ok()?;
    let mut buf = Vec::new();
    file.take((MAX_ASSET_SIDECAR_BYTES as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_ASSET_SIDECAR_BYTES {
        return None;
    }

    let text = String::from_utf8(buf).ok()?;
    let parsed: Value = serde_saphyr::from_str_with_options(&text, model_yaml_options()).ok()?;
    let obj = parsed.as_object()?;
    let nested_data = obj.get("data").and_then(Value::as_object);

    let lookup_str = |key: &str| -> Option<String> {
        obj.get(key)
            .and_then(Value::as_str)
            .or_else(|| nested_data.and_then(|d| d.get(key)).and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };

    let lookup_u32 = |key: &str| -> Option<u32> {
        obj.get(key)
            .and_then(Value::as_u64)
            .or_else(|| nested_data.and_then(|d| d.get(key)).and_then(Value::as_u64))
            .and_then(|n| u32::try_from(n).ok())
    };

    let focal_val = obj
        .get("focal_point")
        .or_else(|| nested_data.and_then(|d| d.get("focal_point")));

    let alt_val = obj
        .get("alt")
        .or_else(|| nested_data.and_then(|d| d.get("alt")));
    let alt = alt_val.and_then(parse_localized_text);

    Some(AssetSidecarMeta {
        alt,
        caption: lookup_str("caption"),
        width: lookup_u32("width"),
        height: lookup_u32("height"),
        mime_type: lookup_str("mime_type").or_else(|| lookup_str("mime")),
        focal_point: focal_val.and_then(parse_focal_point),
    })
}

fn parse_localized_text(val: &Value) -> Option<crate::media::LocalizedText> {
    match val {
        Value::String(s) => {
            if s.is_empty() {
                None
            } else {
                Some(crate::media::LocalizedText::Single(s.clone()))
            }
        }
        Value::Object(map) => {
            let mut out = IndexMap::with_capacity(map.len());
            for (k, v) in map {
                if let Some(s) = v.as_str()
                    && !s.is_empty()
                {
                    out.insert(k.clone(), s.to_owned());
                }
            }
            if out.is_empty() {
                None
            } else {
                Some(crate::media::LocalizedText::Localized(out))
            }
        }
        _ => None,
    }
}

fn parse_focal_point(val: &Value) -> Option<(f64, f64)> {
    match val {
        Value::Array(arr) if arr.len() == 2 => {
            let x = arr[0].as_f64()?;
            let y = arr[1].as_f64()?;
            if x.is_finite() && y.is_finite() {
                Some((x, y))
            } else {
                None
            }
        }
        Value::Object(map) => {
            let x = map.get("x").and_then(Value::as_f64)?;
            let y = map.get("y").and_then(Value::as_f64)?;
            if x.is_finite() && y.is_finite() {
                Some((x, y))
            } else {
                None
            }
        }
        Value::String(s) => {
            let parts: Vec<&str> = s.split(['-', ',']).collect();
            if parts.len() >= 2 {
                let x = parts[0].trim().parse::<f64>().ok()?;
                let y = parts[1].trim().parse::<f64>().ok()?;
                if x.is_finite() && y.is_finite() {
                    return Some((x, y));
                }
            }
            None
        }
        _ => None,
    }
}

fn infer_mime_from_extension(path: &Path) -> Option<String> {
    crate::media::infer_mime_from_extension(path).map(str::to_owned)
}

fn extract_string_array_config(config: &IndexMap<String, Value>, key: &str) -> Vec<String> {
    config
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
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

fn collect_entry_reading_text(
    body_plain: &str,
    fields: &IndexMap<String, AugmentedValue>,
) -> String {
    let mut parts = Vec::new();
    if !body_plain.trim().is_empty() {
        parts.push(body_plain.trim().to_owned());
    }

    for (key, val) in fields {
        if matches!(key.as_str(), "title" | "slug" | "excerpt") {
            continue;
        }
        collect_rich_plain_text(val, &mut parts);
    }

    if parts.is_empty() {
        for (key, val) in fields {
            if matches!(key.as_str(), "slug" | "id") {
                continue;
            }
            if let AugmentedValue::String(s) = val
                && !s.trim().is_empty()
            {
                parts.push(s.trim().to_owned());
            }
        }
    }

    markdown::normalize_whitespace(&parts.join(" "))
}

fn collect_rich_plain_text(val: &AugmentedValue, parts: &mut Vec<String>) {
    match val {
        AugmentedValue::Markdown(r) if !r.plain_text.is_empty() => parts.push(r.plain_text.clone()),
        AugmentedValue::Aesop(r) if !r.plain_text.is_empty() => parts.push(r.plain_text.clone()),
        AugmentedValue::Replicator(blocks) => {
            for block in blocks {
                for v in block.values.values() {
                    collect_block_plain_text(v, parts);
                }
            }
        }
        _ => {}
    }
}

fn collect_block_plain_text(val: &AugmentedValue, parts: &mut Vec<String>) {
    match val {
        AugmentedValue::String(s) if !s.trim().is_empty() => parts.push(s.trim().to_owned()),
        AugmentedValue::Markdown(r) if !r.plain_text.is_empty() => parts.push(r.plain_text.clone()),
        AugmentedValue::Aesop(r) if !r.plain_text.is_empty() => parts.push(r.plain_text.clone()),
        AugmentedValue::Replicator(blocks) => {
            for block in blocks {
                for v in block.values.values() {
                    collect_block_plain_text(v, parts);
                }
            }
        }
        AugmentedValue::List(items) => {
            for item in items {
                collect_block_plain_text(item, parts);
            }
        }
        AugmentedValue::Map(map) => {
            for v in map.values() {
                collect_block_plain_text(v, parts);
            }
        }
        _ => {}
    }
}

/// Builds a UTF-8-safe, word-boundary plain-text excerpt truncated to at most `max_chars` + `"..."`.
fn build_excerpt(text: &str, max_chars: usize) -> String {
    let normalized = markdown::normalize_whitespace(text);
    if normalized.chars().count() <= max_chars {
        return normalized;
    }

    let prefix: String = normalized.chars().take(max_chars).collect();
    let trimmed = match prefix.rfind(char::is_whitespace) {
        Some(idx) if idx > 0 => prefix[..idx].trim_end(),
        _ => prefix.trim_end(),
    };
    let clean = trimmed.trim_end_matches([',', ';', ':']);
    format!("{clean}...")
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use crate::config::{SiteConfig, StokeConfig};

    use super::*;

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn multi_site_config() -> StokeConfig {
        StokeConfig {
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
                    name: "French".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
            ],
            ..StokeConfig::default()
        }
    }

    #[tokio::test]
    async fn terminates_cyclic_relations_hydrates_diamond_dag_and_enforces_max_depth() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        write_file(
            root,
            "blueprints/collections/nodes/node.yaml",
            r#"handle: node
namespace: collections/nodes
title: Node
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: related
        display: Related
        type: entries
        config:
          collections: ["nodes"]
"#,
        );

        write_file(
            root,
            "content/collections/nodes/collection.yaml",
            "title: Nodes\nroute: /nodes/{slug}\ndefault_blueprint: collections/nodes/node\n",
        );

        // Cycle: cyc-a <-> cyc-b
        write_file(
            root,
            "content/collections/nodes/cyc-a.md",
            "---\nid: cyc-a\ntitle: Cycle A\nslug: cyc-a\nstatus: published\nrelated:\n  - cyc-b\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/cyc-b.md",
            "---\nid: cyc-b\ntitle: Cycle B\nslug: cyc-b\nstatus: published\nrelated:\n  - cyc-a\n---\n",
        );

        // Diamond DAG: d-a -> [d-b, d-c], d-b -> [d-d], d-c -> [d-d]
        write_file(
            root,
            "content/collections/nodes/d-a.md",
            "---\nid: d-a\ntitle: Diamond A\nslug: d-a\nstatus: published\nrelated:\n  - d-b\n  - d-c\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/d-b.md",
            "---\nid: d-b\ntitle: Diamond B\nslug: d-b\nstatus: published\nrelated:\n  - d-d\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/d-c.md",
            "---\nid: d-c\ntitle: Diamond C\nslug: d-c\nstatus: published\nrelated:\n  - d-d\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/d-d.md",
            "---\nid: d-d\ntitle: Diamond D\nslug: d-d\nstatus: published\nrelated: []\n---\n",
        );

        // Deep chain: c0 -> c1 -> c2 -> c3 -> c4 (tests max_depth = 3 cutoff)
        write_file(
            root,
            "content/collections/nodes/c0.md",
            "---\nid: c0\ntitle: Chain 0\nslug: c0\nstatus: published\nrelated:\n  - c1\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/c1.md",
            "---\nid: c1\ntitle: Chain 1\nslug: c1\nstatus: published\nrelated:\n  - c2\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/c2.md",
            "---\nid: c2\ntitle: Chain 2\nslug: c2\nstatus: published\nrelated:\n  - c3\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/c3.md",
            "---\nid: c3\ntitle: Chain 3\nslug: c3\nstatus: published\nrelated:\n  - c4\n---\n",
        );
        write_file(
            root,
            "content/collections/nodes/c4.md",
            "---\nid: c4\ntitle: Chain 4\nslug: c4\nstatus: published\nrelated: []\n---\n",
        );

        let graph = ContentGraph::build(root, StokeConfig::default())
            .await
            .unwrap();
        let augmenter = Augmenter::new(&graph);

        // 1. A <-> B cycle terminates with EntrySummary(truncated = true)
        let aug_a = augmenter.augment(graph.entry("cyc-a").unwrap());
        let AugmentedValue::List(a_rel) = aug_a.fields.get("related").unwrap() else {
            panic!("expected related list");
        };
        let AugmentedValue::Entry(aug_b) = &a_rel[0] else {
            panic!("expected hydrated cyc-b");
        };
        assert_eq!(aug_b.id, "cyc-b");
        let AugmentedValue::List(b_rel) = aug_b.fields.get("related").unwrap() else {
            panic!("expected cyc-b related list");
        };
        match &b_rel[0] {
            AugmentedValue::EntrySummary(summary) => {
                assert_eq!(summary.id, "cyc-a");
                assert!(summary.truncated);
                assert_eq!(summary.title.as_deref(), Some("Cycle A"));
            }
            other => panic!("expected truncated EntrySummary for cycle, got {other:?}"),
        }

        // 2. Diamond DAG hydrates D fully under BOTH B and C
        let aug_da = augmenter.augment(graph.entry("d-a").unwrap());
        let AugmentedValue::List(da_rel) = aug_da.fields.get("related").unwrap() else {
            panic!("expected list");
        };
        assert_eq!(da_rel.len(), 2);
        for branch in da_rel {
            let AugmentedValue::Entry(branch_entry) = branch else {
                panic!("expected hydrated branch entry");
            };
            let AugmentedValue::List(branch_rel) = branch_entry.fields.get("related").unwrap()
            else {
                panic!("expected branch related list");
            };
            match &branch_rel[0] {
                AugmentedValue::Entry(leaf_d) => assert_eq!(leaf_d.id, "d-d"),
                other => panic!("expected fully hydrated diamond leaf D, got {other:?}"),
            }
        }

        // 3. Max depth = 3 cutoff: c0 (0) -> c1 (1) -> c2 (2) -> c3 (3) -> c4 truncated!
        let aug_c0 = augmenter.augment(graph.entry("c0").unwrap());
        let AugmentedValue::List(r0) = aug_c0.fields.get("related").unwrap() else {
            panic!();
        };
        let AugmentedValue::Entry(c1) = &r0[0] else {
            panic!();
        };
        let AugmentedValue::List(r1) = c1.fields.get("related").unwrap() else {
            panic!();
        };
        let AugmentedValue::Entry(c2) = &r1[0] else {
            panic!();
        };
        let AugmentedValue::List(r2) = c2.fields.get("related").unwrap() else {
            panic!();
        };
        let AugmentedValue::Entry(c3) = &r2[0] else {
            panic!();
        };
        let AugmentedValue::List(r3) = c3.fields.get("related").unwrap() else {
            panic!();
        };
        match &r3[0] {
            AugmentedValue::EntrySummary(summary) => {
                assert_eq!(summary.id, "c4");
                assert!(summary.truncated);
            }
            other => panic!("expected truncated EntrySummary at depth 3 cutoff, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn augments_markdown_aesop_replicator_assets_terms_links_reading_time_and_multisite() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        write_file(
            root,
            "blocks/callout.yaml",
            r#"handle: callout
namespace: blocks
title: Callout
sections:
  main:
    display: Main
    fields:
      - handle: tone
        display: Tone
        type: text
      - handle: body
        display: Body
        type: markdown
"#,
        );

        write_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
      - handle: intro_md
        display: Intro
        type: markdown
        localizable: false
      - handle: content
        display: Content
        type: aesop
        localizable: false
        config:
          sets: ["callout"]
      - handle: blocks
        display: Blocks
        type: replicator
        localizable: false
        config:
          blocks: ["callout"]
      - handle: cover
        display: Cover
        type: asset
        localizable: false
        config:
          disk: public
      - handle: tags
        display: Tags
        type: terms
        localizable: false
        config:
          taxonomies: ["tags"]
      - handle: cta
        display: CTA
        type: link
        localizable: false
"#,
        );

        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\ntaxonomies:\n  - tags\nsites:\n  - en\n  - fr\n",
        );

        write_file(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            root,
            "content/taxonomies/tags/rust.yaml",
            "id: term-rust\ntitle: Rust\n",
        );

        // Asset + sidecar `.meta/cover.jpg.yaml`
        write_file(
            root,
            "storage/app/public/assets/heroes/cover.jpg",
            "fake-jpg-bytes",
        );
        write_file(
            root,
            "storage/app/public/assets/heroes/.meta/cover.jpg.yaml",
            r#"alt: Stoke mountain banner
caption: Captured at dawn
width: 1920
height: 1080
mime_type: image/jpeg
focal_point:
  x: 0.4
  y: 0.6
"#,
        );

        write_file(
            root,
            "content/collections/articles/target.md",
            "---\nid: target-entry\ntitle: Target Page\nslug: target\nstatus: published\n---\nTarget.\n",
        );

        // Generate 250-word body so reading_time_minutes == 2
        let words_250 = std::iter::repeat_n("stoke", 250).collect::<Vec<_>>().join(" ");
        let origin_md = format!(
            r#"---
id: art-origin
title: Origin Article
slug: origin-article
status: published
intro_md: "Intro with **markdown** and <script>evil()</script>."
content:
  - kind: prose
    node:
      type: doc
      content:
        - type: paragraph
          content:
            - type: text
              text: "Aesop prose paragraph."
  - kind: set
    id: set-enabled
    type: callout
    enabled: true
    values:
      tone: tip
      body: "Enabled **tip** body."
  - kind: set
    id: set-disabled
    type: callout
    enabled: false
    values:
      tone: warning
      body: "HIDDEN DISABLED SET"
blocks:
  - id: blk-1
    type: callout
    enabled: true
    tone: info
    body: "Enabled replicator block."
  - id: blk-2
    type: callout
    enabled: false
    tone: danger
    body: "HIDDEN REPLICATOR BLOCK"
cover: heroes/cover.jpg
tags:
  - rust
cta:
  kind: entry
  entry_id: target-entry
  label: Read Target
  new_tab: true
---
# Main Title

## Sub Section

{words_250}
"#
        );
        write_file(root, "content/collections/articles/origin-article.md", &origin_md);

        // French localized entry inherits all non-localizable fields + body_markdown from `art-origin`!
        write_file(
            root,
            "content/collections/articles/fr/origin-article-fr.md",
            r#"---
id: art-fr
origin_id: art-origin
title: Article Origine
slug: origin-article-fr
status: published
---
"#,
        );

        let graph = ContentGraph::build(root, multi_site_config()).await.unwrap();
        let augmenter = Augmenter::new(&graph);

        let aug_fr = augmenter.augment(graph.entry("art-fr").unwrap());
        assert_eq!(aug_fr.title.as_deref(), Some("Article Origine"));

        // Body HTML & TOC inherited from origin!
        let body_html = aug_fr.body_html.as_deref().unwrap();
        assert!(body_html.contains("<h1 id=\"main-title\">Main Title</h1>"));
        assert!(body_html.contains("<h2 id=\"sub-section\">Sub Section</h2>"));
        assert_eq!(aug_fr.toc.len(), 2);
        assert!(aug_fr.word_count >= 250);
        assert_eq!(aug_fr.reading_time_minutes, aug_fr.word_count.div_ceil(200));
        assert!(aug_fr.excerpt.ends_with("..."));
        assert!(aug_fr.excerpt.chars().count() <= DEFAULT_EXCERPT_MAX_CHARS + 3);

        // Markdown field sanitized & inherited
        match aug_fr.fields.get("intro_md").unwrap() {
            AugmentedValue::Markdown(rendered) => {
                assert!(rendered.html.contains("<strong>markdown</strong>"));
                assert!(!rendered.html.contains("<script"));
            }
            other => panic!("expected Markdown, got {other:?}"),
        }

        // Aesop rendered prose + enabled set only (disabled set skipped)
        match aug_fr.fields.get("content").unwrap() {
            AugmentedValue::Aesop(aesop) => {
                assert!(aesop.html.contains("<p>Aesop prose paragraph.</p>"));
                assert_eq!(aesop.blocks.len(), 1);
                assert_eq!(aesop.blocks[0].id, "set-enabled");
                assert!(!aesop.plain_text.contains("HIDDEN DISABLED SET"));
                match aesop.blocks[0].values.get("body").unwrap() {
                    AugmentedValue::Markdown(m) => assert!(m.html.contains("<strong>tip</strong>")),
                    other => panic!("expected augmented markdown inside aesop set, got {other:?}"),
                }
            }
            other => panic!("expected Aesop, got {other:?}"),
        }

        // Replicator skips disabled block
        match aug_fr.fields.get("blocks").unwrap() {
            AugmentedValue::Replicator(blocks) => {
                assert_eq!(blocks.len(), 1);
                assert_eq!(blocks[0].id, "blk-1");
            }
            other => panic!("expected Replicator, got {other:?}"),
        }

        // AssetRef populated from sidecar `.meta/cover.jpg.yaml`
        match aug_fr.fields.get("cover").unwrap() {
            AugmentedValue::Asset(asset) => {
                assert_eq!(asset.disk, "public");
                assert_eq!(asset.path, "heroes/cover.jpg");
                assert_eq!(asset.url, "/assets/heroes/cover.jpg");
                assert_eq!(asset.alt.as_deref(), Some("Stoke mountain banner"));
                assert_eq!(asset.caption.as_deref(), Some("Captured at dawn"));
                assert_eq!(asset.width, Some(1920));
                assert_eq!(asset.height, Some(1080));
                assert_eq!(asset.mime_type.as_deref(), Some("image/jpeg"));
                assert_eq!(asset.focal_point, Some((0.4, 0.6)));
            }
            other => panic!("expected Asset, got {other:?}"),
        }

        // Terms hydrated into `Term`
        match aug_fr.fields.get("tags").unwrap() {
            AugmentedValue::List(terms) => {
                assert_eq!(terms.len(), 1);
                match &terms[0] {
                    AugmentedValue::Term(t) => {
                        assert_eq!(t.id, "term-rust");
                        assert_eq!(t.slug, "rust");
                        assert_eq!(t.title, "Rust");
                    }
                    other => panic!("expected hydrated Term, got {other:?}"),
                }
            }
            other => panic!("expected List of Terms, got {other:?}"),
        }

        // Link entry URI resolved
        match aug_fr.fields.get("cta").unwrap() {
            AugmentedValue::Link(link) => {
                assert_eq!(link.kind, "entry");
                assert_eq!(link.url.as_deref(), Some("/articles/target"));
                assert_eq!(link.label.as_deref(), Some("Read Target"));
                assert!(link.new_tab);
            }
            other => panic!("expected Link, got {other:?}"),
        }

        // Unsafe path traversal in asset resolution never reads outside disk root,
        // never leaks raw `..` into `AssetRef.url`, and never panics.
        for malicious in [
            "../../etc/passwd",
            "/etc/passwd",
            "heroes/../../../etc/passwd",
            "heroes\\..\\secret.png",
            "heroes/bad\0name.png",
            "heroes/bad\nname.png",
            "C:/Windows/win.ini",
        ] {
            let unsafe_asset = augmenter.resolve_asset("public", malicious);
            assert!(
                !unsafe_asset.url.contains(".."),
                "AssetRef.url must never contain '..' for {malicious:?}, got {:?}",
                unsafe_asset.url
            );
            assert_eq!(
                unsafe_asset.url, "",
                "unsafe asset path {malicious:?} must produce empty url"
            );
            assert_eq!(unsafe_asset.path, "");
            assert!(unsafe_asset.alt.is_none());
            assert!(unsafe_asset.width.is_none());
        }
    }

    #[tokio::test]
    async fn resolve_asset_emits_url_when_disk_root_missing_and_rejects_escaping_disk_root() {
        use crate::config::DiskSettings;

        let dir = TempDir::new().unwrap();
        let root = dir.path();

        // Workspace has NO `storage/app/public/assets` directory yet, plus an escaping disk root.
        let mut config = StokeConfig::default();
        config.storage.disks.insert(
            "escaping".to_owned(),
            DiskSettings {
                driver: "local".to_owned(),
                root: Some("../outside-assets".to_owned()),
                url: Some("/escaping".to_owned()),
                ..DiskSettings::default()
            },
        );

        assert!(!root.join("storage/app/public/assets").exists());

        let graph = ContentGraph::build(root, config).await.unwrap();
        let augmenter = Augmenter::new(&graph);

        // (a) Valid asset under non-existent local disk root still resolves path, url, and mime_type.
        let asset = augmenter.resolve_asset("public", "heroes/banner.webp");
        assert_eq!(asset.disk, "public");
        assert_eq!(asset.path, "heroes/banner.webp");
        assert_eq!(asset.url, "/assets/heroes/banner.webp");
        assert_eq!(asset.mime_type.as_deref(), Some("image/webp"));
        assert!(asset.alt.is_none());

        // (b) Configured local disk root containing `..` returns an empty AssetRef.
        let escaped = augmenter.resolve_asset("escaping", "heroes/banner.webp");
        assert_eq!(escaped.disk, "escaping");
        assert_eq!(escaped.path, "");
        assert_eq!(escaped.url, "");
        assert!(escaped.mime_type.is_none());
        assert!(escaped.alt.is_none());
    }

    #[tokio::test]
    async fn resolve_asset_for_site_resolves_localized_alt_map_along_fallback_chain() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        let img_path = root.join("storage/app/public/assets/heroes/cover.jpg");
        fs::create_dir_all(img_path.parent().unwrap()).unwrap();
        fs::write(&img_path, "fake-jpg-bytes").unwrap();

        let meta_path = root.join("storage/app/public/assets/heroes/.meta/cover.jpg.yaml");
        fs::create_dir_all(meta_path.parent().unwrap()).unwrap();
        fs::write(
            &meta_path,
            "alt:\n  en: Sunrise over the harbor\n  fr: Lever de soleil sur le port\nmime_type: image/jpeg\nbytes: 14\n",
        )
        .unwrap();

        let graph = ContentGraph::build(root, multi_site_config()).await.unwrap();
        let augmenter = Augmenter::new(&graph);

        let en = augmenter.resolve_asset_for_site("public", "heroes/cover.jpg", Some("en"));
        assert_eq!(en.alt.as_deref(), Some("Sunrise over the harbor"));

        let fr = augmenter.resolve_asset_for_site("public", "heroes/cover.jpg", Some("fr"));
        assert_eq!(fr.alt.as_deref(), Some("Lever de soleil sur le port"));

        // Default site fallback when site is None
        let def = augmenter.resolve_asset("public", "heroes/cover.jpg");
        assert_eq!(def.alt.as_deref(), Some("Sunrise over the harbor"));
    }

    #[tokio::test]
    async fn related_entries_and_links_resolve_to_localized_versions_with_origin_fallback() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        let config = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "el".to_owned(),
                    name: "Greek".to_owned(),
                    locale: "el".to_owned(),
                    og_locale: None,
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    og_locale: None,
                    url_prefix: "/en".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "en_gb".to_owned(),
                    name: "British English".to_owned(),
                    locale: "en-GB".to_owned(),
                    og_locale: None,
                    url_prefix: "/en-gb".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        write_file(
            root,
            "blueprints/collections/home/home.yaml",
            r#"handle: home
namespace: collections/home
title: Home
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        localizable: true
      - handle: games
        display: Games
        type: entries
        localizable: false
        config:
          collections: ["games"]
      - handle: spotlight
        display: Spotlight
        type: link
        localizable: false
        config:
          collections: ["games"]
"#,
        );
        write_file(
            root,
            "blueprints/collections/games/game.yaml",
            r#"handle: game
namespace: collections/games
title: Game
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        localizable: true
"#,
        );
        write_file(
            root,
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\ndefault_blueprint: collections/home/home\nsites:\n  - el\n  - en\n  - en_gb\n",
        );
        write_file(
            root,
            "content/collections/games/collection.yaml",
            "title: Games\nroute: /games/{slug}\ndefault_blueprint: collections/games/game\nsites:\n  - el\n  - en\n  - en_gb\n",
        );

        // Games on default site (el)
        write_file(
            root,
            "content/collections/games/el/skaki.md",
            "---\nid: game-1-el\ntitle: Σκάκι\nslug: skaki\nstatus: published\n---\n",
        );
        write_file(
            root,
            "content/collections/games/el/tavli.md",
            "---\nid: game-2-el\ntitle: Τάβλι\nslug: tavli\nstatus: published\n---\n",
        );
        write_file(
            root,
            "content/collections/games/el/dama.md",
            "---\nid: game-3-el\ntitle: Ντάμα\nslug: dama\nstatus: published\n---\n",
        );

        // English translations: game-1 is published, game-2 has no English version, game-3 is draft
        write_file(
            root,
            "content/collections/games/en/chess.md",
            "---\nid: game-1-en\norigin_id: game-1-el\ntitle: Chess\nslug: chess\nstatus: published\n---\n",
        );
        write_file(
            root,
            "content/collections/games/en/checkers.md",
            "---\nid: game-3-en\norigin_id: game-3-el\ntitle: Checkers Draft\nslug: checkers\nstatus: draft\n---\n",
        );

        // Home entries: `games` & `spotlight` are NOT localizable so `/en` & `/en-gb` inherit the Greek IDs
        write_file(
            root,
            "content/collections/home/el/home.md",
            "---\nid: home-el\ntitle: Αρχική\nslug: home\nstatus: published\ngames:\n  - game-1-el\n  - game-2-el\n  - game-3-el\nspotlight:\n  kind: entry\n  entry_id: game-1-el\n  label: Featured\n---\n",
        );
        write_file(
            root,
            "content/collections/home/en/home.md",
            "---\nid: home-en\norigin_id: home-el\ntitle: Home\nslug: home\nstatus: published\n---\n",
        );
        write_file(
            root,
            "content/collections/home/en_gb/home.md",
            "---\nid: home-en-gb\norigin_id: home-el\ntitle: Home UK\nslug: home\nstatus: published\n---\n",
        );

        let graph = ContentGraph::build(root, config).await.unwrap();
        let now = Utc::now();

        // 1. Public augmenter (`with_published_as_of`): skips draft `game-3-en` and falls back to `game-3-el`.
        let pub_aug = Augmenter::new(&graph).with_published_as_of(now);
        let en_home = pub_aug.augment(graph.entry("home-en").unwrap());
        let AugmentedValue::List(games) = en_home.fields.get("games").unwrap() else {
            panic!("expected hydrated games list");
        };
        assert_eq!(games.len(), 3);
        let ids: Vec<(&str, &str, Option<&str>)> = games
            .iter()
            .map(|v| match v {
                AugmentedValue::Entry(e) => (e.id.as_str(), e.site.as_str(), e.uri.as_deref()),
                other => panic!("expected AugmentedValue::Entry, got {other:?}"),
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                ("game-1-en", "en", Some("/en/games/chess")),
                ("game-2-el", "el", Some("/games/tavli")),
                ("game-3-el", "el", Some("/games/dama")),
            ]
        );

        // Link field resolves to English version's URI & ID as well.
        match en_home.fields.get("spotlight").unwrap() {
            AugmentedValue::Link(link) => {
                assert_eq!(link.entry_id.as_deref(), Some("game-1-en"));
                assert_eq!(link.url.as_deref(), Some("/en/games/chess"));
            }
            other => panic!("expected Link, got {other:?}"),
        }

        // 2. Unfiltered augmenter (preview): resolves `game-3-en` even while draft.
        let preview_aug = Augmenter::new(&graph);
        let en_home_preview = preview_aug.augment(graph.entry("home-en").unwrap());
        let AugmentedValue::List(preview_games) = en_home_preview.fields.get("games").unwrap()
        else {
            panic!("expected hydrated games list");
        };
        let preview_ids: Vec<&str> = preview_games
            .iter()
            .map(|v| match v {
                AugmentedValue::Entry(e) => e.id.as_str(),
                other => panic!("expected Entry, got {other:?}"),
            })
            .collect();
        assert_eq!(preview_ids, vec!["game-1-en", "game-2-el", "game-3-en"]);

        // 3. Multi-hop site fallback chain (`en_gb -> en`): inherits `game-1-en` from `en`,
        //    and falls back to original `game-2-el` when neither `en_gb` nor `en` has a version.
        let gb_home = pub_aug.augment(graph.entry("home-en-gb").unwrap());
        let AugmentedValue::List(gb_games) = gb_home.fields.get("games").unwrap() else {
            panic!("expected hydrated games list");
        };
        let gb_ids: Vec<&str> = gb_games
            .iter()
            .map(|v| match v {
                AugmentedValue::Entry(e) => e.id.as_str(),
                other => panic!("expected Entry, got {other:?}"),
            })
            .collect();
        assert_eq!(gb_ids, vec!["game-1-en", "game-2-el", "game-3-el"]);
    }

    #[cfg(unix)]
    #[test]
    fn local_asset_sidecar_cache_caches_missing_meta_and_blocks_disk_root_symlink_swap() {
        use std::os::unix::fs::symlink;

        invalidate_local_asset_sidecar_cache();
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let disk_dir = workspace.path().join("public/assets");
        std::fs::create_dir_all(&disk_dir).unwrap();
        std::fs::write(disk_dir.join("hero.jpg"), b"img-bytes").unwrap();
        std::fs::write(outside.path().join("hero.jpg"), b"secret-bytes").unwrap();

        // First lookup populates cache with negative sidecar entry (no `.meta/` dir yet).
        assert!(matches!(
            resolve_cached_local_asset_sidecar(workspace.path(), "public/assets", "hero.jpg"),
            LocalAssetLookup::Ok(None)
        ));
        // Second lookup hits negative cache cleanly without failing on missing `.meta/`.
        assert!(matches!(
            resolve_cached_local_asset_sidecar(workspace.path(), "public/assets", "hero.jpg"),
            LocalAssetLookup::Ok(None)
        ));

        // Swap `public/assets` (`disk_root`) for a symlink escaping outside `workspace`.
        std::fs::remove_dir_all(&disk_dir).unwrap();
        symlink(outside.path(), &disk_dir).unwrap();

        assert!(
            matches!(
                resolve_cached_local_asset_sidecar(workspace.path(), "public/assets", "hero.jpg"),
                LocalAssetLookup::InvalidPath
            ),
            "symlink swap on disk_root must be rejected even with a warm sidecar cache entry"
        );
    }
}
