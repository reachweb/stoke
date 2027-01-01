//! Immutable in-memory `ContentGraph` snapshot, secondary indexes, backlinks,
//! multi-site `origin_id` field resolution, and full-project validation.

mod taxonomy_refs;

pub use taxonomy_refs::{GlobalTermRef, TaxonomyDeleteBlockers, TaxonomyFieldRef, TermHolderKind};

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use serde_json::Value;

use crate::config::StokeConfig;
use crate::fs::SafePath;
use crate::loader::{ContentLoader, FilesystemLoader};
use crate::models::{
    CollectionConfig, CollectionTree, Entry, FormConfig, GlobalSet, MAX_FORMS, ModelError, NavTree,
    TaxonomyConfig, Term, TreeNodeMeta, model_yaml_options,
};
use crate::parallel::map_in_parallel;
use crate::schema::{
    AesopNode, Blueprint, BlueprintError, BlueprintFieldEntry, BlueprintRegistry, CoercionError,
    CoercionOptions, ConditionContext, EntryStatus, FieldCoercionSpec, FieldDefinition, FieldType,
    FieldValue, Fieldset, MAX_NESTING_DEPTH, ResolvedField, ValidationRule, coerce_map_with_specs,
};
use crate::store::StoreError;
use crate::validation::diagnostic::unknown_field_error;
use crate::validation::{
    AssetInfo, DiagnosticCategory, DiagnosticSeverity, ReferentialLookup, ValidationContext,
    ValidationDiagnostic, join_field_path, summarize_field_value, truncate_actual, validate_data,
    validate_value,
};

/// Maximum `origin_id` inheritance chain depth (R1.1 §1.3).
pub const MAX_LINEAGE_HOPS: usize = 16;

/// Maximum raw byte size read from an asset `.meta/<file>.yaml` sidecar.
const MAX_ASSET_SIDECAR_BYTES: usize = 64 * 1024;

static NEXT_GRAPH_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Unique per-instance identifier for [`ContentGraph`]. Cloning a graph assigns a fresh ID so
/// derived snapshots (for example `--base-url` clones in `StaticExporter`) never collide in
/// generation-keyed caches.
#[derive(Debug, PartialEq, Eq, Hash)]
struct GraphInstanceId(u64);

impl GraphInstanceId {
    fn next() -> Self {
        Self(NEXT_GRAPH_INSTANCE_ID.fetch_add(1, Ordering::Relaxed))
    }
}

impl Clone for GraphInstanceId {
    fn clone(&self) -> Self {
        Self::next()
    }
}

/// Immutable in-memory snapshot of the entire flat-file CMS repository.
///
/// Readers grab an `Arc<ContentGraph>` with zero locks via `ArcSwap` in [`crate::store::ContentStore`].
#[derive(Debug, Clone)]
pub struct ContentGraph {
    /// Monotonically increasing snapshot generation counter.
    pub generation: u64,
    /// Unique identifier for this `ContentGraph` instance (distinct across clones & test graphs).
    instance_id: GraphInstanceId,
    /// Workspace root directory on disk.
    pub root: PathBuf,
    /// Active CMS configuration snapshot.
    pub config: Arc<StokeConfig>,
    /// Loaded blueprints keyed by `blueprint.key()` (e.g. `"collections/articles/article"`).
    pub blueprints: HashMap<String, Arc<Blueprint>>,
    /// Loaded reusable fieldsets keyed by handle (e.g. `"seo"`).
    pub fieldsets: HashMap<String, Arc<Fieldset>>,
    /// Loaded global reusable blocks keyed by handle (e.g. `"hero"`).
    pub blocks: HashMap<String, Arc<Blueprint>>,
    /// Loaded collection configurations keyed by collection handle.
    pub collections: HashMap<String, Arc<CollectionConfig>>,
    /// Loaded taxonomy configurations keyed by taxonomy handle.
    pub taxonomies: HashMap<String, Arc<TaxonomyConfig>>,
    /// Loaded form configurations (`content/forms/{handle}.yaml`) in deterministic sorted handle order.
    pub forms: IndexMap<String, Arc<FormConfig>>,
    /// BLAKE3 ETags of loaded form configuration YAML files keyed by form handle.
    pub form_etags: HashMap<String, String>,
    /// All loaded entries keyed by unique `entry.id`.
    pub entries_by_id: HashMap<String, Arc<Entry>>,
    /// Secondary URI index mapping `(site, normalized_uri) -> entry_id`.
    pub entries_by_uri: HashMap<(String, String), String>,
    /// Secondary collection index mapping `collection_handle -> deterministically sorted entry IDs`.
    pub entries_by_collection: HashMap<String, Vec<String>>,
    /// Secondary translation-cluster index mapping `(collection, lineage_root_id) -> deterministically sorted entry IDs`.
    entries_by_lineage_root: HashMap<(String, String), Vec<String>>,
    /// All loaded taxonomy terms keyed by unique `term.id`.
    pub terms_by_id: HashMap<String, Arc<Term>>,
    /// Loaded global sets keyed by `(site, handle)`.
    pub globals: HashMap<(String, String), Arc<GlobalSet>>,
    /// Loaded navigation trees keyed by `(site, handle)`.
    pub navigations: HashMap<(String, String), Arc<NavTree>>,
    /// Loaded structured collection trees keyed by `(site, collection)`.
    pub trees: HashMap<(String, String), Arc<CollectionTree>>,
    /// O(1) hierarchy metadata (`parent_id`, `depth`, `order`, `resolved_uri`) keyed by `entry_id`.
    pub tree_meta_by_entry_id: HashMap<String, TreeNodeMeta>,
    /// Reverse reference index mapping `target_id -> set of referencing entry IDs`.
    pub backlinks: HashMap<String, HashSet<String>>,
    /// All validation, coercion, tree, URI collision, and lineage diagnostics for this snapshot.
    pub validation_issues: Vec<ValidationDiagnostic>,
    /// Pre-resolved blueprint and block fields keyed by canonical `blueprint.key()`.
    pub(crate) resolved_blueprints: HashMap<String, Arc<Vec<ResolvedField>>>,
    /// O(1) field-handle -> index lookup table per resolved blueprint/block key.
    resolved_field_indexes: HashMap<String, HashMap<String, usize>>,
    /// Pre-sorted `published_at` timestamps for `Published` entries (for O(log K) next-expiry checks).
    scheduled_publish_timestamps: Vec<DateTime<Utc>>,
    /// Case-insensitive POSIX `source_path` -> owning entry IDs for O(1) collision checks on saves.
    entries_by_source_path_lower: HashMap<String, Vec<String>>,
    /// Secondary slug index mapping `(site, collection, slug) -> deterministically smallest entry ID`.
    entries_by_slug: HashMap<(String, String, String), String>,
    /// Secondary slug index mapping `(site, slug) -> deterministically smallest entry ID`.
    entries_by_site_slug: HashMap<(String, String), String>,
    /// Secondary term slug index mapping `(site, taxonomy, slug) -> deterministically smallest term ID`.
    terms_by_slug: HashMap<(String, String, String), String>,
    /// Secondary term slug index mapping `(site, slug) -> deterministically smallest term ID`.
    terms_by_site_slug: HashMap<(String, String), String>,
    /// `(collection, field_handle)` pairs covered by `unique_field_index`.
    indexed_unique_fields: HashSet<(String, String)>,
    /// Pre-computed uniqueness index mapping `(collection, site, field_handle) -> (value -> owners)`.
    unique_field_index: HashMap<(String, String, String), HashMap<UniqueValueKey, UniqueOwners>>,
    /// Persisted `duplicate_entry_id` diagnostics merged into `validation_issues` across rebuilds.
    pub(crate) duplicate_id_issues: Vec<ValidationDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum UniqueValueKey {
    Null,
    Bool(bool),
    Integer(i64),
    FloatBits(u64),
    Date(chrono::NaiveDate),
    DateTime(chrono::DateTime<chrono::Utc>),
    String(String),
    List(Vec<UniqueValueKey>),
    Map(Vec<(String, UniqueValueKey)>),
    Aesop(String),
    Replicator(String),
}

impl UniqueValueKey {
    fn from_field_value(val: &FieldValue) -> Self {
        match val {
            FieldValue::Null => Self::Null,
            FieldValue::Bool(b) => Self::Bool(*b),
            FieldValue::Integer(i) => Self::Integer(*i),
            FieldValue::Float(f) => {
                let normalized = if *f == 0.0 { 0.0_f64 } else { *f };
                Self::FloatBits(normalized.to_bits())
            }
            FieldValue::Date(d) => Self::Date(*d),
            FieldValue::DateTime(dt) => Self::DateTime(*dt),
            FieldValue::String(s) => Self::String(s.clone()),
            FieldValue::List(items) => {
                Self::List(items.iter().map(Self::from_field_value).collect())
            }
            FieldValue::Map(map) => {
                let mut pairs: Vec<(String, Self)> = map
                    .iter()
                    .map(|(k, v)| (k.clone(), Self::from_field_value(v)))
                    .collect();
                pairs.sort_by(|(a, _), (b, _)| a.cmp(b));
                Self::Map(pairs)
            }
            FieldValue::Aesop(nodes) => {
                Self::Aesop(serde_json::to_string(nodes).unwrap_or_default())
            }
            FieldValue::Replicator(blocks) => {
                Self::Replicator(serde_json::to_string(blocks).unwrap_or_default())
            }
        }
    }
}

#[derive(Debug, Clone)]
struct UniqueOwners {
    first: String,
    second: Option<String>,
}

impl UniqueOwners {
    fn new(id: String) -> Self {
        Self {
            first: id,
            second: None,
        }
    }

    fn record(&mut self, id: &str) {
        if self.first == id {
            return;
        }
        if self.second.is_none() {
            self.second = Some(id.to_owned());
        }
    }

    fn find_other(&self, exclude_entry_id: Option<&str>) -> Option<String> {
        if exclude_entry_id != Some(self.first.as_str()) {
            return Some(self.first.clone());
        }
        self.second.clone()
    }
}

struct CachedCoercionPlan {
    specs: IndexMap<String, FieldCoercionSpec>,
    schema_errors: Vec<CoercionError>,
}

impl ContentGraph {
    /// Builds a complete [`ContentGraph`] from disk using [`FilesystemLoader`].
    pub async fn build(root: impl AsRef<Path>, config: StokeConfig) -> Result<Self, StoreError> {
        let loader = FilesystemLoader::from_config(root.as_ref(), &config);
        Self::build_with_loader(root, config, &loader).await
    }

    /// Builds a complete [`ContentGraph`] from disk using a custom [`ContentLoader`].
    pub async fn build_with_loader(
        root: impl AsRef<Path>,
        config: StokeConfig,
        loader: &dyn ContentLoader,
    ) -> Result<Self, StoreError> {
        config.validate()?;
        let root_path = root.as_ref().to_path_buf();

        // 1. Load Blueprints, Fieldsets, Global Blocks, and Collection configs off the async runtime.
        let phase1_root = root_path.clone();
        let (registry, collections) = run_blocking(move || {
            let registry = BlueprintRegistry::load_from_disk(&phase1_root)?;
            let collections = load_collections_from_disk(&phase1_root)?;
            Ok((registry, collections))
        })
        .await?;

        // 2. Load entries via `loader`, recording diagnostics instead of silently overwriting duplicate IDs.
        let mut collection_handles: Vec<&String> = collections.keys().collect();
        collection_handles.sort();

        let mut entries_by_id: HashMap<String, Arc<Entry>> = HashMap::new();
        let mut duplicate_id_issues: Vec<ValidationDiagnostic> = Vec::new();
        for handle in collection_handles {
            let cfg = &collections[handle];
            let loaded_entries = loader.load_collection(cfg).await?;
            for entry in loaded_entries {
                if let Some(existing) = entries_by_id.get(&entry.id) {
                    let duplicate_file = posix_path(&entry.source_path);
                    let existing_file = posix_path(&existing.source_path);
                    if duplicate_file != existing_file {
                        duplicate_id_issues.push(make_duplicate_entry_id_diagnostic(
                            &entry.id,
                            duplicate_file,
                            &existing_file,
                        ));
                    }
                } else {
                    entries_by_id.insert(entry.id.clone(), Arc::new(entry));
                }
            }
        }

        // 3. Scan trees, taxonomies/terms, globals, navigations, and forms off the async runtime.
        let phase3_root = root_path.clone();
        let phase3_config = config.clone();
        let (trees, taxonomies, terms_by_id, globals, navigations, forms, form_etags) =
            run_blocking(move || {
                let trees = load_collection_trees_from_disk(&phase3_root, &phase3_config)?;
                let (taxonomies, terms_by_id) =
                    load_taxonomies_and_terms_from_disk(&phase3_root, &phase3_config)?;
                let globals = load_globals_from_disk(&phase3_root, &phase3_config)?;
                let navigations = load_navigations_from_disk(&phase3_root, &phase3_config)?;
                let (forms, form_etags) = load_forms_from_disk(&phase3_root)?;
                Ok((
                    trees,
                    taxonomies,
                    terms_by_id,
                    globals,
                    navigations,
                    forms,
                    form_etags,
                ))
            })
            .await?;

        let mut graph = Self {
            generation: 1,
            instance_id: GraphInstanceId::next(),
            root: root_path,
            config: Arc::new(config),
            blueprints: registry.blueprints,
            fieldsets: registry.fieldsets,
            blocks: registry.blocks,
            collections,
            taxonomies,
            forms,
            form_etags,
            entries_by_id,
            entries_by_uri: HashMap::new(),
            entries_by_collection: HashMap::new(),
            entries_by_lineage_root: HashMap::new(),
            terms_by_id,
            globals,
            navigations,
            trees,
            tree_meta_by_entry_id: HashMap::new(),
            backlinks: HashMap::new(),
            validation_issues: Vec::new(),
            resolved_blueprints: HashMap::new(),
            resolved_field_indexes: HashMap::new(),
            scheduled_publish_timestamps: Vec::new(),
            entries_by_source_path_lower: HashMap::new(),
            entries_by_slug: HashMap::new(),
            entries_by_site_slug: HashMap::new(),
            terms_by_slug: HashMap::new(),
            terms_by_site_slug: HashMap::new(),
            indexed_unique_fields: HashSet::new(),
            unique_field_index: HashMap::new(),
            duplicate_id_issues,
        };

        graph.rebuild_indexes_and_validation();
        Ok(graph)
    }

    /// Computes the normalized URI for an unsaved preview [`Entry`] overlay in O(1) without
    /// cloning or re-validating the graph.
    #[must_use]
    pub fn compute_preview_uri(&self, entry: &Entry) -> Option<String> {
        if let Some(uri) = entry.uri.as_deref().filter(|u| !u.trim().is_empty()) {
            return Some(normalize_uri(uri));
        }
        let col = self.collections.get(&entry.collection)?;
        let pattern = col.route.as_deref()?;
        let parent_uri = self
            .tree_meta_by_entry_id
            .get(&entry.id)
            .and_then(|meta| meta.parent_id.as_deref())
            .and_then(|pid| self.tree_meta_by_entry_id.get(pid))
            .map(|pm| pm.resolved_uri.as_str())
            .unwrap_or("");
        Some(substitute_entry_route(pattern, entry, parent_uri))
    }

    /// Returns a cloned [`ContentGraph`] with a single transient in-memory [`Entry`] overlaid
    /// into its entry/URI/collection/slug indexes without touching disk or running full-repo
    /// re-validation.
    #[must_use]
    pub fn with_transient_entry_overlay(
        &self,
        overlay_entry: Arc<Entry>,
        explicit_uri: Option<&str>,
    ) -> (Self, Option<String>) {
        let effective_uri = self
            .compute_preview_uri(&overlay_entry)
            .or_else(|| explicit_uri.map(normalize_uri));

        let mut cloned = self.clone();

        let prev_collection = cloned
            .entries_by_id
            .get(&overlay_entry.id)
            .map(|prev| prev.collection.clone());

        // Remove stale URI/collection mappings if an existing entry with this ID moved.
        if let Some(prev) = cloned.entries_by_id.get(&overlay_entry.id).cloned() {
            if let Some(prev_uri) = prev.uri.as_deref() {
                let prev_key = (prev.site.clone(), normalize_uri(prev_uri));
                if cloned.entries_by_uri.get(&prev_key).map(String::as_str)
                    == Some(overlay_entry.id.as_str())
                {
                    cloned.entries_by_uri.remove(&prev_key);
                }
            }
            if prev.collection != overlay_entry.collection
                && let Some(ids) = cloned.entries_by_collection.get_mut(&prev.collection)
            {
                ids.retain(|id| id != &overlay_entry.id);
            }
        }

        let mut updated = (*overlay_entry).clone();
        updated.uri = effective_uri.clone();
        let entry_arc = Arc::new(updated);

        cloned
            .entries_by_id
            .insert(entry_arc.id.clone(), Arc::clone(&entry_arc));

        if let Some(ref uri) = effective_uri {
            cloned
                .entries_by_uri
                .insert((entry_arc.site.clone(), uri.clone()), entry_arc.id.clone());
        }

        let col_ids = cloned
            .entries_by_collection
            .entry(entry_arc.collection.clone())
            .or_default();
        if !col_ids.iter().any(|id| id == &entry_arc.id) {
            col_ids.push(entry_arc.id.clone());
        }

        cloned.entries_by_slug.insert(
            (
                entry_arc.site.clone(),
                entry_arc.collection.clone(),
                entry_arc.slug.clone(),
            ),
            entry_arc.id.clone(),
        );
        cloned.entries_by_site_slug.insert(
            (entry_arc.site.clone(), entry_arc.slug.clone()),
            entry_arc.id.clone(),
        );

        cloned.rebuild_lineage_clusters_for_collection(&entry_arc.collection);
        if let Some(old_col) = prev_collection
            && old_col != entry_arc.collection
        {
            cloned.rebuild_lineage_clusters_for_collection(&old_col);
        }

        (cloned, effective_uri)
    }

    /// Recomputes Tier-2 coercions, tree metadata, URIs, secondary indexes, backlinks,
    /// and full project + lineage validation diagnostics in place.
    ///
    /// Used by both [`Self::build_with_loader`] and incremental [`crate::store::ContentStore`] mutations.
    pub fn rebuild_indexes_and_validation(&mut self) {
        self.instance_id = GraphInstanceId::next();
        self.resolved_blueprints.clear();
        self.resolved_field_indexes.clear();
        self.scheduled_publish_timestamps.clear();
        self.entries_by_source_path_lower.clear();
        self.tree_meta_by_entry_id.clear();
        self.entries_by_uri.clear();
        self.entries_by_collection.clear();
        self.entries_by_lineage_root.clear();
        self.entries_by_slug.clear();
        self.entries_by_site_slug.clear();
        self.terms_by_slug.clear();
        self.terms_by_site_slug.clear();
        self.indexed_unique_fields.clear();
        self.unique_field_index.clear();
        self.backlinks.clear();
        self.validation_issues.clear();

        let mut issues = Vec::new();

        // 0. Pre-resolve all blueprints and global blocks once for this snapshot.
        let coercion_plans = self.precompute_resolved_blueprints_and_coercion_plans();

        // 1. Coerce entry, term, and global data against their pre-resolved coercion plans.
        self.coerce_all_entries(&coercion_plans, &mut issues);
        self.coerce_all_terms(&coercion_plans, &mut issues);
        self.coerce_all_globals(&coercion_plans, &mut issues);

        // 2. Resolve structured CollectionTrees and populate `tree_meta_by_entry_id`.
        self.resolve_all_trees(&mut issues);

        // 3. Compute entry URIs, populate `entries_by_uri`, `entries_by_collection`, & slug indexes.
        self.compute_entry_uris_and_indexes(&mut issues);

        // 4. Compute term URIs from `TaxonomyConfig::route` and populate term slug indexes.
        self.compute_term_uris();

        // 5. Pre-compute O(1) uniqueness index for `UniqueInCollection` fields and `slug`.
        self.build_unique_field_index();

        // 6. Compute reverse backlinks index across all entries.
        self.compute_backlinks();

        // 7. Run full project validation across entries, terms, globals, and multi-site lineage.
        self.run_full_validation(&mut issues);

        // 8. Re-merge persisted `duplicate_entry_id` diagnostics from disk loads / reloads.
        issues.extend(self.duplicate_id_issues.iter().cloned());

        // Deduplicate identical `(file, field_path, rule)` diagnostics (e.g. coercion + validator overlap).
        let mut seen_diag: HashSet<(String, Option<String>, String)> = HashSet::new();
        for diag in issues {
            let key = (diag.file.clone(), diag.field_path.clone(), diag.rule.clone());
            if seen_diag.insert(key) {
                self.validation_issues.push(diag);
            }
        }
    }

    pub(crate) fn prune_duplicate_id_issues_for_file(&mut self, rel_posix: &str) {
        self.duplicate_id_issues.retain(|d| d.file != rel_posix);
    }

    pub(crate) fn record_duplicate_id_issue(
        &mut self,
        entry_id: &str,
        duplicate_file: String,
        existing_file: &str,
    ) {
        self.duplicate_id_issues
            .retain(|d| d.file != duplicate_file);
        self.duplicate_id_issues
            .push(make_duplicate_entry_id_diagnostic(
                entry_id,
                duplicate_file,
                existing_file,
            ));
    }

    // =========================================================================
    // Public Lookup & Resolution Helpers (used by QueryBuilder, Augmenter, CP, MCP)
    // =========================================================================

    /// Looks up an entry by its unique `id`.
    #[must_use]
    pub fn entry(&self, id: &str) -> Option<&Arc<Entry>> {
        self.entries_by_id.get(id)
    }

    /// Looks up an entry by `(site, uri)` (normalizing `uri` before lookup).
    #[must_use]
    pub fn entry_by_uri(&self, site: &str, uri: &str) -> Option<&Arc<Entry>> {
        let normalized = normalize_uri(uri);
        let id = self.entries_by_uri.get(&(site.to_owned(), normalized))?;
        self.entries_by_id.get(id)
    }

    /// Looks up an entry by `(collection, site, slug)` in O(1).
    #[must_use]
    pub fn entry_by_slug(&self, collection: &str, site: &str, slug: &str) -> Option<&Arc<Entry>> {
        let id = self
            .entries_by_slug
            .get(&(site.to_owned(), collection.to_owned(), slug.to_owned()))?;
        self.entries_by_id.get(id)
    }

    /// Looks up a taxonomy term by its unique `id`.
    #[must_use]
    pub fn term(&self, id: &str) -> Option<&Arc<Term>> {
        self.terms_by_id.get(id)
    }

    /// Looks up a taxonomy term by `(taxonomy, site, slug)` in O(1).
    #[must_use]
    pub fn term_by_slug(&self, taxonomy: &str, site: &str, slug: &str) -> Option<&Arc<Term>> {
        let id = self
            .terms_by_slug
            .get(&(site.to_owned(), taxonomy.to_owned(), slug.to_owned()))?;
        self.terms_by_id.get(id)
    }

    /// Resolves the registered [`Blueprint`] for an [`Entry`], supporting both canonical keys
    /// (`"collections/articles/article"`) and short handles (`"article"`).
    #[must_use]
    pub fn blueprint_for_entry(&self, entry: &Entry) -> Option<&Arc<Blueprint>> {
        self.resolve_collection_blueprint(&entry.blueprint, &entry.collection)
    }

    /// Resolves a collection blueprint by canonical key or short handle.
    #[must_use]
    pub fn resolve_collection_blueprint(
        &self,
        blueprint_key: &str,
        collection: &str,
    ) -> Option<&Arc<Blueprint>> {
        if let Some(bp) = self.blueprints.get(blueprint_key) {
            return Some(bp);
        }
        if !blueprint_key.contains('/') {
            let scoped = format!("collections/{collection}/{blueprint_key}");
            if let Some(bp) = self.blueprints.get(&scoped) {
                return Some(bp);
            }
        }
        None
    }

    /// Resolves the registered [`Blueprint`] for a [`Term`].
    #[must_use]
    pub fn blueprint_for_term(&self, term: &Term) -> Option<&Arc<Blueprint>> {
        if let Some(bp) = self.blueprints.get(&term.blueprint) {
            return Some(bp);
        }
        if !term.blueprint.contains('/') {
            let scoped = format!("taxonomies/{}/{}", term.taxonomy, term.blueprint);
            if let Some(bp) = self.blueprints.get(&scoped) {
                return Some(bp);
            }
        }
        None
    }

    /// Resolves the registered [`Blueprint`] for a [`GlobalSet`].
    #[must_use]
    pub fn blueprint_for_global(&self, global: &GlobalSet) -> Option<&Arc<Blueprint>> {
        if let Some(bp) = self.blueprints.get(&global.blueprint) {
            return Some(bp);
        }
        if !global.blueprint.contains('/') {
            let scoped = format!("globals/{}", global.blueprint);
            if let Some(bp) = self.blueprints.get(&scoped) {
                return Some(bp);
            }
        }
        None
    }

    /// Looks up a configured [`FormConfig`] by handle.
    #[must_use]
    pub fn form(&self, handle: &str) -> Option<&Arc<FormConfig>> {
        self.forms.get(handle)
    }

    /// Looks up a configured [`FormConfig`] by either its exact snake_case handle (`newsletter_pitch`)
    /// or its hyphenated Automagic slug (`newsletter-pitch`).
    #[must_use]
    pub fn form_by_automagic_slug(&self, slug_or_handle: &str) -> Option<&Arc<FormConfig>> {
        if let Some(form) = self.forms.get(slug_or_handle) {
            return Some(form);
        }
        let normalized = slug_or_handle.replace('-', "_");
        self.forms.get(&normalized)
    }

    /// Returns the BLAKE3 ETag of `content/forms/{handle}.yaml` if loaded.
    #[must_use]
    pub fn form_etag(&self, handle: &str) -> Option<&str> {
        self.form_etags.get(handle).map(String::as_str)
    }

    /// Resolves the registered form [`Blueprint`] (`blueprints/forms/{handle}.yaml`) for `form`.
    #[must_use]
    pub fn blueprint_for_form(&self, form: &FormConfig) -> Option<&Arc<Blueprint>> {
        let key = form.resolved_blueprint_key();
        self.blueprints.get(&key)
    }

    /// Returns the set of entry IDs referencing `target_id` (an entry ID or term ID).
    #[must_use]
    pub fn backlinks_for(&self, target_id: &str) -> Option<&HashSet<String>> {
        self.backlinks.get(target_id)
    }

    /// Returns the structured [`CollectionTree`] for `(collection, site)` if present.
    #[must_use]
    pub fn tree_for(&self, collection: &str, site: &str) -> Option<&Arc<CollectionTree>> {
        self.trees
            .get(&(site.to_owned(), collection.to_owned()))
    }

    /// Resolves a field value on `entry` following exact **R1.1 §1.3** multi-site `origin_id`
    /// inheritance precedence:
    ///
    /// - If `field.localizable == false`: walks `origin_id` chain to the root origin (ignoring any
    ///   local override on `entry`), falling back to Blueprint `default` then `FieldValue::Null`.
    /// - If `field.localizable == true`: returns `entry.data[field_handle]` when key is present
    ///   (including explicit `FieldValue::Null`, which stops inheritance), otherwise walks
    ///   `origin_id` ancestors, then Blueprint `default`, then `FieldValue::Null`.
    /// - Guards against `origin_id` cycles using a `visited` set and caps depth at [`MAX_LINEAGE_HOPS`].
    #[must_use]
    pub fn resolve_entry_field(&self, entry: &Entry, field_handle: &str) -> FieldValue {
        self.resolve_entry_field_ref(entry, field_handle)
            .into_owned()
    }

    /// Borrowed zero-clone variant of [`Self::resolve_entry_field`] for hot query, search, and
    /// template loops.
    ///
    /// Fast-paths root / single-site entries (`entry.origin_id.is_none()`) with an O(1) map lookup
    /// (zero blueprint lookup, zero `FieldDefinition` clone, zero `HashSet` allocation).
    #[must_use]
    pub fn resolve_entry_field_ref<'a>(
        &'a self,
        entry: &'a Entry,
        field_handle: &str,
    ) -> std::borrow::Cow<'a, FieldValue> {
        // Per R1.1 §1.3, `slug` is always per-site/localizable and never inherited from root.
        if field_handle == "slug" {
            return match entry.data.get("slug") {
                Some(val) => std::borrow::Cow::Borrowed(val),
                None => std::borrow::Cow::Owned(FieldValue::String(entry.slug.clone())),
            };
        }

        // Fast path: root/single-site entries (`origin_id.is_none()`) are their own root origin,
        // so whether the field is localizable or not, an explicit value on `entry.data` wins
        // immediately without touching Blueprint metadata or allocating a lineage visited set!
        if entry.origin_id.is_none() {
            if let Some(val) = entry.data.get(field_handle) {
                return std::borrow::Cow::Borrowed(val);
            }
            return match self
                .resolved_field_ref_for_entry(entry, field_handle)
                .and_then(|f| f.default.as_ref())
            {
                Some(def) => std::borrow::Cow::Borrowed(def),
                None => std::borrow::Cow::Owned(FieldValue::Null),
            };
        }

        let field_def = self.resolved_field_ref_for_entry(entry, field_handle);
        let (localizable, default_val) = match field_def {
            Some(f) => (f.localizable, f.default.as_ref()),
            None => (field_handle == "title", None),
        };

        if !localizable {
            if let Some(f) = field_def
                && self.field_has_nested_localizable(f)
            {
                return std::borrow::Cow::Owned(self.resolve_partially_localizable_field(entry, f));
            }
            // Walk origin_id chain to root origin (cycle-safe, max 16 hops).
            let root = self.walk_to_root_origin(entry);
            if let Some(val) = root.data.get(field_handle) {
                return std::borrow::Cow::Borrowed(val);
            }
            return match default_val {
                Some(def) => std::borrow::Cow::Borrowed(def),
                None => std::borrow::Cow::Owned(FieldValue::Null),
            };
        }

        // Localizable field: first entry along `entry -> O1 -> O2 -> ...` that explicitly contains the key.
        let mut visited: [&str; MAX_LINEAGE_HOPS + 1] = [""; MAX_LINEAGE_HOPS + 1];
        let mut visited_len = 0usize;
        let mut current = entry;
        visited[visited_len] = current.id.as_str();
        visited_len += 1;

        for hop in 0..=MAX_LINEAGE_HOPS {
            if let Some(val) = current.data.get(field_handle) {
                return std::borrow::Cow::Borrowed(val);
            }
            if hop == MAX_LINEAGE_HOPS {
                break;
            }
            let Some(oid) = current.origin_id.as_deref() else {
                break;
            };
            if visited[..visited_len].contains(&oid) {
                break;
            }
            visited[visited_len] = oid;
            visited_len += 1;
            let Some(parent) = self.entries_by_id.get(oid) else {
                break;
            };
            current = parent.as_ref();
        }

        match default_val {
            Some(def) => std::borrow::Cow::Borrowed(def),
            None => std::borrow::Cow::Owned(FieldValue::Null),
        }
    }

    /// Resolves `body_markdown` on `entry` along its `origin_id` chain.
    ///
    /// Returns the first `Some(body)` encountered — an explicit `Some("")` on a localized entry
    /// intentionally stops inheritance and returns `Some("")`.
    #[must_use]
    pub fn resolve_entry_body_markdown<'a>(&'a self, entry: &'a Entry) -> Option<&'a str> {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut current = entry;
        visited.insert(current.id.as_str());

        for hop in 0..=MAX_LINEAGE_HOPS {
            if let Some(body) = current.body_markdown.as_deref() {
                return Some(body);
            }
            if hop == MAX_LINEAGE_HOPS {
                break;
            }
            let Some(oid) = current.origin_id.as_deref() else {
                break;
            };
            if !visited.insert(oid) {
                break;
            }
            let Some(parent) = self.entries_by_id.get(oid) else {
                break;
            };
            current = parent.as_ref();
        }

        None
    }

    /// Returns the public site-prefixed URI for a site-local path (e.g. `("/en", "/")` -> `"/en"`,
    /// `("/en", "/support")` -> `"/en/support"`, or `"/en/"` / `"/en/support/"` when
    /// `trailing_slash: always`).
    ///
    /// Idempotent when `local_uri` already carries the site's `url_prefix`.
    #[must_use]
    pub fn public_uri_for_site(&self, site_handle: &str, local_uri: &str) -> String {
        let prefix = self
            .config
            .site(site_handle)
            .map_or("/", |s| s.url_prefix.as_str());
        let prefixed = prefix_site_url_path(prefix, local_uri);
        apply_trailing_slash(&prefixed, self.config.trailing_slash)
    }

    /// Returns the public site-prefixed URI for `entry`, if routed.
    #[must_use]
    pub fn public_entry_uri(&self, entry: &Entry) -> Option<String> {
        entry
            .uri
            .as_deref()
            .map(|uri| self.public_uri_for_site(&entry.site, uri))
    }

    /// Returns `true` when `field` is a `group`, `replicator`, or `aesop` container containing at
    /// least one nested `localizable: true` field.
    #[must_use]
    pub fn field_has_nested_localizable(&self, field: &FieldDefinition) -> bool {
        field.has_nested_localizable_with_resolved(
            &self.fieldsets,
            &self.blocks,
            Some(&self.resolved_blueprints),
        )
    }

    /// Returns `true` when `field` is directly `localizable: true` OR contains nested
    /// `localizable: true` child/block fields.
    #[must_use]
    pub fn field_is_effectively_localizable(&self, field: &FieldDefinition) -> bool {
        field.localizable || self.field_has_nested_localizable(field)
    }

    /// Strips non-localizable overrides from `val` for a localized entry save.
    ///
    /// Returns `None` when the field has no localizable overrides left and should be omitted from
    /// the localized entry's frontmatter. Undeclared keys inside partially-localizable containers
    /// are preserved so downstream `unknown_field` validation rejects typos rather than silently
    /// discarding user edits.
    #[must_use]
    pub fn strip_non_localizable_override(
        &self,
        field: &FieldDefinition,
        val: &FieldValue,
    ) -> Option<FieldValue> {
        self.strip_non_localizable_override_inner(field, val, 0)
    }

    fn strip_non_localizable_override_inner(
        &self,
        field: &FieldDefinition,
        val: &FieldValue,
        depth: usize,
    ) -> Option<FieldValue> {
        if field.localizable || (depth == 0 && field.handle == "slug") {
            return Some(val.clone());
        }
        if depth >= MAX_NESTING_DEPTH || !self.field_has_nested_localizable(field) {
            return None;
        }

        match (field.field_type, val) {
            (FieldType::Group, FieldValue::Map(map)) => {
                let children = field.resolve_group_children(&self.fieldsets, &self.blocks);
                let child_map: HashMap<&str, &FieldDefinition> = children
                    .iter()
                    .map(|c| (c.handle.as_str(), c))
                    .collect();
                let mut out = IndexMap::new();
                for (k, child_val) in map {
                    if let Some(child) = child_map.get(k.as_str()) {
                        if let Some(kept) =
                            self.strip_non_localizable_override_inner(child, child_val, depth + 1)
                        {
                            out.insert(k.clone(), kept);
                        }
                    } else {
                        // Preserve undeclared keys so `unknown_field` validation rejects typos.
                        out.insert(k.clone(), child_val.clone());
                    }
                }
                if out.is_empty() {
                    None
                } else {
                    Some(FieldValue::Map(out))
                }
            }
            (FieldType::Replicator, FieldValue::Replicator(blocks)) => {
                let mut kept_blocks = Vec::new();
                for block in blocks {
                    let Some(stripped_values) =
                        self.strip_block_non_localizable(&block.block_type, &block.values, depth + 1)
                    else {
                        continue;
                    };
                    kept_blocks.push(crate::schema::ReplicatorBlock {
                        id: block.id.clone(),
                        block_type: block.block_type.clone(),
                        // `enabled` is non-localizable (always taken from origin at runtime);
                        // normalize to `true` so local `enabled: false` isn't silently stored.
                        enabled: true,
                        values: stripped_values,
                    });
                }
                if kept_blocks.is_empty() {
                    None
                } else {
                    Some(FieldValue::Replicator(kept_blocks))
                }
            }
            (FieldType::Aesop, FieldValue::Aesop(nodes)) => {
                let mut kept_nodes = Vec::new();
                for node in nodes {
                    if let crate::schema::AesopNode::Set {
                        id,
                        block_type,
                        values,
                        ..
                    } = node
                        && let Some(stripped_values) =
                            self.strip_block_non_localizable(block_type, values, depth + 1)
                    {
                        kept_nodes.push(crate::schema::AesopNode::Set {
                            id: id.clone(),
                            block_type: block_type.clone(),
                            enabled: true,
                            values: stripped_values,
                        });
                    }
                }
                if kept_nodes.is_empty() {
                    None
                } else {
                    Some(FieldValue::Aesop(kept_nodes))
                }
            }
            _ => None,
        }
    }

    fn strip_block_non_localizable(
        &self,
        block_type: &str,
        values: &IndexMap<String, FieldValue>,
        depth: usize,
    ) -> Option<IndexMap<String, FieldValue>> {
        let Some(block_bp) = self.blocks.get(block_type) else {
            return (!values.is_empty()).then(|| values.clone());
        };
        let resolved = self.resolved_fields_for_blueprint(block_bp)?;
        let field_map: HashMap<&str, &FieldDefinition> = resolved
            .iter()
            .map(|rf| (rf.field.handle.as_str(), &rf.field))
            .collect();
        let mut out = IndexMap::new();
        for (k, child_val) in values {
            if let Some(def) = field_map.get(k.as_str()) {
                if let Some(kept) = self.strip_non_localizable_override_inner(def, child_val, depth)
                {
                    out.insert(k.clone(), kept);
                }
            } else {
                // Preserve undeclared keys so `unknown_field` validation rejects typos.
                out.insert(k.clone(), child_val.clone());
            }
        }
        if out.is_empty() { None } else { Some(out) }
    }

    /// Collects the lineage chain starting at `entry` down to (and including) its root origin,
    /// with cycle protection (`MAX_LINEAGE_HOPS`).
    fn collect_lineage_chain<'a>(&'a self, entry: &'a Entry) -> Vec<&'a Entry> {
        let mut chain = Vec::new();
        let mut visited: HashSet<&str> = HashSet::new();
        let mut current = entry;
        visited.insert(current.id.as_str());
        chain.push(current);

        for _ in 0..MAX_LINEAGE_HOPS {
            let Some(oid) = current.origin_id.as_deref() else {
                break;
            };
            if !visited.insert(oid) {
                break;
            }
            let Some(parent) = self.entries_by_id.get(oid) else {
                break;
            };
            current = parent.as_ref();
            chain.push(current);
        }

        chain
    }

    fn resolve_partially_localizable_field(
        &self,
        entry: &Entry,
        field: &FieldDefinition,
    ) -> FieldValue {
        self.resolve_partially_localizable_field_with_options(entry, field, false)
    }

    fn resolve_partially_localizable_field_with_options(
        &self,
        entry: &Entry,
        field: &FieldDefinition,
        preserve_unknown_locals: bool,
    ) -> FieldValue {
        let chain = self.collect_lineage_chain(entry);
        let Some((&root, local_chain)) = chain.split_last() else {
            return field.default.clone().unwrap_or(FieldValue::Null);
        };
        let root_val = root.data.get(&field.handle);
        let local_vals: Vec<Option<&FieldValue>> = local_chain
            .iter()
            .map(|e| e.data.get(&field.handle))
            .collect();
        self.merge_partially_localizable_value(
            field,
            root_val,
            &local_vals,
            0,
            preserve_unknown_locals,
        )
        .unwrap_or_else(|| field.default.clone().unwrap_or(FieldValue::Null))
    }

    fn merge_partially_localizable_value(
        &self,
        field: &FieldDefinition,
        root_val: Option<&FieldValue>,
        local_vals: &[Option<&FieldValue>],
        depth: usize,
        preserve_unknown_locals: bool,
    ) -> Option<FieldValue> {
        if field.localizable {
            if let Some(val) = local_vals.iter().flatten().next() {
                return Some((*val).clone());
            }
            return root_val.cloned().or_else(|| field.default.clone());
        }
        if depth >= MAX_NESTING_DEPTH || !self.field_has_nested_localizable(field) {
            return root_val.cloned().or_else(|| field.default.clone());
        }

        match field.field_type {
            FieldType::Group => {
                let root_map = match root_val {
                    Some(FieldValue::Map(m)) => Some(m),
                    _ => None,
                };
                let local_maps: Vec<Option<&IndexMap<String, FieldValue>>> = local_vals
                    .iter()
                    .map(|opt| match opt {
                        Some(FieldValue::Map(m)) => Some(m),
                        _ => None,
                    })
                    .collect();

                if root_map.is_none() && local_maps.iter().all(Option::is_none) {
                    return field.default.clone();
                }

                let children = field.resolve_group_children(&self.fieldsets, &self.blocks);
                let declared: HashSet<&str> = children.iter().map(|c| c.handle.as_str()).collect();
                let mut merged = IndexMap::new();
                for child in &children {
                    let child_root = root_map.and_then(|m| m.get(&child.handle));
                    let child_locals: Vec<Option<&FieldValue>> = local_maps
                        .iter()
                        .map(|m| m.and_then(|map| map.get(&child.handle)))
                        .collect();
                    if let Some(v) = self.merge_partially_localizable_value(
                        child,
                        child_root,
                        &child_locals,
                        depth + 1,
                        preserve_unknown_locals,
                    ) {
                        merged.insert(child.handle.clone(), v);
                    }
                }
                // Preserve any undeclared root keys (e.g. legacy keys not yet in blueprint).
                if let Some(rmap) = root_map {
                    for (k, v) in rmap {
                        if !merged.contains_key(k) {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                }
                // During validation, preserve undeclared local keys on the leaf entry so
                // `unknown_field` validation rejects typos inside partially-localizable groups.
                if preserve_unknown_locals
                    && let Some(Some(leaf_map)) = local_maps.first()
                {
                    for (k, v) in *leaf_map {
                        if !declared.contains(k.as_str()) && !merged.contains_key(k) {
                            merged.insert(k.clone(), v.clone());
                        }
                    }
                }
                Some(FieldValue::Map(merged))
            }
            FieldType::Replicator => {
                let Some(FieldValue::Replicator(root_blocks)) = root_val else {
                    return root_val.cloned().or_else(|| field.default.clone());
                };
                let local_block_lists: Vec<Option<&[crate::schema::ReplicatorBlock]>> = local_vals
                    .iter()
                    .map(|opt| match opt {
                        Some(FieldValue::Replicator(blocks)) => Some(blocks.as_slice()),
                        _ => None,
                    })
                    .collect();

                let mut merged_blocks = Vec::with_capacity(root_blocks.len());
                for root_block in root_blocks {
                    let matching_local_blocks: Vec<Option<&IndexMap<String, FieldValue>>> =
                        local_block_lists
                            .iter()
                            .map(|list| {
                                list.and_then(|blocks| {
                                    blocks
                                        .iter()
                                        .find(|b| {
                                            b.id == root_block.id
                                                && b.block_type == root_block.block_type
                                        })
                                        .map(|b| &b.values)
                                })
                            })
                            .collect();
                    let merged_values = self.merge_block_values(
                        &root_block.block_type,
                        &root_block.values,
                        &matching_local_blocks,
                        depth + 1,
                        preserve_unknown_locals,
                    );
                    merged_blocks.push(crate::schema::ReplicatorBlock {
                        id: root_block.id.clone(),
                        block_type: root_block.block_type.clone(),
                        enabled: root_block.enabled,
                        values: merged_values,
                    });
                }
                Some(FieldValue::Replicator(merged_blocks))
            }
            FieldType::Aesop => {
                let Some(FieldValue::Aesop(root_nodes)) = root_val else {
                    return root_val.cloned().or_else(|| field.default.clone());
                };
                let local_node_lists: Vec<Option<&[crate::schema::AesopNode]>> = local_vals
                    .iter()
                    .map(|opt| match opt {
                        Some(FieldValue::Aesop(nodes)) => Some(nodes.as_slice()),
                        _ => None,
                    })
                    .collect();

                let mut merged_nodes = Vec::with_capacity(root_nodes.len());
                for node in root_nodes {
                    match node {
                        crate::schema::AesopNode::Set {
                            id: root_id,
                            block_type: root_block_type,
                            enabled: root_enabled,
                            values: root_values,
                        } => {
                            let matching_local_blocks: Vec<Option<&IndexMap<String, FieldValue>>> =
                                local_node_lists
                                    .iter()
                                    .map(|list| {
                                        list.and_then(|nodes| {
                                            nodes.iter().find_map(|n| match n {
                                                crate::schema::AesopNode::Set {
                                                    id,
                                                    block_type,
                                                    values,
                                                    ..
                                                } if id == root_id
                                                    && block_type == root_block_type =>
                                                {
                                                    Some(values)
                                                }
                                                _ => None,
                                            })
                                        })
                                    })
                                    .collect();
                            let merged_values = self.merge_block_values(
                                root_block_type,
                                root_values,
                                &matching_local_blocks,
                                depth + 1,
                                preserve_unknown_locals,
                            );
                            merged_nodes.push(crate::schema::AesopNode::Set {
                                id: root_id.clone(),
                                block_type: root_block_type.clone(),
                                enabled: *root_enabled,
                                values: merged_values,
                            });
                        }
                        other => merged_nodes.push(other.clone()),
                    }
                }
                Some(FieldValue::Aesop(merged_nodes))
            }
            _ => root_val.cloned().or_else(|| field.default.clone()),
        }
    }

    fn merge_block_values(
        &self,
        block_type: &str,
        root_values: &IndexMap<String, FieldValue>,
        local_block_values: &[Option<&IndexMap<String, FieldValue>>],
        depth: usize,
        preserve_unknown_locals: bool,
    ) -> IndexMap<String, FieldValue> {
        let Some(block_bp) = self.blocks.get(block_type) else {
            return root_values.clone();
        };
        let Some(resolved) = self.resolved_fields_for_blueprint(block_bp) else {
            return root_values.clone();
        };

        let declared: HashSet<&str> = resolved.iter().map(|rf| rf.field.handle.as_str()).collect();
        let mut merged = IndexMap::with_capacity(root_values.len().max(resolved.len()));
        for rf in resolved.iter() {
            let child_root = root_values.get(&rf.field.handle);
            let child_locals: Vec<Option<&FieldValue>> = local_block_values
                .iter()
                .map(|m| m.and_then(|map| map.get(&rf.field.handle)))
                .collect();
            if let Some(v) = self.merge_partially_localizable_value(
                &rf.field,
                child_root,
                &child_locals,
                depth,
                preserve_unknown_locals,
            ) {
                merged.insert(rf.field.handle.clone(), v);
            }
        }
        for (k, v) in root_values {
            if !merged.contains_key(k) {
                merged.insert(k.clone(), v.clone());
            }
        }
        if preserve_unknown_locals
            && let Some(Some(leaf_map)) = local_block_values.first()
        {
            for (k, v) in *leaf_map {
                if !declared.contains(k.as_str()) && !merged.contains_key(k) {
                    merged.insert(k.clone(), v.clone());
                }
            }
        }
        merged
    }

    /// Returns deeply merged global field data for `(site, handle)` across
    /// [`Self::global_fallback_chain`], or `None` when no site in the chain defines `handle`.
    ///
    /// Uses Blueprint field metadata (when registered) so `FieldType::Group` maps deep-merge
    /// sibling keys while atomic map fields such as `FieldType::Link` (and `localizable: true`
    /// groups) replace cleanly without leaking stale fallback keys.
    #[must_use]
    pub fn merged_global_data(
        &self,
        site: &str,
        handle: &str,
    ) -> Option<IndexMap<String, FieldValue>> {
        let chain = self.global_fallback_chain(site);
        let bp_fields = self.resolved_global_field_defs(handle);
        let mut merged = IndexMap::new();
        let mut found = false;
        for candidate_site in chain.iter().rev() {
            if let Some(g) = self.globals.get(&(candidate_site.clone(), handle.to_owned())) {
                found = true;
                self.merge_global_field_maps_with_schema(
                    &mut merged,
                    &g.data,
                    bp_fields.as_deref(),
                    0,
                );
            }
        }
        found.then_some(merged)
    }

    /// Walks `SiteConfig.fallback_site` starting at `site` and appends the configured default site
    /// as a final fallback when `site` is a secondary site without a path to the default site.
    ///
    /// Used for global set inheritance and validation so secondary-site globals consistently inherit
    /// default-site values both at render time and during `save_global` / `upsert_global` validation.
    #[must_use]
    pub fn global_fallback_chain(&self, site: &str) -> Vec<String> {
        let mut chain = self.resolve_site_fallback_chain(site);
        if let Some(default_site) = self.config.default_site()
            && !chain.iter().any(|s| s == &default_site.handle)
        {
            chain.push(default_site.handle.clone());
        }
        chain
    }

    /// Builds an effective merged global data map for `global` by layering inherited values from
    /// [`ContentGraph::global_fallback_chain`] beneath `global.data`.
    ///
    /// Uses Blueprint field metadata so non-localizable `FieldType::Group` maps merge sibling keys
    /// while atomic map fields such as `FieldType::Link` (and `localizable: true` groups) replace
    /// cleanly without leaking incompatible keys from fallback sites.
    #[must_use]
    pub fn build_effective_global_data(
        &self,
        global: &GlobalSet,
    ) -> IndexMap<String, FieldValue> {
        let chain = self.global_fallback_chain(&global.site);
        if chain.len() <= 1 {
            return global.data.clone();
        }

        let bp_fields = self
            .blueprint_for_global(global)
            .and_then(|bp| self.resolved_fields_for_blueprint(bp))
            .map(|rfs| rfs.iter().map(|rf| rf.field.clone()).collect::<Vec<_>>());
        let mut merged: IndexMap<String, FieldValue> = IndexMap::new();
        for fallback_site in chain[1..].iter().rev() {
            if let Some(fallback_global) = self
                .globals
                .get(&(fallback_site.clone(), global.handle.clone()))
            {
                self.merge_global_field_maps_with_schema(
                    &mut merged,
                    &fallback_global.data,
                    bp_fields.as_deref(),
                    0,
                );
            }
        }
        self.merge_global_field_maps_with_schema(
            &mut merged,
            &global.data,
            bp_fields.as_deref(),
            0,
        );
        merged
    }

    fn resolved_global_field_defs(&self, handle: &str) -> Option<Vec<FieldDefinition>> {
        let bp_key = format!("globals/{handle}");
        let bp = self
            .blueprints
            .get(&bp_key)
            .or_else(|| {
                self.globals
                    .iter()
                    .find(|((_, h), _)| h == handle)
                    .and_then(|(_, g)| self.blueprint_for_global(g))
            })?;
        self.resolved_fields_for_blueprint(bp)
            .map(|rfs| rfs.iter().map(|rf| rf.field.clone()).collect())
    }

    fn merge_global_field_maps_with_schema(
        &self,
        base: &mut IndexMap<String, FieldValue>,
        overlay: &IndexMap<String, FieldValue>,
        fields: Option<&[FieldDefinition]>,
        depth: usize,
    ) {
        for (key, val) in overlay {
            let field_def = fields.and_then(|fs| fs.iter().find(|f| f.handle == *key));
            let should_merge_group = depth < MAX_NESTING_DEPTH
                && match (base.get(key), val, field_def) {
                    (Some(FieldValue::Map(_)), FieldValue::Map(_), Some(def)) => {
                        def.field_type == FieldType::Group && !def.localizable
                    }
                    (Some(FieldValue::Map(base_map)), FieldValue::Map(overlay_map), None) => {
                        // Zero-blueprint fallback: never merge `Link`-like `{ kind: ... }` maps.
                        !base_map.contains_key("kind") && !overlay_map.contains_key("kind")
                    }
                    _ => false,
                };

            if should_merge_group
                && let (Some(FieldValue::Map(base_map)), FieldValue::Map(overlay_map)) =
                    (base.get_mut(key), val)
            {
                let child_defs =
                    field_def.map(|def| def.resolve_group_children(&self.fieldsets, &self.blocks));
                self.merge_global_field_maps_with_schema(
                    base_map,
                    overlay_map,
                    child_defs.as_deref(),
                    depth + 1,
                );
            } else {
                base.insert(key.clone(), val.clone());
            }
        }
    }

    /// Walks `SiteConfig.fallback_site` starting at `site` with cycle protection.
    ///
    /// Always returns at least `[site.to_owned()]`.
    #[must_use]
    pub fn resolve_site_fallback_chain(&self, site: &str) -> Vec<String> {
        let mut chain = vec![site.to_owned()];
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(site);

        let mut current = site;
        while let Some(site_cfg) = self.config.site(current) {
            let Some(fb) = site_cfg.fallback_site.as_deref() else {
                break;
            };
            if !visited.insert(fb) {
                break;
            }
            chain.push(fb.to_owned());
            current = fb;
        }

        chain
    }

    /// Resolves the canonical translation lineage root ID for `entry`, walking `origin_id`
    /// with cycle protection (`MAX_LINEAGE_HOPS`).
    ///
    /// Entries sharing an `origin_id` cluster (including siblings of a deleted origin or
    /// multi-hop translation chains) compute the same lineage root ID.
    #[must_use]
    pub fn lineage_root_id(&self, entry: &Entry) -> String {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut current = entry;
        visited.insert(current.id.as_str());

        for _ in 0..MAX_LINEAGE_HOPS {
            let Some(oid) = current.origin_id.as_deref() else {
                break;
            };
            if !visited.insert(oid) {
                return visited
                    .into_iter()
                    .min()
                    .unwrap_or(current.id.as_str())
                    .to_owned();
            }
            let Some(parent) = self.entries_by_id.get(oid) else {
                return oid.to_owned();
            };
            current = parent.as_ref();
        }

        current.id.clone()
    }

    /// Returns the deterministically sorted entry IDs belonging to `entry`'s translation cluster
    /// (entries in the same collection sharing [`Self::lineage_root_id`]).
    #[must_use]
    pub fn translation_cluster_ids(&self, entry: &Entry) -> Option<&[String]> {
        let root_id = self.lineage_root_id(entry);
        self.entries_by_lineage_root
            .get(&(entry.collection.clone(), root_id))
            .map(Vec::as_slice)
    }

    /// Returns the public URI for a navigation item referencing `entry` while rendering
    /// `target_site`.
    ///
    /// When `entry.site` lies in `target_site`'s fallback chain (so `SiteRouter` serves `entry`
    /// under `target_site`'s `url_prefix`), prefixes with `target_site`'s `url_prefix`.
    /// Otherwise (an untranslated origin fallback when `fallback_site` is unset), falls back to
    /// `entry`'s own routable [`Self::public_entry_uri`] so the link never 404s.
    #[must_use]
    pub fn public_nav_entry_uri(&self, entry: &Entry, target_site: &str) -> Option<String> {
        let local_uri = entry.uri.as_deref()?;
        let site_chain = self.resolve_site_fallback_chain(target_site);
        if site_chain.iter().any(|candidate| candidate == &entry.site) {
            Some(self.public_uri_for_site(target_site, local_uri))
        } else {
            self.public_entry_uri(entry)
        }
    }

    /// Resolves `entry` to the best translation in `target_site` (walking
    /// [`Self::resolve_site_fallback_chain`]), falling back to `entry` itself when no
    /// translation exists in the chain.
    #[must_use]
    pub fn resolve_entry_for_site(&self, entry: &Arc<Entry>, target_site: &str) -> Arc<Entry> {
        self.resolve_entry_for_site_matching(entry, target_site, |_| true)
    }

    /// Resolves `entry` to the best translation in `target_site` (walking
    /// [`Self::resolve_site_fallback_chain`]) that satisfies `accept` (for example, public
    /// publication visibility), falling back to `entry` itself when no candidate in the chain
    /// matches `accept`.
    #[must_use]
    pub fn resolve_entry_for_site_matching(
        &self,
        entry: &Arc<Entry>,
        target_site: &str,
        accept: impl Fn(&Entry) -> bool,
    ) -> Arc<Entry> {
        if entry.site == target_site {
            return Arc::clone(entry);
        }

        let Some(cluster_ids) = self.translation_cluster_ids(entry) else {
            return Arc::clone(entry);
        };

        if cluster_ids.len() <= 1 {
            return Arc::clone(entry);
        }

        let site_chain = self.resolve_site_fallback_chain(target_site);
        for candidate_site in &site_chain {
            if entry.site == *candidate_site && accept(entry) {
                return Arc::clone(entry);
            }
            for id in cluster_ids {
                if let Some(candidate) = self.entries_by_id.get(id)
                    && candidate.site == *candidate_site
                    && accept(candidate)
                {
                    return Arc::clone(candidate);
                }
            }
        }

        Arc::clone(entry)
    }

    /// Resolves an entry reference (`id` or `slug`) for `target_site`, walking
    /// [`Self::resolve_site_fallback_chain`] and preferring candidates satisfying `accept`
    /// (for example, public publication visibility) while falling back to the original or first
    /// matching entry when no acceptable candidate exists.
    #[must_use]
    pub fn resolve_entry_reference_matching(
        &self,
        id_or_slug: &str,
        allowed_collections: &[String],
        target_site: &str,
        accept: impl Fn(&Entry) -> bool,
    ) -> Option<Arc<Entry>> {
        if id_or_slug.trim().is_empty() {
            return None;
        }

        if let Some(entry) = self.entry(id_or_slug)
            && (allowed_collections.is_empty()
                || allowed_collections.iter().any(|c| c == &entry.collection))
        {
            return Some(self.resolve_entry_for_site_matching(entry, target_site, accept));
        }

        let site_chain = self.resolve_site_fallback_chain(target_site);
        let mut first_fallback: Option<Arc<Entry>> = None;
        for candidate_site in &site_chain {
            if !allowed_collections.is_empty() {
                for col in allowed_collections {
                    if let Some(entry) = self.entry_by_slug(col, candidate_site, id_or_slug) {
                        if accept(entry) {
                            return Some(Arc::clone(entry));
                        }
                        if first_fallback.is_none() {
                            first_fallback = Some(Arc::clone(entry));
                        }
                    }
                }
            } else {
                let mut matches: Vec<&Arc<Entry>> = self
                    .entries_by_id
                    .values()
                    .filter(|e| &e.site == candidate_site && e.slug == id_or_slug)
                    .collect();
                matches.sort_by(|a, b| a.id.cmp(&b.id));
                if let Some(visible) = matches.iter().copied().find(|e| accept(e)) {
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

    fn rebuild_lineage_clusters_for_collection(&mut self, collection: &str) {
        self.entries_by_lineage_root
            .retain(|(col, _), _| col != collection);
        let Some(ids) = self.entries_by_collection.get(collection) else {
            return;
        };
        let mut sorted_ids = ids.clone();
        sorted_ids.sort();
        for id in sorted_ids {
            if let Some(entry) = self.entries_by_id.get(&id) {
                let root_id = self.lineage_root_id(entry);
                self.entries_by_lineage_root
                    .entry((collection.to_owned(), root_id))
                    .or_default()
                    .push(id);
            }
        }
        for ((col, _), cluster_ids) in &mut self.entries_by_lineage_root {
            if col == collection {
                cluster_ids.sort();
            }
        }
    }

    // =========================================================================
    // Internal Graph Construction, Indexing & Validation Helpers
    // =========================================================================

    fn walk_to_root_origin<'a>(&'a self, entry: &'a Entry) -> &'a Entry {
        let mut visited: HashSet<&str> = HashSet::new();
        let mut current = entry;
        visited.insert(current.id.as_str());

        for _ in 0..MAX_LINEAGE_HOPS {
            let Some(oid) = current.origin_id.as_deref() else {
                break;
            };
            if !visited.insert(oid) {
                break;
            }
            let Some(parent) = self.entries_by_id.get(oid) else {
                break;
            };
            current = parent.as_ref();
        }

        current
    }

    /// Returns the unique per-instance ID for this `ContentGraph` snapshot.
    #[must_use]
    pub const fn instance_id(&self) -> u64 {
        self.instance_id.0
    }

    /// Returns the earliest `published_at > now` among `Published` entries in O(log K) using
    /// the pre-sorted schedule index (instead of scanning every entry in the graph).
    #[must_use]
    pub fn next_scheduled_publish_at(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let idx = self
            .scheduled_publish_timestamps
            .partition_point(|ts| *ts <= now);
        self.scheduled_publish_timestamps.get(idx).copied()
    }

    /// O(1) case-insensitive POSIX `source_path` lookup returning the first owning entry ID (if any).
    #[must_use]
    pub fn entry_id_by_source_path_ci(&self, rel_posix: &str) -> Option<&str> {
        self.entries_by_source_path_lower
            .get(&rel_posix.to_ascii_lowercase())
            .and_then(|ids| ids.first())
            .map(String::as_str)
    }

    /// O(1) case-insensitive POSIX `source_path` collision check returning the first owning entry
    /// ID other than `exclude_id` (if any).
    #[must_use]
    pub fn conflicting_entry_id_by_source_path_ci(
        &self,
        rel_posix: &str,
        exclude_id: &str,
    ) -> Option<&str> {
        self.entries_by_source_path_lower
            .get(&rel_posix.to_ascii_lowercase())
            .and_then(|ids| ids.iter().find(|id| id.as_str() != exclude_id))
            .map(String::as_str)
    }

    /// Returns the full pre-resolved blueprint & block cache map for [`ValidationContext`].
    #[must_use]
    pub fn resolved_blueprints_map(&self) -> &HashMap<String, Arc<Vec<ResolvedField>>> {
        &self.resolved_blueprints
    }

    /// Returns pre-resolved [`ResolvedField`]s for `blueprint` from the graph cache (falling back
    /// to on-the-fly resolution only when `blueprint` is not registered in this graph).
    #[must_use]
    pub fn resolved_fields_for_blueprint(
        &self,
        blueprint: &Blueprint,
    ) -> Option<Arc<Vec<ResolvedField>>> {
        let key = blueprint.key();
        if let Some(cached) = self.resolved_blueprints.get(&key) {
            return Some(Arc::clone(cached));
        }
        blueprint
            .resolve_fields(&self.fieldsets, &self.blocks)
            .ok()
            .map(Arc::new)
    }

    /// Returns pre-resolved [`ResolvedField`]s for a global block handle (e.g. `"hero"`).
    #[must_use]
    pub fn resolved_fields_for_block(&self, block_type: &str) -> Option<Arc<Vec<ResolvedField>>> {
        let block_bp = self.blocks.get(block_type)?;
        self.resolved_fields_for_blueprint(block_bp)
    }

    fn precompute_resolved_blueprints_and_coercion_plans(
        &mut self,
    ) -> HashMap<String, CachedCoercionPlan> {
        let mut plans = HashMap::with_capacity(self.blueprints.len());

        for bp in self.blueprints.values() {
            let bp_key = bp.key();
            match bp.resolve_fields(&self.fieldsets, &self.blocks) {
                Ok(resolved) => {
                    let mut specs = IndexMap::with_capacity(resolved.len());
                    let mut schema_errors = Vec::new();
                    let mut field_index = HashMap::with_capacity(resolved.len());
                    for (idx, rf) in resolved.iter().enumerate() {
                        field_index.insert(rf.field.handle.clone(), idx);
                        let field_path = format!("data.{}", rf.field.handle);
                        match rf.field.to_coercion_spec(&self.fieldsets, &self.blocks) {
                            Ok(spec) => {
                                specs.insert(rf.field.handle.clone(), spec);
                            }
                            Err(err) => {
                                schema_errors.push(schema_coercion_error(&field_path, &err));
                            }
                        }
                    }
                    self.resolved_blueprints
                        .insert(bp_key.clone(), Arc::new(resolved));
                    self.resolved_field_indexes
                        .insert(bp_key.clone(), field_index);
                    plans.insert(
                        bp_key,
                        CachedCoercionPlan {
                            specs,
                            schema_errors,
                        },
                    );
                }
                Err(err) => {
                    plans.insert(
                        bp_key,
                        CachedCoercionPlan {
                            specs: IndexMap::new(),
                            schema_errors: vec![schema_coercion_error("data", &err)],
                        },
                    );
                }
            }
        }

        for block_bp in self.blocks.values() {
            let block_key = block_bp.key();
            if let Ok(resolved) = block_bp.resolve_fields(&self.fieldsets, &self.blocks) {
                let field_index: HashMap<String, usize> = resolved
                    .iter()
                    .enumerate()
                    .map(|(idx, rf)| (rf.field.handle.clone(), idx))
                    .collect();
                self.resolved_blueprints
                    .insert(block_key.clone(), Arc::new(resolved));
                self.resolved_field_indexes.insert(block_key, field_index);
            }
        }

        plans
    }

    fn resolved_field_ref_for_entry<'a>(
        &'a self,
        entry: &Entry,
        field_handle: &str,
    ) -> Option<&'a FieldDefinition> {
        let bp = self.blueprint_for_entry(entry)?;
        let key = bp.key();
        let resolved = self.resolved_blueprints.get(&key)?;
        if let Some(map) = self.resolved_field_indexes.get(&key) {
            return map
                .get(field_handle)
                .and_then(|&idx| resolved.get(idx))
                .map(|rf| &rf.field);
        }
        resolved
            .iter()
            .find(|rf| rf.field.handle == field_handle)
            .map(|rf| &rf.field)
    }

    fn coerce_all_entries(
        &mut self,
        coercion_plans: &HashMap<String, CachedCoercionPlan>,
        issues: &mut Vec<ValidationDiagnostic>,
    ) {
        let mut entry_ids: Vec<String> = self.entries_by_id.keys().cloned().collect();
        entry_ids.sort();

        type CoercedEntryOutcome = (
            String,
            Option<IndexMap<String, FieldValue>>,
            Vec<ValidationDiagnostic>,
        );

        // Run coercion in parallel across CPU cores while preserving deterministic diagnostic order.
        let results: Vec<CoercedEntryOutcome> = map_in_parallel(&entry_ids, |id| {
            let entry = &self.entries_by_id[id];
            let Some(bp) = self.blueprint_for_entry(entry) else {
                return (id.clone(), None, Vec::new());
            };
            let bp_key = bp.key();
            let Some(plan) = coercion_plans.get(&bp_key) else {
                return (id.clone(), None, Vec::new());
            };
            let file = posix_path(&entry.source_path);
            let mut local_issues = Vec::new();
            match field_map_to_json_map(&entry.data) {
                Ok(raw_map) => {
                    for err in &plan.schema_errors {
                        local_issues.push(ValidationDiagnostic::from_coercion_error(&file, err));
                    }
                    let (coerced, errs) = coerce_map_with_specs(
                        raw_map,
                        &plan.specs,
                        "data",
                        CoercionOptions::default(),
                    );
                    for err in &errs {
                        local_issues.push(ValidationDiagnostic::from_coercion_error(&file, err));
                    }
                    let updated = (entry.data != coerced).then_some(coerced);
                    (id.clone(), updated, local_issues)
                }
                Err(msg) => {
                    local_issues.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Validation,
                        file,
                        field_path: None,
                        rule: "type".to_owned(),
                        expected: "valid finite FieldValue data".to_owned(),
                        actual: truncate_actual(&msg),
                        message: format!("Failed to prepare entry '{id}' data for coercion: {msg}"),
                        fix_hint: "Ensure all numeric field values are finite numbers.".to_owned(),
                    });
                    (id.clone(), None, local_issues)
                }
            }
        });

        for (id, updated_data, local_issues) in results {
            issues.extend(local_issues);
            if let Some(coerced) = updated_data
                && let Some(entry_arc) = self.entries_by_id.get_mut(&id)
            {
                Arc::make_mut(entry_arc).data = coerced;
            }
        }
    }

    fn coerce_all_terms(
        &mut self,
        coercion_plans: &HashMap<String, CachedCoercionPlan>,
        issues: &mut Vec<ValidationDiagnostic>,
    ) {
        let mut term_ids: Vec<String> = self.terms_by_id.keys().cloned().collect();
        term_ids.sort();

        for id in term_ids {
            let (bp_key_opt, file, raw_json_result) = {
                let term = &self.terms_by_id[&id];
                let bp_key_opt = self.blueprint_for_term(term).map(|bp| bp.key());
                let file = posix_path(&term.source_path);
                let raw_json_result = bp_key_opt.as_ref().map(|_| field_map_to_json_map(&term.data));
                (bp_key_opt, file, raw_json_result)
            };

            let (Some(bp_key), Some(raw_res)) = (bp_key_opt, raw_json_result) else {
                continue;
            };
            let Some(plan) = coercion_plans.get(&bp_key) else {
                continue;
            };

            match raw_res {
                Ok(raw_map) => {
                    for err in &plan.schema_errors {
                        issues.push(ValidationDiagnostic::from_coercion_error(&file, err));
                    }
                    let (coerced, errs) = coerce_map_with_specs(
                        raw_map,
                        &plan.specs,
                        "data",
                        CoercionOptions::default(),
                    );
                    for err in &errs {
                        issues.push(ValidationDiagnostic::from_coercion_error(&file, err));
                    }
                    if let Some(term_arc) = self.terms_by_id.get_mut(&id)
                        && term_arc.data != coerced
                    {
                        Arc::make_mut(term_arc).data = coerced;
                    }
                }
                Err(msg) => {
                    issues.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Validation,
                        file,
                        field_path: None,
                        rule: "type".to_owned(),
                        expected: "valid finite FieldValue data".to_owned(),
                        actual: truncate_actual(&msg),
                        message: format!("Failed to prepare term '{id}' data for coercion: {msg}"),
                        fix_hint: "Ensure all numeric field values are finite numbers.".to_owned(),
                    });
                }
            }
        }
    }

    fn coerce_all_globals(
        &mut self,
        coercion_plans: &HashMap<String, CachedCoercionPlan>,
        issues: &mut Vec<ValidationDiagnostic>,
    ) {
        let mut global_keys: Vec<(String, String)> = self.globals.keys().cloned().collect();
        global_keys.sort();

        for key in global_keys {
            let (bp_key_opt, file, raw_json_result) = {
                let global = &self.globals[&key];
                let bp_key_opt = self.blueprint_for_global(global).map(|bp| bp.key());
                let file = posix_path(&global.source_path);
                let raw_json_result =
                    bp_key_opt.as_ref().map(|_| field_map_to_json_map(&global.data));
                (bp_key_opt, file, raw_json_result)
            };

            let (Some(bp_key), Some(raw_res)) = (bp_key_opt, raw_json_result) else {
                continue;
            };
            let Some(plan) = coercion_plans.get(&bp_key) else {
                continue;
            };

            match raw_res {
                Ok(raw_map) => {
                    for err in &plan.schema_errors {
                        issues.push(ValidationDiagnostic::from_coercion_error(&file, err));
                    }
                    let (coerced, errs) = coerce_map_with_specs(
                        raw_map,
                        &plan.specs,
                        "data",
                        CoercionOptions::default(),
                    );
                    for err in &errs {
                        issues.push(ValidationDiagnostic::from_coercion_error(&file, err));
                    }
                    if let Some(global_arc) = self.globals.get_mut(&key)
                        && global_arc.data != coerced
                    {
                        Arc::make_mut(global_arc).data = coerced;
                    }
                }
                Err(msg) => {
                    issues.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Validation,
                        file,
                        field_path: None,
                        rule: "type".to_owned(),
                        expected: "valid finite FieldValue data".to_owned(),
                        actual: truncate_actual(&msg),
                        message: format!(
                            "Failed to prepare global '{}:{}' data for coercion: {msg}",
                            key.0, key.1
                        ),
                        fix_hint: "Ensure all numeric field values are finite numbers.".to_owned(),
                    });
                }
            }
        }
    }

    fn resolve_all_trees(&mut self, issues: &mut Vec<ValidationDiagnostic>) {
        if self.trees.is_empty() {
            return;
        }

        let mut slugs_by_site_collection: HashMap<(String, String), HashMap<String, String>> =
            HashMap::new();
        for entry in self.entries_by_id.values() {
            let key = (entry.site.clone(), entry.collection.clone());
            if self.trees.contains_key(&key) {
                slugs_by_site_collection
                    .entry(key)
                    .or_default()
                    .insert(entry.id.clone(), entry.slug.clone());
            }
        }
        let empty_slugs = HashMap::new();

        let mut tree_keys: Vec<(String, String)> = self.trees.keys().cloned().collect();
        tree_keys.sort();

        for key in tree_keys {
            let tree = Arc::clone(&self.trees[&key]);
            let (_site, collection_handle) = &key;
            let route_pattern = self
                .collections
                .get(collection_handle)
                .and_then(|c| c.route.as_deref())
                .unwrap_or("/{parent_uri}/{slug}");

            let slugs_by_id = slugs_by_site_collection.get(&key).unwrap_or(&empty_slugs);

            match tree.resolve_uris(route_pattern, slugs_by_id) {
                Ok(resolved_map) => {
                    for (entry_id, mut meta) in resolved_map {
                        if let Some(entry) = self.entries_by_id.get(&entry_id) {
                            // Apply any additional route placeholders beyond `{parent_uri}` and `{slug}`.
                            meta.resolved_uri = substitute_entry_route(
                                &meta.resolved_uri,
                                entry,
                                &meta.parent_uri,
                            );
                        }
                        self.tree_meta_by_entry_id.insert(entry_id, meta);
                    }
                }
                Err(err) => {
                    issues.push(tree_error_to_diagnostic(&tree, &err));
                }
            }
        }
    }

    fn compute_entry_uris_and_indexes(&mut self, issues: &mut Vec<ValidationDiagnostic>) {
        // Ensure every registered collection has an entry in `entries_by_collection`.
        for handle in self.collections.keys() {
            self.entries_by_collection
                .entry(handle.clone())
                .or_default();
        }

        let mut entry_ids: Vec<String> = self.entries_by_id.keys().cloned().collect();
        entry_ids.sort();

        for id in entry_ids {
            let computed_uri = {
                let entry = &self.entries_by_id[&id];
                self.compute_uri_for_entry(entry)
            };

            let (site, collection, slug, source_file, published_future) = {
                let entry_arc = self
                    .entries_by_id
                    .get_mut(&id)
                    .expect("entry ID collected from entries_by_id");
                if entry_arc.uri != computed_uri {
                    Arc::make_mut(entry_arc).uri = computed_uri.clone();
                }
                let published_future = (entry_arc.status == EntryStatus::Published)
                    .then_some(entry_arc.published_at)
                    .flatten();
                (
                    entry_arc.site.clone(),
                    entry_arc.collection.clone(),
                    entry_arc.slug.clone(),
                    posix_path(&entry_arc.source_path),
                    published_future,
                )
            };

            if let Some(pub_at) = published_future {
                self.scheduled_publish_timestamps.push(pub_at);
            }
            self.entries_by_source_path_lower
                .entry(source_file.to_ascii_lowercase())
                .or_default()
                .push(id.clone());

            self.entries_by_collection
                .entry(collection.clone())
                .or_default()
                .push(id.clone());

            self.entries_by_slug
                .entry((site.clone(), collection, slug.clone()))
                .or_insert_with(|| id.clone());
            self.entries_by_site_slug
                .entry((site.clone(), slug))
                .or_insert_with(|| id.clone());

            if let Some(uri) = computed_uri {
                let uri_key = (site.clone(), uri.clone());
                if let Some(existing_id) = self.entries_by_uri.get(&uri_key) {
                    issues.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Reference,
                        file: source_file,
                        field_path: Some("meta.slug".to_owned()),
                        rule: "duplicate_uri".to_owned(),
                        expected: format!("Unique URI in site '{site}'"),
                        actual: truncate_actual(&uri),
                        message: format!(
                            "Computed URI '{uri}' in site '{site}' collides with entry '{existing_id}'."
                        ),
                        fix_hint: format!(
                            "Change the slug or tree placement so '{id}' does not share URI '{uri}' with '{existing_id}'."
                        ),
                    });
                } else {
                    self.entries_by_uri.insert(uri_key, id);
                }
            }
        }

        for ids in self.entries_by_collection.values_mut() {
            ids.sort();
        }
        self.scheduled_publish_timestamps.sort_unstable();
        self.scheduled_publish_timestamps.dedup();

        let mut cluster_entries: Vec<(String, String, String)> = self
            .entries_by_id
            .values()
            .map(|entry| {
                (
                    entry.collection.clone(),
                    self.lineage_root_id(entry),
                    entry.id.clone(),
                )
            })
            .collect();
        cluster_entries.sort();
        for (collection, root_id, id) in cluster_entries {
            self.entries_by_lineage_root
                .entry((collection, root_id))
                .or_default()
                .push(id);
        }
    }

    pub(crate) fn compute_uri_for_entry(&self, entry: &Entry) -> Option<String> {
        if let Some(meta) = self.tree_meta_by_entry_id.get(&entry.id) {
            return Some(meta.resolved_uri.clone());
        }
        let collection = self.collections.get(&entry.collection)?;
        let pattern = collection.route.as_deref()?;
        Some(substitute_entry_route(pattern, entry, ""))
    }

    fn compute_term_uris(&mut self) {
        let mut term_ids: Vec<String> = self.terms_by_id.keys().cloned().collect();
        term_ids.sort();

        for id in term_ids {
            let (computed, site, taxonomy, slug) = {
                let term = &self.terms_by_id[&id];
                let computed = self
                    .taxonomies
                    .get(&term.taxonomy)
                    .and_then(|tax| tax.route.as_deref())
                    .map(|pattern| substitute_term_route(pattern, term));
                (
                    computed,
                    term.site.clone(),
                    term.taxonomy.clone(),
                    term.slug.clone(),
                )
            };
            if let Some(term_arc) = self.terms_by_id.get_mut(&id)
                && term_arc.uri != computed
            {
                Arc::make_mut(term_arc).uri = computed;
            }
            self.terms_by_slug
                .entry((site.clone(), taxonomy, slug.clone()))
                .or_insert_with(|| id.clone());
            self.terms_by_site_slug
                .entry((site, slug))
                .or_insert_with(|| id);
        }
    }

    fn build_unique_field_index(&mut self) {
        let mut fields_by_collection: HashMap<String, HashSet<String>> = HashMap::new();

        // Always index `slug` for every registered collection.
        for (col_handle, col_cfg) in &self.collections {
            fields_by_collection
                .entry(col_handle.clone())
                .or_default()
                .insert("slug".to_owned());

            if let Some(default_bp_key) = col_cfg.default_blueprint.as_deref()
                && let Some(bp) = self.resolve_collection_blueprint(default_bp_key, col_handle)
                && let Some(resolved) = self.resolved_blueprints.get(&bp.key())
            {
                let set = fields_by_collection.entry(col_handle.clone()).or_default();
                for rf in resolved.iter() {
                    if rf
                        .field
                        .validate
                        .iter()
                        .any(|r| matches!(r, ValidationRule::UniqueInCollection))
                    {
                        set.insert(rf.field.handle.clone());
                    }
                }
            }
        }

        // Include any `UniqueInCollection` field from blueprints scoped to `collections/{col}/*`.
        for (bp_key, resolved) in &self.resolved_blueprints {
            if let Some(rest) = bp_key.strip_prefix("collections/")
                && let Some((col_handle, _)) = rest.split_once('/')
            {
                for rf in resolved.iter() {
                    if rf
                        .field
                        .validate
                        .iter()
                        .any(|r| matches!(r, ValidationRule::UniqueInCollection))
                    {
                        fields_by_collection
                            .entry(col_handle.to_owned())
                            .or_default()
                            .insert(rf.field.handle.clone());
                    }
                }
            }
        }

        // Also cover any blueprint explicitly attached to an entry (even outside `collections/{col}/`).
        for entry in self.entries_by_id.values() {
            if let Some(bp) = self.blueprint_for_entry(entry)
                && let Some(resolved) = self.resolved_blueprints.get(&bp.key())
            {
                for rf in resolved.iter() {
                    if rf
                        .field
                        .validate
                        .iter()
                        .any(|r| matches!(r, ValidationRule::UniqueInCollection))
                    {
                        fields_by_collection
                            .entry(entry.collection.clone())
                            .or_default()
                            .insert(rf.field.handle.clone());
                    }
                }
            }
        }

        for (col, handles) in &fields_by_collection {
            for handle in handles {
                self.indexed_unique_fields
                    .insert((col.clone(), handle.clone()));
            }
        }

        let mut entry_ids: Vec<&String> = self.entries_by_id.keys().collect();
        entry_ids.sort();

        for id in entry_ids {
            let entry = &self.entries_by_id[id];
            let Some(handles) = fields_by_collection.get(&entry.collection) else {
                continue;
            };
            for handle in handles {
                if let Some(val) = entry.data.get(handle) {
                    let key = UniqueValueKey::from_field_value(val);
                    self.unique_field_index
                        .entry((entry.collection.clone(), entry.site.clone(), handle.clone()))
                        .or_default()
                        .entry(key)
                        .and_modify(|owners| owners.record(&entry.id))
                        .or_insert_with(|| UniqueOwners::new(entry.id.clone()));
                }
                if handle == "slug" {
                    let slug_key = UniqueValueKey::String(entry.slug.clone());
                    self.unique_field_index
                        .entry((entry.collection.clone(), entry.site.clone(), handle.clone()))
                        .or_default()
                        .entry(slug_key)
                        .and_modify(|owners| owners.record(&entry.id))
                        .or_insert_with(|| UniqueOwners::new(entry.id.clone()));
                }
            }
        }
    }

    fn compute_backlinks(&mut self) {
        let mut entry_ids: Vec<String> = self.entries_by_id.keys().cloned().collect();
        entry_ids.sort();

        let mut new_backlinks: HashMap<String, HashSet<String>> = HashMap::new();

        for id in entry_ids {
            let entry = &self.entries_by_id[&id];
            let Some(bp) = self.blueprint_for_entry(entry) else {
                continue;
            };
            let Some(resolved) = self.resolved_fields_for_blueprint(bp) else {
                continue;
            };
            self.collect_backlinks_from_resolved(
                &id,
                &entry.site,
                &resolved,
                &entry.data,
                0,
                &mut new_backlinks,
            );
        }

        self.backlinks = new_backlinks;
    }

    fn collect_backlinks_from_resolved(
        &self,
        source_entry_id: &str,
        site: &str,
        fields: &[ResolvedField],
        data: &IndexMap<String, FieldValue>,
        depth: usize,
        backlinks: &mut HashMap<String, HashSet<String>>,
    ) {
        if depth > MAX_NESTING_DEPTH {
            return;
        }
        for rf in fields {
            self.collect_backlinks_for_field(
                source_entry_id,
                site,
                &rf.field,
                data,
                depth,
                backlinks,
            );
        }
    }

    fn collect_backlinks_from_map(
        &self,
        source_entry_id: &str,
        site: &str,
        fields: &[FieldDefinition],
        data: &IndexMap<String, FieldValue>,
        depth: usize,
        backlinks: &mut HashMap<String, HashSet<String>>,
    ) {
        if depth > MAX_NESTING_DEPTH {
            return;
        }
        for field in fields {
            self.collect_backlinks_for_field(source_entry_id, site, field, data, depth, backlinks);
        }
    }

    fn collect_backlinks_for_field(
        &self,
        source_entry_id: &str,
        site: &str,
        field: &FieldDefinition,
        data: &IndexMap<String, FieldValue>,
        depth: usize,
        backlinks: &mut HashMap<String, HashSet<String>>,
    ) {
        let Some(val) = data.get(&field.handle) else {
            return;
        };
        match field.field_type {
            FieldType::Entries => {
                let allowed_collections = extract_string_array_config(&field.config, "collections");
                for target_ref in extract_reference_strings(val) {
                    if let Some(target_id) =
                        self.resolve_entry_reference(target_ref, &allowed_collections, site)
                    {
                        backlinks
                            .entry(target_id)
                            .or_default()
                            .insert(source_entry_id.to_owned());
                    }
                }
            }

            FieldType::Terms => {
                let allowed_taxonomies = extract_string_array_config(&field.config, "taxonomies");
                for target_ref in extract_reference_strings(val) {
                    if let Some(target_id) =
                        self.resolve_term_reference(target_ref, &allowed_taxonomies, site)
                    {
                        backlinks
                            .entry(target_id)
                            .or_default()
                            .insert(source_entry_id.to_owned());
                    }
                }
            }

            FieldType::Link => {
                if let FieldValue::Map(map) = val
                    && matches!(map.get("kind"), Some(FieldValue::String(k)) if k == "entry")
                    && let Some(FieldValue::String(target_ref)) = map.get("entry_id")
                {
                    let allowed_collections =
                        extract_string_array_config(&field.config, "collections");
                    if let Some(target_id) =
                        self.resolve_entry_reference(target_ref, &allowed_collections, site)
                    {
                        backlinks
                            .entry(target_id)
                            .or_default()
                            .insert(source_entry_id.to_owned());
                    }
                }
            }

            FieldType::Group => {
                if let FieldValue::Map(child_map) = val
                    && let Some(child_defs) = extract_resolved_group_fields(field)
                {
                    self.collect_backlinks_from_map(
                        source_entry_id,
                        site,
                        &child_defs,
                        child_map,
                        depth + 1,
                        backlinks,
                    );
                }
            }

            FieldType::Replicator => {
                if let FieldValue::Replicator(blocks_val) = val {
                    for block in blocks_val {
                        if let Some(block_bp) = self.blocks.get(&block.block_type)
                            && let Some(resolved) = self.resolved_fields_for_blueprint(block_bp)
                        {
                            self.collect_backlinks_from_resolved(
                                source_entry_id,
                                site,
                                &resolved,
                                &block.values,
                                depth + 1,
                                backlinks,
                            );
                        }
                    }
                }
            }

            FieldType::Aesop => {
                if let FieldValue::Aesop(nodes) = val {
                    for node in nodes {
                        if let AesopNode::Set {
                            block_type, values, ..
                        } = node
                            && let Some(block_bp) = self.blocks.get(block_type)
                            && let Some(resolved) = self.resolved_fields_for_blueprint(block_bp)
                        {
                            self.collect_backlinks_from_resolved(
                                source_entry_id,
                                site,
                                &resolved,
                                values,
                                depth + 1,
                                backlinks,
                            );
                        }
                    }
                }
            }

            _ => {}
        }
    }

    pub(crate) fn resolve_entry_reference(
        &self,
        id_or_slug: &str,
        allowed_collections: &[String],
        site: &str,
    ) -> Option<String> {
        if id_or_slug.trim().is_empty() {
            return None;
        }

        // 1. Direct entry ID lookup (exact ID is unambiguous across sites when allowed_collections permits).
        if let Some(target) = self.entries_by_id.get(id_or_slug)
            && (allowed_collections.is_empty()
                || allowed_collections.iter().any(|c| c == &target.collection))
        {
            return Some(target.id.clone());
        }

        // 2. O(1) / O(|allowed_collections|) slug lookup scoped to the requesting site and allowed collections.
        if allowed_collections.is_empty() {
            return self
                .entries_by_site_slug
                .get(&(site.to_owned(), id_or_slug.to_owned()))
                .cloned();
        }

        let mut best: Option<&str> = None;
        for col in allowed_collections {
            if let Some(candidate) =
                self.entries_by_slug
                    .get(&(site.to_owned(), col.clone(), id_or_slug.to_owned()))
                && best.is_none_or(|cur| candidate.as_str() < cur)
            {
                best = Some(candidate.as_str());
            }
        }
        best.map(str::to_owned)
    }

    pub(crate) fn resolve_term_reference(
        &self,
        slug_or_id: &str,
        allowed_taxonomies: &[String],
        site: &str,
    ) -> Option<String> {
        if slug_or_id.trim().is_empty() {
            return None;
        }

        // 1. Direct term ID lookup.
        if let Some(target) = self.terms_by_id.get(slug_or_id)
            && (allowed_taxonomies.is_empty()
                || allowed_taxonomies.iter().any(|t| t == &target.taxonomy))
        {
            return Some(target.id.clone());
        }

        // 2. O(1) / O(|allowed_taxonomies|) slug lookup scoped to site and allowed taxonomies.
        if allowed_taxonomies.is_empty() {
            return self
                .terms_by_site_slug
                .get(&(site.to_owned(), slug_or_id.to_owned()))
                .cloned();
        }

        let mut best: Option<&str> = None;
        for tax in allowed_taxonomies {
            if let Some(candidate) =
                self.terms_by_slug
                    .get(&(site.to_owned(), tax.clone(), slug_or_id.to_owned()))
                && best.is_none_or(|cur| candidate.as_str() < cur)
            {
                best = Some(candidate.as_str());
            }
        }
        best.map(str::to_owned)
    }

    fn run_full_validation(&self, issues: &mut Vec<ValidationDiagnostic>) {
        let lookup = CachedAssetLookup::new(self);

        // 1. Validate all entries (lineage + blueprint rules).
        let mut entry_ids: Vec<&String> = self.entries_by_id.keys().collect();
        entry_ids.sort();

        issues.extend(
            map_in_parallel(&entry_ids, |id| {
                let mut found = Vec::new();
                self.validate_entry_with_lookup(&self.entries_by_id[*id], &lookup, &mut found);
                found
            })
            .into_iter()
            .flatten(),
        );

        // 2. Validate all terms that have a matching blueprint.
        let mut term_ids: Vec<&String> = self.terms_by_id.keys().collect();
        term_ids.sort();
        for id in term_ids {
            let term = &self.terms_by_id[id];
            if let Some(bp) = self.blueprint_for_term(term) {
                let file = posix_path(&term.source_path);
                let ctx = ValidationContext::new(&self.fieldsets, &self.blocks)
                    .with_file(file)
                    .with_site(&term.site)
                    .with_referential(&lookup)
                    .with_resolved_blueprints(&self.resolved_blueprints);
                issues.extend(self.validate_data_for_blueprint(bp, &term.data, &ctx));
            }
        }

        // 3. Validate all globals that have a matching blueprint (merging fallback-site values for
        //    secondary sites so inherited required fields pass validation).
        let mut global_keys: Vec<&(String, String)> = self.globals.keys().collect();
        global_keys.sort();
        for key in global_keys {
            let global = &self.globals[key];
            if let Some(bp) = self.blueprint_for_global(global) {
                let file = posix_path(&global.source_path);
                let ctx = ValidationContext::new(&self.fieldsets, &self.blocks)
                    .with_file(file)
                    .with_site(&global.site)
                    .with_referential(&lookup)
                    .with_resolved_blueprints(&self.resolved_blueprints);
                let effective = self.build_effective_global_data(global);
                issues.extend(self.validate_data_for_blueprint(bp, &effective, &ctx));
            }
        }

        // 4. Validate all forms reference an existing form-safe blueprint.
        for (handle, form) in &self.forms {
            let file = format!("content/forms/{handle}.yaml");
            let bp_key = form.resolved_blueprint_key();
            match self.blueprints.get(&bp_key) {
                None => {
                    issues.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Schema,
                        file,
                        field_path: Some("blueprint".to_owned()),
                        rule: "missing_form_blueprint".to_owned(),
                        expected: format!("Existing form blueprint at blueprints/{bp_key}.yaml"),
                        actual: bp_key.clone(),
                        message: format!(
                            "Form '{handle}' references missing blueprint '{bp_key}'."
                        ),
                        fix_hint: format!(
                            "Create blueprints/{bp_key}.yaml or update 'blueprint' in content/forms/{handle}.yaml."
                        ),
                    });
                }
                Some(bp) => match bp.resolve_fields(&self.fieldsets, &self.blocks) {
                    Err(err) => {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            category: DiagnosticCategory::Schema,
                            file: format!("blueprints/{bp_key}.yaml"),
                            field_path: None,
                            rule: "invalid_form_blueprint".to_owned(),
                            expected: "Valid form-safe blueprint".to_owned(),
                            actual: bp_key.clone(),
                            message: err.to_string(),
                            fix_hint: "Replace disallowed admin-only CMS fieldtypes with form-safe fieldtypes."
                                .to_owned(),
                        });
                    }
                    Ok(resolved) => {
                        if form.spam.honeypot_enabled
                            && resolved
                                .iter()
                                .any(|rf| rf.field.handle == form.spam.honeypot_field)
                        {
                            issues.push(ValidationDiagnostic {
                                severity: DiagnosticSeverity::Error,
                                category: DiagnosticCategory::Schema,
                                file,
                                field_path: Some("spam.honeypot_field".to_owned()),
                                rule: "honeypot_field_collision".to_owned(),
                                expected: "Honeypot field handle distinct from blueprint field handles".to_owned(),
                                actual: form.spam.honeypot_field.clone(),
                                message: format!(
                                    "Form '{handle}' honeypot field '{}' collides with a data field in blueprint '{bp_key}'.",
                                    form.spam.honeypot_field
                                ),
                                fix_hint: "Rename spam.honeypot_field (e.g. '_hp_website') or rename the conflicting blueprint field.".to_owned(),
                            });
                        }
                    }
                },
            }
        }
    }

    fn validate_entry_with_lookup(
        &self,
        entry: &Entry,
        lookup: &CachedAssetLookup<'_>,
        issues: &mut Vec<ValidationDiagnostic>,
    ) {
        let lineage_has_errors = self.validate_entry_lineage(entry, issues);

        if let Some(bp) = self.blueprint_for_entry(entry) {
            let file = posix_path(&entry.source_path);
            let ctx = ValidationContext::new(&self.fieldsets, &self.blocks)
                .with_file(file)
                .with_site(&entry.site)
                .with_collection(&entry.collection)
                .with_entry_id(&entry.id)
                .with_referential(lookup)
                .with_resolved_blueprints(&self.resolved_blueprints);

            if entry.origin_id.is_some() && !lineage_has_errors {
                let effective = self.build_effective_data_for_validation(entry, bp);
                issues.extend(self.validate_entry_data_against_blueprint(bp, &effective, &ctx));
            } else {
                issues.extend(self.validate_entry_data_against_blueprint(
                    bp,
                    &entry.data,
                    &ctx,
                ));
            }
        }
    }

    /// Validates R1.1 §1.3 multi-site `origin_id` lineage rules for `entry`.
    ///
    /// Returns `true` if a blocking lineage error (`origin_cycle`, `origin_not_found`, or
    /// `origin_collection_mismatch`) was emitted.
    pub(crate) fn validate_entry_lineage(
        &self,
        entry: &Entry,
        issues: &mut Vec<ValidationDiagnostic>,
    ) -> bool {
        let Some(direct_origin_id) = entry.origin_id.as_deref() else {
            return false;
        };

        let file = posix_path(&entry.source_path);
        let mut has_error = false;

        // Walk origin_id chain for cycles, dangling IDs, and cross-collection mismatches.
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(entry.id.as_str());
        let mut current_origin_id = direct_origin_id;

        for hop in 0..=MAX_LINEAGE_HOPS {
            if !visited.insert(current_origin_id) || hop == MAX_LINEAGE_HOPS {
                issues.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Lineage,
                    file: file.clone(),
                    field_path: Some("meta.origin_id".to_owned()),
                    rule: "origin_cycle".to_owned(),
                    expected: "Acyclic origin_id lineage chain (<= 16 hops)".to_owned(),
                    actual: truncate_actual(direct_origin_id),
                    message: format!(
                        "Entry '{}' has a cyclic or overly deep origin_id chain via '{current_origin_id}'.",
                        entry.id
                    ),
                    fix_hint: format!(
                        "Break the origin_id cycle on entry '{}' so it points to a root origin entry.",
                        entry.id
                    ),
                });
                has_error = true;
                break;
            }

            let Some(origin_entry) = self.entries_by_id.get(current_origin_id) else {
                issues.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Lineage,
                    file: file.clone(),
                    field_path: Some("meta.origin_id".to_owned()),
                    rule: "origin_not_found".to_owned(),
                    expected: format!("Existing origin entry in collection '{}'", entry.collection),
                    actual: truncate_actual(current_origin_id),
                    message: format!(
                        "Entry '{}' references missing origin_id '{current_origin_id}'.",
                        entry.id
                    ),
                    fix_hint: format!(
                        "Point 'origin_id' to an existing entry ID in collection '{}' or remove 'origin_id'.",
                        entry.collection
                    ),
                });
                has_error = true;
                break;
            };

            if origin_entry.collection != entry.collection {
                issues.push(ValidationDiagnostic {
                    severity: DiagnosticSeverity::Error,
                    category: DiagnosticCategory::Lineage,
                    file: file.clone(),
                    field_path: Some("meta.origin_id".to_owned()),
                    rule: "origin_collection_mismatch".to_owned(),
                    expected: format!("Origin entry in collection '{}'", entry.collection),
                    actual: format!("{} (collection '{}')", origin_entry.id, origin_entry.collection),
                    message: format!(
                        "Entry '{}' in collection '{}' references origin '{}' in different collection '{}'.",
                        entry.id, entry.collection, origin_entry.id, origin_entry.collection
                    ),
                    fix_hint: format!(
                        "Reference an origin entry from collection '{}' instead of '{}'.",
                        entry.collection, origin_entry.collection
                    ),
                });
                has_error = true;
                break;
            }

            match origin_entry.origin_id.as_deref() {
                Some(next_id) => current_origin_id = next_id,
                None => break,
            }
        }

        // Check for non-localizable local overrides (`DiagnosticSeverity::Warning`).
        // Per R1.1 §1.3, `slug` is always per-site/localizable.
        if let Some(bp) = self.blueprint_for_entry(entry)
            && let Some(resolved) = self.resolved_fields_for_blueprint(bp)
        {
            let root = self.walk_to_root_origin(entry);
            for rf in resolved.iter() {
                if !rf.field.localizable
                    && rf.field.handle != "slug"
                    && let Some(val) = entry.data.get(&rf.field.handle)
                {
                    let field_path = join_field_path("data", &rf.field.handle);
                    if self.field_has_nested_localizable(&rf.field) {
                        self.validate_nested_localizable_overrides(
                            entry,
                            root.data.get(&rf.field.handle),
                            &root.id,
                            &file,
                            &rf.field,
                            val,
                            &field_path,
                            0,
                            issues,
                        );
                    } else {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.clone(),
                            field_path: Some(field_path.clone()),
                            rule: "non_localizable_override".to_owned(),
                            expected: "Omitted on localized entry (inherited from origin_id)"
                                .to_owned(),
                            actual: summarize_field_value(val),
                            message: format!(
                                "Localized entry '{}' sets non-localizable field '{}' locally; it is ignored at runtime in favor of origin '{}'.",
                                entry.id, rf.field.handle, direct_origin_id
                            ),
                            fix_hint: format!(
                                "Remove '{}' from localized entry '{}' so it inherits cleanly from origin '{}', or mark the field localizable: true in the blueprint.",
                                rf.field.handle, entry.id, direct_origin_id
                            ),
                        });
                    }
                }
            }
        }

        has_error
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_nested_localizable_overrides(
        &self,
        entry: &Entry,
        root_val: Option<&FieldValue>,
        root_origin_id: &str,
        file: &str,
        field: &FieldDefinition,
        local_val: &FieldValue,
        field_path: &str,
        depth: usize,
        issues: &mut Vec<ValidationDiagnostic>,
    ) {
        if depth >= MAX_NESTING_DEPTH {
            return;
        }
        match (field.field_type, local_val) {
            (FieldType::Group, FieldValue::Map(map)) => {
                let root_map = match root_val {
                    Some(FieldValue::Map(m)) => Some(m),
                    _ => None,
                };
                for child in field.resolve_group_children(&self.fieldsets, &self.blocks) {
                    if !child.localizable
                        && let Some(cv) = map.get(&child.handle)
                    {
                        let child_path = format!("{field_path}.{}", child.handle);
                        if self.field_has_nested_localizable(&child) {
                            self.validate_nested_localizable_overrides(
                                entry,
                                root_map.and_then(|m| m.get(&child.handle)),
                                root_origin_id,
                                file,
                                &child,
                                cv,
                                &child_path,
                                depth + 1,
                                issues,
                            );
                        } else {
                            issues.push(ValidationDiagnostic {
                                severity: DiagnosticSeverity::Warning,
                                category: DiagnosticCategory::Lineage,
                                file: file.to_owned(),
                                field_path: Some(child_path.clone()),
                                rule: "non_localizable_override".to_owned(),
                                expected: "Omitted on localized entry (inherited from origin_id)"
                                    .to_owned(),
                                actual: summarize_field_value(cv),
                                message: format!(
                                    "Localized entry '{}' sets non-localizable nested field '{}' locally; it is ignored at runtime in favor of origin '{}'.",
                                    entry.id, child_path, root_origin_id
                                ),
                                fix_hint: format!(
                                    "Remove '{}' from localized entry '{}' or mark it localizable: true in the blueprint.",
                                    child_path, entry.id
                                ),
                            });
                        }
                    }
                }
            }
            (FieldType::Replicator, FieldValue::Replicator(local_blocks)) => {
                let root_blocks = match root_val {
                    Some(FieldValue::Replicator(b)) => b.as_slice(),
                    _ => &[],
                };
                let mut seen_ids: HashSet<(&str, &str)> = HashSet::new();
                for (idx, lb) in local_blocks.iter().enumerate() {
                    let matched_root = root_blocks
                        .iter()
                        .find(|rb| rb.id == lb.id && rb.block_type == lb.block_type);
                    let block_path = format!("{field_path}[{idx}]");
                    let Some(rb) = matched_root else {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(block_path),
                            rule: "orphaned_block_localization".to_owned(),
                            expected: format!(
                                "Block id matching an origin block in '{}'",
                                root_origin_id
                            ),
                            actual: format!("id={} (type={})", lb.id, lb.block_type),
                            message: format!(
                                "Localized entry '{}' contains block '{}' (type '{}') that does not exist on origin '{}'; it is ignored at runtime.",
                                entry.id, lb.id, lb.block_type, root_origin_id
                            ),
                            fix_hint: format!(
                                "Match block ids with origin '{}', remove the orphaned block, or mark '{}' localizable: true to manage blocks independently per site.",
                                root_origin_id, field.handle
                            ),
                        });
                        continue;
                    };
                    if !seen_ids.insert((lb.id.as_str(), lb.block_type.as_str())) {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(block_path.clone()),
                            rule: "duplicate_block_localization".to_owned(),
                            expected: format!("Unique localized override per origin block id '{}'", lb.id),
                            actual: format!("duplicate id={} (type={})", lb.id, lb.block_type),
                            message: format!(
                                "Localized entry '{}' declares duplicate override for block '{}' (type '{}'); only the first entry is applied at runtime.",
                                entry.id, lb.id, lb.block_type
                            ),
                            fix_hint: format!(
                                "Remove the duplicate block '{}' entry from '{}'.",
                                lb.id, field_path
                            ),
                        });
                        continue;
                    }
                    if lb.enabled != rb.enabled {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(format!("{block_path}.enabled")),
                            rule: "non_localizable_override".to_owned(),
                            expected: format!("enabled={} (inherited from origin '{}')", rb.enabled, root_origin_id),
                            actual: format!("enabled={}", lb.enabled),
                            message: format!(
                                "Localized entry '{}' overrides block '{}.enabled' locally; block visibility is inherited from origin '{}'.",
                                entry.id, block_path, root_origin_id
                            ),
                            fix_hint: format!(
                                "Remove 'enabled' from localized block '{}' or mark '{}' localizable: true.",
                                lb.id, field.handle
                            ),
                        });
                    }
                    if let Some(block_bp) = self.blocks.get(&lb.block_type)
                        && let Some(resolved) = self.resolved_fields_for_blueprint(block_bp)
                    {
                        for rf in resolved.iter() {
                            if !rf.field.localizable
                                && let Some(bv) = lb.values.get(&rf.field.handle)
                            {
                                let bv_path = format!("{block_path}.{}", rf.field.handle);
                                if self.field_has_nested_localizable(&rf.field) {
                                    self.validate_nested_localizable_overrides(
                                        entry,
                                        rb.values.get(&rf.field.handle),
                                        root_origin_id,
                                        file,
                                        &rf.field,
                                        bv,
                                        &bv_path,
                                        depth + 1,
                                        issues,
                                    );
                                } else {
                                    issues.push(ValidationDiagnostic {
                                        severity: DiagnosticSeverity::Warning,
                                        category: DiagnosticCategory::Lineage,
                                        file: file.to_owned(),
                                        field_path: Some(bv_path.clone()),
                                        rule: "non_localizable_override".to_owned(),
                                        expected: "Omitted on localized entry (inherited from origin_id)"
                                            .to_owned(),
                                        actual: summarize_field_value(bv),
                                        message: format!(
                                            "Localized entry '{}' sets non-localizable block field '{}' locally; it is ignored at runtime in favor of origin '{}'.",
                                            entry.id, bv_path, root_origin_id
                                        ),
                                        fix_hint: format!(
                                            "Remove '{}' from localized entry '{}' or mark it localizable: true in blocks/{}.yaml.",
                                            rf.field.handle, entry.id, lb.block_type
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            (FieldType::Aesop, FieldValue::Aesop(local_nodes)) => {
                let root_nodes = match root_val {
                    Some(FieldValue::Aesop(n)) => n.as_slice(),
                    _ => &[],
                };
                let mut seen_ids: HashSet<(&str, &str)> = HashSet::new();
                for (idx, ln) in local_nodes.iter().enumerate() {
                    let block_path = format!("{field_path}[{idx}]");
                    let AesopNode::Set {
                        id,
                        block_type,
                        enabled,
                        values,
                    } = ln
                    else {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(block_path),
                            rule: "non_localizable_override".to_owned(),
                            expected: format!(
                                "Omitted on localized entry (prose nodes are inherited from origin '{}')",
                                root_origin_id
                            ),
                            actual: "prose".to_owned(),
                            message: format!(
                                "Localized entry '{}' contains a local Aesop prose node in non-localizable field '{}'; it is ignored at runtime in favor of origin '{}'.",
                                entry.id, field.handle, root_origin_id
                            ),
                            fix_hint: format!(
                                "Remove local prose nodes from '{}' or mark '{}' localizable: true in the blueprint.",
                                entry.id, field.handle
                            ),
                        });
                        continue;
                    };
                    let matched_root = root_nodes.iter().find_map(|rn| match rn {
                        AesopNode::Set {
                            id: r_id,
                            block_type: r_bt,
                            enabled: r_enabled,
                            values: r_vals,
                        } if r_id == id && r_bt == block_type => Some((*r_enabled, r_vals)),
                        _ => None,
                    });
                    let Some((r_enabled, rb_values)) = matched_root else {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(block_path),
                            rule: "orphaned_block_localization".to_owned(),
                            expected: format!(
                                "Block id matching an origin block in '{}'",
                                root_origin_id
                            ),
                            actual: format!("id={id} (type={block_type})"),
                            message: format!(
                                "Localized entry '{}' contains block '{}' (type '{}') that does not exist on origin '{}'; it is ignored at runtime.",
                                entry.id, id, block_type, root_origin_id
                            ),
                            fix_hint: format!(
                                "Match block ids with origin '{}', remove the orphaned block, or mark '{}' localizable: true to manage blocks independently per site.",
                                root_origin_id, field.handle
                            ),
                        });
                        continue;
                    };
                    if !seen_ids.insert((id.as_str(), block_type.as_str())) {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(block_path.clone()),
                            rule: "duplicate_block_localization".to_owned(),
                            expected: format!("Unique localized override per origin block id '{id}'"),
                            actual: format!("duplicate id={id} (type={block_type})"),
                            message: format!(
                                "Localized entry '{}' declares duplicate override for block '{id}' (type '{block_type}'); only the first entry is applied at runtime.",
                                entry.id
                            ),
                            fix_hint: format!(
                                "Remove the duplicate block '{id}' entry from '{field_path}'."
                            ),
                        });
                        continue;
                    }
                    if *enabled != r_enabled {
                        issues.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Lineage,
                            file: file.to_owned(),
                            field_path: Some(format!("{block_path}.enabled")),
                            rule: "non_localizable_override".to_owned(),
                            expected: format!("enabled={r_enabled} (inherited from origin '{root_origin_id}')"),
                            actual: format!("enabled={enabled}"),
                            message: format!(
                                "Localized entry '{}' overrides block '{block_path}.enabled' locally; block visibility is inherited from origin '{root_origin_id}'.",
                                entry.id
                            ),
                            fix_hint: format!(
                                "Remove 'enabled' from localized block '{id}' or mark '{}' localizable: true.",
                                field.handle
                            ),
                        });
                    }
                    if let Some(block_bp) = self.blocks.get(block_type)
                        && let Some(resolved) = self.resolved_fields_for_blueprint(block_bp)
                    {
                        for rf in resolved.iter() {
                            if !rf.field.localizable
                                && let Some(bv) = values.get(&rf.field.handle)
                            {
                                let bv_path = format!("{block_path}.{}", rf.field.handle);
                                if self.field_has_nested_localizable(&rf.field) {
                                    self.validate_nested_localizable_overrides(
                                        entry,
                                        rb_values.get(&rf.field.handle),
                                        root_origin_id,
                                        file,
                                        &rf.field,
                                        bv,
                                        &bv_path,
                                        depth + 1,
                                        issues,
                                    );
                                } else {
                                    issues.push(ValidationDiagnostic {
                                        severity: DiagnosticSeverity::Warning,
                                        category: DiagnosticCategory::Lineage,
                                        file: file.to_owned(),
                                        field_path: Some(bv_path.clone()),
                                        rule: "non_localizable_override".to_owned(),
                                        expected: "Omitted on localized entry (inherited from origin_id)"
                                            .to_owned(),
                                        actual: summarize_field_value(bv),
                                        message: format!(
                                            "Localized entry '{}' sets non-localizable block field '{}' locally; it is ignored at runtime in favor of origin '{}'.",
                                            entry.id, bv_path, root_origin_id
                                        ),
                                        fix_hint: format!(
                                            "Remove '{}' from localized entry '{}' or mark it localizable: true in blocks/{}.yaml.",
                                            rf.field.handle, entry.id, block_type
                                        ),
                                    });
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Returns `true` if `blueprint` resolves a field with the given `handle`.
    #[must_use]
    pub fn blueprint_declares_field(&self, blueprint: &Blueprint, handle: &str) -> bool {
        self.resolved_fields_for_blueprint(blueprint)
            .is_some_and(|resolved| resolved.iter().any(|rf| rf.field.handle == handle))
    }

    pub(crate) fn validate_data_for_blueprint(
        &self,
        blueprint: &Blueprint,
        data: &IndexMap<String, FieldValue>,
        ctx: &ValidationContext<'_>,
    ) -> Vec<ValidationDiagnostic> {
        let Some(resolved) = self.resolved_fields_for_blueprint(blueprint) else {
            return validate_data(blueprint, data, ctx);
        };
        let bp_key = blueprint.key();
        validate_data_with_resolved(&bp_key, &resolved, data, ctx)
    }

    /// Validates entry `data` against `blueprint`, omitting the envelope-persisted `"slug"` key
    /// when `blueprint` does not explicitly declare a `"slug"` field (preventing spurious
    /// `unknown_field` errors on disk round-trips while keeping `"slug"` validation intact when
    /// the blueprint declares `"slug"`).
    pub fn validate_entry_data_against_blueprint(
        &self,
        blueprint: &Blueprint,
        data: &IndexMap<String, FieldValue>,
        ctx: &ValidationContext<'_>,
    ) -> Vec<ValidationDiagnostic> {
        let Some(resolved) = self.resolved_fields_for_blueprint(blueprint) else {
            return validate_data(blueprint, data, ctx);
        };
        let bp_key = blueprint.key();
        let declares_slug = resolved.iter().any(|rf| rf.field.handle == "slug");
        if data.contains_key("slug") && !declares_slug {
            let mut filtered = data.clone();
            filtered.shift_remove("slug");
            validate_data_with_resolved(&bp_key, &resolved, &filtered, ctx)
        } else {
            validate_data_with_resolved(&bp_key, &resolved, data, ctx)
        }
    }

    /// Builds an effective merged data map for validating a localized entry (`origin_id.is_some()`),
    /// inheriting non-localizable fields and omitted localizable fields from the origin chain while
    /// preserving any unknown local keys so `unknown_field` validation still catches them.
    pub(crate) fn build_effective_data_for_validation(
        &self,
        entry: &Entry,
        blueprint: &Blueprint,
    ) -> IndexMap<String, FieldValue> {
        let Some(resolved) = self.resolved_fields_for_blueprint(blueprint) else {
            return entry.data.clone();
        };

        let mut merged = IndexMap::with_capacity(entry.data.len() + resolved.len());
        let mut declared: HashSet<&str> = HashSet::with_capacity(resolved.len());

        for rf in resolved.iter() {
            declared.insert(rf.field.handle.as_str());
            if rf.field.handle == "slug" {
                let slug_val = entry
                    .data
                    .get("slug")
                    .cloned()
                    .unwrap_or_else(|| FieldValue::String(entry.slug.clone()));
                merged.insert("slug".to_owned(), slug_val);
            } else if !rf.field.localizable {
                let resolved_val = if entry.origin_id.is_some()
                    && self.field_has_nested_localizable(&rf.field)
                {
                    self.resolve_partially_localizable_field_with_options(entry, &rf.field, true)
                } else {
                    self.resolve_entry_field(entry, &rf.field.handle)
                };
                if !matches!(resolved_val, FieldValue::Null) {
                    merged.insert(rf.field.handle.clone(), resolved_val);
                }
            } else if let Some(val) = entry.data.get(&rf.field.handle) {
                merged.insert(rf.field.handle.clone(), val.clone());
            } else if let Some(inherited) = self.find_inherited_localizable(entry, &rf.field.handle)
            {
                merged.insert(rf.field.handle.clone(), inherited);
            }
        }

        // Preserve any undeclared local keys so unknown_field validation still reports them.
        for (key, val) in &entry.data {
            if !declared.contains(key.as_str()) {
                merged.insert(key.clone(), val.clone());
            }
        }

        merged
    }

    fn find_inherited_localizable(&self, entry: &Entry, field_handle: &str) -> Option<FieldValue> {
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(entry.id.as_str());
        let mut current = entry;

        for _ in 0..MAX_LINEAGE_HOPS {
            let oid = current.origin_id.as_deref()?;
            if !visited.insert(oid) {
                return None;
            }
            let parent = self.entries_by_id.get(oid)?;
            if let Some(val) = parent.data.get(field_handle) {
                return Some(val.clone());
            }
            current = parent.as_ref();
        }
        None
    }
}

/// Asset lookups, hits and misses alike, keyed by `(disk, path)`.
type AssetCache = HashMap<(String, String), Option<AssetInfo>>;

/// [`ReferentialLookup`] for one full validation pass.
///
/// Everything but assets is answered from the graph's own in-memory indexes. Assets live on disk,
/// so an image shared by many entries is not read again for each of them. The cache must not outlive
/// the pass: files can change between two of them.
struct CachedAssetLookup<'a> {
    graph: &'a ContentGraph,
    assets: Mutex<AssetCache>,
}

impl<'a> CachedAssetLookup<'a> {
    fn new(graph: &'a ContentGraph) -> Self {
        Self {
            graph,
            assets: Mutex::new(HashMap::new()),
        }
    }

    fn lock_assets(&self) -> MutexGuard<'_, AssetCache> {
        self.assets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl ReferentialLookup for CachedAssetLookup<'_> {
    fn entry_exists(&self, id_or_slug: &str, allowed_collections: &[String], site: &str) -> bool {
        self.graph
            .entry_exists(id_or_slug, allowed_collections, site)
    }

    fn term_exists(&self, slug_or_id: &str, allowed_taxonomies: &[String], site: &str) -> bool {
        self.graph.term_exists(slug_or_id, allowed_taxonomies, site)
    }

    fn asset_info(&self, disk: &str, path: &str) -> Option<AssetInfo> {
        let key = (disk.to_owned(), path.to_owned());
        if let Some(known) = self.lock_assets().get(&key) {
            return known.clone();
        }
        // Read the disk without holding the lock, so threads only wait for each other's inserts.
        let info = self.graph.asset_info(disk, path);
        self.lock_assets().insert(key, info.clone());
        info
    }

    fn find_unique_conflict(
        &self,
        collection: &str,
        site: &str,
        field_handle: &str,
        value: &FieldValue,
        exclude_entry_id: Option<&str>,
    ) -> Option<String> {
        self.graph
            .find_unique_conflict(collection, site, field_handle, value, exclude_entry_id)
    }
}

impl ReferentialLookup for ContentGraph {
    fn entry_exists(&self, id_or_slug: &str, allowed_collections: &[String], site: &str) -> bool {
        self.resolve_entry_reference(id_or_slug, allowed_collections, site)
            .is_some()
    }

    fn term_exists(&self, slug_or_id: &str, allowed_taxonomies: &[String], site: &str) -> bool {
        self.resolve_term_reference(slug_or_id, allowed_taxonomies, site)
            .is_some()
    }

    fn asset_info(&self, disk: &str, path: &str) -> Option<AssetInfo> {
        let disk_root = self.config.storage.local_disk_root(disk)?;

        let disk_safe = SafePath::resolve(&self.root, disk_root).ok()?;
        let asset_safe = SafePath::resolve(disk_safe.as_path(), path).ok()?;
        let meta = std::fs::metadata(asset_safe.as_path()).ok()?;
        if !meta.is_file() {
            return None;
        }

        let rel_posix = posix_path(asset_safe.relative());
        let sidecar_mime = read_asset_sidecar_mime(disk_safe.as_path(), asset_safe.relative());
        let mime_type = sidecar_mime.or_else(|| infer_mime_from_extension(asset_safe.as_path()));

        Some(AssetInfo {
            path: rel_posix,
            mime_type,
        })
    }

    fn find_unique_conflict(
        &self,
        collection: &str,
        site: &str,
        field_handle: &str,
        value: &FieldValue,
        exclude_entry_id: Option<&str>,
    ) -> Option<String> {
        if self
            .indexed_unique_fields
            .contains(&(collection.to_owned(), field_handle.to_owned()))
        {
            let value_map = self.unique_field_index.get(&(
                collection.to_owned(),
                site.to_owned(),
                field_handle.to_owned(),
            ))?;
            let key = UniqueValueKey::from_field_value(value);
            return value_map
                .get(&key)
                .and_then(|owners| owners.find_other(exclude_entry_id));
        }

        let ids = self.entries_by_collection.get(collection)?;
        for id in ids {
            if exclude_entry_id == Some(id.as_str()) {
                continue;
            }
            let Some(entry) = self.entries_by_id.get(id) else {
                continue;
            };
            if entry.site != site {
                continue;
            }
            if entry.data.get(field_handle) == Some(value) {
                return Some(entry.id.clone());
            }
            if field_handle == "slug"
                && let FieldValue::String(candidate_slug) = value
                && entry.slug == *candidate_slug
            {
                return Some(entry.id.clone());
            }
        }
        None
    }
}

fn validate_data_with_resolved(
    blueprint_key: &str,
    resolved: &[ResolvedField],
    data: &IndexMap<String, FieldValue>,
    ctx: &ValidationContext<'_>,
) -> Vec<ValidationDiagnostic> {
    let cond_ctx = ConditionContext {
        root: data,
        local: data,
    };

    let mut diagnostics = Vec::new();
    let mut declared_handles = HashSet::with_capacity(resolved.len());

    for rf in resolved {
        declared_handles.insert(rf.field.handle.as_str());
        let field_path = join_field_path("data", &rf.field.handle);
        let value = data.get(&rf.field.handle);
        diagnostics.extend(validate_value(
            &rf.field,
            value,
            &cond_ctx,
            &field_path,
            ctx,
        ));
    }

    if !ctx.allow_unknown_fields {
        for (key, val) in data {
            if !declared_handles.contains(key.as_str()) {
                let key_path = join_field_path("data", key);
                diagnostics.push(unknown_field_error(
                    &ctx.file,
                    &key_path,
                    key,
                    blueprint_key,
                    summarize_field_value(val),
                ));
            }
        }
    }

    diagnostics
}

fn schema_coercion_error(field_path: &str, err: &BlueprintError) -> CoercionError {
    CoercionError {
        field_path: field_path.to_owned(),
        rule: "schema".to_owned(),
        expected: "valid resolved blueprint schema".to_owned(),
        actual: err.to_string(),
        message: format!("Schema resolution failed for '{field_path}': {err}"),
        fix_hint: "Fix the blueprint, fieldset, or block schema definition and retry.".to_owned(),
    }
}

fn make_duplicate_entry_id_diagnostic(
    entry_id: &str,
    duplicate_file: String,
    existing_file: &str,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Reference,
        file: duplicate_file,
        field_path: Some("meta.id".to_owned()),
        rule: "duplicate_entry_id".to_owned(),
        expected: "Unique entry ID across all collections and sites".to_owned(),
        actual: truncate_actual(entry_id),
        message: format!(
            "Duplicate entry ID '{entry_id}' collides with existing entry loaded from '{existing_file}'."
        ),
        fix_hint: format!(
            "Assign a unique 'id' to this entry so it does not collide with '{existing_file}'."
        ),
    }
}

// =============================================================================
// Disk Scanning Helpers (all paths strictly resolved via SafePath)
// =============================================================================

fn default_site_handle(config: &StokeConfig) -> String {
    config
        .default_site()
        .map(|s| s.handle.clone())
        .or_else(|| config.sites.first().map(|s| s.handle.clone()))
        .unwrap_or_else(|| "default".to_owned())
}

fn configured_site_set(config: &StokeConfig) -> HashSet<String> {
    config.sites.iter().map(|s| s.handle.clone()).collect()
}

fn load_collections_from_disk(
    root: &Path,
) -> Result<HashMap<String, Arc<CollectionConfig>>, StoreError> {
    let mut collections = HashMap::new();
    let dir_safe = SafePath::resolve(root, "content/collections")?;
    let names = match read_sorted_dir_names(dir_safe.as_path())? {
        Some(names) => names,
        None => return Ok(collections),
    };

    for name in names {
        let sub_rel = format!("content/collections/{name}");
        let sub_safe = SafePath::resolve(root, &sub_rel)?;
        let Ok(meta) = std::fs::metadata(sub_safe.as_path()) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let cfg_rel = format!("{sub_rel}/collection.yaml");
        let cfg_safe = SafePath::resolve(root, &cfg_rel)?;
        if !cfg_safe.as_path().is_file() {
            continue;
        }
        let cfg = CollectionConfig::load_from_file(root, &cfg_rel)?;
        collections.insert(cfg.handle.clone(), Arc::new(cfg));
    }

    Ok(collections)
}

fn load_collection_trees_from_disk(
    root: &Path,
    config: &StokeConfig,
) -> Result<HashMap<(String, String), Arc<CollectionTree>>, StoreError> {
    let mut trees = HashMap::new();
    let files = scan_site_scoped_yaml_dir(root, "content/trees/collections", config)?;
    for (site, stem, rel_path) in files {
        let tree = CollectionTree::load_from_file(root, &rel_path, &stem, &site)?;
        trees.insert((site, stem), Arc::new(tree));
    }
    Ok(trees)
}

type LoadedTaxonomies = (HashMap<String, Arc<TaxonomyConfig>>, HashMap<String, Arc<Term>>);

fn load_taxonomies_and_terms_from_disk(
    root: &Path,
    config: &StokeConfig,
) -> Result<LoadedTaxonomies, StoreError> {
    let mut taxonomies = HashMap::new();
    let mut terms_by_id = HashMap::new();

    let dir_safe = SafePath::resolve(root, "content/taxonomies")?;
    let names = match read_sorted_dir_names(dir_safe.as_path())? {
        Some(names) => names,
        None => return Ok((taxonomies, terms_by_id)),
    };

    for name in names {
        let tax_dir_rel = format!("content/taxonomies/{name}");
        let tax_dir_safe = SafePath::resolve(root, &tax_dir_rel)?;
        let Ok(meta) = std::fs::metadata(tax_dir_safe.as_path()) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }

        let cfg_rel = format!("{tax_dir_rel}/taxonomy.yaml");
        let cfg_safe = SafePath::resolve(root, &cfg_rel)?;
        if !cfg_safe.as_path().is_file() {
            continue;
        }
        let cfg = TaxonomyConfig::load_from_file(root, &cfg_rel)?;
        load_taxonomy_terms_from_disk(root, config, &cfg, &tax_dir_rel, &mut terms_by_id)?;
        taxonomies.insert(cfg.handle.clone(), Arc::new(cfg));
    }

    Ok((taxonomies, terms_by_id))
}

/// Loads the terms of one taxonomy from `{tax_dir_rel}/[{site}/]{slug}.yaml` into `terms_by_id`.
pub(crate) fn load_taxonomy_terms_from_disk(
    root: &Path,
    config: &StokeConfig,
    cfg: &TaxonomyConfig,
    tax_dir_rel: &str,
    terms_by_id: &mut HashMap<String, Arc<Term>>,
) -> Result<(), StoreError> {
    let tax_dir_safe = SafePath::resolve(root, tax_dir_rel)?;
    let default_site = default_site_handle(config);
    let all_sites: Vec<String> = config.sites.iter().map(|s| s.handle.clone()).collect();
    let active_sites: &[String] = if cfg.sites.is_empty() {
        &all_sites
    } else {
        &cfg.sites
    };
    let root_site = if active_sites.iter().any(|s| s == &default_site) {
        default_site.as_str()
    } else {
        active_sites
            .first()
            .map(String::as_str)
            .unwrap_or(default_site.as_str())
    };

    // Load direct term files `content/taxonomies/{handle}/{slug}.yaml`.
    if let Some(entries) = read_sorted_dir_names(tax_dir_safe.as_path())? {
        for item_name in entries {
            if item_name == "taxonomy.yaml" {
                continue;
            }
            let item_rel = format!("{tax_dir_rel}/{item_name}");
            let item_safe = SafePath::resolve(root, &item_rel)?;
            let Ok(item_meta) = std::fs::metadata(item_safe.as_path()) else {
                continue;
            };
            if item_meta.is_file() && item_name.ends_with(".yaml") {
                let term =
                    Term::load_from_file(root, &item_rel, &cfg.handle, root_site, Some(cfg))?;
                terms_by_id.insert(term.id.clone(), Arc::new(term));
            }
        }
    }

    // Load site-scoped term files `content/taxonomies/{handle}/{site}/{slug}.yaml`.
    for site in active_sites {
        let site_dir_rel = format!("{tax_dir_rel}/{site}");
        let site_dir_safe = SafePath::resolve(root, &site_dir_rel)?;
        let Some(site_items) = read_sorted_dir_names(site_dir_safe.as_path())? else {
            continue;
        };
        for item_name in site_items {
            if !item_name.ends_with(".yaml") {
                continue;
            }
            let item_rel = format!("{site_dir_rel}/{item_name}");
            let item_safe = SafePath::resolve(root, &item_rel)?;
            let Ok(item_meta) = std::fs::metadata(item_safe.as_path()) else {
                continue;
            };
            if item_meta.is_file() {
                let term =
                    Term::load_from_file(root, &item_rel, &cfg.handle, site, Some(cfg))?;
                terms_by_id.insert(term.id.clone(), Arc::new(term));
            }
        }
    }
    Ok(())
}

fn load_globals_from_disk(
    root: &Path,
    config: &StokeConfig,
) -> Result<HashMap<(String, String), Arc<GlobalSet>>, StoreError> {
    let mut globals = HashMap::new();
    let files = scan_site_scoped_yaml_dir(root, "content/globals", config)?;
    for (site, handle, rel_path) in files {
        let global = GlobalSet::load_from_file(root, &rel_path, &handle, &site)?;
        globals.insert((site, handle), Arc::new(global));
    }
    Ok(globals)
}

fn load_navigations_from_disk(
    root: &Path,
    config: &StokeConfig,
) -> Result<HashMap<(String, String), Arc<NavTree>>, StoreError> {
    let mut navs = HashMap::new();
    let files = scan_site_scoped_yaml_dir(root, "content/trees/navigations", config)?;
    for (site, handle, rel_path) in files {
        let nav = NavTree::load_from_file(root, &rel_path, &handle, &site)?;
        navs.insert((site, handle), Arc::new(nav));
    }
    Ok(navs)
}

/// Scans `{base_rel}/[{site}/]{handle}.yaml` returning `(site, handle, rel_path)` triples
/// in deterministic sorted order.
fn scan_site_scoped_yaml_dir(
    root: &Path,
    base_rel: &str,
    config: &StokeConfig,
) -> Result<Vec<(String, String, String)>, StoreError> {
    let mut results = Vec::new();
    let base_safe = SafePath::resolve(root, base_rel)?;
    let Some(names) = read_sorted_dir_names(base_safe.as_path())? else {
        return Ok(results);
    };

    let default_site = default_site_handle(config);
    let known_sites = configured_site_set(config);

    // 1. Direct root-level files (`{base_rel}/{handle}.yaml` -> default_site).
    for name in &names {
        if !name.ends_with(".yaml") {
            continue;
        }
        let rel = format!("{base_rel}/{name}");
        let safe = SafePath::resolve(root, &rel)?;
        let Ok(meta) = std::fs::metadata(safe.as_path()) else {
            continue;
        };
        if meta.is_file()
            && let Some(stem) = name.strip_suffix(".yaml")
            && !stem.is_empty()
        {
            results.push((default_site.clone(), stem.to_owned(), rel));
        }
    }

    // 2. Site subfolders (`{base_rel}/{site}/{handle}.yaml`).
    for name in &names {
        if !known_sites.contains(name.as_str()) {
            continue;
        }
        let site_rel = format!("{base_rel}/{name}");
        let site_safe = SafePath::resolve(root, &site_rel)?;
        let Some(child_names) = read_sorted_dir_names(site_safe.as_path())? else {
            continue;
        };
        for child_name in child_names {
            if !child_name.ends_with(".yaml") {
                continue;
            }
            let rel = format!("{site_rel}/{child_name}");
            let safe = SafePath::resolve(root, &rel)?;
            let Ok(meta) = std::fs::metadata(safe.as_path()) else {
                continue;
            };
            if meta.is_file()
                && let Some(stem) = child_name.strip_suffix(".yaml")
                && !stem.is_empty()
            {
                results.push((name.clone(), stem.to_owned(), rel));
            }
        }
    }

    Ok(results)
}

type LoadedForms = (IndexMap<String, Arc<FormConfig>>, HashMap<String, String>);

fn load_forms_from_disk(root: &Path) -> Result<LoadedForms, StoreError> {
    let mut forms = IndexMap::new();
    let mut etags = HashMap::new();

    let safe_dir = SafePath::resolve(root, "content/forms")?;
    let Some(names) = read_sorted_dir_names(safe_dir.as_path())? else {
        return Ok((forms, etags));
    };

    for name in names {
        if name.starts_with('.') || !name.ends_with(".yaml") {
            continue;
        }
        if forms.len() >= MAX_FORMS {
            return Err(StoreError::InvalidInput {
                message: format!(
                    "workspace exceeds maximum of {MAX_FORMS} forms in content/forms/"
                ),
            });
        }
        let rel = format!("content/forms/{name}");
        let safe_file = SafePath::resolve(root, &rel)?;
        if !safe_file.as_path().is_file() {
            continue;
        }
        let (cfg, etag) = FormConfig::load_from_file(root, &rel)?;
        let handle = cfg.handle.clone();
        if forms.contains_key(&handle) {
            return Err(StoreError::AlreadyExists {
                kind: "form",
                id: handle,
            });
        }
        forms.insert(handle.clone(), Arc::new(cfg));
        etags.insert(handle, etag);
    }

    Ok((forms, etags))
}

fn read_sorted_dir_names(dir: &Path) -> Result<Option<Vec<String>>, StoreError> {
    match std::fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => return Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreError::Io {
                path: dir.to_path_buf(),
                source,
            });
        }
    }

    let mut names = Vec::new();
    let rd = std::fs::read_dir(dir).map_err(|source| StoreError::Io {
        path: dir.to_path_buf(),
        source,
    })?;
    for item in rd {
        let item = item.map_err(|source| StoreError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        if let Some(name) = item.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    names.sort();
    Ok(Some(names))
}

// =============================================================================
// Route Normalization, Asset Sidecar, & Field Extraction Helpers
// =============================================================================

/// Returns `true` when `ext` (without leading `.`) is a recognized static/downloadable file
/// extension rather than a dotted page slug segment (e.g. `v1.2.0` -> `0`, `dr.smith` -> `smith`).
fn is_known_static_file_extension(ext: &str) -> bool {
    if crate::media::infer_mime_from_ext(ext).is_some() {
        return true;
    }
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rss"
            | "atom"
            | "map"
            | "webmanifest"
            | "wasm"
            | "gz"
            | "br"
            | "tar"
            | "tgz"
            | "yaml"
            | "yml"
            | "toml"
            | "tsv"
            | "ics"
            | "vcf"
            | "doc"
            | "docx"
            | "xls"
            | "xlsx"
            | "ppt"
            | "pptx"
            | "rtf"
            | "epub"
            | "cjs"
            | "eot"
            | "srt"
    )
}

/// Applies [`crate::config::TrailingSlashMode`] to a normalized URI path (preserving any `?query`
/// or `#fragment` suffix).
///
/// Root `"/"` always stays `"/"`, and file paths whose final segment carries a known file
/// extension (e.g. `"/sitemap.xml"`, `"/404.html"`, `"/assets/file.pdf"`) never gain a trailing
/// slash, while dotted page slugs (e.g. `"/releases/v1.2.0"`) follow the configured policy.
#[must_use]
pub fn apply_trailing_slash(path: &str, mode: crate::config::TrailingSlashMode) -> String {
    let split_idx = path.find(['?', '#']).unwrap_or(path.len());
    let (raw_path, suffix) = path.split_at(split_idx);
    let normalized = normalize_uri(raw_path);
    if mode == crate::config::TrailingSlashMode::Never || normalized == "/" {
        return if suffix.is_empty() {
            normalized
        } else {
            format!("{normalized}{suffix}")
        };
    }
    let last_segment = normalized.rsplit('/').next().unwrap_or("");
    if last_segment
        .rsplit_once('.')
        .is_some_and(|(stem, ext)| !stem.is_empty() && is_known_static_file_extension(ext))
    {
        return if suffix.is_empty() {
            normalized
        } else {
            format!("{normalized}{suffix}")
        };
    }
    if suffix.is_empty() {
        format!("{normalized}/")
    } else {
        format!("{normalized}/{suffix}")
    }
}

/// Prepends a site's normalized `url_prefix` (e.g. `"/en"`) to a site-local URI (e.g. `"/"` or
/// `"/support"`, or `"/en/lessons"` -> `"/en/en/lessons"`).
#[must_use]
pub fn prefix_site_url_path(url_prefix: &str, local_uri: &str) -> String {
    let normalized = normalize_uri(local_uri);
    let prefix = normalize_uri(url_prefix);
    if prefix == "/" {
        return normalized;
    }
    if normalized == "/" {
        prefix
    } else {
        format!("{prefix}{normalized}")
    }
}

/// Strips a site's normalized `url_prefix` from a public URI path, returning the normalized
/// site-local URI.
#[must_use]
pub fn strip_site_url_prefix(url_prefix: &str, path: &str) -> String {
    let normalized = normalize_uri(path);
    let prefix = normalize_uri(url_prefix);
    if prefix == "/" {
        return normalized;
    }
    if normalized == prefix {
        "/".to_owned()
    } else if let Some(rest) = normalized.strip_prefix(prefix.as_str())
        && rest.starts_with('/')
    {
        rest.to_owned()
    } else {
        normalized
    }
}

/// Normalizes a URI path: ensures leading `/`, collapses repeated `//`, strips trailing `/`
/// except for `"/"`.
#[must_use]
pub fn normalize_uri(raw: &str) -> String {
    let mut collapsed = String::with_capacity(raw.len() + 1);
    if !raw.starts_with('/') {
        collapsed.push('/');
    }
    let mut prev_slash = false;
    for ch in raw.chars() {
        if ch == '/' {
            if !prev_slash {
                collapsed.push('/');
            }
            prev_slash = true;
        } else {
            collapsed.push(ch);
            prev_slash = false;
        }
    }
    if collapsed.len() > 1 && collapsed.ends_with('/') {
        collapsed.pop();
    }
    if collapsed.is_empty() {
        "/".to_owned()
    } else {
        collapsed
    }
}

pub(crate) fn substitute_entry_route(pattern: &str, entry: &Entry, parent_uri: &str) -> String {
    let clean_slug = entry.slug.trim_matches('/');
    let (year, month, day) = match entry.published_at {
        Some(dt) => (
            dt.format("%Y").to_string(),
            dt.format("%m").to_string(),
            dt.format("%d").to_string(),
        ),
        None => (String::new(), String::new(), String::new()),
    };

    let substituted = pattern
        .replace("{parent_uri}", parent_uri)
        .replace("{slug}", clean_slug)
        .replace("{year}", &year)
        .replace("{month}", &month)
        .replace("{day}", &day)
        .replace("{collection}", &entry.collection)
        .replace("{site}", &entry.site)
        .replace("{id}", &entry.id);

    normalize_uri(&substituted)
}

fn substitute_term_route(pattern: &str, term: &Term) -> String {
    let clean_slug = term.slug.trim_matches('/');
    let substituted = pattern
        .replace("{slug}", clean_slug)
        .replace("{taxonomy}", &term.taxonomy)
        .replace("{site}", &term.site)
        .replace("{id}", &term.id);
    normalize_uri(&substituted)
}

async fn run_blocking<F, T>(f: F) -> Result<T, StoreError>
where
    F: FnOnce() -> Result<T, StoreError> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|err| StoreError::Io {
                path: PathBuf::new(),
                source: std::io::Error::other(format!("blocking graph load task failed: {err}")),
            })?
    } else {
        f()
    }
}

/// Converts an already-validated workspace-relative path to a forward-slash POSIX string.
///
/// Never call this on untrusted caller paths before [`SafePath::resolve`] validation because it
/// only collects [`Component::Normal`] segments.
pub(crate) fn posix_path(path: &Path) -> String {
    let mut parts = Vec::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    parts.join("/")
}

pub(crate) fn field_map_to_json_map(
    data: &IndexMap<String, FieldValue>,
) -> Result<IndexMap<String, Value>, String> {
    let mut out = IndexMap::with_capacity(data.len());
    for (k, v) in data {
        let json_val = v
            .to_json_value()
            .map_err(|err| format!("field '{k}': {err}"))?;
        out.insert(k.clone(), json_val);
    }
    Ok(out)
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

fn extract_reference_strings(val: &FieldValue) -> Vec<&str> {
    match val {
        FieldValue::String(s) if !s.trim().is_empty() => vec![s.as_str()],
        FieldValue::List(items) => items
            .iter()
            .filter_map(|item| match item {
                FieldValue::String(s) if !s.trim().is_empty() => Some(s.as_str()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_resolved_group_fields(field: &FieldDefinition) -> Option<Vec<FieldDefinition>> {
    let raw = field.config.get("fields")?;
    if let Ok(defs) = serde_json::from_value::<Vec<FieldDefinition>>(raw.clone()) {
        return Some(defs);
    }
    if let Ok(entries) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()) {
        let defs = entries
            .into_iter()
            .filter_map(|e| match e {
                BlueprintFieldEntry::Inline(f) => Some(f),
                BlueprintFieldEntry::Import { .. } | BlueprintFieldEntry::Presentation(_) => None,
            })
            .collect();
        return Some(defs);
    }
    None
}

fn tree_error_to_diagnostic(tree: &CollectionTree, err: &ModelError) -> ValidationDiagnostic {
    let file = posix_path(&tree.source_path);
    match err {
        ModelError::TreeCycle {
            collection,
            entry_id,
        } => ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Reference,
            file,
            field_path: None,
            rule: "tree_cycle".to_owned(),
            expected: format!("Acyclic collection tree for '{collection}'"),
            actual: truncate_actual(entry_id),
            message: err.to_string(),
            fix_hint: format!(
                "Remove the circular reference to entry '{entry_id}' in collection tree '{collection}'."
            ),
        },
        ModelError::DuplicateTreeEntry {
            collection,
            entry_id,
        } => ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Reference,
            file,
            field_path: None,
            rule: "tree_duplicate_entry".to_owned(),
            expected: format!("Each entry appearing at most once in tree '{collection}'"),
            actual: truncate_actual(entry_id),
            message: err.to_string(),
            fix_hint: format!(
                "Remove the duplicate occurrence of entry '{entry_id}' from tree '{collection}'."
            ),
        },
        ModelError::MissingTreeEntry {
            collection,
            entry_id,
        } => ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Reference,
            file,
            field_path: None,
            rule: "tree_missing_entry".to_owned(),
            expected: format!("Existing entry in collection '{collection}'"),
            actual: truncate_actual(entry_id),
            message: err.to_string(),
            fix_hint: format!(
                "Create entry '{entry_id}' in collection '{collection}' or remove it from the collection tree."
            ),
        },
        ModelError::MaxTreeDepthExceeded {
            collection,
            max_depth,
        } => ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file,
            field_path: None,
            rule: "tree_max_depth".to_owned(),
            expected: format!("Tree depth <= {max_depth}"),
            actual: collection.clone(),
            message: err.to_string(),
            fix_hint: format!(
                "Flatten nested branches in tree '{collection}' to at most {max_depth} levels."
            ),
        },
        _ => ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file,
            field_path: None,
            rule: "tree_error".to_owned(),
            expected: "Valid structured collection tree".to_owned(),
            actual: truncate_actual(&err.to_string()),
            message: err.to_string(),
            fix_hint: "Fix the collection tree YAML file and reload.".to_owned(),
        },
    }
}

fn read_asset_sidecar_mime(disk_root: &Path, asset_rel: &Path) -> Option<String> {
    let file_name = asset_rel.file_name()?.to_str()?;
    let sidecar_rel = match asset_rel.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            format!("{}/.meta/{file_name}.yaml", posix_path(parent))
        }
        _ => format!(".meta/{file_name}.yaml"),
    };

    let sidecar_safe = SafePath::resolve(disk_root, &sidecar_rel).ok()?;
    let file = std::fs::File::open(sidecar_safe.as_path()).ok()?;
    let mut buf = Vec::new();
    use std::io::Read;
    file.take((MAX_ASSET_SIDECAR_BYTES as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > MAX_ASSET_SIDECAR_BYTES {
        return None;
    }
    let text = String::from_utf8(buf).ok()?;
    let parsed: Value = serde_saphyr::from_str_with_options(&text, model_yaml_options()).ok()?;
    let obj = parsed.as_object()?;
    obj.get("mime_type")
        .or_else(|| obj.get("mime"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn infer_mime_from_extension(path: &Path) -> Option<String> {
    crate::media::infer_mime_from_extension(path).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use crate::config::SiteConfig;

    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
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
                SiteConfig {
                    handle: "fr_ca".to_owned(),
                    name: "French Canada".to_owned(),
                    locale: "fr-CA".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr-ca".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("fr".to_owned()),
                },
            ],
            ..StokeConfig::default()
        }
    }

    fn seed_full_workspace(root: &Path) {
        // Fieldset
        write(
            root,
            "fieldsets/seo.yaml",
            r#"
handle: seo
title: SEO
fields:
  - handle: title
    display: SEO Title
    type: text
    localizable: true
"#,
        );

        // Global block with entry relation & link
        write(
            root,
            "blocks/related_card.yaml",
            r#"
handle: related_card
namespace: blocks
title: Related Card
sections:
  main:
    display: Card
    fields:
      - handle: headline
        display: Headline
        type: text
        required: true
      - handle: target_page
        display: Target Page
        type: entries
        config:
          collections: ["pages"]
          multiple: false
      - handle: cta
        display: CTA Link
        type: link
"#,
        );

        // Author blueprint
        write(
            root,
            "blueprints/collections/authors/author.yaml",
            r#"
handle: author
namespace: collections/authors
title: Author
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Name
        type: text
        required: true
        localizable: true
      - handle: slug
        display: Slug
        type: slug
        required: true
        validate:
          - rule: unique_in_collection
"#,
        );

        // Page blueprint
        write(
            root,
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
      - handle: slug
        display: Slug
        type: slug
"#,
        );

        // Article blueprint with relations, group, replicator, aesop, asset, date, fieldset import
        write(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
namespace: collections/articles
title: Article
sections:
  main:
    display: Content
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
      - handle: slug
        display: Slug
        type: slug
        validate:
          - rule: unique_in_collection
      - handle: publish_date
        display: Publish Date
        type: date
      - handle: cover
        display: Cover
        type: asset
        config:
          disk: public
        validate:
          - rule: allowed_mime_types
            types: ["image/jpeg", "image/png"]
      - handle: authors
        display: Authors
        type: entries
        config:
          collections: ["authors"]
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies: ["tags"]
      - handle: primary_link
        display: Primary Link
        type: link
      - handle: sidebar_group
        display: Sidebar Group
        type: group
        config:
          fields:
            - handle: featured_author
              display: Featured Author
              type: entries
              config:
                collections: ["authors"]
                multiple: false
      - handle: blocks
        display: Blocks
        type: replicator
        config:
          blocks: ["related_card"]
      - handle: rich_body
        display: Rich Body
        type: aesop
        config:
          sets: ["related_card"]
      - import: seo
        prefix: seo_
"#,
        );

        // Term blueprint
        write(
            root,
            "blueprints/taxonomies/tags/tag.yaml",
            r#"
handle: tag
namespace: taxonomies/tags
title: Tag
sections:
  main:
    display: Tag
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: color
        display: Color
        type: color
"#,
        );

        // Global blueprint
        write(
            root,
            "blueprints/globals/site.yaml",
            r#"
handle: site
namespace: globals
title: Site Settings
sections:
  main:
    display: Site
    fields:
      - handle: title
        display: Site Title
        type: text
        required: true
      - handle: tagline
        display: Tagline
        type: text
"#,
        );

        // Collections
        write(
            root,
            "content/collections/authors/collection.yaml",
            "title: Authors\nroute: /authors/{slug}\ndefault_blueprint: collections/authors/author\n",
        );
        write(
            root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{parent_uri}/{slug}\nstructured: true\ndefault_blueprint: collections/pages/page\n",
        );
        write(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{year}/{month}/{slug}\ndated: true\ndefault_blueprint: collections/articles/article\ntaxonomies:\n  - tags\n",
        );

        // Assets + sidecar
        write(root, "storage/app/public/assets/heroes/cover.jpg", "fakejpg");
        write(
            root,
            "storage/app/public/assets/heroes/.meta/cover.jpg.yaml",
            "mime_type: image/jpeg\nalt: Cover\n",
        );

        // Author entries
        write(
            root,
            "content/collections/authors/alice.md",
            "---\nid: author_alice\ntitle: Alice\nslug: alice\nstatus: published\n---\n",
        );
        write(
            root,
            "content/collections/authors/bob.md",
            "---\nid: author_bob\ntitle: Bob\nslug: bob\nstatus: published\n---\n",
        );

        // 3-level structured Pages
        write(
            root,
            "content/collections/pages/docs.md",
            "---\nid: page_docs\ntitle: Docs\nslug: docs\nstatus: published\n---\n",
        );
        write(
            root,
            "content/collections/pages/guides.md",
            "---\nid: page_guides\ntitle: Guides\nslug: guides\nstatus: published\n---\n",
        );
        write(
            root,
            "content/collections/pages/routing.md",
            "---\nid: page_routing\ntitle: Routing\nslug: routing\nstatus: published\n---\n",
        );
        write(
            root,
            "content/trees/collections/pages.yaml",
            r#"
tree:
  - entry: page_docs
    children:
      - entry: page_guides
        children:
          - entry: page_routing
"#,
        );

        // Taxonomy + Terms
        write(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\ndefault_blueprint: taxonomies/tags/tag\n",
        );
        write(
            root,
            "content/taxonomies/tags/rust.yaml",
            "id: term_rust\ntitle: Rust\ncolor: \"#C84E1D\"\n",
        );

        // Article referencing authors (ID + slug), term (slug), link, group, replicator, and aesop set
        write(
            root,
            "content/collections/articles/2026-12-01.hello-stoke.md",
            r#"---
id: art_hello
title: Hello Stoke
slug: hello-stoke
status: published
published_at: 2026-12-01T10:00:00Z
publish_date: 2026-12-01
cover: heroes/cover.jpg
authors:
  - author_alice
tags:
  - rust
primary_link:
  kind: entry
  entry_id: page_docs
sidebar_group:
  featured_author: bob
blocks:
  - id: blk_1
    type: related_card
    enabled: true
    headline: Deep Dive
    target_page: page_guides
    cta:
      kind: entry
      entry_id: page_routing
rich_body:
  - kind: prose
    node:
      type: paragraph
      content:
        - type: text
          text: Welcome to Stoke!
  - kind: set
    id: set_1
    type: related_card
    enabled: true
    values:
      headline: Read Docs
      target_page: page_docs
seo_title: Hello SEO
---

Hello body!
"#,
        );

        // Global + Navigation
        write(
            root,
            "content/globals/site.yaml",
            "title: Stoke CMS\ntagline: Rust Flat-File Speed\n",
        );
        write(
            root,
            "content/trees/navigations/main.yaml",
            "title: Main Menu\ntree:\n  - title: Docs\n    entry_id: page_docs\n",
        );
    }

    #[tokio::test]
    async fn validation_issues_of_a_large_collection_come_out_in_entry_order() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write(
            root,
            "blueprints/collections/notes/note.yaml",
            "handle: note\ntitle: Note\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n      - handle: cover\n        display: Cover\n        type: asset\n",
        );
        write(
            root,
            "content/collections/notes/collection.yaml",
            "handle: notes\ntitle: Notes\ndefault_blueprint: note\nroute: /notes/{slug}\n",
        );
        write(root, "storage/app/public/assets/here.svg", "<svg/>");
        for i in 0..600 {
            let cover = if i % 3 == 0 { "missing.svg" } else { "here.svg" };
            write(
                root,
                &format!("content/collections/notes/n{i:04}.md"),
                &format!("---\nid: note_{i:04}\ntitle: Note {i}\ncover: {cover}\n---\n"),
            );
        }

        let graph = ContentGraph::build(root, StokeConfig::default()).await.unwrap();
        let files: Vec<&str> = graph.validation_issues.iter().map(|d| d.file.as_str()).collect();
        let expected: Vec<String> = (0..600)
            .step_by(3)
            .map(|i| format!("content/collections/notes/n{i:04}.md"))
            .collect();
        assert_eq!(files, expected);
    }

    #[tokio::test]
    async fn builds_full_graph_with_uris_coercion_indexes_backlinks_and_zero_errors() {
        let dir = TempDir::new().unwrap();
        seed_full_workspace(dir.path());

        let graph = ContentGraph::build(dir.path(), StokeConfig::default())
            .await
            .unwrap();

        assert_eq!(graph.generation, 1);
        assert!(
            graph.validation_issues.is_empty(),
            "unexpected diagnostics: {:#?}",
            graph.validation_issues
        );

        // Blueprints, fieldsets, blocks
        assert!(graph.blueprints.contains_key("collections/articles/article"));
        assert!(graph.fieldsets.contains_key("seo"));
        assert!(graph.blocks.contains_key("related_card"));

        // Dated article URI & Tier-2 Date coercion
        let article = graph.entry("art_hello").unwrap();
        assert_eq!(
            article.uri.as_deref(),
            Some("/articles/2026/12/hello-stoke")
        );
        assert_eq!(
            graph.entry_by_uri("default", "/articles/2026/12/hello-stoke/").map(|e| e.id.as_str()),
            Some("art_hello")
        );
        assert!(matches!(
            article.data.get("publish_date"),
            Some(FieldValue::Date(_))
        ));
        assert!(matches!(
            article.data.get("blocks"),
            Some(FieldValue::Replicator(v)) if v.len() == 1
        ));
        assert!(matches!(
            article.data.get("rich_body"),
            Some(FieldValue::Aesop(v)) if v.len() == 2
        ));

        // 3-level structured tree URIs & tree_meta_by_entry_id
        assert_eq!(
            graph.entry("page_docs").unwrap().uri.as_deref(),
            Some("/docs")
        );
        assert_eq!(
            graph.entry("page_guides").unwrap().uri.as_deref(),
            Some("/docs/guides")
        );
        assert_eq!(
            graph.entry("page_routing").unwrap().uri.as_deref(),
            Some("/docs/guides/routing")
        );
        let routing_meta = &graph.tree_meta_by_entry_id["page_routing"];
        assert_eq!(routing_meta.parent_id.as_deref(), Some("page_guides"));
        assert_eq!(routing_meta.depth, 2);
        assert_eq!(routing_meta.order, 0);
        assert!(graph.tree_for("pages", "default").is_some());

        // Term URI & lookups
        let rust_term = graph.term_by_slug("tags", "default", "rust").unwrap();
        assert_eq!(rust_term.id, "term_rust");
        assert_eq!(rust_term.uri.as_deref(), Some("/tags/rust"));

        // Globals & Navigations
        assert!(graph.globals.contains_key(&("default".to_owned(), "site".to_owned())));
        assert!(graph.navigations.contains_key(&("default".to_owned(), "main".to_owned())));

        // Backlinks from top-level entries, terms, link, group, replicator, and aesop set
        for target in [
            "author_alice",
            "author_bob",
            "term_rust",
            "page_docs",
            "page_guides",
            "page_routing",
        ] {
            let refs = graph
                .backlinks_for(target)
                .unwrap_or_else(|| panic!("expected backlink for {target}"));
            assert!(
                refs.contains("art_hello"),
                "backlinks for {target} missing art_hello: {refs:?}"
            );
        }

        // ReferentialLookup::asset_info checks sidecar & extension fallback (including audio like .m4a)
        let info = graph.asset_info("public", "heroes/cover.jpg").unwrap();
        assert_eq!(info.mime_type.as_deref(), Some("image/jpeg"));
        write(
            dir.path(),
            "storage/app/public/assets/audio/pronunciation.m4a",
            "dummy-m4a",
        );
        let audio_info = graph
            .asset_info("public", "audio/pronunciation.m4a")
            .unwrap();
        assert_eq!(audio_info.mime_type.as_deref(), Some("audio/mp4"));
        assert!(graph.asset_info("public", "../outside.jpg").is_none());
        assert!(graph.asset_info("public", "heroes/missing.jpg").is_none());

        // The per-pass cache answers the same, hit or miss, and holds within one pass only.
        let lookup = CachedAssetLookup::new(&graph);
        for _ in 0..2 {
            assert_eq!(lookup.asset_info("public", "heroes/cover.jpg"), Some(info.clone()));
            assert!(lookup.asset_info("public", "../outside.jpg").is_none());
            assert!(lookup.asset_info("public", "heroes/missing.jpg").is_none());
        }

        // Secondary index `entries_by_collection` is deterministically sorted
        assert_eq!(
            graph.entries_by_collection["pages"],
            vec!["page_docs", "page_guides", "page_routing"]
        );
    }

    #[tokio::test]
    async fn multi_site_origin_inheritance_and_lineage_diagnostics() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "blueprints/collections/posts/post.yaml",
            r#"
handle: post
namespace: collections/posts
title: Post
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
      - handle: subtitle
        display: Subtitle
        type: text
        localizable: true
        default: Default Subtitle
      - handle: category
        display: Category
        type: select
        required: true
        localizable: false
        default: news
        config:
          options: ["news", "guides"]
"#,
        );
        write(
            dir.path(),
            "content/collections/posts/collection.yaml",
            "title: Posts\nroute: /{site}/posts/{slug}\ndefault_blueprint: collections/posts/post\nsites:\n  - en\n  - fr\n  - fr_ca\n",
        );
        write(
            dir.path(),
            "content/collections/posts/en/launch.md",
            "---\nid: post_en\ntitle: Launch\nsubtitle: Big News\ncategory: guides\nstatus: published\n---\n\nEnglish body.\n",
        );
        // French translation: overrides title, explicitly clears subtitle with null, locally overrides non-localizable category (warning!)
        write(
            dir.path(),
            "content/collections/posts/fr/launch.md",
            "---\nid: post_fr\norigin_id: post_en\ntitle: Lancement\nsubtitle: null\ncategory: news\nstatus: published\n---\n",
        );
        // French Canada inherits title from fr, omits subtitle so gets fr's explicit Null
        write(
            dir.path(),
            "content/collections/posts/fr_ca/launch.md",
            "---\nid: post_fr_ca\norigin_id: post_fr\nstatus: published\n---\n",
        );
        // Cycle entries
        write(
            dir.path(),
            "content/collections/posts/en/cyc_a.md",
            "---\nid: cyc_a\norigin_id: cyc_b\ntitle: Cycle A\ncategory: news\n---\n",
        );
        write(
            dir.path(),
            "content/collections/posts/fr/cyc_b.md",
            "---\nid: cyc_b\norigin_id: cyc_a\ntitle: Cycle B\n---\n",
        );
        // Dangling origin
        write(
            dir.path(),
            "content/collections/posts/fr/dangling.md",
            "---\nid: post_dangling\norigin_id: does_not_exist\ntitle: Dangling\ncategory: news\n---\n",
        );

        let graph = ContentGraph::build(dir.path(), multi_site_config())
            .await
            .unwrap();

        let post_fr = graph.entry("post_fr").unwrap();
        let post_fr_ca = graph.entry("post_fr_ca").unwrap();

        // Localizable field overridden on fr
        assert_eq!(
            graph.resolve_entry_field(post_fr, "title"),
            FieldValue::String("Lancement".to_owned())
        );
        // Localizable field inherited by fr_ca from fr
        assert_eq!(
            graph.resolve_entry_field(post_fr_ca, "title"),
            FieldValue::String("Lancement".to_owned())
        );
        // Localizable field explicitly set to Null on fr stops inheritance from en!
        assert_eq!(
            graph.resolve_entry_field(post_fr, "subtitle"),
            FieldValue::Null
        );
        // Non-localizable field IGNORES local override ("news") on post_fr and reads root origin ("guides")!
        assert_eq!(
            graph.resolve_entry_field(post_fr, "category"),
            FieldValue::String("guides".to_owned())
        );
        assert_eq!(
            graph.resolve_entry_field(post_fr_ca, "category"),
            FieldValue::String("guides".to_owned())
        );

        // Body markdown inherits from origin when None, and stops at explicit Some("")
        assert_eq!(
            graph.resolve_entry_body_markdown(post_fr),
            Some("English body.\n")
        );
        let mut empty_body_entry = (**post_fr).clone();
        empty_body_entry.body_markdown = Some(String::new());
        assert_eq!(
            graph.resolve_entry_body_markdown(&empty_body_entry),
            Some("")
        );

        // Cycle termination on runtime lookup (must not infinite-loop or panic)
        let cyc_a = graph.entry("cyc_a").unwrap();
        let _ = graph.resolve_entry_field(cyc_a, "subtitle");
        let _ = graph.resolve_entry_field(cyc_a, "category");

        // Fallback site chain
        assert_eq!(
            graph.resolve_site_fallback_chain("fr_ca"),
            vec!["fr_ca", "fr", "en"]
        );

        // Lineage diagnostics present
        assert!(graph.validation_issues.iter().any(|d| {
            d.category == DiagnosticCategory::Lineage
                && d.severity == DiagnosticSeverity::Warning
                && d.rule == "non_localizable_override"
                && d.field_path.as_deref() == Some("data.category")
        }));
        assert!(graph.validation_issues.iter().any(|d| {
            d.category == DiagnosticCategory::Lineage
                && d.severity == DiagnosticSeverity::Error
                && d.rule == "origin_cycle"
        }));
        assert!(graph.validation_issues.iter().any(|d| {
            d.category == DiagnosticCategory::Lineage
                && d.severity == DiagnosticSeverity::Error
                && d.rule == "origin_not_found"
        }));
    }

    #[tokio::test]
    async fn records_duplicate_uri_and_tree_errors_as_diagnostics_without_aborting_build() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{parent_uri}/{slug}\nstructured: true\n",
        );
        write(
            dir.path(),
            "content/collections/pages/a.md",
            "---\nid: p1\nslug: same-slug\ntitle: First\n---\n",
        );
        write(
            dir.path(),
            "content/collections/pages/b.md",
            "---\nid: p2\nslug: same-slug\ntitle: Second\n---\n",
        );
        // Tree referencing a missing entry
        write(
            dir.path(),
            "content/trees/collections/pages.yaml",
            "tree:\n  - entry: missing_page_id\n",
        );

        let graph = ContentGraph::build(dir.path(), StokeConfig::default())
            .await
            .unwrap();

        assert!(graph.validation_issues.iter().any(|d| d.rule == "tree_missing_entry"));
        assert!(graph.validation_issues.iter().any(|d| d.rule == "duplicate_uri"));
    }

    #[tokio::test]
    async fn blueprint_without_slug_field_passes_build_validation_with_zero_errors() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "blueprints/collections/notes/note.yaml",
            r#"
handle: note
namespace: collections/notes
title: Note
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
"#,
        );
        write(
            dir.path(),
            "content/collections/notes/collection.yaml",
            "title: Notes\nroute: /notes/{slug}\ndefault_blueprint: collections/notes/note\n",
        );
        write(
            dir.path(),
            "content/collections/notes/hello-note.md",
            "---\nid: note_1\nblueprint: collections/notes/note\ntitle: Hello Note\nslug: hello-note\nstatus: published\n---\n\nNote body.\n",
        );

        let graph = ContentGraph::build(dir.path(), StokeConfig::default())
            .await
            .unwrap();

        assert!(
            graph.validation_issues.is_empty(),
            "expected zero diagnostics when blueprint omits explicit slug field, got: {:#?}",
            graph.validation_issues
        );
        let note = graph.entry("note_1").unwrap();
        assert_eq!(note.slug, "hello-note");
    }

    #[tokio::test]
    async fn duplicate_entry_id_across_two_files_emits_diagnostic_without_overwriting() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\n",
        );
        write(
            dir.path(),
            "content/collections/articles/a-first.md",
            "---\nid: dup_id\ntitle: First\nslug: first\nstatus: published\n---\n",
        );
        write(
            dir.path(),
            "content/collections/articles/b-second.md",
            "---\nid: dup_id\ntitle: Second\nslug: second\nstatus: published\n---\n",
        );

        let graph = ContentGraph::build(dir.path(), StokeConfig::default())
            .await
            .unwrap();

        assert_eq!(
            graph.entry("dup_id").unwrap().slug,
            "first",
            "first deterministic entry should not be silently overwritten"
        );
        assert!(
            graph.validation_issues.iter().any(|d| {
                d.severity == DiagnosticSeverity::Error
                    && d.category == DiagnosticCategory::Reference
                    && d.rule == "duplicate_entry_id"
                    && d.file == "content/collections/articles/b-second.md"
            }),
            "expected duplicate_entry_id diagnostic, got: {:#?}",
            graph.validation_issues
        );
    }

    #[tokio::test]
    async fn cached_secondary_indexes_and_unique_conflict_lookup_match_exact_semantics() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "blueprints/collections/products/product.yaml",
            r#"
handle: product
namespace: collections/products
title: Product
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: sku
        display: SKU
        type: text
        validate:
          - rule: unique_in_collection
      - handle: tag_label
        display: Tag Label
        type: text
"#,
        );
        write(
            dir.path(),
            "content/collections/products/collection.yaml",
            "title: Products\nroute: /products/{slug}\ndefault_blueprint: collections/products/product\n",
        );
        write(
            dir.path(),
            "content/collections/products/alpha.md",
            "---\nid: prod_a\ntitle: Alpha\nslug: alpha\nsku: SKU-1\ntag_label: shared\nstatus: published\n---\n",
        );
        write(
            dir.path(),
            "content/collections/products/beta.md",
            "---\nid: prod_b\ntitle: Beta\nslug: beta\nsku: SKU-1\ntag_label: shared\nstatus: published\n---\n",
        );

        let graph = ContentGraph::build(dir.path(), StokeConfig::default())
            .await
            .unwrap();

        // Pre-resolved blueprints cache populated.
        assert!(graph
            .resolved_blueprints
            .contains_key("collections/products/product"));

        // O(1) entry_by_slug & resolve_entry_reference work with and without collection filter.
        assert_eq!(
            graph.entry_by_slug("products", "default", "alpha").map(|e| e.id.as_str()),
            Some("prod_a")
        );
        assert!(graph.entry_exists("beta", &["products".to_owned()], "default"));
        assert!(graph.entry_exists("beta", &[], "default"));
        assert!(!graph.entry_exists("beta", &["other".to_owned()], "default"));

        // Indexed `UniqueInCollection` field detects conflict in O(1) and emits validation diagnostics.
        assert_eq!(
            graph.find_unique_conflict(
                "products",
                "default",
                "sku",
                &FieldValue::String("SKU-1".to_owned()),
                Some("prod_a"),
            ),
            Some("prod_b".to_owned())
        );
        assert_eq!(
            graph.find_unique_conflict(
                "products",
                "default",
                "sku",
                &FieldValue::String("SKU-1".to_owned()),
                Some("prod_b"),
            ),
            Some("prod_a".to_owned())
        );
        assert!(graph
            .validation_issues
            .iter()
            .any(|d| d.rule == "unique_in_collection"));

        // Standalone non-indexed field call still accurately detects conflicts via fallback scan.
        assert_eq!(
            graph.find_unique_conflict(
                "products",
                "default",
                "tag_label",
                &FieldValue::String("shared".to_owned()),
                Some("prod_a"),
            ),
            Some("prod_b".to_owned())
        );
    }

    #[tokio::test]
    async fn audio_asset_without_sidecar_passes_allowed_mime_types_wildcard() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "blueprints/collections/lessons/lesson.yaml",
            r#"
handle: lesson
namespace: collections/lessons
title: Lesson
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: pronunciation
        display: Pronunciation
        type: asset
        required: true
        validate:
          - rule: allowed_mime_types
            types:
              - "audio/*"
"#,
        );
        write(
            dir.path(),
            "content/collections/lessons/collection.yaml",
            "title: Lessons\nroute: /lessons/{slug}\ndefault_blueprint: collections/lessons/lesson\n",
        );
        write(
            dir.path(),
            "storage/app/public/assets/audio/word.m4a",
            "dummy-m4a-without-sidecar",
        );
        write(
            dir.path(),
            "content/collections/lessons/alpha.md",
            r#"---
id: 01JAUDIO000000000000000001
blueprint: collections/lessons/lesson
title: Alpha
slug: alpha
status: published
pronunciation: audio/word.m4a
---
"#,
        );

        let graph = ContentGraph::build(dir.path(), StokeConfig::default())
            .await
            .unwrap();
        let errors: Vec<_> = graph
            .validation_issues
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "expected .m4a without sidecar to satisfy allowed_mime_types [audio/*], got: {errors:#?}"
        );
    }

    #[tokio::test]
    async fn nested_localizable_fields_merge_in_groups_and_replicator_blocks_by_id() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "blocks/feature.yaml",
            r#"
handle: feature
namespace: blocks
title: Feature
sections:
  main:
    display: Main
    fields:
      - handle: image
        display: Image
        type: asset
        required: true
      - handle: heading
        display: Heading
        type: text
        required: true
        localizable: true
"#,
        );
        write(
            dir.path(),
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
      - handle: hero
        display: Hero
        type: group
        config:
          fields:
            - handle: cover
              display: Cover
              type: asset
              required: true
            - handle: headline
              display: Headline
              type: text
              required: true
              localizable: true
      - handle: sections
        display: Sections
        type: replicator
        config:
          blocks:
            - feature
"#,
        );
        write(
            dir.path(),
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\ndefault_blueprint: collections/pages/page\n",
        );
        write(dir.path(), "storage/app/public/assets/hero.png", "png");
        write(dir.path(), "storage/app/public/assets/feat1.png", "png");
        write(dir.path(), "storage/app/public/assets/feat2.png", "png");
        write(
            dir.path(),
            "content/collections/pages/el/home.md",
            r#"---
id: home_el
blueprint: collections/pages/page
title: Αρχική
slug: home
status: published
hero:
  cover: hero.png
  headline: Καλώς ήρθατε
sections:
  - id: blk_1
    type: feature
    image: feat1.png
    heading: Πρώτο
  - id: blk_2
    type: feature
    image: feat2.png
    heading: Δεύτερο
---
"#,
        );
        write(
            dir.path(),
            "content/collections/pages/en/home.md",
            r#"---
id: home_en
origin_id: home_el
blueprint: collections/pages/page
title: Home
slug: home
status: published
hero:
  headline: Welcome
sections:
  - id: blk_1
    type: feature
    heading: First
---
"#,
        );

        let cfg = StokeConfig {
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
                    fallback_site: Some("el".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let graph = ContentGraph::build(dir.path(), cfg).await.unwrap();
        let errors: Vec<_> = graph
            .validation_issues
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();
        assert!(
            errors.is_empty(),
            "expected inherited required image in group/replicator to pass validation, got: {errors:#?}"
        );
        let non_loc_warnings: Vec<_> = graph
            .validation_issues
            .iter()
            .filter(|d| d.rule == "non_localizable_override")
            .collect();
        assert!(
            non_loc_warnings.is_empty(),
            "nested localizable overrides must not emit non_localizable_override warnings: {non_loc_warnings:#?}"
        );

        let en_entry = graph.entry("home_en").unwrap();
        // Group merges shared `cover` from origin + localized `headline` from English.
        let resolved_hero = graph.resolve_entry_field(en_entry, "hero");
        match resolved_hero {
            FieldValue::Map(map) => {
                assert_eq!(map.get("cover"), Some(&FieldValue::String("hero.png".into())));
                assert_eq!(map.get("headline"), Some(&FieldValue::String("Welcome".into())));
            }
            other => panic!("expected Map for hero, got {other:?}"),
        }

        // Replicator merges blocks by `id`: blk_1 gets English heading + origin feat1.png,
        // blk_2 falls back cleanly to origin heading + feat2.png.
        let resolved_sections = graph.resolve_entry_field(en_entry, "sections");
        match &resolved_sections {
            FieldValue::Replicator(blocks) => {
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[0].id, "blk_1");
                assert_eq!(
                    blocks[0].values.get("image"),
                    Some(&FieldValue::String("feat1.png".into()))
                );
                assert_eq!(
                    blocks[0].values.get("heading"),
                    Some(&FieldValue::String("First".into()))
                );
                assert_eq!(blocks[1].id, "blk_2");
                assert_eq!(
                    blocks[1].values.get("image"),
                    Some(&FieldValue::String("feat2.png".into()))
                );
                assert_eq!(
                    blocks[1].values.get("heading"),
                    Some(&FieldValue::String("Δεύτερο".into()))
                );
            }
            other => panic!("expected Replicator for sections, got {other:?}"),
        }

        // Saving through ContentStore strips non-localizable child fields while preserving localized ones.
        let bp = graph.blueprint_for_entry(en_entry).unwrap();
        let resolved_fields = bp.resolve_fields(&graph.fieldsets, &graph.blocks).unwrap();
        let sections_def = resolved_fields
            .iter()
            .find(|rf| rf.field.handle == "sections")
            .unwrap();
        let stripped = graph
            .strip_non_localizable_override(&sections_def.field, &resolved_sections)
            .expect("should keep localized heading values");
        match stripped {
            FieldValue::Replicator(blocks) => {
                assert_eq!(blocks.len(), 2);
                assert!(!blocks[0].values.contains_key("image"));
                assert_eq!(
                    blocks[0].values.get("heading"),
                    Some(&FieldValue::String("First".into()))
                );
            }
            other => panic!("expected stripped Replicator, got {other:?}"),
        }
    }
}
