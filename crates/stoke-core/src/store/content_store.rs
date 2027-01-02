//! Thread-safe `ContentStore` (`ArcSwap<ContentGraph>` + serialized atomic writers +
//! broadcast `StoreEvent`s + `EchoSuppressionRing`).

mod taxonomies;

pub use taxonomies::{
    CreateTermInput, DeleteTermsInput, DeletedTerms, SaveTaxonomyInput, SavedTaxonomy, SavedTerm,
    UpdateTermInput,
};

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use chrono::{DateTime, SecondsFormat, Utc};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, broadcast};

use crate::codec::{
    CodecError, SYSTEM_KEYS, frontmatter_parse_options, frontmatter_serializer_options,
    parse_frontmatter, serialize_frontmatter,
};
use crate::config::{ConfigError, StokeConfig};
use crate::fs::{AtomicWriteError, SafePath, SafePathError, atomic_write_string};
use crate::loader::{FilesystemLoader, LoaderError, MAX_ENTRY_FILE_BYTES};
use crate::models::{
    CollectionConfig, CollectionTree, Entry, FormConfig, GlobalSet, MAX_FORMS, ModelError, NavNode,
    NavTree, TreeNode, is_effectively_empty_yaml, parse_flexible_datetime, validate_form_handle,
};
use crate::schema::{
    Blueprint, BlueprintError, CoercionOptions, EntryStatus, FieldValue, Fieldset,
    coerce_data_for_blueprint,
};
use crate::store::graph::{
    ContentGraph, GlobalTermRef, field_map_to_json_map, posix_path, substitute_entry_route,
};
use crate::store::readback;
use crate::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationContext, ValidationDiagnostic,
    truncate_actual,
};

/// Default TTL for [`EchoSuppressionRing`] entries (5 seconds).
pub const DEFAULT_ECHO_TTL: Duration = Duration::from_secs(5);

/// Default maximum entry capacity for [`EchoSuppressionRing`].
pub const DEFAULT_ECHO_CAPACITY: usize = 256;

/// Default broadcast channel capacity for [`StoreEvent`] subscribers.
pub const DEFAULT_EVENT_CHANNEL_CAPACITY: usize = 256;

/// Metadata keys handled explicitly during Markdown frontmatter serialization.
const ENTRY_ENVELOPE_KEYS: &[&str] = &[
    "id",
    "blueprint",
    "slug",
    "status",
    "published_at",
    "origin_id",
    "updated_at",
    "updated_by",
];

/// Errors returned by [`ContentGraph`] construction and [`ContentStore`] operations.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Filesystem I/O failure.
    #[error("I/O error accessing '{path}': {source}")]
    Io {
        /// Offending filesystem path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Sandbox path validation or symlink-escape rejection from [`SafePath`].
    #[error("unsafe path: {0}")]
    SafePath(#[from] SafePathError),

    /// Crash-safe atomic file write error.
    #[error("atomic write failed: {0}")]
    AtomicWrite(#[from] AtomicWriteError),

    /// Frontmatter codec parse or serialization error.
    #[error("frontmatter codec error: {0}")]
    Codec(#[from] CodecError),

    /// CMS configuration load or validation error.
    #[error("configuration error: {0}")]
    Config(#[from] ConfigError),

    /// Blueprint, fieldset, or block schema error.
    #[error("blueprint schema error: {0}")]
    Blueprint(#[from] BlueprintError),

    /// Content loader error.
    #[error("content loader error: {0}")]
    Loader(#[from] LoaderError),

    /// Flat-file model parse or validation error.
    #[error("content model error: {0}")]
    Model(#[from] ModelError),

    /// YAML serialization error.
    #[error("YAML serialization error: {0}")]
    YamlSerialize(#[from] serde_saphyr::SerializeError),

    /// Blueprint, referential, lineage, or URI validation failed prior to writing to disk.
    #[error(
        "validation failed with {} error(s){}",
        diagnostics.len(),
        diagnostics.first().map_or_else(String::new, |d| format!(": {}", d.message))
    )]
    ValidationFailed {
        /// Structured field-path diagnostics explaining every failure.
        diagnostics: Vec<ValidationDiagnostic>,
    },

    /// Optimistic concurrency control (`ETag` / BLAKE3 hash) mismatch.
    #[error(
        "ETag mismatch: expected '{expected}', actual {}",
        actual.as_deref().unwrap_or("<none>")
    )]
    EtagMismatch {
        /// ETag supplied by caller.
        expected: String,
        /// Current BLAKE3 hash on disk / in store (`None` if resource does not exist).
        actual: Option<String>,
    },

    /// Requested resource does not exist.
    #[error("{kind} '{id}' not found")]
    NotFound {
        /// Resource kind (`"entry"`, `"collection"`, etc.).
        kind: &'static str,
        /// Resource identifier.
        id: String,
    },

    /// Target resource or file path is already owned by another item.
    #[error("{kind} '{id}' already exists")]
    AlreadyExists {
        /// Resource kind.
        kind: &'static str,
        /// Resource identifier or path.
        id: String,
    },

    /// Resource can't be deleted while other content still uses it.
    #[error("{kind} '{id}' is still in use")]
    InUse {
        /// Resource kind (`"taxonomy"`, `"term"`).
        kind: &'static str,
        /// Resource identifier.
        id: String,
    },

    /// The caller may not change a collection the operation has to edit.
    #[error("collection '{collection}' can't be edited by this caller")]
    CollectionNotEditable {
        /// Collection whose links or Blueprint would change.
        collection: String,
    },

    /// Global sets, other terms, or field defaults still use the terms. Only editing those helps.
    #[error("terms are still used by '{}'", globals.first().map_or("", |g| g.title.as_str()))]
    UsedByGlobals {
        /// Everything other than an entry that uses one of the terms.
        globals: Vec<GlobalTermRef>,
    },

    /// More entries use the terms than the caller confirmed.
    #[error("more entries use these terms than expected")]
    UsageChanged {
        /// Current entry count per selected term slug.
        usage: BTreeMap<String, usize>,
    },

    /// A localized entry inherits the term, so it has to be taken out of the origin entry.
    #[error("entry '{entry_id}' inherits the term from entry '{origin_id}'")]
    TermInherited {
        /// Entry that uses the term without storing it.
        entry_id: String,
        /// Entry that stores the reference.
        origin_id: String,
    },

    /// The caller may not edit an entry that uses the terms being deleted.
    #[error("entry '{entry_id}' uses these terms and can't be edited by this caller")]
    EntryNotEditable {
        /// Entry the caller's check refused.
        entry_id: String,
    },

    /// An entry would be invalid without the term references `remove_links` has to take out.
    #[error("entry '{entry_id}' can't be saved without the deleted terms")]
    LinksNotRemovable {
        /// Entry that would become invalid.
        entry_id: String,
        /// Problems the entry doesn't have today.
        diagnostics: Vec<ValidationDiagnostic>,
    },

    /// Caller supplied malformed or semantically invalid mutation input.
    #[error("invalid input: {message}")]
    InvalidInput {
        /// Human-readable description of the invalid input.
        message: String,
    },
}

/// Reactive store mutation events broadcast to downstream subscribers
/// (SQLite FTS5 search indexer, static HTML cache invalidator, Live Preview, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StoreEvent {
    /// An entry was created, updated, or reloaded from disk.
    EntryUpserted {
        /// Entry ID.
        entry_id: String,
        /// Owning collection handle.
        collection: String,
        /// Site handle.
        site: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// An entry was deleted from disk and removed from the graph.
    EntryDeleted {
        /// Deleted entry ID.
        entry_id: String,
        /// Owning collection handle.
        collection: String,
        /// Site handle.
        site: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A blueprint or global block schema was saved.
    BlueprintSaved {
        /// Canonical blueprint key (e.g. `"collections/articles/article"` or `"blocks/hero"`).
        key: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A collection configuration (`collection.yaml`) was saved.
    CollectionSaved {
        /// Collection handle.
        handle: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A global settings set was saved.
    GlobalSaved {
        /// Global handle.
        handle: String,
        /// Site handle.
        site: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A navigation tree was saved.
    NavigationSaved {
        /// Navigation handle.
        handle: String,
        /// Site handle.
        site: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A structured collection tree was saved.
    TreeSaved {
        /// Collection handle.
        collection: String,
        /// Site handle.
        site: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A taxonomy was created or its settings, collection links, or added Blueprint fields changed.
    TaxonomySaved {
        /// Taxonomy handle.
        handle: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A taxonomy and its terms were deleted.
    TaxonomyDeleted {
        /// Deleted taxonomy handle.
        handle: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A taxonomy term was created or updated.
    TermSaved {
        /// Owning taxonomy handle.
        taxonomy: String,
        /// Term ID.
        term_id: String,
        /// Site handle.
        site: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// One or more terms of a taxonomy were deleted.
    TermsDeleted {
        /// Owning taxonomy handle.
        taxonomy: String,
        /// Deleted term IDs.
        term_ids: Vec<String>,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A form configuration (`content/forms/{handle}.yaml`) was created or updated.
    FormSaved {
        /// Form handle.
        handle: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// A form configuration (`content/forms/{handle}.yaml`) was deleted.
    FormDeleted {
        /// Deleted form handle.
        handle: String,
        /// New graph snapshot generation.
        generation: u64,
    },
    /// The entire [`ContentGraph`] was rebuilt from disk.
    GraphReloaded {
        /// New graph snapshot generation.
        generation: u64,
    },
}

impl StoreEvent {
    /// Returns the [`ContentGraph::generation`] that produced this event.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        match self {
            Self::EntryUpserted { generation, .. }
            | Self::EntryDeleted { generation, .. }
            | Self::BlueprintSaved { generation, .. }
            | Self::CollectionSaved { generation, .. }
            | Self::GlobalSaved { generation, .. }
            | Self::NavigationSaved { generation, .. }
            | Self::TreeSaved { generation, .. }
            | Self::TaxonomySaved { generation, .. }
            | Self::TaxonomyDeleted { generation, .. }
            | Self::TermSaved { generation, .. }
            | Self::TermsDeleted { generation, .. }
            | Self::FormSaved { generation, .. }
            | Self::FormDeleted { generation, .. }
            | Self::GraphReloaded { generation } => *generation,
        }
    }
}

/// Internal result of preparing and validating an [`UpsertEntryInput`] against a graph snapshot.
struct PreparedEntryCandidate {
    existing: Option<Arc<Entry>>,
    blueprint_opt: Option<Arc<Blueprint>>,
    candidate_entry: Entry,
    write_path: PathBuf,
    final_rel_path: PathBuf,
    canonical_rel: String,
    blocking_errors: Vec<ValidationDiagnostic>,
}

/// Input payload for [`ContentStore::upsert_entry`].
#[derive(Debug, Clone)]
pub struct UpsertEntryInput {
    /// Optional explicit entry ID. Generates a new ULID when `None`.
    pub id: Option<String>,
    /// Owning collection handle (must exist in `graph.collections`).
    pub collection: String,
    /// Optional blueprint key override.
    pub blueprint: Option<String>,
    /// Optional site handle (defaults to existing entry's site or default configured site).
    pub site: Option<String>,
    /// Optional multi-site translation lineage origin entry ID.
    pub origin_id: Option<String>,
    /// URL slug for this entry.
    pub slug: String,
    /// Publication lifecycle status.
    pub status: EntryStatus,
    /// Optional publication timestamp.
    pub published_at: Option<DateTime<Utc>>,
    /// Optional explicit `updated_at` timestamp persisted to frontmatter when `Some`.
    /// Leave `None` for zero-diff deterministic Git serialization.
    pub updated_at: Option<DateTime<Utc>>,
    /// Optional editor / agent identifier.
    pub updated_by: Option<String>,
    /// Blueprint-governed content fields (Tier-1 or Tier-2 [`FieldValue`]s).
    pub data: IndexMap<String, FieldValue>,
    /// Optional trailing Markdown body written after closing `---` frontmatter fence.
    pub body_markdown: Option<String>,
    /// Optimistic concurrency guard: must match existing entry's `content_hash` when `Some`.
    pub expected_etag: Option<String>,
    /// Tier-2 schema coercion options applied before validation and persistence.
    pub coercion_options: CoercionOptions,
}

impl UpsertEntryInput {
    /// Creates a draft [`UpsertEntryInput`] for `collection` and `slug` with empty data.
    #[must_use]
    pub fn new(collection: impl Into<String>, slug: impl Into<String>) -> Self {
        Self {
            id: None,
            collection: collection.into(),
            blueprint: None,
            site: None,
            origin_id: None,
            slug: slug.into(),
            status: EntryStatus::Draft,
            published_at: None,
            updated_at: None,
            updated_by: None,
            data: IndexMap::new(),
            body_markdown: None,
            expected_etag: None,
            coercion_options: CoercionOptions::default(),
        }
    }
}

#[derive(Debug, Clone)]
struct EchoRecord {
    rel_path: PathBuf,
    content_hash: Option<String>,
    recorded_at: Instant,
}

/// Time-bounded ring buffer tracking recent self-initiated disk writes and deletes so the
/// filesystem watcher (`T1.8`) suppresses self-echoes without ever dropping external edits.
///
/// Entries are retained until their TTL expires (rather than consumed on first hit) because
/// OS watchers such as macOS FSEvents can emit multiple notifications for a single atomic rename.
/// Because writes match on the exact BLAKE3 `content_hash`, any subsequent external edit with
/// different content immediately bypasses suppression.
#[derive(Debug)]
pub struct EchoSuppressionRing {
    ttl: Duration,
    capacity: usize,
    entries: VecDeque<EchoRecord>,
}

impl Default for EchoSuppressionRing {
    fn default() -> Self {
        Self::new(DEFAULT_ECHO_TTL, DEFAULT_ECHO_CAPACITY)
    }
}

impl EchoSuppressionRing {
    /// Creates a new [`EchoSuppressionRing`] with the given `ttl` and maximum `capacity`.
    #[must_use]
    pub fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            ttl,
            capacity: capacity.max(1),
            entries: VecDeque::with_capacity(capacity.clamp(1, 1024)),
        }
    }

    /// Records a self-initiated write of `rel_path` with its exact BLAKE3 `content_hash`.
    pub fn record_write(&mut self, rel_path: &Path, content_hash: &str) {
        self.record_at(rel_path, Some(content_hash.to_owned()), Instant::now());
    }

    /// Records a self-initiated deletion of `rel_path`.
    pub fn record_delete(&mut self, rel_path: &Path) {
        self.record_at(rel_path, None, Instant::now());
    }

    /// Returns `true` if a non-expired matching `(rel_path, content_hash)` exists in the ring.
    pub fn is_self_echo(&mut self, rel_path: &Path, content_hash: Option<&str>) -> bool {
        self.is_self_echo_at(rel_path, content_hash, Instant::now())
    }

    /// Removes any recorded self-echo entries for `rel_path`.
    pub fn clear_path(&mut self, rel_path: &Path) {
        let normalized = normalize_rel_path(rel_path);
        self.entries.retain(|rec| rec.rel_path != normalized);
    }

    /// Clears all recorded self-echo entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Prunes expired entries and returns a snapshot of active `(rel_path, content_hash)` pairs.
    pub(crate) fn snapshot_active(&mut self) -> Vec<(PathBuf, Option<String>)> {
        self.prune_expired(Instant::now());
        self.entries
            .iter()
            .map(|rec| (rec.rel_path.clone(), rec.content_hash.clone()))
            .collect()
    }

    /// Prunes expired entries and retains only records matching `keep(rel_path, content_hash)`.
    pub(crate) fn retain_matching<F>(&mut self, mut keep: F)
    where
        F: FnMut(&Path, Option<&str>) -> bool,
    {
        self.prune_expired(Instant::now());
        self.entries
            .retain(|rec| keep(&rec.rel_path, rec.content_hash.as_deref()));
    }

    /// Returns the number of currently tracked (unpruned) records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no records are currently stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn record_at(&mut self, rel_path: &Path, content_hash: Option<String>, now: Instant) {
        self.prune_expired(now);
        let normalized = normalize_rel_path(rel_path);
        // Newer self-writes/deletes supersede any prior echo records for the same path.
        self.entries.retain(|rec| rec.rel_path != normalized);
        while self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(EchoRecord {
            rel_path: normalized,
            content_hash,
            recorded_at: now,
        });
    }

    fn is_self_echo_at(
        &mut self,
        rel_path: &Path,
        content_hash: Option<&str>,
        now: Instant,
    ) -> bool {
        self.prune_expired(now);
        let normalized = normalize_rel_path(rel_path);
        self.entries.iter().any(|rec| {
            rec.rel_path == normalized && rec.content_hash.as_deref() == content_hash
        })
    }

    fn prune_expired(&mut self, now: Instant) {
        while let Some(front) = self.entries.front() {
            if now.saturating_duration_since(front.recorded_at) > self.ttl {
                self.entries.pop_front();
            } else {
                break;
            }
        }
    }
}

/// Synchronous observer callback invoked on the mutating task/thread immediately after
/// [`ContentStore`] swaps a new [`ContentGraph`] snapshot into its `ArcSwap`.
///
/// Hooks must be non-blocking and must not acquire `ContentStore`'s internal write lock.
pub type StoreEventHook = Arc<dyn Fn(&StoreEvent, &ContentGraph) + Send + Sync>;

/// Optional environment variable lookup used when [`ContentStore::reload_full`] re-reads
/// `config/stoke.yaml` so `.env` and test `with_envs` overrides are preserved across hot reloads.
pub type ConfigEnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// Thread-safe handle to the in-memory [`ContentGraph`] and serialized atomic flat-file writer.
///
/// - **Reads (`load`, `config`):** Completely lock-free via `ArcSwap`.
/// - **Writes (`upsert_entry`, `delete_entry`, `save_*`, `reload_*`):** Serialized by an async
///   `tokio::sync::Mutex<()>`, validated before touching disk, persisted atomically via
///   [`atomic_write_string`], published via atomic `ArcSwap::store`, and announced to synchronous
///   event hooks plus a `tokio::sync::broadcast` channel.
pub struct ContentStore {
    root: PathBuf,
    config: ArcSwap<StokeConfig>,
    graph: ArcSwap<ContentGraph>,
    write_lock: AsyncMutex<()>,
    events: broadcast::Sender<StoreEvent>,
    event_hooks: std::sync::RwLock<Vec<StoreEventHook>>,
    echo_ring: std::sync::Mutex<EchoSuppressionRing>,
    has_disk_config: AtomicBool,
    emitted_generation: AtomicU64,
    config_env_lookup: std::sync::RwLock<Option<ConfigEnvLookup>>,
}

impl std::fmt::Debug for ContentStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContentStore")
            .field("root", &self.root)
            .field("generation", &self.graph.load().generation)
            .field(
                "event_hooks",
                &self.event_hooks.read().map(|h| h.len()).unwrap_or(0),
            )
            .finish_non_exhaustive()
    }
}

impl ContentStore {
    /// Opens a [`ContentStore`] rooted at `root` using an explicit [`StokeConfig`].
    pub async fn open(root: impl Into<PathBuf>, config: StokeConfig) -> Result<Self, StoreError> {
        let root_path = root.into();
        let has_disk_cfg = SafePath::resolve(&root_path, "config/stoke.yaml")
            .map(|p| p.as_path().is_file())
            .unwrap_or(false);
        let graph = ContentGraph::build(&root_path, config.clone()).await?;
        let initial_gen = graph.generation;
        let (events, _) = broadcast::channel(DEFAULT_EVENT_CHANNEL_CAPACITY);

        Ok(Self {
            root: root_path,
            config: ArcSwap::from_pointee(config),
            graph: ArcSwap::from_pointee(graph),
            write_lock: AsyncMutex::new(()),
            events,
            event_hooks: std::sync::RwLock::new(Vec::new()),
            echo_ring: std::sync::Mutex::new(EchoSuppressionRing::default()),
            has_disk_config: AtomicBool::new(has_disk_cfg),
            emitted_generation: AtomicU64::new(initial_gen),
            config_env_lookup: std::sync::RwLock::new(None),
        })
    }

    /// Opens a [`ContentStore`] rooted at `root`, loading `config/stoke.yaml` when present
    /// or falling back to validated zero-config [`StokeConfig::default()`].
    pub async fn open_from_disk(root: impl Into<PathBuf>) -> Result<Self, StoreError> {
        let root_path = root.into();
        let cfg_safe = SafePath::resolve(&root_path, "config/stoke.yaml")?;
        let has_disk_cfg = cfg_safe.as_path().is_file();
        let config = StokeConfig::load_from_file_or_default(cfg_safe.as_path())?;
        let graph = ContentGraph::build(&root_path, config.clone()).await?;
        let initial_gen = graph.generation;
        let (events, _) = broadcast::channel(DEFAULT_EVENT_CHANNEL_CAPACITY);

        Ok(Self {
            root: root_path,
            config: ArcSwap::from_pointee(config),
            graph: ArcSwap::from_pointee(graph),
            write_lock: AsyncMutex::new(()),
            events,
            event_hooks: std::sync::RwLock::new(Vec::new()),
            echo_ring: std::sync::Mutex::new(EchoSuppressionRing::default()),
            has_disk_config: AtomicBool::new(has_disk_cfg),
            emitted_generation: AtomicU64::new(initial_gen),
            config_env_lookup: std::sync::RwLock::new(None),
        })
    }

    /// Opens a [`ContentStore`] rooted at `root`, resolving `${ENV_VAR}` placeholders in
    /// `config/stoke.yaml` via `lookup` and retaining `lookup` for future [`Self::reload_full`]
    /// calls.
    pub async fn open_from_disk_with_env(
        root: impl Into<PathBuf>,
        lookup: ConfigEnvLookup,
    ) -> Result<Self, StoreError> {
        let root_path = root.into();
        let cfg_safe = SafePath::resolve(&root_path, "config/stoke.yaml")?;
        let has_disk_cfg = cfg_safe.as_path().is_file();
        let config = StokeConfig::load_from_file_or_default_with_env(cfg_safe.as_path(), |key| {
            lookup(key)
        })?;
        let graph = ContentGraph::build(&root_path, config.clone()).await?;
        let initial_gen = graph.generation;
        let (events, _) = broadcast::channel(DEFAULT_EVENT_CHANNEL_CAPACITY);

        Ok(Self {
            root: root_path,
            config: ArcSwap::from_pointee(config),
            graph: ArcSwap::from_pointee(graph),
            write_lock: AsyncMutex::new(()),
            events,
            event_hooks: std::sync::RwLock::new(Vec::new()),
            echo_ring: std::sync::Mutex::new(EchoSuppressionRing::default()),
            has_disk_config: AtomicBool::new(has_disk_cfg),
            emitted_generation: AtomicU64::new(initial_gen),
            config_env_lookup: std::sync::RwLock::new(Some(lookup)),
        })
    }

    /// Registers an optional environment lookup used when [`Self::reload_full`] re-reads
    /// `config/stoke.yaml` so `.env` / test overrides are preserved across hot reloads.
    pub fn set_config_env_lookup(&self, lookup: ConfigEnvLookup) {
        *self
            .config_env_lookup
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(lookup);
    }

    /// Lock-free snapshot load of the current immutable [`ContentGraph`].
    #[must_use]
    pub fn load(&self) -> Arc<ContentGraph> {
        self.graph.load_full()
    }

    /// Deterministically serializes `entry` into its canonical flat-file Markdown/YAML snapshot
    /// representation matching the exact bytes persisted on disk by [`Self::upsert_entry`].
    pub fn serialize_entry_snapshot(&self, entry: &Entry) -> Result<String, StoreError> {
        let graph = self.graph.load_full();
        let blueprint = graph.resolve_collection_blueprint(&entry.blueprint, &entry.collection);
        let is_yaml = entry
            .source_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml"));
        serialize_entry_document(entry, None, blueprint.map(Arc::as_ref), &graph, is_yaml)
    }

    /// Lock-free snapshot load of the current [`StokeConfig`].
    #[must_use]
    pub fn config(&self) -> Arc<StokeConfig> {
        self.config.load_full()
    }

    /// Returns the workspace root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Subscribes to reactive [`StoreEvent`] notifications.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<StoreEvent> {
        self.events.subscribe()
    }

    /// Registers a synchronous [`StoreEventHook`] invoked on the mutating caller's task/thread
    /// immediately after each [`ContentGraph`] swap and before broadcast fan-out.
    pub fn register_event_hook(&self, hook: StoreEventHook) {
        if let Ok(mut hooks) = self.event_hooks.write() {
            hooks.push(hook);
        }
    }

    fn publish_graph_and_emit(&self, next: ContentGraph, event: StoreEvent) {
        self.publish_graph_and_emit_all(next, vec![event]);
    }

    /// Returns the highest [`ContentGraph::generation`] whose full event batch has finished
    /// broadcasting to subscribers.
    #[must_use]
    pub fn emitted_generation(&self) -> u64 {
        self.emitted_generation.load(Ordering::Acquire)
    }

    /// Publishes one graph snapshot and every event that describes how it changed.
    fn publish_graph_and_emit_all(&self, next: ContentGraph, events: Vec<StoreEvent>) {
        let generation = next.generation;
        let next_arc = Arc::new(next);
        self.graph.store(Arc::clone(&next_arc));
        let hooks: Vec<StoreEventHook> = self
            .event_hooks
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        for event in events {
            for hook in &hooks {
                hook(&event, next_arc.as_ref());
            }
            let _ = self.events.send(event);
        }
        self.emitted_generation.store(generation, Ordering::Release);
    }

    /// Records a self-initiated write in the echo-suppression ring.
    pub fn record_self_write(&self, rel_path: &Path, content_hash: &str) {
        if let Ok(mut ring) = self.echo_ring.lock() {
            ring.record_write(rel_path, content_hash);
        }
    }

    /// Records a self-initiated delete in the echo-suppression ring.
    pub fn record_self_delete(&self, rel_path: &Path) {
        if let Ok(mut ring) = self.echo_ring.lock() {
            ring.record_delete(rel_path);
        }
    }

    /// Removes any recorded self-echo entries for `rel_path`.
    pub fn clear_self_echo(&self, rel_path: &Path) {
        if let Ok(mut ring) = self.echo_ring.lock() {
            ring.clear_path(rel_path);
        }
    }

    /// Returns `true` if the filesystem event `(rel_path, content_hash)` matches a recent
    /// non-expired self-write or self-delete recorded by this store.
    #[must_use]
    pub fn is_self_echo(&self, rel_path: &Path, content_hash: Option<&str>) -> bool {
        self.echo_ring
            .lock()
            .map(|mut ring| ring.is_self_echo(rel_path, content_hash))
            .unwrap_or(false)
    }

    /// Waits for any currently in-flight serialized write, delete, or reload operation to finish
    /// publishing its [`ContentGraph`] snapshot.
    pub(crate) async fn wait_for_pending_writes(&self) {
        let _guard = self.write_lock.lock().await;
    }

    /// Records a self-write echo, performs an atomic disk write on the blocking pool, and clears
    /// the self-echo record if the write fails. Returns the BLAKE3 hex hash of `payload`.
    async fn atomic_write_with_echo(
        &self,
        safe_path: &SafePath,
        payload: String,
    ) -> Result<String, StoreError> {
        let content_hash = blake3::hash(payload.as_bytes()).to_hex().to_string();
        self.record_self_write(safe_path.relative(), &content_hash);
        let write_path = safe_path.as_path().to_path_buf();
        if let Err(err) = run_blocking_io(move || {
            atomic_write_string(&write_path, &payload).map_err(StoreError::from)
        })
        .await
        {
            self.clear_self_echo(safe_path.relative());
            return Err(err);
        }
        Ok(content_hash)
    }

    // =========================================================================
    // Serialized Atomic Write APIs
    // =========================================================================

    /// Validates a candidate entry mutation purely in memory against the current [`ContentGraph`]
    /// snapshot without acquiring `write_lock`, writing to disk, or mutating any indexes.
    ///
    /// Shares the same candidate preparation and validation pipeline as [`Self::upsert_entry`]
    /// while collecting all field diagnostics in one pass for Laravel Precognition live validation.
    pub fn validate_entry_input(
        &self,
        input: &UpsertEntryInput,
    ) -> Result<Vec<ValidationDiagnostic>, StoreError> {
        let current = self.graph.load_full();
        let prepared = self.prepare_entry_candidate(&current, input, true)?;
        Ok(prepared.blocking_errors)
    }

    fn prepare_entry_candidate(
        &self,
        current: &Arc<ContentGraph>,
        input: &UpsertEntryInput,
        collect_all_errors: bool,
    ) -> Result<PreparedEntryCandidate, StoreError> {
        let collection_cfg =
            current
                .collections
                .get(&input.collection)
                .ok_or_else(|| StoreError::NotFound {
                    kind: "collection",
                    id: input.collection.clone(),
                })?;

        let existing = input
            .id
            .as_deref()
            .and_then(|id| current.entries_by_id.get(id))
            .cloned();

        if let Some(ref prev) = existing
            && prev.collection != input.collection
        {
            return Err(StoreError::InvalidInput {
                message: format!(
                    "entry '{}' belongs to collection '{}' and cannot be upserted into '{}'",
                    prev.id, prev.collection, input.collection
                ),
            });
        }

        let entry_id = match input.id.as_deref() {
            Some(id) => {
                if id.trim().is_empty() {
                    return Err(StoreError::InvalidInput {
                        message: "entry id must not be empty".to_owned(),
                    });
                }
                id.to_owned()
            }
            None => ulid::Ulid::generate().to_string(),
        };

        let default_site = default_site_handle(&current.config);
        let site = input
            .site
            .clone()
            .or_else(|| existing.as_ref().map(|e| e.site.clone()))
            .unwrap_or_else(|| {
                infer_root_fallback_site(&current.config, Some(collection_cfg), &default_site)
            });

        validate_site_handle_input(&site)?;
        if current.config.site(&site).is_none() {
            return Err(StoreError::InvalidInput {
                message: format!("unconfigured site handle '{site}'"),
            });
        }
        if !collection_cfg.sites.is_empty() && !collection_cfg.sites.iter().any(|s| s == &site) {
            return Err(StoreError::InvalidInput {
                message: format!(
                    "site '{site}' is not enabled for collection '{}'",
                    collection_cfg.handle
                ),
            });
        }

        if let Some(ref prev) = existing
            && prev.site != site
        {
            return Err(StoreError::InvalidInput {
                message: format!(
                    "entry '{}' belongs to site '{}' and cannot be moved to site '{}'",
                    prev.id, prev.site, site
                ),
            });
        }

        let blueprint_key = input
            .blueprint
            .clone()
            .or_else(|| existing.as_ref().map(|e| e.blueprint.clone()))
            .or_else(|| collection_cfg.default_blueprint.clone())
            .unwrap_or_else(|| {
                format!(
                    "collections/{}/{}",
                    collection_cfg.handle, collection_cfg.handle
                )
            });

        let normalized_body = normalize_body_for_storage(input.body_markdown.as_deref());

        let mut all_diagnostics = Vec::new();
        let slug_valid = if !collect_all_errors {
            validate_safe_slug(&input.slug)?;
            true
        } else if input.slug.trim().is_empty() {
            all_diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: format!("content/collections/{}/", collection_cfg.handle),
                field_path: Some("meta.slug".to_owned()),
                rule: "required".to_owned(),
                expected: "Non-empty URL-safe slug".to_owned(),
                actual: String::new(),
                message: "Slug is required.".to_owned(),
                fix_hint: "Enter a lowercase URL-safe slug.".to_owned(),
            });
            false
        } else if let Err(err) = validate_safe_slug(&input.slug) {
            all_diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Schema,
                file: format!("content/collections/{}/", collection_cfg.handle),
                field_path: Some("meta.slug".to_owned()),
                rule: "slug".to_owned(),
                expected: "URL-safe slug without path separators".to_owned(),
                actual: truncate_actual(&input.slug),
                message: err.to_string(),
                fix_hint: "Use lowercase letters, digits, hyphens, or underscores.".to_owned(),
            });
            false
        } else {
            true
        };

        let effective_slug = if slug_valid {
            input.slug.as_str()
        } else {
            "_precognition_placeholder"
        };

        // Compute target file path (handling dated prefix, multi-site subfolder, and extension).
        let target_rel_path = compute_entry_rel_path(
            collection_cfg,
            &current.config,
            &site,
            &default_site,
            effective_slug,
            input.published_at,
            existing.as_deref(),
            normalized_body.is_some(),
        );
        let safe_target = SafePath::resolve(&self.root, &target_rel_path)?;
        let resolved_rel_posix = posix_path(safe_target.relative());

        // On case-insensitive filesystems (APFS/NTFS), `SafePath::resolve` canonicalizes an
        // existing case-colliding filename to its on-disk casing. Preserve the exact desired leaf
        // casing when only ASCII case differs so case-only slug renames update disk & graph cleanly.
        let (write_path, final_rel_path) = if resolved_rel_posix != target_rel_path
            && resolved_rel_posix.eq_ignore_ascii_case(&target_rel_path)
            && let Some(desired_leaf) = Path::new(&target_rel_path).file_name()
        {
            let write_p = safe_target
                .as_path()
                .parent()
                .map(|p| p.join(desired_leaf))
                .unwrap_or_else(|| safe_target.as_path().to_path_buf());
            let rel_p = safe_target
                .relative()
                .parent()
                .map(|p| p.join(desired_leaf))
                .unwrap_or_else(|| safe_target.relative().to_path_buf());
            (write_p, rel_p)
        } else {
            (
                safe_target.as_path().to_path_buf(),
                safe_target.relative().to_path_buf(),
            )
        };
        let canonical_rel = posix_path(&final_rel_path);

        // Reject accidental overwrite of a DIFFERENT entry's source file (case-insensitive to
        // prevent clobbering across macOS APFS / Windows NTFS).
        let mut slug_collision_recorded = false;
        if slug_valid
            && let Some(conflict_id) =
                current.conflicting_entry_id_by_source_path_ci(&canonical_rel, &entry_id)
        {
            if !collect_all_errors {
                return Err(StoreError::AlreadyExists {
                    kind: "entry_path",
                    id: format!("{canonical_rel} (owned by '{conflict_id}')"),
                });
            }
            slug_collision_recorded = true;
            all_diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Reference,
                file: canonical_rel.clone(),
                field_path: Some("meta.slug".to_owned()),
                rule: "duplicate_uri".to_owned(),
                expected: format!("Unique slug in collection '{}'", collection_cfg.handle),
                actual: truncate_actual(&input.slug),
                message: format!(
                    "Entry path '{canonical_rel}' collides with existing entry '{conflict_id}'."
                ),
                fix_hint: format!(
                    "Choose a different slug so it does not collide with '{conflict_id}'."
                ),
            });
        }

        // Coerce data against resolved Blueprint (if registered).
        let blueprint_opt = current
            .resolve_collection_blueprint(&blueprint_key, &collection_cfg.handle)
            .cloned();
        let mut coerced_error_paths: HashSet<String> = HashSet::new();
        let mut coerced_data = if let Some(ref bp) = blueprint_opt {
            let mut raw_json = field_map_to_json_map(&input.data)
                .map_err(|msg| StoreError::InvalidInput { message: msg })?;

            // Ensure `slug` is present in `data` when declared in the blueprint so slug & unique
            // rules validate consistently with disk reloads.
            if current.blueprint_declares_field(bp, "slug") && !raw_json.contains_key("slug") {
                raw_json.insert("slug".to_owned(), Value::String(input.slug.clone()));
            }

            let (mut data, coercion_errs) = coerce_data_for_blueprint(
                raw_json,
                bp,
                &current.fieldsets,
                &current.blocks,
                input.coercion_options,
            );
            if !coercion_errs.is_empty() {
                let diagnostics: Vec<ValidationDiagnostic> = coercion_errs
                    .iter()
                    .map(|err| ValidationDiagnostic::from_coercion_error(&canonical_rel, err))
                    .collect();
                if !collect_all_errors {
                    return Err(StoreError::ValidationFailed { diagnostics });
                }
                for diag in diagnostics {
                    if let Some(ref fp) = diag.field_path {
                        coerced_error_paths.insert(fp.clone());
                    }
                    all_diagnostics.push(diag);
                }
            }

            // Per R1.1 §1.3, strip local overrides on non-localizable fields (and non-localizable
            // child/block fields inside partially localizable containers) when saving a localized
            // entry (`origin_id.is_some()`). `slug` is always per-site/localizable.
            if input.origin_id.is_some()
                && let Some(resolved) = current.resolved_fields_for_blueprint(bp)
            {
                let field_map: HashMap<&str, &crate::schema::FieldDefinition> = resolved
                    .iter()
                    .map(|rf| (rf.field.handle.as_str(), &rf.field))
                    .collect();
                let mut next_data = IndexMap::with_capacity(data.len());
                for (k, v) in data {
                    if let Some(def) = field_map.get(k.as_str()) {
                        if let Some(kept) = current.strip_non_localizable_override(def, &v) {
                            next_data.insert(k, kept);
                        }
                    } else {
                        next_data.insert(k, v);
                    }
                }
                data = next_data;
            }

            data
        } else {
            input.data.clone()
        };

        // Keep `slug` consistent if present in `data`.
        if coerced_data.contains_key("slug") {
            coerced_data.insert("slug".to_owned(), FieldValue::String(input.slug.clone()));
        }

        let candidate_entry = Entry {
            id: entry_id.clone(),
            collection: collection_cfg.handle.clone(),
            blueprint: blueprint_key,
            site: site.clone(),
            origin_id: input.origin_id.clone(),
            slug: input.slug.clone(),
            uri: None,
            status: input.status,
            published_at: input.published_at,
            updated_at: input.updated_at.unwrap_or_else(Utc::now),
            updated_by: input.updated_by.clone(),
            data: coerced_data,
            body_markdown: normalized_body,
            source_path: final_rel_path.clone(),
            content_hash: String::new(),
        };

        // Validate lineage, Blueprint rules, referential integrity, and URI collisions BEFORE disk write.
        let lineage_has_errors =
            current.validate_entry_lineage(&candidate_entry, &mut all_diagnostics);

        if let Some(ref bp) = blueprint_opt {
            let ctx = ValidationContext::new(&current.fieldsets, &current.blocks)
                .with_file(&canonical_rel)
                .with_site(&site)
                .with_collection(&collection_cfg.handle)
                .with_entry_id(&entry_id)
                .with_referential(current.as_ref())
                .with_resolved_blueprints(current.resolved_blueprints_map());

            let bp_diagnostics = if candidate_entry.origin_id.is_some() && !lineage_has_errors {
                let effective = current.build_effective_data_for_validation(&candidate_entry, bp);
                current.validate_entry_data_against_blueprint(bp, &effective, &ctx)
            } else {
                current.validate_entry_data_against_blueprint(bp, &candidate_entry.data, &ctx)
            };

            // Avoid emitting spurious secondary Blueprint errors (e.g. `required`) on fields that
            // already emitted a coercion error in this pass.
            for diag in bp_diagnostics {
                let shadowed_by_coercion = diag
                    .field_path
                    .as_deref()
                    .is_some_and(|fp| coerced_error_paths.contains(fp));
                if !shadowed_by_coercion {
                    all_diagnostics.push(diag);
                }
            }
        }

        // Check URI collision against other entries in the same site.
        if slug_valid
            && !slug_collision_recorded
            && let Some(candidate_uri) = compute_candidate_entry_uri(current, &candidate_entry)
            && let Some(existing_owner) = current
                .entries_by_uri
                .get(&(site.clone(), candidate_uri.clone()))
            && existing_owner != &entry_id
        {
            all_diagnostics.push(ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Reference,
                file: canonical_rel.clone(),
                field_path: Some("meta.slug".to_owned()),
                rule: "duplicate_uri".to_owned(),
                expected: format!("Unique URI in site '{site}'"),
                actual: truncate_actual(&candidate_uri),
                message: format!(
                    "Computed URI '{candidate_uri}' in site '{site}' collides with entry '{existing_owner}'."
                ),
                fix_hint: format!(
                    "Choose a different slug so '{entry_id}' does not collide with '{existing_owner}'."
                ),
            });
        }

        let blocking_errors: Vec<ValidationDiagnostic> = all_diagnostics
            .into_iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();

        if !collect_all_errors && !blocking_errors.is_empty() {
            return Err(StoreError::ValidationFailed {
                diagnostics: blocking_errors,
            });
        }

        Ok(PreparedEntryCandidate {
            existing,
            blueprint_opt,
            candidate_entry,
            write_path,
            final_rel_path,
            canonical_rel,
            blocking_errors,
        })
    }

    /// Creates or updates a flat-file content entry atomically.
    ///
    /// Performs optimistic locking (`expected_etag`), Tier-2 Blueprint coercion, full runtime +
    /// referential + lineage + URI-collision validation BEFORE touching disk, writes atomically
    /// with deterministic frontmatter ordering, cleans up the previous file on slug/date rename,
    /// swaps the immutable [`ContentGraph`] snapshot, and emits [`StoreEvent::EntryUpserted`].
    pub async fn upsert_entry(&self, input: UpsertEntryInput) -> Result<Arc<Entry>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        if !current.collections.contains_key(&input.collection) {
            return Err(StoreError::NotFound {
                kind: "collection",
                id: input.collection.clone(),
            });
        }

        validate_safe_slug(&input.slug)?;

        let existing_for_etag = input
            .id
            .as_deref()
            .and_then(|id| current.entries_by_id.get(id));

        // 1. Optimistic concurrency check against live on-disk bytes (closes both stale-memory
        //    stdio sessions and pre-watcher-debounce races over HTTP).
        if let Some(expected) = input.expected_etag.as_deref() {
            match existing_for_etag {
                Some(prev) => {
                    let prev_rel = posix_path(&prev.source_path);
                    let prev_safe = SafePath::resolve(&self.root, &prev_rel)?;
                    verify_file_etag(prev_safe.as_path(), Some(expected)).await?;
                }
                None => {
                    return Err(StoreError::EtagMismatch {
                        expected: expected.to_owned(),
                        actual: None,
                    });
                }
            }
        }

        // 2–4. Prepare target path, coerce data, and validate lineage/Blueprint/URI collisions.
        let PreparedEntryCandidate {
            existing,
            blueprint_opt,
            candidate_entry,
            write_path,
            final_rel_path,
            canonical_rel,
            ..
        } = self.prepare_entry_candidate(&current, &input, false)?;

        // True no-op guard: when an existing entry's coerced semantic fields and target path are
        // completely unchanged (and no explicit `updated_at` was requested), skip rewriting disk so
        // unchanged saves preserve existing bytes and produce a zero-byte Git diff without
        // injecting `updated_by` or re-quoting frontmatter scalars.
        if let Some(ref prev) = existing
            && entry_is_semantically_unchanged(
                prev,
                &candidate_entry,
                &canonical_rel,
                input.updated_at,
            )
        {
            return Ok(Arc::clone(prev));
        }

        // 5. Serialize deterministically (ordered by SYSTEM_KEYS -> Blueprint fields -> unknown keys).
        let entry_id = candidate_entry.id.clone();
        let is_yaml_entry = canonical_rel.ends_with(".yaml");
        let serialized = serialize_entry_document(
            &candidate_entry,
            input.updated_at,
            blueprint_opt.as_deref(),
            &current,
            is_yaml_entry,
        )?;
        readback::check_entry(&candidate_entry, &serialized)?;
        let content_hash = blake3::hash(serialized.as_bytes()).to_hex().to_string();

        // Resolve the previous file path BEFORE writing so any resolution error aborts cleanly.
        let old_safe_opt = if let Some(old_entry) = existing
            && posix_path(&old_entry.source_path) != canonical_rel
        {
            let old_rel = posix_path(&old_entry.source_path);
            Some(SafePath::resolve(&self.root, &old_rel)?)
        } else {
            None
        };

        // 6. Record self-echo BEFORE atomic write, then persist atomically.
        self.record_self_write(&final_rel_path, &content_hash);
        let write_path_clone = write_path.clone();
        let write_payload = serialized;
        if let Err(err) = run_blocking_io(move || {
            atomic_write_string(&write_path_clone, &write_payload).map_err(StoreError::from)
        })
        .await
        {
            self.clear_self_echo(&final_rel_path);
            return Err(err);
        }

        // 7. Clean up old file if slug/date/extension changed the entry's source_path.
        if let Some(old_safe) = old_safe_opt {
            let old_abs_check = old_safe.as_path().to_path_buf();
            let target_abs_check = write_path.clone();
            let same_file =
                run_blocking_io(move || Ok(is_same_file(&old_abs_check, &target_abs_check)))
                    .await?;

            if same_file {
                // Case-only rename on a case-insensitive filesystem (APFS / NTFS): `old_safe` and
                // `write_path` refer to the SAME underlying file — NEVER delete it!
                let old_abs_rename = old_safe.as_path().to_path_buf();
                let target_abs_rename = write_path.clone();
                if old_abs_rename != target_abs_rename {
                    self.record_self_write(old_safe.relative(), &content_hash);
                    if let Err(err) = run_blocking_io(move || {
                        ensure_case_rename_on_disk(&old_abs_rename, &target_abs_rename)
                    })
                    .await
                    {
                        self.clear_self_echo(old_safe.relative());
                        self.clear_self_echo(&final_rel_path);
                        return Err(err);
                    }
                }
            } else {
                self.record_self_delete(old_safe.relative());
                let old_abs_delete = old_safe.as_path().to_path_buf();
                if let Err(err) =
                    run_blocking_io(move || remove_file_if_exists(&old_abs_delete)).await
                {
                    // Roll back Step 6 so we never leave an orphaned duplicate entry file on disk.
                    self.clear_self_echo(&final_rel_path);
                    self.clear_self_echo(old_safe.relative());
                    let rollback_abs = write_path.clone();
                    let _ = run_blocking_io(move || remove_file_if_exists(&rollback_abs)).await;
                    return Err(err);
                }
            }
        }

        // 8. Clone ContentGraph, apply mutation, rebuild indexes/backlinks/validation, swap ArcSwap.
        let mut final_entry = candidate_entry;
        final_entry.content_hash = content_hash;

        let mut next = (*current).clone();
        next.entries_by_id
            .insert(entry_id.clone(), Arc::new(final_entry));
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;
        let stored_entry = Arc::clone(
            next.entries_by_id
                .get(&entry_id)
                .expect("inserted entry must exist after rebuild"),
        );

        self.publish_graph_and_emit(
            next,
            StoreEvent::EntryUpserted {
                entry_id,
                collection: stored_entry.collection.clone(),
                site: stored_entry.site.clone(),
                generation: new_generation,
            },
        );

        Ok(stored_entry)
    }

    /// Deletes an existing entry atomically from disk and removes it from [`ContentGraph`].
    pub async fn delete_entry(
        &self,
        entry_id: &str,
        expected_etag: Option<&str>,
    ) -> Result<Arc<Entry>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        let existing = current
            .entries_by_id
            .get(entry_id)
            .ok_or_else(|| StoreError::NotFound {
                kind: "entry",
                id: entry_id.to_owned(),
            })?;

        let rel_path = posix_path(&existing.source_path);
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;
        verify_file_etag(safe_path.as_path(), expected_etag).await?;
        self.record_self_delete(safe_path.relative());
        let abs_path = safe_path.as_path().to_path_buf();
        if let Err(err) = run_blocking_io(move || remove_file_if_exists(&abs_path)).await {
            self.clear_self_echo(safe_path.relative());
            return Err(err);
        }

        let deleted = Arc::clone(existing);
        let mut next = (*current).clone();
        next.entries_by_id.remove(entry_id);
        next.prune_duplicate_id_issues_for_file(&rel_path);
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::EntryDeleted {
                entry_id: deleted.id.clone(),
                collection: deleted.collection.clone(),
                site: deleted.site.clone(),
                generation: new_generation,
            },
        );

        Ok(deleted)
    }

    /// Validates, serializes deterministically, and atomically saves a [`Blueprint`] (or global block
    /// when `blueprint.namespace == "blocks"`).
    pub async fn save_blueprint(
        &self,
        blueprint: Blueprint,
        expected_etag: Option<&str>,
    ) -> Result<Arc<Blueprint>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        let is_block = blueprint.namespace == "blocks";
        let mut candidate_blocks = current.blocks.clone();
        if is_block {
            candidate_blocks.insert(blueprint.handle.clone(), Arc::new(blueprint.clone()));
        }

        // Validate syntax, imports, handles, and cycle freedom before touching disk.
        blueprint.resolve_fields(&current.fieldsets, &candidate_blocks)?;
        if is_block {
            for blk in candidate_blocks.values() {
                blk.resolve_fields(&current.fieldsets, &candidate_blocks)?;
            }
            for bp in current.blueprints.values() {
                bp.resolve_fields(&current.fieldsets, &candidate_blocks)?;
            }
        }

        let rel_path = if is_block {
            format!("blocks/{}.yaml", blueprint.handle)
        } else if blueprint.namespace.is_empty() {
            format!("blueprints/{}.yaml", blueprint.handle)
        } else {
            format!("blueprints/{}/{}.yaml", blueprint.namespace, blueprint.handle)
        };
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;

        verify_file_etag(safe_path.as_path(), expected_etag).await?;

        let mut yaml =
            serde_saphyr::to_string_with_options(&blueprint, frontmatter_serializer_options())?;
        if !yaml.ends_with('\n') {
            yaml.push('\n');
        }
        // Verify strict YAML round-trip syntax compliance.
        let _ = Blueprint::from_yaml_str(&yaml)?;

        let _content_hash = self.atomic_write_with_echo(&safe_path, yaml).await?;

        let key = blueprint.key();
        let bp_arc = Arc::new(blueprint);
        let mut next = (*current).clone();
        if is_block {
            next.blocks.insert(bp_arc.handle.clone(), Arc::clone(&bp_arc));
        } else {
            next.blueprints.insert(key.clone(), Arc::clone(&bp_arc));
        }
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::BlueprintSaved {
                key,
                generation: new_generation,
            },
        );

        Ok(bp_arc)
    }

    /// Validates, serializes deterministically, and atomically saves a reusable [`Fieldset`]
    /// to `fieldsets/{handle}.yaml`, verifying cycle freedom and resolution across all blueprints
    /// and global blocks before touching disk.
    pub async fn save_fieldset(
        &self,
        fieldset: Fieldset,
        expected_etag: Option<&str>,
    ) -> Result<Arc<Fieldset>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        let mut yaml =
            serde_saphyr::to_string_with_options(&fieldset, frontmatter_serializer_options())?;
        if !yaml.ends_with('\n') {
            yaml.push('\n');
        }
        // Strict YAML round-trip + handle/width/regex/config syntax validation.
        let validated = Fieldset::from_yaml_str(&yaml)?;

        let mut candidate_fieldsets = current.fieldsets.clone();
        candidate_fieldsets.insert(validated.handle.clone(), Arc::new(validated.clone()));

        // Validate that this fieldset (and every dependent block/blueprint) resolves cleanly
        // without missing imports, circular imports, or duplicate field handles.
        let probe_bp = Blueprint {
            handle: validated.handle.clone(),
            namespace: "fieldsets".to_owned(),
            title: validated.title.clone(),
            description: validated.description.clone(),
            icon: None,
            color: None,
            sections: IndexMap::from([(
                "main".to_owned(),
                crate::schema::BlueprintSection {
                    display: validated.title.clone(),
                    placement: crate::schema::SectionPlacement::Main,
                    fields: vec![crate::schema::BlueprintFieldEntry::Import {
                        import: validated.handle.clone(),
                        prefix: None,
                    }],
                },
            )]),
        };
        probe_bp.resolve_fields(&candidate_fieldsets, &current.blocks)?;
        for blk in current.blocks.values() {
            blk.resolve_fields(&candidate_fieldsets, &current.blocks)?;
        }
        for bp in current.blueprints.values() {
            bp.resolve_fields(&candidate_fieldsets, &current.blocks)?;
        }

        let rel_path = format!("fieldsets/{}.yaml", validated.handle);
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;
        verify_file_etag(safe_path.as_path(), expected_etag).await?;

        let _content_hash = self.atomic_write_with_echo(&safe_path, yaml).await?;

        let key = format!("fieldsets/{}", validated.handle);
        let fs_arc = Arc::new(validated);
        let mut next = (*current).clone();
        next.fieldsets
            .insert(fs_arc.handle.clone(), Arc::clone(&fs_arc));
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::BlueprintSaved {
                key,
                generation: new_generation,
            },
        );

        Ok(fs_arc)
    }

    /// Validates, serializes deterministically, and atomically saves `collection.yaml`.
    pub async fn save_collection(
        &self,
        config: CollectionConfig,
        expected_etag: Option<&str>,
    ) -> Result<Arc<CollectionConfig>, StoreError> {
        self.save_collection_inner(config, expected_etag, false)
            .await
    }

    /// Validates, serializes deterministically, and atomically creates a new `collection.yaml`,
    /// failing with [`StoreError::AlreadyExists`] under `write_lock` if the collection already
    /// exists in the graph or on disk.
    pub async fn create_collection(
        &self,
        config: CollectionConfig,
    ) -> Result<Arc<CollectionConfig>, StoreError> {
        self.save_collection_inner(config, None, true).await
    }

    async fn save_collection_inner(
        &self,
        config: CollectionConfig,
        expected_etag: Option<&str>,
        create_only: bool,
    ) -> Result<Arc<CollectionConfig>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_snake_handle_input("collection", &config.handle)?;

        let rel_path = format!("content/collections/{}/collection.yaml", config.handle);
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;

        if create_only {
            let exists_on_disk = tokio::fs::try_exists(safe_path.as_path())
                .await
                .map_err(|source| StoreError::Io {
                    path: safe_path.as_path().to_path_buf(),
                    source,
                })?;
            if current.collections.contains_key(&config.handle) || exists_on_disk {
                return Err(StoreError::AlreadyExists {
                    kind: "collection",
                    id: config.handle,
                });
            }
        } else {
            verify_file_etag(safe_path.as_path(), expected_etag).await?;
        }

        let mut yaml =
            serde_saphyr::to_string_with_options(&config, frontmatter_serializer_options())?;
        if !yaml.ends_with('\n') {
            yaml.push('\n');
        }
        // Round-trip validate all CollectionConfig constraints (title, taxonomies, sites, etc.).
        let _ = CollectionConfig::from_yaml_str(&yaml)?;

        let _content_hash = self.atomic_write_with_echo(&safe_path, yaml).await?;

        let handle = config.handle.clone();
        let cfg_arc = Arc::new(config);
        let mut next = (*current).clone();
        next.collections
            .insert(handle.clone(), Arc::clone(&cfg_arc));
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::CollectionSaved {
                handle,
                generation: new_generation,
            },
        );

        Ok(cfg_arc)
    }

    /// Validates, serializes deterministically, and atomically creates a new form
    /// (`content/forms/{handle}.yaml`) together with its form-safe [`Blueprint`]
    /// (`blueprints/{blueprint_key}.yaml`), failing with [`StoreError::AlreadyExists`] under
    /// `write_lock` if the form or its target blueprint already exists.
    pub async fn create_form(
        &self,
        mut config: FormConfig,
        mut blueprint: Blueprint,
    ) -> Result<(Arc<FormConfig>, Arc<Blueprint>, String), StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_form_handle(&config.handle)?;
        if current.forms.len() >= MAX_FORMS {
            return Err(StoreError::InvalidInput {
                message: format!("workspace already has the maximum of {MAX_FORMS} forms"),
            });
        }
        if config.blueprint.trim().is_empty() {
            config.blueprint = format!("forms/{}", config.handle);
        }
        config.validate()?;

        let bp_key_str = config.resolved_blueprint_key();
        let bp_handle = bp_key_str
            .strip_prefix("forms/")
            .unwrap_or(&config.handle)
            .to_owned();
        blueprint.handle = bp_handle.clone();
        blueprint.namespace = "forms".to_owned();
        let resolved_fields = blueprint.resolve_fields(&current.fieldsets, &current.blocks)?;
        if config.spam.honeypot_enabled
            && resolved_fields
                .iter()
                .any(|rf| rf.field.handle == config.spam.honeypot_field)
        {
            return Err(StoreError::InvalidInput {
                message: format!(
                    "honeypot field '{}' collides with a data field in blueprint '{bp_key_str}'",
                    config.spam.honeypot_field
                ),
            });
        }

        let form_rel = format!("content/forms/{}.yaml", config.handle);
        let bp_rel = format!("blueprints/forms/{bp_handle}.yaml");
        let form_safe = SafePath::resolve(&self.root, &form_rel)?;
        let bp_safe = SafePath::resolve(&self.root, &bp_rel)?;

        let form_exists = tokio::fs::try_exists(form_safe.as_path())
            .await
            .map_err(|source| StoreError::Io {
                path: form_safe.as_path().to_path_buf(),
                source,
            })?;
        if current.forms.contains_key(&config.handle) || form_exists {
            return Err(StoreError::AlreadyExists {
                kind: "form",
                id: config.handle,
            });
        }
        let bp_exists = tokio::fs::try_exists(bp_safe.as_path())
            .await
            .map_err(|source| StoreError::Io {
                path: bp_safe.as_path().to_path_buf(),
                source,
            })?;
        if current.blueprints.contains_key(&bp_key_str) || bp_exists {
            return Err(StoreError::AlreadyExists {
                kind: "blueprint",
                id: bp_key_str,
            });
        }

        let bp_yaml = {
            let mut y =
                serde_saphyr::to_string_with_options(&blueprint, frontmatter_serializer_options())?;
            if !y.ends_with('\n') {
                y.push('\n');
            }
            let _ = Blueprint::from_yaml_str(&y)?;
            y
        };
        let form_yaml = config.to_yaml_string()?;
        let _ = FormConfig::from_yaml_str(&form_yaml)?;

        let _bp_hash = self.atomic_write_with_echo(&bp_safe, bp_yaml).await?;
        let form_etag = match self.atomic_write_with_echo(&form_safe, form_yaml).await {
            Ok(etag) => etag,
            Err(err) => {
                // Best-effort rollback of newly created blueprint file on form write failure.
                let bp_abs = bp_safe.as_path().to_path_buf();
                let _ = run_blocking_io(move || remove_file_if_exists(&bp_abs)).await;
                self.clear_self_echo(bp_safe.relative());
                return Err(err);
            }
        };

        let handle = config.handle.clone();
        let bp_key = blueprint.key();
        let form_arc = Arc::new(config);
        let bp_arc = Arc::new(blueprint);
        let mut next = (*current).clone();
        next.blueprints.insert(bp_key, Arc::clone(&bp_arc));
        next.forms.insert(handle.clone(), Arc::clone(&form_arc));
        next.forms.sort_keys();
        next.form_etags.insert(handle.clone(), form_etag.clone());
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::FormSaved {
                handle,
                generation: new_generation,
            },
        );

        Ok((form_arc, bp_arc, form_etag))
    }

    /// Validates, serializes deterministically, and atomically saves `content/forms/{handle}.yaml`
    /// (and optionally its form-safe `blueprints/{blueprint_key}.yaml`), verifying `expected_etag`
    /// against the form config file when provided.
    pub async fn save_form(
        &self,
        config: FormConfig,
        expected_etag: Option<&str>,
    ) -> Result<(Arc<FormConfig>, String), StoreError> {
        self.save_form_with_blueprint(config, None, expected_etag)
            .await
    }

    /// Atomically creates or updates a form config and optional form-safe [`Blueprint`].
    pub async fn save_form_with_blueprint(
        &self,
        mut config: FormConfig,
        blueprint: Option<Blueprint>,
        expected_etag: Option<&str>,
    ) -> Result<(Arc<FormConfig>, String), StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_form_handle(&config.handle)?;
        let is_new = !current.forms.contains_key(&config.handle);
        if is_new && current.forms.len() >= MAX_FORMS {
            return Err(StoreError::InvalidInput {
                message: format!("workspace already has the maximum of {MAX_FORMS} forms"),
            });
        }
        if config.blueprint.trim().is_empty() {
            config.blueprint = format!("forms/{}", config.handle);
        }
        config.validate()?;

        let form_rel = format!("content/forms/{}.yaml", config.handle);
        let form_safe = SafePath::resolve(&self.root, &form_rel)?;
        verify_file_etag(form_safe.as_path(), expected_etag).await?;

        let bp_key_str = config.resolved_blueprint_key();
        let bp_handle = bp_key_str
            .strip_prefix("forms/")
            .unwrap_or(&config.handle)
            .to_owned();

        let validated_bp = if let Some(mut bp) = blueprint {
            bp.handle = bp_handle.clone();
            bp.namespace = "forms".to_owned();
            let resolved = bp.resolve_fields(&current.fieldsets, &current.blocks)?;
            if config.spam.honeypot_enabled
                && resolved
                    .iter()
                    .any(|rf| rf.field.handle == config.spam.honeypot_field)
            {
                return Err(StoreError::InvalidInput {
                    message: format!(
                        "honeypot field '{}' collides with a data field in blueprint '{bp_key_str}'",
                        config.spam.honeypot_field
                    ),
                });
            }
            let mut bp_yaml =
                serde_saphyr::to_string_with_options(&bp, frontmatter_serializer_options())?;
            if !bp_yaml.ends_with('\n') {
                bp_yaml.push('\n');
            }
            let _ = Blueprint::from_yaml_str(&bp_yaml)?;
            Some((bp, bp_yaml))
        } else {
            if config.spam.honeypot_enabled
                && let Some(existing_bp) = current.blueprints.get(&bp_key_str)
                && let Ok(resolved) = existing_bp.resolve_fields(&current.fieldsets, &current.blocks)
                && resolved
                    .iter()
                    .any(|rf| rf.field.handle == config.spam.honeypot_field)
            {
                return Err(StoreError::InvalidInput {
                    message: format!(
                        "honeypot field '{}' collides with a data field in blueprint '{bp_key_str}'",
                        config.spam.honeypot_field
                    ),
                });
            }
            None
        };

        let form_yaml = config.to_yaml_string()?;
        let _ = FormConfig::from_yaml_str(&form_yaml)?;

        let mut next = (*current).clone();
        let mut written_bp: Option<(SafePath, Option<Vec<u8>>)> = None;
        if let Some((bp, bp_yaml)) = validated_bp {
            let bp_rel = format!("blueprints/forms/{bp_handle}.yaml");
            let bp_safe = SafePath::resolve(&self.root, &bp_rel)?;
            let prev_bytes = tokio::fs::read(bp_safe.as_path()).await.ok();
            let _ = self.atomic_write_with_echo(&bp_safe, bp_yaml).await?;
            let bp_key = bp.key();
            next.blueprints.insert(bp_key, Arc::new(bp));
            written_bp = Some((bp_safe, prev_bytes));
        }

        let form_etag = match self.atomic_write_with_echo(&form_safe, form_yaml).await {
            Ok(etag) => etag,
            Err(err) => {
                if let Some((bp_safe, prev_bytes)) = written_bp {
                    match prev_bytes {
                        Some(prev) => {
                            let bp_abs = bp_safe.as_path().to_path_buf();
                            let _ = run_blocking_io(move || {
                                crate::fs::atomic_write_bytes(&bp_abs, &prev)
                                    .map(|_| ())
                                    .map_err(|e| StoreError::Io {
                                        path: bp_abs,
                                        source: std::io::Error::other(e.to_string()),
                                    })
                            })
                            .await;
                        }
                        None => {
                            let bp_abs = bp_safe.as_path().to_path_buf();
                            let _ = run_blocking_io(move || remove_file_if_exists(&bp_abs)).await;
                        }
                    }
                    self.clear_self_echo(bp_safe.relative());
                }
                return Err(err);
            }
        };

        let handle = config.handle.clone();
        let form_arc = Arc::new(config);
        next.forms.insert(handle.clone(), Arc::clone(&form_arc));
        next.forms.sort_keys();
        next.form_etags.insert(handle.clone(), form_etag.clone());
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::FormSaved {
                handle,
                generation: new_generation,
            },
        );

        Ok((form_arc, form_etag))
    }

    /// Atomically removes `content/forms/{handle}.yaml` and its dedicated
    /// `blueprints/forms/{handle}.yaml` (if present and unreferenced by any other form),
    /// returning the list of removed workspace-relative POSIX paths.
    pub async fn delete_form(
        &self,
        handle: &str,
        expected_etag: Option<&str>,
    ) -> Result<Vec<String>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_form_handle(handle)?;
        let Some(existing) = current.forms.get(handle).cloned() else {
            return Err(StoreError::NotFound {
                kind: "form",
                id: handle.to_owned(),
            });
        };

        let form_rel = format!("content/forms/{handle}.yaml");
        let form_safe = SafePath::resolve(&self.root, &form_rel)?;
        verify_file_etag(form_safe.as_path(), expected_etag).await?;

        self.record_self_delete(form_safe.relative());
        let form_abs = form_safe.as_path().to_path_buf();
        if let Err(err) = run_blocking_io(move || remove_file_if_exists(&form_abs)).await {
            self.clear_self_echo(form_safe.relative());
            return Err(err);
        }
        let mut removed_paths = vec![form_rel];

        let bp_key = existing.resolved_blueprint_key();
        let bp_shared_by_other = current
            .forms
            .iter()
            .any(|(h, f)| h != handle && f.resolved_blueprint_key() == bp_key);
        let dedicated_bp_key = format!("forms/{handle}");
        let mut removed_bp_key: Option<String> = None;
        let mut bp_cleanup_err: Option<StoreError> = None;
        if bp_key == dedicated_bp_key && !bp_shared_by_other {
            let bp_rel = format!("blueprints/forms/{handle}.yaml");
            match SafePath::resolve(&self.root, &bp_rel) {
                Ok(bp_safe) => {
                    if tokio::fs::try_exists(bp_safe.as_path())
                        .await
                        .unwrap_or(false)
                    {
                        self.record_self_delete(bp_safe.relative());
                        let bp_abs = bp_safe.as_path().to_path_buf();
                        match run_blocking_io(move || remove_file_if_exists(&bp_abs)).await {
                            Ok(()) => {
                                removed_paths.push(bp_rel);
                                removed_bp_key = Some(dedicated_bp_key);
                            }
                            Err(err) => {
                                self.clear_self_echo(bp_safe.relative());
                                bp_cleanup_err = Some(err);
                            }
                        }
                    } else {
                        removed_bp_key = Some(dedicated_bp_key);
                    }
                }
                Err(err) => {
                    bp_cleanup_err = Some(err.into());
                }
            }
        }

        // Always publish the updated graph once `content/forms/{handle}.yaml` has been removed
        // so ArcSwap never stays diverged with a deleted form live in memory.
        let mut next = (*current).clone();
        next.forms.shift_remove(handle);
        next.form_etags.remove(handle);
        if let Some(key) = removed_bp_key {
            next.blueprints.remove(&key);
        }
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::FormDeleted {
                handle: handle.to_owned(),
                generation: new_generation,
            },
        );

        if let Some(err) = bp_cleanup_err {
            return Err(err);
        }

        Ok(removed_paths)
    }

    /// Validates, coerces, serializes deterministically, and atomically saves a [`GlobalSet`].
    pub async fn save_global(
        &self,
        mut global: GlobalSet,
        expected_etag: Option<&str>,
    ) -> Result<Arc<GlobalSet>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_snake_handle_input("global", &global.handle)?;
        validate_site_handle_input(&global.site)?;
        if current.config.site(&global.site).is_none() {
            return Err(StoreError::InvalidInput {
                message: format!("unconfigured site handle '{}'", global.site),
            });
        }

        let key = (global.site.clone(), global.handle.clone());
        let existing = current.globals.get(&key);

        if global.blueprint.trim().is_empty() {
            global.blueprint = format!("globals/{}", global.handle);
        }

        let default_site = default_site_handle(&current.config);
        let rel_path = if let Some(prev) = existing {
            posix_path(&prev.source_path)
        } else if current.config.sites.len() > 1 || global.site != default_site {
            format!("content/globals/{}/{}.yaml", global.site, global.handle)
        } else {
            format!("content/globals/{}.yaml", global.handle)
        };
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;
        verify_file_etag(safe_path.as_path(), expected_etag).await?;
        let canonical_rel = posix_path(safe_path.relative());

        // Coerce & validate against matching global blueprint if registered.
        let bp_opt = current.blueprint_for_global(&global);
        if let Some(bp) = bp_opt {
            let raw_json = field_map_to_json_map(&global.data)
                .map_err(|msg| StoreError::InvalidInput { message: msg })?;
            let (coerced, coercion_errs) = coerce_data_for_blueprint(
                raw_json,
                bp,
                &current.fieldsets,
                &current.blocks,
                CoercionOptions::default(),
            );
            if !coercion_errs.is_empty() {
                let diagnostics = coercion_errs
                    .iter()
                    .map(|err| ValidationDiagnostic::from_coercion_error(&canonical_rel, err))
                    .collect();
                return Err(StoreError::ValidationFailed { diagnostics });
            }
            global.data = coerced;

            let ctx = ValidationContext::new(&current.fieldsets, &current.blocks)
                .with_file(&canonical_rel)
                .with_site(&global.site)
                .with_referential(current.as_ref())
                .with_resolved_blueprints(current.resolved_blueprints_map());
            let effective_data = current.build_effective_global_data(&global);
            let errors: Vec<ValidationDiagnostic> = current
                .validate_data_for_blueprint(bp, &effective_data, &ctx)
                .into_iter()
                .filter(|d| d.severity == DiagnosticSeverity::Error)
                .collect();
            if !errors.is_empty() {
                return Err(StoreError::ValidationFailed {
                    diagnostics: errors,
                });
            }
        }

        let yaml = serialize_global_yaml(&global, bp_opt.map(Arc::as_ref), &current)?;
        GlobalSet::from_yaml_str(&yaml, &safe_path, &global.handle, &global.site, Utc::now())
            .map_err(|err| readback::model_refusal(err, &yaml, "data", Some(&global.data)))?;
        let content_hash = self.atomic_write_with_echo(&safe_path, yaml).await?;

        global.source_path = safe_path.relative().to_path_buf();
        global.content_hash = content_hash;
        if global.title.is_none()
            && let Some(FieldValue::String(t)) = global.data.get("title")
        {
            global.title = Some(t.clone());
        }

        let global_arc = Arc::new(global);
        let mut next = (*current).clone();
        next.globals.insert(key, Arc::clone(&global_arc));
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::GlobalSaved {
                handle: global_arc.handle.clone(),
                site: global_arc.site.clone(),
                generation: new_generation,
            },
        );

        Ok(global_arc)
    }

    /// Validates, serializes deterministically, and atomically saves a [`NavTree`].
    pub async fn save_navigation(
        &self,
        mut nav: NavTree,
        expected_etag: Option<&str>,
    ) -> Result<Arc<NavTree>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_snake_handle_input("navigation", &nav.handle)?;
        validate_site_handle_input(&nav.site)?;
        if current.config.site(&nav.site).is_none() {
            return Err(StoreError::InvalidInput {
                message: format!("unconfigured site handle '{}'", nav.site),
            });
        }

        let key = (nav.site.clone(), nav.handle.clone());
        let existing = current.navigations.get(&key);

        let default_site = default_site_handle(&current.config);
        let rel_path = if let Some(prev) = existing {
            posix_path(&prev.source_path)
        } else if current.config.sites.len() > 1 || nav.site != default_site {
            format!(
                "content/trees/navigations/{}/{}.yaml",
                nav.site, nav.handle
            )
        } else {
            format!("content/trees/navigations/{}.yaml", nav.handle)
        };
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;
        verify_file_etag(safe_path.as_path(), expected_etag).await?;

        #[derive(Serialize)]
        struct SerializableNavFile<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            title: &'a Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            max_depth: &'a Option<usize>,
            tree: &'a [NavNode],
        }

        let payload = SerializableNavFile {
            title: &nav.title,
            max_depth: &nav.max_depth,
            tree: &nav.tree,
        };
        let mut yaml =
            serde_saphyr::to_string_with_options(&payload, frontmatter_serializer_options())?;
        if !yaml.ends_with('\n') {
            yaml.push('\n');
        }
        NavTree::from_yaml_str(&yaml, &safe_path, &nav.handle, &nav.site)
            .map_err(|err| readback::model_refusal(err, &yaml, "tree", None))?;
        let content_hash = self.atomic_write_with_echo(&safe_path, yaml).await?;

        nav.source_path = safe_path.relative().to_path_buf();
        nav.content_hash = content_hash;

        let nav_arc = Arc::new(nav);
        let mut next = (*current).clone();
        next.navigations.insert(key, Arc::clone(&nav_arc));
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::NavigationSaved {
                handle: nav_arc.handle.clone(),
                site: nav_arc.site.clone(),
                generation: new_generation,
            },
        );

        Ok(nav_arc)
    }

    /// Validates acyclicity/uniqueness/entry existence, serializes deterministically, and
    /// atomically saves a structured [`CollectionTree`].
    pub async fn save_tree(
        &self,
        mut tree: CollectionTree,
        expected_etag: Option<&str>,
    ) -> Result<Arc<CollectionTree>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        validate_snake_handle_input("collection", &tree.collection)?;
        validate_site_handle_input(&tree.site)?;
        if current.config.site(&tree.site).is_none() {
            return Err(StoreError::InvalidInput {
                message: format!("unconfigured site handle '{}'", tree.site),
            });
        }

        let key = (tree.site.clone(), tree.collection.clone());
        let existing = current.trees.get(&key);

        let default_site = default_site_handle(&current.config);
        let rel_path = if let Some(prev) = existing {
            posix_path(&prev.source_path)
        } else if current.config.sites.len() > 1 || tree.site != default_site {
            format!(
                "content/trees/collections/{}/{}.yaml",
                tree.site, tree.collection
            )
        } else {
            format!("content/trees/collections/{}.yaml", tree.collection)
        };
        let safe_path = SafePath::resolve(&self.root, &rel_path)?;
        verify_file_etag(safe_path.as_path(), expected_etag).await?;

        // Validate tree acyclicity, uniqueness, max depth, and entry existence before writing.
        let route_pattern = current
            .collections
            .get(&tree.collection)
            .and_then(|c| c.route.as_deref())
            .unwrap_or("/{parent_uri}/{slug}");
        let slugs_by_id: std::collections::HashMap<String, String> = current
            .entries_by_id
            .values()
            .filter(|e| e.collection == tree.collection && e.site == tree.site)
            .map(|e| (e.id.clone(), e.slug.clone()))
            .collect();
        tree.resolve_uris(route_pattern, &slugs_by_id)?;

        #[derive(Serialize)]
        struct SerializableTreeFile<'a> {
            tree: &'a [TreeNode],
        }

        let payload = SerializableTreeFile { tree: &tree.tree };
        let mut yaml =
            serde_saphyr::to_string_with_options(&payload, frontmatter_serializer_options())?;
        if !yaml.ends_with('\n') {
            yaml.push('\n');
        }
        CollectionTree::from_yaml_str(&yaml, &safe_path, &tree.collection, &tree.site)
            .map_err(|err| readback::model_refusal(err, &yaml, "tree", None))?;
        let content_hash = self.atomic_write_with_echo(&safe_path, yaml).await?;

        tree.source_path = safe_path.relative().to_path_buf();
        tree.content_hash = content_hash;

        let tree_arc = Arc::new(tree);
        let mut next = (*current).clone();
        next.trees.insert(key, Arc::clone(&tree_arc));
        next.rebuild_indexes_and_validation();
        next.generation = current.generation + 1;
        let new_generation = next.generation;

        self.publish_graph_and_emit(
            next,
            StoreEvent::TreeSaved {
                collection: tree_arc.collection.clone(),
                site: tree_arc.site.clone(),
                generation: new_generation,
            },
        );

        Ok(tree_arc)
    }

    // =========================================================================
    // Watcher-Friendly Incremental & Full Reload APIs (`T1.8`)
    // =========================================================================

    /// Incrementally reloads or removes a single entry file on disk.
    ///
    /// - If `rel_path` exists on disk, loads it via [`FilesystemLoader`], updates the cloned
    ///   [`ContentGraph`], increments `generation`, swaps `ArcSwap`, and broadcasts
    ///   [`StoreEvent::EntryUpserted`].
    /// - If `rel_path` was deleted from disk and matched an entry's `source_path`, removes it,
    ///   increments `generation`, swaps `ArcSwap`, and broadcasts [`StoreEvent::EntryDeleted`].
    /// - If `rel_path` does not exist on disk and was not tracked in the graph, returns `Ok(None)`.
    pub async fn reload_entry_file(
        &self,
        rel_path: &Path,
    ) -> Result<Option<StoreEvent>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        let safe_path = self.resolve_workspace_path(rel_path)?;
        self.clear_self_echo(safe_path.relative());
        let target_rel_posix = posix_path(safe_path.relative());

        if safe_path.as_path().is_file() {
            let Some((collection, site)) = infer_collection_and_site_from_rel(
                safe_path.relative(),
                &current.config,
                &current.collections,
            ) else {
                return Ok(None);
            };
            let Some(col_cfg) = current.collections.get(&collection) else {
                return Ok(None);
            };
            if current.config.site(&site).is_none()
                || (!col_cfg.sites.is_empty() && !col_cfg.sites.iter().any(|s| s == &site))
            {
                return Ok(None);
            }

            let loader = FilesystemLoader::from_config(&self.root, &current.config);
            let loaded_entry = loader
                .load_entry_with_config(&target_rel_posix, col_cfg, &site)
                .await?;

            let mut next = (*current).clone();
            next.prune_duplicate_id_issues_for_file(&target_rel_posix);

            // Remove any stale entry previously occupying this source_path (e.g. if frontmatter `id` changed).
            let stale_ids: Vec<String> = next
                .entries_by_id
                .values()
                .filter(|e| posix_path(&e.source_path) == target_rel_posix && e.id != loaded_entry.id)
                .map(|e| e.id.clone())
                .collect();
            for stale_id in stale_ids {
                next.entries_by_id.remove(&stale_id);
            }

            // Never silently overwrite an existing entry owned by a different file on duplicate ID.
            if let Some(existing_owner) = next.entries_by_id.get(&loaded_entry.id) {
                let existing_file = posix_path(&existing_owner.source_path);
                if existing_file != target_rel_posix {
                    next.record_duplicate_id_issue(
                        &loaded_entry.id,
                        target_rel_posix,
                        &existing_file,
                    );
                    next.rebuild_indexes_and_validation();
                    next.generation = current.generation + 1;
                    self.graph.store(Arc::new(next));
                    return Ok(None);
                }
            }

            let entry_id = loaded_entry.id.clone();
            let collection = loaded_entry.collection.clone();
            let site = loaded_entry.site.clone();

            next.entries_by_id
                .insert(entry_id.clone(), Arc::new(loaded_entry));
            next.rebuild_indexes_and_validation();
            next.generation = current.generation + 1;
            let generation = next.generation;

            let event = StoreEvent::EntryUpserted {
                entry_id,
                collection,
                site,
                generation,
            };
            self.publish_graph_and_emit(next, event.clone());
            Ok(Some(event))
        } else {
            let matching = current
                .entries_by_id
                .values()
                .find(|e| posix_path(&e.source_path) == target_rel_posix)
                .cloned();

            let Some(removed) = matching else {
                if current
                    .duplicate_id_issues
                    .iter()
                    .any(|d| d.file == target_rel_posix)
                {
                    let mut next = (*current).clone();
                    next.prune_duplicate_id_issues_for_file(&target_rel_posix);
                    next.rebuild_indexes_and_validation();
                    next.generation = current.generation + 1;
                    self.graph.store(Arc::new(next));
                }
                return Ok(None);
            };

            let mut next = (*current).clone();
            next.entries_by_id.remove(&removed.id);
            next.prune_duplicate_id_issues_for_file(&target_rel_posix);
            next.rebuild_indexes_and_validation();
            next.generation = current.generation + 1;
            let generation = next.generation;

            let event = StoreEvent::EntryDeleted {
                entry_id: removed.id.clone(),
                collection: removed.collection.clone(),
                site: removed.site.clone(),
                generation,
            };
            self.publish_graph_and_emit(next, event.clone());
            Ok(Some(event))
        }
    }

    /// Rebuilds the entire [`ContentGraph`] and reloads `config/stoke.yaml` (if present),
    /// incrementing `generation = prev + 1`, atomically swapping both `config` and `graph`,
    /// and broadcasting [`StoreEvent::GraphReloaded`].
    pub async fn reload_full(&self) -> Result<u64, StoreError> {
        let _guard = self.write_lock.lock().await;
        self.reload_full_locked().await
    }

    /// Acquires `self.write_lock` so external disk sync pipelines (such as inbound GitHub
    /// webhooks or boot-time content refresh) can register self-echo hashes, apply atomic disk
    /// writes/deletes, and invoke [`Self::reload_full_with_lock`] without interleaving with
    /// `ContentWatcher` or concurrent Control Panel / MCP mutations.
    pub async fn lock_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.write_lock.lock().await
    }

    /// Rebuilds the entire [`ContentGraph`] while the caller already holds [`Self::lock_writes`].
    pub async fn reload_full_with_lock(
        &self,
        _guard: &tokio::sync::MutexGuard<'_, ()>,
    ) -> Result<u64, StoreError> {
        self.reload_full_locked().await
    }

    /// Serializes a read-modify-write update to `config/stoke.yaml` under `self.write_lock`,
    /// patches only the changed keys while preserving existing key order, quoting, and comments,
    /// validates the resulting [`StokeConfig`], writes atomically via [`SafePath`], and runs a
    /// full reload before releasing the lock.
    ///
    /// Returns `(effective_reloaded_config, yaml_blake3_digest, new_generation)` so callers see
    /// the actual post-reload configuration (including any active `STOKE_*` environment overrides).
    pub async fn update_config<F>(&self, mutate: F) -> Result<(StokeConfig, String, u64), StoreError>
    where
        F: FnOnce(&mut StokeConfig) -> Result<(), StoreError>,
    {
        let _guard = self.write_lock.lock().await;
        let safe_path = SafePath::resolve(&self.root, "config/stoke.yaml")?;
        // Load raw YAML from disk WITHOUT expanding `${ENV_VAR}` placeholders or applying
        // transient `STOKE_*` env overrides so saving one setting preserves literal placeholders,
        // keeps untouched keys/comments/quoting intact, and never bakes temporary environment
        // overrides or omitted struct defaults permanently into `config/stoke.yaml`.
        let file_existed = safe_path.as_path().is_file();
        let (raw_yaml, before) = if file_existed {
            let raw = StokeConfig::read_raw_file(safe_path.as_path())?;
            let parsed = StokeConfig::load_from_str_raw(&raw)?;
            (raw, parsed)
        } else {
            (String::new(), StokeConfig::default())
        };
        let mut updated = before.clone();
        mutate(&mut updated)?;

        let yaml = super::yaml_patch::patch_stoke_config_yaml(&raw_yaml, &before, &updated)?;

        // Validate the patched YAML by expanding `${...}` placeholders against the active
        // environment WITHOUT applying `STOKE_*` overrides, so invalid edits are rejected even
        // if masked by an env override while `${APP_URL:-...}` / `${VAR}` remain unexpanded on disk.
        let env_lookup = self
            .config_env_lookup
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        match env_lookup.as_ref() {
            Some(lookup) => StokeConfig::load_from_str_expanding_env_only(&yaml, |k| lookup(k))?,
            None => {
                StokeConfig::load_from_str_expanding_env_only(&yaml, |k| std::env::var(k).ok())?
            }
        };

        let digest = blake3::hash(yaml.as_bytes()).to_hex().to_string();

        if !file_existed || yaml != raw_yaml {
            let abs_path = safe_path.as_path().to_path_buf();
            let yaml_to_write = yaml;

            self.record_self_write(Path::new("config/stoke.yaml"), &digest);
            if let Err(err) =
                tokio::task::spawn_blocking(move || atomic_write_string(&abs_path, &yaml_to_write))
                    .await
                    .map_err(|err| StoreError::Io {
                        path: PathBuf::from("config/stoke.yaml"),
                        source: std::io::Error::other(format!("config writer task failed: {err}")),
                    })?
            {
                self.clear_self_echo(Path::new("config/stoke.yaml"));
                return Err(err.into());
            }
        }

        let generation = self.reload_full_locked().await?;
        let effective = (*self.config.load_full()).clone();
        Ok((effective, digest, generation))
    }

    async fn reload_full_locked(&self) -> Result<u64, StoreError> {
        let current = self.graph.load_full();

        let cfg_safe = SafePath::resolve(&self.root, "config/stoke.yaml")?;
        let prev_has_disk_config = self.has_disk_config.load(Ordering::Acquire);
        let env_lookup = self
            .config_env_lookup
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let (next_config, next_has_disk_config) = if cfg_safe.as_path().is_file() {
            let loaded = match env_lookup.as_ref() {
                Some(lookup) => {
                    StokeConfig::load_from_file_with_env(cfg_safe.as_path(), |k| lookup(k))?
                }
                None => StokeConfig::load_from_file(cfg_safe.as_path())?,
            };
            (loaded, true)
        } else if prev_has_disk_config {
            let loaded = match env_lookup.as_ref() {
                Some(lookup) => StokeConfig::load_from_file_or_default_with_env(
                    cfg_safe.as_path(),
                    |k| lookup(k),
                )?,
                None => StokeConfig::load_from_file_or_default(cfg_safe.as_path())?,
            };
            (loaded, false)
        } else {
            ((*self.config.load_full()).clone(), false)
        };

        let mut next = ContentGraph::build(&self.root, next_config.clone()).await?;
        next.generation = current.generation + 1;
        let generation = next.generation;

        self.reconcile_echo_ring_after_full_reload(&next).await;
        self.has_disk_config
            .store(next_has_disk_config, Ordering::Release);
        self.config.store(Arc::new(next_config));
        self.publish_graph_and_emit(next, StoreEvent::GraphReloaded { generation });
        Ok(generation)
    }

    async fn reconcile_echo_ring_after_full_reload(&self, next: &ContentGraph) {
        let active_records = match self.echo_ring.lock() {
            Ok(mut ring) => ring.snapshot_active(),
            Err(_) => return,
        };
        if active_records.is_empty() {
            return;
        }

        // Map every content-hashed graph resource to its exact BLAKE3 hash in `next`.
        let mut graph_hashes: HashMap<PathBuf, String> = HashMap::new();
        for entry in next.entries_by_id.values() {
            graph_hashes.insert(
                normalize_rel_path(&entry.source_path),
                entry.content_hash.clone(),
            );
        }
        for term in next.terms_by_id.values() {
            graph_hashes.insert(
                normalize_rel_path(&term.source_path),
                term.content_hash.clone(),
            );
        }
        for global in next.globals.values() {
            graph_hashes.insert(
                normalize_rel_path(&global.source_path),
                global.content_hash.clone(),
            );
        }
        for nav in next.navigations.values() {
            graph_hashes.insert(
                normalize_rel_path(&nav.source_path),
                nav.content_hash.clone(),
            );
        }
        for tree in next.trees.values() {
            graph_hashes.insert(
                normalize_rel_path(&tree.source_path),
                tree.content_hash.clone(),
            );
        }
        for (handle, etag) in &next.form_etags {
            graph_hashes.insert(
                PathBuf::from(format!("content/forms/{handle}.yaml")),
                etag.clone(),
            );
        }

        // For non-graph-hashed files (blueprints, blocks, fieldsets, collection.yaml, config),
        // hash on disk off the async runtime so we keep valid echoes and evict contradicting ones.
        let disk_check_paths: Vec<PathBuf> = active_records
            .iter()
            .filter_map(|(rel, _)| {
                if !graph_hashes.contains_key(rel) && !is_graph_hash_tracked_path(rel) {
                    Some(rel.clone())
                } else {
                    None
                }
            })
            .collect();

        let disk_hashes: HashMap<PathBuf, Option<String>> = if disk_check_paths.is_empty() {
            HashMap::new()
        } else {
            let root = self.root.clone();
            run_blocking_io(move || {
                let mut map = HashMap::with_capacity(disk_check_paths.len());
                for rel in disk_check_paths {
                    let rel_posix = posix_path(&rel);
                    let hash = SafePath::resolve(&root, &rel_posix)
                        .ok()
                        .and_then(|safe| {
                            hash_file_bounded(safe.as_path(), MAX_ENTRY_FILE_BYTES as u64)
                                .ok()
                                .flatten()
                        });
                    map.insert(rel, hash);
                }
                Ok(map)
            })
            .await
            .unwrap_or_default()
        };

        if let Ok(mut ring) = self.echo_ring.lock() {
            ring.retain_matching(|rel_path, recorded_hash| {
                if let Some(graph_hash) = graph_hashes.get(rel_path) {
                    recorded_hash == Some(graph_hash.as_str())
                } else if is_graph_hash_tracked_path(rel_path) {
                    recorded_hash.is_none()
                } else if let Some(disk_hash) = disk_hashes.get(rel_path) {
                    recorded_hash == disk_hash.as_deref()
                } else {
                    false
                }
            });
        }
    }

    fn resolve_workspace_path(&self, path: &Path) -> Result<SafePath, StoreError> {
        if !path.is_absolute() {
            let rel = strict_rel_path_to_posix(path, path)?;
            return Ok(SafePath::resolve(&self.root, &rel)?);
        }

        if path
            .components()
            .any(|comp| matches!(comp, Component::ParentDir))
        {
            return Err(StoreError::SafePath(SafePathError::PathTraversal {
                path: path.display().to_string(),
            }));
        }

        if let Ok(stripped) = path.strip_prefix(&self.root) {
            let rel = strict_rel_path_to_posix(stripped, path)?;
            return Ok(SafePath::resolve(&self.root, &rel)?);
        }

        let canonical_root =
            std::fs::canonicalize(&self.root).map_err(|source| SafePathError::InvalidRoot {
                root: self.root.clone(),
                source,
            })?;
        if let Ok(stripped) = path.strip_prefix(&canonical_root) {
            let rel = strict_rel_path_to_posix(stripped, path)?;
            return Ok(SafePath::resolve(&self.root, &rel)?);
        }

        if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
            && let Ok(canonical_parent) = std::fs::canonicalize(parent)
        {
            let candidate = canonical_parent.join(file_name);
            if let Ok(stripped) = candidate.strip_prefix(&canonical_root) {
                let rel = strict_rel_path_to_posix(stripped, path)?;
                return Ok(SafePath::resolve(&self.root, &rel)?);
            }
        }

        Err(StoreError::SafePath(SafePathError::AbsolutePath {
            path: path.display().to_string(),
        }))
    }
}

// =============================================================================
// Internal Serialization, Path, & Validation Helpers
// =============================================================================

fn default_site_handle(config: &StokeConfig) -> String {
    config
        .default_site()
        .map(|s| s.handle.clone())
        .or_else(|| config.sites.first().map(|s| s.handle.clone()))
        .unwrap_or_else(|| "default".to_owned())
}

fn normalize_rel_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            normalized.push(seg);
        }
    }
    normalized
}

fn validate_safe_slug(slug: &str) -> Result<(), StoreError> {
    if slug.is_empty()
        || slug == "."
        || slug == ".."
        || slug.contains('/')
        || slug.contains('\\')
        || slug.contains('\0')
        || !slug
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(StoreError::InvalidInput {
            message: format!(
                "invalid entry slug '{slug}': must be non-empty and contain only [a-zA-Z0-9_-]"
            ),
        });
    }
    Ok(())
}

fn validate_snake_handle_input(kind: &'static str, handle: &str) -> Result<(), StoreError> {
    let valid = !handle.is_empty()
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidInput {
            message: format!("invalid {kind} handle '{handle}' (must match ^[a-z0-9_]+$)"),
        })
    }
}

fn validate_site_handle_input(site: &str) -> Result<(), StoreError> {
    let valid = !site.is_empty()
        && site
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(StoreError::InvalidInput {
            message: format!("invalid site handle '{site}' (must match ^[a-zA-Z0-9_-]+$)"),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_entry_rel_path(
    collection: &CollectionConfig,
    config: &StokeConfig,
    site: &str,
    default_site: &str,
    slug: &str,
    published_at: Option<DateTime<Utc>>,
    existing: Option<&Entry>,
    has_body: bool,
) -> String {
    let use_yaml = existing.is_some_and(|e| {
        e.source_path
            .extension()
            .and_then(|ext| ext.to_str())
            == Some("yaml")
    }) && !has_body;
    let ext = if use_yaml { "yaml" } else { "md" };

    let filename = if collection.dated {
        if let Some(dt) = published_at {
            format!("{}.{slug}.{ext}", dt.format("%Y-%m-%d"))
        } else {
            format!("{slug}.{ext}")
        }
    } else {
        format!("{slug}.{ext}")
    };

    let active_sites_count = if collection.sites.is_empty() {
        config.sites.len()
    } else {
        collection.sites.len()
    };

    // Preserve site-subfolder layout if existing entry already lived in `{site}/`, or use
    // `{site}/` whenever multi-site or non-default site is targeted.
    let existing_in_site_dir = existing.is_some_and(|e| {
        let parts: Vec<String> = e
            .source_path
            .components()
            .filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect();
        parts.len() == 5 && parts[3] == site
    });

    if existing_in_site_dir || active_sites_count > 1 || site != default_site {
        format!("content/collections/{}/{site}/{filename}", collection.handle)
    } else {
        format!("content/collections/{}/{filename}", collection.handle)
    }
}

fn entry_is_semantically_unchanged(
    existing: &Entry,
    candidate: &Entry,
    canonical_rel: &str,
    explicit_updated_at: Option<DateTime<Utc>>,
) -> bool {
    explicit_updated_at.is_none()
        && posix_path(&existing.source_path) == canonical_rel
        && existing.id == candidate.id
        && existing.collection == candidate.collection
        && existing.blueprint == candidate.blueprint
        && existing.site == candidate.site
        && existing.origin_id == candidate.origin_id
        && existing.slug == candidate.slug
        && existing.status == candidate.status
        && existing.published_at == candidate.published_at
        && existing.data == candidate.data
        && normalize_body_for_storage(existing.body_markdown.as_deref()) == candidate.body_markdown
}

fn normalize_body_for_storage(body: Option<&str>) -> Option<String> {
    let raw = body?;
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim_start_matches('\n').trim_end_matches('\n');
    if trimmed.trim().is_empty() {
        None
    } else {
        Some(format!("{trimmed}\n"))
    }
}

fn compute_candidate_entry_uri(graph: &ContentGraph, entry: &Entry) -> Option<String> {
    let collection = graph.collections.get(&entry.collection)?;
    let route_pattern = collection.route.as_deref()?;
    let parent_uri = graph
        .tree_meta_by_entry_id
        .get(&entry.id)
        .map(|meta| meta.parent_uri.as_str())
        .unwrap_or("");
    Some(substitute_entry_route(route_pattern, entry, parent_uri))
}

fn serialize_entry_document(
    entry: &Entry,
    explicit_updated_at: Option<DateTime<Utc>>,
    blueprint: Option<&Blueprint>,
    graph: &ContentGraph,
    is_yaml_entry: bool,
) -> Result<String, StoreError> {
    let mut map: IndexMap<String, Value> = IndexMap::new();
    map.insert("id".to_owned(), Value::String(entry.id.clone()));
    map.insert(
        "blueprint".to_owned(),
        Value::String(entry.blueprint.clone()),
    );
    if let Some(title) = entry.data.get("title") {
        let json_title = title
            .to_json_value()
            .map_err(|err| StoreError::InvalidInput {
                message: format!("field 'title': {err}"),
            })?;
        map.insert("title".to_owned(), json_title);
    }
    map.insert("slug".to_owned(), Value::String(entry.slug.clone()));
    map.insert(
        "status".to_owned(),
        Value::String(entry.status.as_str().to_owned()),
    );
    if let Some(pub_at) = entry.published_at {
        map.insert(
            "published_at".to_owned(),
            Value::String(pub_at.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
        );
    }
    if let Some(origin_id) = &entry.origin_id {
        map.insert("origin_id".to_owned(), Value::String(origin_id.clone()));
    }
    if let Some(updated_at) = explicit_updated_at {
        map.insert(
            "updated_at".to_owned(),
            Value::String(updated_at.to_rfc3339_opts(SecondsFormat::AutoSi, true)),
        );
    }
    if let Some(updated_by) = &entry.updated_by {
        map.insert("updated_by".to_owned(), Value::String(updated_by.clone()));
    }

    for (key, val) in &entry.data {
        if ENTRY_ENVELOPE_KEYS.contains(&key.as_str()) || key == "title" {
            continue;
        }
        let json_val = val
            .to_json_value()
            .map_err(|err| StoreError::InvalidInput {
                message: format!("field '{key}': {err}"),
            })?;
        map.insert(key.clone(), json_val);
    }

    // Build deterministic field order: extended system meta -> Blueprint resolved fields.
    let mut order_owned: Vec<String> = vec![
        "origin_id".to_owned(),
        "updated_at".to_owned(),
        "updated_by".to_owned(),
    ];
    if let Some(bp) = blueprint
        && let Some(resolved) = graph.resolved_fields_for_blueprint(bp)
    {
        for rf in resolved.iter() {
            if !order_owned.contains(&rf.field.handle) {
                order_owned.push(rf.field.handle.clone());
            }
        }
    }
    let order_refs: Vec<&str> = order_owned.iter().map(String::as_str).collect();

    if is_yaml_entry {
        let mut ordered: IndexMap<&str, &Value> = IndexMap::with_capacity(map.len());
        for &key in SYSTEM_KEYS {
            if let Some(val) = map.get(key) {
                ordered.insert(key, val);
            }
        }
        for &key in &order_refs {
            if !ordered.contains_key(key)
                && let Some(val) = map.get(key)
            {
                ordered.insert(key, val);
            }
        }
        let mut extra: Vec<&str> = map
            .keys()
            .map(String::as_str)
            .filter(|k| !ordered.contains_key(*k))
            .collect();
        extra.sort_unstable();
        for key in extra {
            if let Some(val) = map.get(key) {
                ordered.insert(key, val);
            }
        }
        let mut rendered =
            serde_saphyr::to_string_with_options(&ordered, frontmatter_serializer_options())?;
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        Ok(rendered)
    } else {
        let body = entry.body_markdown.as_deref().unwrap_or("");
        Ok(serialize_frontmatter(&map, body, &order_refs)?)
    }
}

/// Parsed fields extracted from a deterministic serialized revision snapshot (`revisions.yaml_snapshot`).
#[derive(Debug, Clone)]
pub struct ParsedEntrySnapshot {
    pub id: Option<String>,
    pub blueprint: Option<String>,
    pub slug: Option<String>,
    pub status: Option<EntryStatus>,
    pub published_at: Option<DateTime<Utc>>,
    pub origin_id: Option<String>,
    pub updated_at: Option<DateTime<Utc>>,
    pub updated_by: Option<String>,
    pub data: IndexMap<String, FieldValue>,
    pub body_markdown: Option<String>,
}

/// Safely parses a serialized Markdown-frontmatter or pure-YAML entry snapshot produced by
/// [`ContentStore::serialize_entry_snapshot`] using YAML 1.2 DoS budgets (`serde-saphyr`).
pub fn parse_entry_snapshot(raw: &str) -> Result<ParsedEntrySnapshot, StoreError> {
    let cleaned = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let trimmed_start = cleaned.trim_start_matches(['\r', '\n']);

    let (raw_map, body_markdown) =
        if trimmed_start.starts_with("---\n") || trimmed_start.starts_with("---\r\n") || trimmed_start == "---" {
            let doc = parse_frontmatter(cleaned)?;
            let body = (!doc.body.is_empty()).then_some(doc.body);
            (doc.data, body)
        } else if is_effectively_empty_yaml(cleaned) {
            (IndexMap::new(), None)
        } else {
            let parsed: Value =
                serde_saphyr::from_str_with_options(cleaned, frontmatter_parse_options()).map_err(
                    |err| StoreError::InvalidInput {
                        message: format!("invalid revision snapshot YAML: {err}"),
                    },
                )?;
            let map = match parsed {
                Value::Null => IndexMap::new(),
                Value::Object(obj) => obj.into_iter().collect(),
                _ => {
                    return Err(StoreError::InvalidInput {
                        message: "revision snapshot YAML root must be a mapping".to_owned(),
                    });
                }
            };
            (map, None)
        };

    let str_opt = |key: &str| -> Option<String> {
        raw_map
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };

    let status = str_opt("status").and_then(|s| EntryStatus::from_str(&s).ok());
    let published_at = str_opt("published_at")
        .and_then(|s| parse_flexible_datetime(&s, "published_at").ok());
    let updated_at = str_opt("updated_at")
        .and_then(|s| parse_flexible_datetime(&s, "updated_at").ok());

    let mut data = IndexMap::with_capacity(raw_map.len());
    for (key, val) in &raw_map {
        // Mirror `FilesystemLoader`: strip pure metadata envelope keys while keeping `title` and `slug`.
        if matches!(
            key.as_str(),
            "id" | "blueprint" | "status" | "published_at" | "origin_id" | "updated_at" | "updated_by"
        ) {
            continue;
        }
        let fv = FieldValue::from_json_value(val).map_err(|err| StoreError::InvalidInput {
            message: format!("invalid snapshot field '{key}': {err}"),
        })?;
        data.insert(key.clone(), fv);
    }

    Ok(ParsedEntrySnapshot {
        id: str_opt("id"),
        blueprint: str_opt("blueprint"),
        slug: str_opt("slug"),
        status,
        published_at,
        origin_id: str_opt("origin_id"),
        updated_at,
        updated_by: str_opt("updated_by"),
        data,
        body_markdown,
    })
}

fn serialize_global_yaml(
    global: &GlobalSet,
    blueprint: Option<&Blueprint>,
    graph: &ContentGraph,
) -> Result<String, StoreError> {
    let mut map: IndexMap<String, Value> = IndexMap::new();
    if let Some(title_val) = global.data.get("title") {
        let json_val = title_val
            .to_json_value()
            .map_err(|err| StoreError::InvalidInput {
                message: format!("field 'title': {err}"),
            })?;
        map.insert("title".to_owned(), json_val);
    } else if let Some(title) = &global.title {
        map.insert("title".to_owned(), Value::String(title.clone()));
    }

    if !global.blueprint.is_empty() {
        map.insert(
            "blueprint".to_owned(),
            Value::String(global.blueprint.clone()),
        );
    }

    for (key, val) in &global.data {
        if key == "title" || key == "blueprint" || key == "updated_at" {
            continue;
        }
        let json_val = val
            .to_json_value()
            .map_err(|err| StoreError::InvalidInput {
                message: format!("field '{key}': {err}"),
            })?;
        map.insert(key.clone(), json_val);
    }

    let mut ordered: IndexMap<&str, &Value> = IndexMap::with_capacity(map.len());
    for &key in &["title", "blueprint"] {
        if let Some(val) = map.get(key) {
            ordered.insert(key, val);
        }
    }
    if let Some(bp) = blueprint
        && let Some(resolved) = graph.resolved_fields_for_blueprint(bp)
    {
        for rf in resolved.iter() {
            if !ordered.contains_key(rf.field.handle.as_str())
                && let Some((k, v)) = map.get_key_value(&rf.field.handle)
            {
                ordered.insert(k.as_str(), v);
            }
        }
    }
    let mut remaining: Vec<&str> = map
        .keys()
        .map(String::as_str)
        .filter(|k| !ordered.contains_key(*k))
        .collect();
    remaining.sort_unstable();
    for key in remaining {
        if let Some(val) = map.get(key) {
            ordered.insert(key, val);
        }
    }

    if ordered.is_empty() {
        return Ok("{}\n".to_owned());
    }
    let mut rendered =
        serde_saphyr::to_string_with_options(&ordered, frontmatter_serializer_options())?;
    if !rendered.ends_with('\n') {
        rendered.push('\n');
    }
    Ok(rendered)
}

async fn verify_file_etag(path: &Path, expected_etag: Option<&str>) -> Result<(), StoreError> {
    let Some(expected) = expected_etag else {
        return Ok(());
    };
    let path_owned = path.to_path_buf();
    let expected_owned = expected.to_owned();
    run_blocking_io(move || {
        let actual = hash_file_bounded(&path_owned, MAX_ENTRY_FILE_BYTES as u64)?;
        if actual.as_deref() != Some(expected_owned.as_str()) {
            return Err(StoreError::EtagMismatch {
                expected: expected_owned,
                actual,
            });
        }
        Ok(())
    })
    .await
}

fn hash_file_bounded(path: &Path, max_bytes: u64) -> Result<Option<String>, StoreError> {
    use std::io::Read;

    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                source,
            });
        }
    };

    let mut hasher = blake3::Hasher::new();
    let mut reader = file.take(max_bytes.saturating_add(1));
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if total > max_bytes {
                    return Err(StoreError::Io {
                        path: path.to_path_buf(),
                        source: std::io::Error::new(
                            ErrorKind::InvalidData,
                            format!(
                                "file exceeds maximum ETag verification size of {max_bytes} bytes"
                            ),
                        ),
                    });
                }
                hasher.update(&buf[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(source) => {
                return Err(StoreError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    }

    Ok(Some(hasher.finalize().to_hex().to_string()))
}

fn strict_rel_path_to_posix(rel: &Path, original: &Path) -> Result<String, StoreError> {
    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| StoreError::InvalidInput {
                    message: format!("path '{}' must be valid UTF-8", original.display()),
                })?;
                if s.contains('\0') {
                    return Err(StoreError::SafePath(SafePathError::NullByte));
                }
                if s.contains('\\') {
                    return Err(StoreError::SafePath(
                        SafePathError::InvalidSeparatorOrPrefix {
                            path: original.display().to_string(),
                        },
                    ));
                }
                segments.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(StoreError::SafePath(SafePathError::PathTraversal {
                    path: original.display().to_string(),
                }));
            }
            Component::RootDir => {
                return Err(StoreError::SafePath(SafePathError::AbsolutePath {
                    path: original.display().to_string(),
                }));
            }
            Component::Prefix(_) => {
                return Err(StoreError::SafePath(
                    SafePathError::InvalidSeparatorOrPrefix {
                        path: original.display().to_string(),
                    },
                ));
            }
        }
    }
    if segments.is_empty() {
        return Err(StoreError::SafePath(SafePathError::EmptyPath));
    }
    Ok(segments.join("/"))
}

fn is_same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

fn is_graph_hash_tracked_path(rel: &Path) -> bool {
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    match parts.as_slice() {
        ["content", "collections", _, file] => *file != "collection.yaml",
        ["content", "collections", _, _, file] => *file != "collection.yaml",
        ["content", "taxonomies", _, file] => *file != "taxonomy.yaml",
        ["content", "taxonomies", _, _, file] => *file != "taxonomy.yaml",
        ["content", "globals", ..] | ["content", "trees", ..] => true,
        _ => false,
    }
}

fn has_exact_disk_filename(path: &Path) -> bool {
    std::fs::canonicalize(path)
        .ok()
        .and_then(|canon| canon.file_name().map(std::ffi::OsStr::to_os_string))
        == path.file_name().map(std::ffi::OsStr::to_os_string)
}

fn ensure_case_rename_on_disk(old_abs: &Path, desired_abs: &Path) -> Result<(), StoreError> {
    if has_exact_disk_filename(desired_abs) {
        return Ok(());
    }
    let _ = std::fs::rename(old_abs, desired_abs);
    if has_exact_disk_filename(desired_abs) {
        return Ok(());
    }
    let Some(parent) = desired_abs.parent() else {
        return Err(StoreError::Io {
            path: desired_abs.to_path_buf(),
            source: std::io::Error::new(
                ErrorKind::InvalidInput,
                "cannot case-rename path without parent directory",
            ),
        });
    };
    let tmp = parent.join(format!(".tmp.case.{}", ulid::Ulid::generate()));
    std::fs::rename(old_abs, &tmp).map_err(|source| StoreError::Io {
        path: old_abs.to_path_buf(),
        source,
    })?;
    if let Err(source) = std::fs::rename(&tmp, desired_abs) {
        let _ = std::fs::rename(&tmp, old_abs);
        return Err(StoreError::Io {
            path: desired_abs.to_path_buf(),
            source,
        });
    }
    Ok(())
}

fn remove_file_if_exists(path: &Path) -> Result<(), StoreError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(source) => Err(StoreError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn infer_collection_and_site_from_rel(
    rel: &Path,
    config: &StokeConfig,
    collections: &HashMap<String, Arc<CollectionConfig>>,
) -> Option<(String, String)> {
    let parts: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();

    if parts.len() < 4 || parts[0] != "content" || parts[1] != "collections" {
        return None;
    }

    let collection = parts[2].to_owned();
    let default_site = default_site_handle(config);
    match parts.len() {
        4 => {
            let root_site = infer_root_fallback_site(
                config,
                collections.get(&collection).map(Arc::as_ref),
                &default_site,
            );
            Some((collection, root_site))
        }
        5 => {
            let site = parts[3];
            if config.site(site).is_some() {
                Some((collection, site.to_owned()))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn infer_root_fallback_site(
    config: &StokeConfig,
    collection: Option<&CollectionConfig>,
    default_site: &str,
) -> String {
    let config_sites: Vec<String> = config.sites.iter().map(|s| s.handle.clone()).collect();
    let active_sites: &[String] = match collection {
        Some(col) if !col.sites.is_empty() => &col.sites,
        _ => &config_sites,
    };
    if active_sites.iter().any(|s| s == default_site) {
        default_site.to_owned()
    } else {
        active_sites
            .first()
            .cloned()
            .unwrap_or_else(|| default_site.to_owned())
    }
}

async fn run_blocking_io<F, T>(f: F) -> Result<T, StoreError>
where
    F: FnOnce() -> Result<T, StoreError> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|err| StoreError::Io {
                path: PathBuf::new(),
                source: std::io::Error::other(format!("blocking store I/O task failed: {err}")),
            })?
    } else {
        f()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use chrono::TimeZone;
    use indexmap::IndexMap;
    use tempfile::TempDir;

    use crate::models::{CollectionConfig, CollectionTree, GlobalSet, NavNode, NavTree, TreeNode};
    use crate::schema::{
        Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, FieldType,
        SectionPlacement, ValidationRule,
    };

    use super::*;

    fn write(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn seed_store_workspace(root: &Path) {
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
      - handle: slug
        display: Slug
        type: slug
        required: true
        validate:
          - rule: unique_in_collection
"#,
        );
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
      - handle: slug
        display: Slug
        type: slug
        required: true
        validate:
          - rule: unique_in_collection
      - handle: authors
        display: Authors
        type: entries
        config:
          collections: ["authors"]
"#,
        );
        write(
            root,
            "content/collections/authors/collection.yaml",
            "title: Authors\nroute: /authors/{slug}\ndefault_blueprint: collections/authors/author\n",
        );
        write(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndated: true\ndefault_blueprint: collections/articles/article\n",
        );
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
    }

    #[tokio::test]
    async fn concurrent_readers_and_writers_have_zero_deadlocks_and_monotonic_generations() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let done = Arc::new(AtomicBool::new(false));

        // Spawn 8 concurrent lock-free readers asserting generation monotonicity & graph consistency.
        let mut reader_handles = Vec::new();
        for _ in 0..8 {
            let s = Arc::clone(&store);
            let flag = Arc::clone(&done);
            reader_handles.push(tokio::spawn(async move {
                let mut last_gen = 0u64;
                let mut reads = 0usize;
                while !flag.load(Ordering::Acquire) || reads < 50 {
                    let g = s.load();
                    assert!(
                        g.generation >= last_gen,
                        "generation regressed from {last_gen} to {}",
                        g.generation
                    );
                    last_gen = g.generation;
                    // Every ID in entries_by_collection must exist in entries_by_id.
                    for ids in g.entries_by_collection.values() {
                        for id in ids {
                            assert!(g.entries_by_id.contains_key(id));
                        }
                    }
                    reads += 1;
                    tokio::task::yield_now().await;
                }
            }));
        }

        // Spawn 4 concurrent writers performing creates, updates, and deletes.
        let mut writer_handles = Vec::new();
        for w in 0..4usize {
            let s = Arc::clone(&store);
            writer_handles.push(tokio::spawn(async move {
                for i in 0..5usize {
                    let slug = format!("post-{w}-{i}");
                    let mut input = UpsertEntryInput::new("articles", &slug);
                    input.id = Some(format!("art_{w}_{i}"));
                    input.status = EntryStatus::Published;
                    input.data.insert(
                        "title".to_owned(),
                        FieldValue::String(format!("Post {w}-{i}")),
                    );
                    input.data.insert(
                        "authors".to_owned(),
                        FieldValue::List(vec![FieldValue::String("author_alice".to_owned())]),
                    );
                    let created = s.upsert_entry(input).await.unwrap();

                    if i % 2 == 1 {
                        s.delete_entry(&created.id, Some(&created.content_hash))
                            .await
                            .unwrap();
                    }
                }
            }));
        }

        for wh in writer_handles {
            wh.await.unwrap();
        }
        done.store(true, Ordering::Release);
        for rh in reader_handles {
            rh.await.unwrap();
        }

        let final_graph = store.load();
        // 4 writers * 5 upserts + 4 writers * 2 deletes = 28 mutations + initial gen 1 = 29
        assert_eq!(final_graph.generation, 29);
        // Remaining articles: 4 writers * 3 kept = 12
        assert_eq!(final_graph.entries_by_collection["articles"].len(), 12);
        assert_eq!(
            final_graph.backlinks_for("author_alice").unwrap().len(),
            12
        );
    }

    #[tokio::test]
    async fn updates_backlinks_accurately_across_upsert_change_and_delete() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();
        let mut rx = store.subscribe();

        // 1. Create referencing Alice
        let mut input = UpsertEntryInput::new("articles", "rust-cms");
        input.id = Some("art_1".to_owned());
        input.status = EntryStatus::Published;
        input.published_at = Some(Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap());
        input
            .data
            .insert("title".to_owned(), FieldValue::String("Rust CMS".to_owned()));
        input.data.insert(
            "authors".to_owned(),
            FieldValue::List(vec![FieldValue::String("author_alice".to_owned())]),
        );
        let created = store.upsert_entry(input.clone()).await.unwrap();
        assert_eq!(
            created.source_path,
            PathBuf::from("content/collections/articles/2026-12-01.rust-cms.md")
        );
        assert!(store.is_self_echo(&created.source_path, Some(&created.content_hash)));

        let g1 = store.load();
        assert!(g1.backlinks_for("author_alice").unwrap().contains("art_1"));
        assert!(g1.backlinks_for("author_bob").is_none());

        let ev1 = rx.recv().await.unwrap();
        assert_eq!(
            ev1,
            StoreEvent::EntryUpserted {
                entry_id: "art_1".to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                generation: 2,
            }
        );

        // 2. Update referencing Bob instead of Alice AND rename slug -> old file cleaned up!
        input.slug = "rust-cms-v2".to_owned();
        input.expected_etag = Some(created.content_hash.clone());
        input.data.insert(
            "authors".to_owned(),
            FieldValue::List(vec![FieldValue::String("author_bob".to_owned())]),
        );
        let updated = store.upsert_entry(input).await.unwrap();
        assert_eq!(
            updated.source_path,
            PathBuf::from("content/collections/articles/2026-12-01.rust-cms-v2.md")
        );
        assert!(!dir.path().join(&created.source_path).exists());
        assert!(dir.path().join(&updated.source_path).exists());

        let g2 = store.load();
        assert!(g2.backlinks_for("author_alice").is_none());
        assert!(g2.backlinks_for("author_bob").unwrap().contains("art_1"));

        // 3. Delete removes backlink and file
        store
            .delete_entry("art_1", Some(&updated.content_hash))
            .await
            .unwrap();
        assert!(!dir.path().join(&updated.source_path).exists());
        let g3 = store.load();
        assert!(g3.entry("art_1").is_none());
        assert!(g3.backlinks_for("author_bob").is_none());
    }

    #[tokio::test]
    async fn etag_optimistic_locking_and_validation_reject_without_touching_disk() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        let mut input = UpsertEntryInput::new("articles", "etag-demo");
        input.id = Some("art_etag".to_owned());
        input
            .data
            .insert("title".to_owned(), FieldValue::String("Initial".to_owned()));
        let saved = store.upsert_entry(input.clone()).await.unwrap();
        let disk_path = dir.path().join(&saved.source_path);
        let original_bytes = fs::read_to_string(&disk_path).unwrap();
        let gen_before = store.load().generation;

        // Mismatched ETag on upsert must fail cleanly without touching disk or generation
        let mut stale_update = input.clone();
        stale_update.expected_etag = Some("deadbeef".to_owned());
        stale_update
            .data
            .insert("title".to_owned(), FieldValue::String("Stale".to_owned()));
        let err = store.upsert_entry(stale_update).await.unwrap_err();
        assert!(matches!(err, StoreError::EtagMismatch { .. }));
        assert_eq!(fs::read_to_string(&disk_path).unwrap(), original_bytes);
        assert_eq!(store.load().generation, gen_before);

        // Mismatched ETag on delete must also fail cleanly
        let del_err = store
            .delete_entry("art_etag", Some("wrong_hash"))
            .await
            .unwrap_err();
        assert!(matches!(del_err, StoreError::EtagMismatch { .. }));
        assert!(disk_path.exists());
        assert_eq!(store.load().generation, gen_before);

        // Invalid data (missing required title / broken author reference) must fail BEFORE touching disk
        let mut invalid = UpsertEntryInput::new("articles", "broken-post");
        invalid.data.insert(
            "authors".to_owned(),
            FieldValue::List(vec![FieldValue::String("nonexistent_author".to_owned())]),
        );
        let val_err = store.upsert_entry(invalid).await.unwrap_err();
        assert!(matches!(val_err, StoreError::ValidationFailed { diagnostics } if diagnostics.len() >= 2));
        assert!(!dir.path().join("content/collections/articles/broken-post.md").exists());
        assert_eq!(store.load().generation, gen_before);
    }

    #[tokio::test]
    async fn deterministic_yaml_round_trip_zero_diff_for_all_save_apis() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // 1. Entry round-trip zero-diff
        let mut entry_in = UpsertEntryInput::new("articles", "zero-diff");
        entry_in.id = Some("art_zero".to_owned());
        entry_in.status = EntryStatus::Published;
        entry_in.data.insert(
            "title".to_owned(),
            FieldValue::String("Zero Diff Entry".to_owned()),
        );
        entry_in.data.insert(
            "authors".to_owned(),
            FieldValue::List(vec![FieldValue::String("author_alice".to_owned())]),
        );
        entry_in.body_markdown = Some("# Heading\n\nParagraph text.\n".to_owned());
        let e1 = store.upsert_entry(entry_in.clone()).await.unwrap();
        let bytes1 = fs::read_to_string(dir.path().join(&e1.source_path)).unwrap();
        entry_in.expected_etag = Some(e1.content_hash.clone());
        let e2 = store.upsert_entry(entry_in).await.unwrap();
        let bytes2 = fs::read_to_string(dir.path().join(&e2.source_path)).unwrap();
        assert_eq!(bytes1, bytes2);
        assert_eq!(e1.content_hash, e2.content_hash);

        // 2. Blueprint round-trip zero-diff
        let mut sections = IndexMap::new();
        sections.insert(
            "main".to_owned(),
            BlueprintSection {
                display: "Main".to_owned(),
                placement: SectionPlacement::Main,
                fields: vec![BlueprintFieldEntry::Inline(FieldDefinition {
                    handle: "title".to_owned(),
                    display: "Title".to_owned(),
                    field_type: FieldType::Text,
                    instructions: Some("Page title".to_owned()),
                    required: true,
                    localizable: true,
                    width: 100,
                    default: None,
                    validate: vec![ValidationRule::MinLength { value: 2 }],
                    show_when: None,
                    hide_when: None,
                    config: IndexMap::new(),
                })],
            },
        );
        let bp = Blueprint {
            handle: "page".to_owned(),
            namespace: "collections/pages".to_owned(),
            title: "Page".to_owned(),
            description: Some("Static page".to_owned()),
            icon: Some("file".to_owned()),
            color: Some("#C84E1D".to_owned()),
            sections,
        };
        store.save_blueprint(bp.clone(), None).await.unwrap();
        let bp_path = dir.path().join("blueprints/collections/pages/page.yaml");
        let bp_bytes1 = fs::read_to_string(&bp_path).unwrap();
        let bp_etag = blake3::hash(bp_bytes1.as_bytes()).to_hex().to_string();
        let reloaded_bp = Blueprint::from_yaml_str(&bp_bytes1).unwrap();
        store.save_blueprint(reloaded_bp, Some(&bp_etag)).await.unwrap();
        assert_eq!(fs::read_to_string(&bp_path).unwrap(), bp_bytes1);

        // 3. CollectionConfig round-trip zero-diff
        let col = CollectionConfig {
            handle: "pages".to_owned(),
            title: "Pages".to_owned(),
            route: Some("/{parent_uri}/{slug}".to_owned()),
            template: None,
            layout: None,
            dated: false,
            structured: true,
            sort_field: None,
            sort_dir: Default::default(),
            default_blueprint: Some("collections/pages/page".to_owned()),
            taxonomies: vec![],
            sites: vec![],
            revisions: false,
        };
        store.save_collection(col, None).await.unwrap();
        let col_path = dir.path().join("content/collections/pages/collection.yaml");
        let col_bytes1 = fs::read_to_string(&col_path).unwrap();
        let col_etag = blake3::hash(col_bytes1.as_bytes()).to_hex().to_string();
        let reloaded_col =
            CollectionConfig::load_from_file(dir.path(), "content/collections/pages/collection.yaml")
                .unwrap();
        store
            .save_collection(reloaded_col, Some(&col_etag))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&col_path).unwrap(), col_bytes1);

        // 4. GlobalSet round-trip zero-diff
        let mut g_data = IndexMap::new();
        g_data.insert("title".to_owned(), FieldValue::String("Stoke".to_owned()));
        g_data.insert(
            "tagline".to_owned(),
            FieldValue::String("Flat-file CMS".to_owned()),
        );
        let global = GlobalSet {
            handle: "site".to_owned(),
            site: "default".to_owned(),
            title: Some("Stoke".to_owned()),
            blueprint: "globals/site".to_owned(),
            updated_at: Utc::now(),
            data: g_data,
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let saved_g1 = store.save_global(global, None).await.unwrap();
        let g_path = dir.path().join(&saved_g1.source_path);
        let g_bytes1 = fs::read_to_string(&g_path).unwrap();
        let reloaded_g =
            GlobalSet::load_from_file(dir.path(), &posix_path(&saved_g1.source_path), "site", "default")
                .unwrap();
        let saved_g2 = store
            .save_global(reloaded_g, Some(&saved_g1.content_hash))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&g_path).unwrap(), g_bytes1);
        assert_eq!(saved_g1.content_hash, saved_g2.content_hash);

        // 5. NavTree round-trip zero-diff
        let nav = NavTree {
            handle: "main".to_owned(),
            site: "default".to_owned(),
            title: Some("Main".to_owned()),
            max_depth: Some(2),
            tree: vec![NavNode {
                id: Some("n1".to_owned()),
                title: "Home".to_owned(),
                entry_id: None,
                url: Some("/".to_owned()),
                target: None,
                data: IndexMap::new(),
                children: vec![],
            }],
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let saved_n1 = store.save_navigation(nav, None).await.unwrap();
        let n_path = dir.path().join(&saved_n1.source_path);
        let n_bytes1 = fs::read_to_string(&n_path).unwrap();
        let reloaded_n = NavTree::load_from_file(
            dir.path(),
            &posix_path(&saved_n1.source_path),
            "main",
            "default",
        )
        .unwrap();
        let saved_n2 = store
            .save_navigation(reloaded_n, Some(&saved_n1.content_hash))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&n_path).unwrap(), n_bytes1);
        assert_eq!(saved_n1.content_hash, saved_n2.content_hash);

        // 6. CollectionTree round-trip zero-diff (create two pages first)
        let mut p1 = UpsertEntryInput::new("pages", "docs");
        p1.id = Some("page_docs".to_owned());
        p1.data
            .insert("title".to_owned(), FieldValue::String("Docs".to_owned()));
        store.upsert_entry(p1).await.unwrap();

        let mut p2 = UpsertEntryInput::new("pages", "intro");
        p2.id = Some("page_intro".to_owned());
        p2.data
            .insert("title".to_owned(), FieldValue::String("Intro".to_owned()));
        store.upsert_entry(p2).await.unwrap();

        let tree = CollectionTree {
            collection: "pages".to_owned(),
            site: "default".to_owned(),
            tree: vec![TreeNode {
                entry: "page_docs".to_owned(),
                children: vec![TreeNode {
                    entry: "page_intro".to_owned(),
                    children: vec![],
                }],
            }],
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let saved_t1 = store.save_tree(tree, None).await.unwrap();
        assert_eq!(
            store.load().entry("page_intro").unwrap().uri.as_deref(),
            Some("/docs/intro")
        );
        let t_path = dir.path().join(&saved_t1.source_path);
        let t_bytes1 = fs::read_to_string(&t_path).unwrap();
        let reloaded_t = CollectionTree::load_from_file(
            dir.path(),
            &posix_path(&saved_t1.source_path),
            "pages",
            "default",
        )
        .unwrap();
        let saved_t2 = store
            .save_tree(reloaded_t, Some(&saved_t1.content_hash))
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&t_path).unwrap(), t_bytes1);
        assert_eq!(saved_t1.content_hash, saved_t2.content_hash);
    }

    #[tokio::test]
    async fn reload_entry_file_and_reload_full_handle_external_edits_and_deletes() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();
        let mut rx = store.subscribe();

        // External file creation on disk
        let rel = Path::new("content/collections/articles/2026-12-05.external.md");
        write(
            dir.path(),
            "content/collections/articles/2026-12-05.external.md",
            "---\nid: art_ext\ntitle: External Post\nslug: external\nstatus: published\nauthors:\n  - author_alice\n---\n\nEdited in vim.\n",
        );

        let ev = store.reload_entry_file(rel).await.unwrap().unwrap();
        assert_eq!(
            ev,
            StoreEvent::EntryUpserted {
                entry_id: "art_ext".to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                generation: 2,
            }
        );
        assert_eq!(rx.recv().await.unwrap(), ev);
        assert_eq!(
            store.load().entry("art_ext").unwrap().data.get("title"),
            Some(&FieldValue::String("External Post".to_owned()))
        );
        assert!(
            store
                .load()
                .backlinks_for("author_alice")
                .unwrap()
                .contains("art_ext")
        );

        // External deletion on disk
        fs::remove_file(dir.path().join(rel)).unwrap();
        let del_ev = store.reload_entry_file(rel).await.unwrap().unwrap();
        assert_eq!(
            del_ev,
            StoreEvent::EntryDeleted {
                entry_id: "art_ext".to_owned(),
                collection: "articles".to_owned(),
                site: "default".to_owned(),
                generation: 3,
            }
        );
        assert_eq!(rx.recv().await.unwrap(), del_ev);
        assert!(store.load().entry("art_ext").is_none());

        // Reloading an already-missing untracked path is a no-op
        assert!(store.reload_entry_file(rel).await.unwrap().is_none());
        assert_eq!(store.load().generation, 3);

        // External config update + full reload
        write(
            dir.path(),
            "config/stoke.yaml",
            "brand:\n  name: Reloaded Brand\n",
        );
        let new_gen = store.reload_full().await.unwrap();
        assert_eq!(new_gen, 4);
        assert_eq!(store.config().brand.name, "Reloaded Brand");
        assert_eq!(
            rx.recv().await.unwrap(),
            StoreEvent::GraphReloaded { generation: 4 }
        );
    }

    #[test]
    fn echo_suppression_ring_matches_same_hash_passes_different_hash_and_expires() {
        let mut ring = EchoSuppressionRing::new(Duration::from_secs(5), 4);
        let p = Path::new("./content/collections/articles/hello.md");
        let t0 = Instant::now();

        ring.record_at(p, Some("hash_a".to_owned()), t0);
        // Same path + same hash suppressed across multiple OS events
        assert!(ring.is_self_echo_at(
            Path::new("content/collections/articles/hello.md"),
            Some("hash_a"),
            t0 + Duration::from_millis(50)
        ));
        assert!(ring.is_self_echo_at(
            Path::new("content/collections/articles/hello.md"),
            Some("hash_a"),
            t0 + Duration::from_millis(200)
        ));
        // External edit with different hash MUST NOT be suppressed
        assert!(!ring.is_self_echo_at(
            Path::new("content/collections/articles/hello.md"),
            Some("hash_external"),
            t0 + Duration::from_millis(250)
        ));
        // Delete event not recorded yet -> not suppressed
        assert!(!ring.is_self_echo_at(p, None, t0 + Duration::from_millis(300)));

        // Record self-delete (supersedes prior hash_a record for the same path)
        ring.record_at(p, None, t0 + Duration::from_millis(350));
        assert!(ring.is_self_echo_at(p, None, t0 + Duration::from_millis(400)));
        assert!(
            !ring.is_self_echo_at(p, Some("hash_a"), t0 + Duration::from_millis(400)),
            "newer delete record must supersede older write record for same path"
        );

        // Clearing path removes its echo record immediately
        ring.clear_path(p);
        assert!(!ring.is_self_echo_at(p, None, t0 + Duration::from_millis(410)));
        assert!(ring.is_empty());

        // Re-record and verify expiration after TTL (> 5s)
        ring.record_at(p, Some("hash_b".to_owned()), t0 + Duration::from_millis(420));
        assert!(!ring.is_self_echo_at(p, Some("hash_b"), t0 + Duration::from_secs(6)));
        assert!(ring.is_empty());
    }

    #[tokio::test]
    async fn case_only_slug_rename_preserves_file_and_rejects_case_insensitive_collision() {
        let dir = TempDir::new().unwrap();
        // Use a collection without strict lowercase-only slug regex field so mixed-case slug
        // can be exercised directly for case-only rename testing.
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

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // 1. Create entry with mixed-case slug "Hello".
        let mut create = UpsertEntryInput::new("notes", "Hello");
        create.id = Some("note_case".to_owned());
        create
            .data
            .insert("title".to_owned(), FieldValue::String("Hello V1".to_owned()));
        let created = store.upsert_entry(create).await.unwrap();
        assert_eq!(
            created.source_path,
            PathBuf::from("content/collections/notes/Hello.md")
        );
        assert!(dir.path().join(&created.source_path).is_file());

        // 2. Different entry trying to use case-colliding slug "hello" MUST be rejected!
        let mut colliding = UpsertEntryInput::new("notes", "hello");
        colliding.id = Some("note_other".to_owned());
        colliding
            .data
            .insert("title".to_owned(), FieldValue::String("Other".to_owned()));
        let col_err = store.upsert_entry(colliding).await.unwrap_err();
        assert!(
            matches!(col_err, StoreError::AlreadyExists { kind: "entry_path", .. }),
            "expected AlreadyExists for case-insensitive path collision, got: {col_err:?}"
        );

        // 3. Case-only rename on the SAME entry ("Hello" -> "hello") MUST preserve the file
        //    on disk and in memory without deleting it!
        let mut rename = UpsertEntryInput::new("notes", "hello");
        rename.id = Some("note_case".to_owned());
        rename.expected_etag = Some(created.content_hash.clone());
        rename
            .data
            .insert("title".to_owned(), FieldValue::String("Hello V2".to_owned()));
        let renamed = store.upsert_entry(rename).await.unwrap();
        assert_eq!(
            renamed.source_path,
            PathBuf::from("content/collections/notes/hello.md")
        );
        let final_disk_path = dir.path().join("content/collections/notes/hello.md");
        assert!(
            final_disk_path.is_file(),
            "case-only rename must NOT delete the newly written file"
        );
        let disk_contents = fs::read_to_string(&final_disk_path).unwrap();
        assert!(disk_contents.contains("Hello V2"));
        assert!(disk_contents.contains("slug: hello"));

        // Verify exact on-disk filename casing matches "hello.md".
        let canonical = fs::canonicalize(&final_disk_path).unwrap();
        assert_eq!(
            canonical.file_name().and_then(|n| n.to_str()),
            Some("hello.md")
        );

        // 4. Step 7 rollback: if deleting a DIFFERENT old file fails (e.g., replaced by a dir),
        //    the newly written target file must be rolled back and its echo cleared.
        let mut rollback_seed = UpsertEntryInput::new("notes", "old-name");
        rollback_seed.id = Some("note_rb".to_owned());
        rollback_seed
            .data
            .insert("title".to_owned(), FieldValue::String("Rollback".to_owned()));
        let seeded = store.upsert_entry(rollback_seed).await.unwrap();
        let old_abs = dir.path().join(&seeded.source_path);
        fs::remove_file(&old_abs).unwrap();
        fs::create_dir(&old_abs).unwrap(); // Causes std::fs::remove_file(old_abs) to fail!

        let mut fail_rename = UpsertEntryInput::new("notes", "new-name");
        fail_rename.id = Some("note_rb".to_owned());
        fail_rename
            .data
            .insert("title".to_owned(), FieldValue::String("Moved".to_owned()));
        let rb_err = store.upsert_entry(fail_rename).await.unwrap_err();
        assert!(matches!(rb_err, StoreError::Io { .. }));
        assert!(
            !dir.path().join("content/collections/notes/new-name.md").exists(),
            "newly written target file must be rolled back when Step 7 fails"
        );
    }

    #[tokio::test]
    async fn save_global_navigation_and_tree_ignore_untrusted_source_path_and_reload_rejects_traversal()
    {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        write(
            dir.path(),
            "config/stoke.yaml",
            "brand:\n  name: Sentinel Brand\nsites:\n  - handle: default\n    name: Default\n    locale: en-US\n    url: http://localhost:3000\n    default: true\n",
        );
        let original_config = fs::read_to_string(dir.path().join("config/stoke.yaml")).unwrap();

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // 1. save_global ignores malicious source_path and writes strictly to canonical path.
        let mut g_data = IndexMap::new();
        g_data.insert("title".to_owned(), FieldValue::String("Site".to_owned()));
        let global = GlobalSet {
            handle: "site".to_owned(),
            site: "default".to_owned(),
            title: Some("Site".to_owned()),
            blueprint: "globals/site".to_owned(),
            updated_at: Utc::now(),
            data: g_data,
            source_path: PathBuf::from("config/stoke.yaml"),
            content_hash: String::new(),
        };
        let saved_g = store.save_global(global, None).await.unwrap();
        assert_eq!(saved_g.source_path, PathBuf::from("content/globals/site.yaml"));
        assert_eq!(
            fs::read_to_string(dir.path().join("config/stoke.yaml")).unwrap(),
            original_config
        );

        // 2. save_navigation ignores malicious source_path ("../escape.yaml").
        let nav = NavTree {
            handle: "main".to_owned(),
            site: "default".to_owned(),
            title: Some("Main".to_owned()),
            max_depth: Some(2),
            tree: vec![],
            source_path: PathBuf::from("../escape.yaml"),
            content_hash: String::new(),
        };
        let saved_n = store.save_navigation(nav, None).await.unwrap();
        assert_eq!(
            saved_n.source_path,
            PathBuf::from("content/trees/navigations/main.yaml")
        );
        assert!(!dir.path().join("escape.yaml").exists());

        // 3. save_tree ignores malicious source_path ("config/stoke.yaml").
        let tree = CollectionTree {
            collection: "articles".to_owned(),
            site: "default".to_owned(),
            tree: vec![],
            source_path: PathBuf::from("config/stoke.yaml"),
            content_hash: String::new(),
        };
        let saved_t = store.save_tree(tree, None).await.unwrap();
        assert_eq!(
            saved_t.source_path,
            PathBuf::from("content/trees/collections/articles.yaml")
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("config/stoke.yaml")).unwrap(),
            original_config
        );

        // 4. reload_entry_file rejects traversal paths strictly with StoreError::SafePath.
        let traversal_err = store
            .reload_entry_file(Path::new("../content/collections/articles/hello.md"))
            .await
            .unwrap_err();
        assert!(
            matches!(
                traversal_err,
                StoreError::SafePath(SafePathError::PathTraversal { .. })
            ),
            "expected SafePathError::PathTraversal, got: {traversal_err:?}"
        );
    }

    #[tokio::test]
    async fn blueprint_without_slug_supports_read_modify_write_upsert_with_entry_data() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "blueprints/collections/docs/doc.yaml",
            r#"
handle: doc
namespace: collections/docs
title: Doc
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
            "content/collections/docs/collection.yaml",
            "title: Docs\nroute: /docs/{slug}\ndefault_blueprint: collections/docs/doc\n",
        );

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // Create entry via upsert_entry
        let mut create = UpsertEntryInput::new("docs", "getting-started");
        create.id = Some("doc_1".to_owned());
        create.data.insert(
            "title".to_owned(),
            FieldValue::String("Getting Started".to_owned()),
        );
        let created = store.upsert_entry(create).await.unwrap();
        assert!(store.load().validation_issues.is_empty());

        // Reopen from disk so FilesystemLoader loads frontmatter `slug` into `entry.data`
        let reopened = ContentStore::open_from_disk(dir.path()).await.unwrap();
        assert!(
            reopened.load().validation_issues.is_empty(),
            "unexpected validation issues after reload: {:#?}",
            reopened.load().validation_issues
        );
        let loaded = reopened.load().entry("doc_1").unwrap().clone();
        assert!(
            loaded.data.contains_key("slug"),
            "FilesystemLoader preserves frontmatter slug in entry.data"
        );

        // Read-modify-write passing loaded `entry.data` back into `upsert_entry` MUST succeed!
        let mut update = UpsertEntryInput::new("docs", &loaded.slug);
        update.id = Some(loaded.id.clone());
        update.expected_etag = Some(loaded.content_hash.clone());
        update.data = loaded.data.clone();
        update.data.insert(
            "title".to_owned(),
            FieldValue::String("Getting Started (Updated)".to_owned()),
        );
        let updated = reopened.upsert_entry(update).await.unwrap();
        assert_eq!(updated.id, created.id);
        assert!(reopened.load().validation_issues.is_empty());
    }

    #[tokio::test]
    async fn reload_entry_file_infers_collection_root_fallback_site_when_default_site_excluded() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: MultiSite
sites:
  - handle: en
    name: English
    locale: en-US
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr-FR
    url: https://example.com/fr
    default: false
"#,
        );
        write(
            dir.path(),
            "content/collections/french_only/collection.yaml",
            "title: French Only\nroute: /fr/{slug}\nsites:\n  - fr\n",
        );
        write(
            dir.path(),
            "content/collections/french_only/bonjour.md",
            "---\nid: fr_1\ntitle: Bonjour\nslug: bonjour\nstatus: published\n---\n",
        );

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();
        assert_eq!(store.load().entry("fr_1").unwrap().site, "fr");

        // Externally modify the root-level file and incrementally reload it.
        write(
            dir.path(),
            "content/collections/french_only/bonjour.md",
            "---\nid: fr_1\ntitle: Bonjour V2\nslug: bonjour\nstatus: published\n---\n",
        );
        let evt = store
            .reload_entry_file(Path::new("content/collections/french_only/bonjour.md"))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            evt,
            StoreEvent::EntryUpserted {
                ref entry_id,
                ref site,
                ..
            } if entry_id == "fr_1" && site == "fr"
        ));
        assert_eq!(store.load().entry("fr_1").unwrap().site, "fr");
    }

    #[tokio::test]
    async fn upsert_entry_rejects_site_change_and_keeps_yaml_extension_on_whitespace_body() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: MultiSite
sites:
  - handle: en
    name: English
    locale: en-US
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr-FR
    url: https://example.com/fr
    default: false
"#,
        );
        write(
            dir.path(),
            "content/collections/items/collection.yaml",
            "title: Items\nroute: /{site}/items/{slug}\n",
        );
        write(
            dir.path(),
            "content/collections/items/en/widget.yaml",
            "id: item_1\ntitle: Widget\nslug: widget\nstatus: published\n",
        );

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();
        let initial = store.load().entry("item_1").unwrap().clone();
        assert_eq!(initial.site, "en");
        assert_eq!(
            initial.source_path,
            PathBuf::from("content/collections/items/en/widget.yaml")
        );

        // 1. Attempting to move existing entry to a different site MUST fail with InvalidInput.
        let mut move_site = UpsertEntryInput::new("items", "widget");
        move_site.id = Some("item_1".to_owned());
        move_site.site = Some("fr".to_owned());
        move_site
            .data
            .insert("title".to_owned(), FieldValue::String("Widget FR".to_owned()));
        let site_err = store.upsert_entry(move_site).await.unwrap_err();
        assert!(
            matches!(site_err, StoreError::InvalidInput { .. }),
            "expected InvalidInput when changing site on existing entry, got: {site_err:?}"
        );

        // 2. Updating a .yaml entry with whitespace-only body_markdown MUST keep .yaml extension.
        let mut ws_update = UpsertEntryInput::new("items", "widget");
        ws_update.id = Some("item_1".to_owned());
        ws_update.site = Some("en".to_owned());
        ws_update.body_markdown = Some("  ".to_owned());
        ws_update.data.insert(
            "title".to_owned(),
            FieldValue::String("Widget Updated".to_owned()),
        );
        let updated = store.upsert_entry(ws_update).await.unwrap();
        assert_eq!(
            updated.source_path,
            PathBuf::from("content/collections/items/en/widget.yaml")
        );
        assert!(updated.body_markdown.is_none());
        assert!(dir.path().join("content/collections/items/en/widget.yaml").is_file());
        assert!(!dir.path().join("content/collections/items/en/widget.md").exists());
    }

    #[tokio::test]
    async fn upsert_entry_enforces_collection_sites_and_defaults_to_root_fallback_site() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: MultiSite
sites:
  - handle: en
    name: English
    locale: en-US
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr-FR
    url: https://example.com/fr
    default: false
"#,
        );
        write(
            dir.path(),
            "content/collections/french_only/collection.yaml",
            "title: French Only\nroute: /fr/{slug}\nsites:\n  - fr\n",
        );

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // 1. Explicitly targeting excluded site "en" MUST fail with InvalidInput.
        let mut forbidden = UpsertEntryInput::new("french_only", "hello");
        forbidden.site = Some("en".to_owned());
        forbidden
            .data
            .insert("title".to_owned(), FieldValue::String("Hello".to_owned()));
        let err = store.upsert_entry(forbidden).await.unwrap_err();
        assert!(
            matches!(err, StoreError::InvalidInput { ref message } if message.contains("not enabled")),
            "expected InvalidInput for site excluded from collection.sites, got: {err:?}"
        );
        assert!(!dir.path().join("content/collections/french_only/en/hello.md").exists());

        // 2. Omitting `site: None` MUST default to the collection's root fallback site ("fr").
        let mut defaulted = UpsertEntryInput::new("french_only", "bonjour");
        defaulted.id = Some("fr_defaulted".to_owned());
        defaulted.site = None;
        defaulted
            .data
            .insert("title".to_owned(), FieldValue::String("Bonjour".to_owned()));
        let saved = store.upsert_entry(defaulted).await.unwrap();
        assert_eq!(saved.site, "fr");
        assert_eq!(store.load().entry("fr_defaulted").unwrap().site, "fr");
    }

    #[tokio::test]
    async fn localized_entry_with_declared_slug_validates_own_slug_and_emits_no_override_warning() {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: MultiSite
sites:
  - handle: en
    name: English
    locale: en-US
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr-FR
    url: https://example.com/fr
    default: false
"#,
        );
        // Note: `slug` intentionally omits `localizable: true` (defaults to `localizable: false`).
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
      - handle: slug
        display: Slug
        type: slug
        required: true
      - handle: category
        display: Category
        type: text
        required: true
        localizable: false
"#,
        );
        write(
            dir.path(),
            "content/collections/posts/collection.yaml",
            "title: Posts\nroute: /{site}/posts/{slug}\ndefault_blueprint: collections/posts/post\nsites:\n  - en\n  - fr\n",
        );

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // 1. Create root origin entry in "en".
        let mut root_in = UpsertEntryInput::new("posts", "launch-day");
        root_in.id = Some("post_en".to_owned());
        root_in.site = Some("en".to_owned());
        root_in.data.insert(
            "title".to_owned(),
            FieldValue::String("Launch Day".to_owned()),
        );
        root_in.data.insert(
            "category".to_owned(),
            FieldValue::String("announcements".to_owned()),
        );
        store.upsert_entry(root_in).await.unwrap();

        // 2. Localized entry with invalid slug format (uppercase/underscore fails slug regex) MUST fail validation!
        let mut bad_loc = UpsertEntryInput::new("posts", "Invalid_Slug");
        bad_loc.id = Some("post_fr_bad".to_owned());
        bad_loc.site = Some("fr".to_owned());
        bad_loc.origin_id = Some("post_en".to_owned());
        bad_loc.data.insert(
            "title".to_owned(),
            FieldValue::String("Jour de lancement".to_owned()),
        );
        let bad_err = store.upsert_entry(bad_loc).await.unwrap_err();
        assert!(
            matches!(
                bad_err,
                StoreError::ValidationFailed { ref diagnostics }
                    if diagnostics.iter().any(|d| d.rule == "slug_format")
            ),
            "expected slug_format validation failure for localized entry, got: {bad_err:?}"
        );

        // 3. Valid localized slug succeeds, resolves its own slug (never root's), and reloads with zero warnings.
        let mut ok_loc = UpsertEntryInput::new("posts", "jour-de-lancement");
        ok_loc.id = Some("post_fr".to_owned());
        ok_loc.site = Some("fr".to_owned());
        ok_loc.origin_id = Some("post_en".to_owned());
        ok_loc.data.insert(
            "title".to_owned(),
            FieldValue::String("Jour de lancement".to_owned()),
        );
        let saved_fr = store.upsert_entry(ok_loc).await.unwrap();
        assert_eq!(saved_fr.slug, "jour-de-lancement");
        assert_eq!(
            store.load().resolve_entry_field(&saved_fr, "slug"),
            FieldValue::String("jour-de-lancement".to_owned())
        );

        // Reload from disk and verify ZERO `non_localizable_override` warnings (or any other issues).
        store.reload_full().await.unwrap();
        let reloaded = store.load();
        assert!(
            !reloaded
                .validation_issues
                .iter()
                .any(|d| d.rule == "non_localizable_override"),
            "unexpected non_localizable_override warning on localized slug: {:#?}",
            reloaded.validation_issues
        );
        assert!(
            reloaded.validation_issues.is_empty(),
            "unexpected validation issues after reload: {:#?}",
            reloaded.validation_issues
        );
        assert_eq!(
            reloaded.resolve_entry_field(reloaded.entry("post_fr").unwrap(), "slug"),
            FieldValue::String("jour-de-lancement".to_owned())
        );
    }

    #[tokio::test]
    async fn duplicate_entry_id_persists_across_upserts_and_reload_entry_file_guards_duplicates_and_scope()
    {
        let dir = TempDir::new().unwrap();
        write(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: DupTest
sites:
  - handle: en
    name: English
    locale: en-US
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr-FR
    url: https://example.com/fr
    default: false
"#,
        );
        write(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /{site}/articles/{slug}\nsites:\n  - en\n",
        );
        write(
            dir.path(),
            "content/collections/articles/en/a-first.md",
            "---\nid: dup_id\ntitle: First\nslug: first\nstatus: published\n---\n",
        );
        write(
            dir.path(),
            "content/collections/articles/en/b-second.md",
            "---\nid: dup_id\ntitle: Second\nslug: second\nstatus: published\n---\n",
        );

        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();
        assert!(store.load().validation_issues.iter().any(|d| {
            d.rule == "duplicate_entry_id" && d.file == "content/collections/articles/en/b-second.md"
        }));

        // 1. Subsequent unrelated upsert_entry MUST preserve the `duplicate_entry_id` diagnostic.
        let mut other = UpsertEntryInput::new("articles", "third");
        other.id = Some("art_third".to_owned());
        other.site = Some("en".to_owned());
        other
            .data
            .insert("title".to_owned(), FieldValue::String("Third".to_owned()));
        store.upsert_entry(other).await.unwrap();
        assert!(
            store.load().validation_issues.iter().any(|d| {
                d.rule == "duplicate_entry_id"
                    && d.file == "content/collections/articles/en/b-second.md"
            }),
            "duplicate_entry_id diagnostic must survive subsequent upsert_entry mutations"
        );

        // 2. External duplicate-ID file via reload_entry_file records diagnostic without overwriting original.
        write(
            dir.path(),
            "content/collections/articles/en/c-third-dup.md",
            "---\nid: dup_id\ntitle: Hijack\nslug: hijack\nstatus: published\n---\n",
        );
        let dup_evt = store
            .reload_entry_file(Path::new("content/collections/articles/en/c-third-dup.md"))
            .await
            .unwrap();
        assert!(dup_evt.is_none());
        assert_eq!(
            store.load().entry("dup_id").unwrap().slug,
            "first",
            "existing entry must NOT be overwritten by external duplicate-ID file"
        );
        assert!(store.load().validation_issues.iter().any(|d| {
            d.rule == "duplicate_entry_id"
                && d.file == "content/collections/articles/en/c-third-dup.md"
        }));

        // Deleting the duplicate file and reloading it prunes its diagnostic.
        fs::remove_file(dir.path().join("content/collections/articles/en/c-third-dup.md")).unwrap();
        assert!(
            store
                .reload_entry_file(Path::new("content/collections/articles/en/c-third-dup.md"))
                .await
                .unwrap()
                .is_none()
        );
        assert!(!store.load().validation_issues.iter().any(|d| {
            d.rule == "duplicate_entry_id"
                && d.file == "content/collections/articles/en/c-third-dup.md"
        }));

        // 3. Unregistered collection file returns Ok(None) without mutating graph.
        let gen_before_unreg = store.load().generation;
        write(
            dir.path(),
            "content/collections/ghost/en/phantom.md",
            "---\nid: ghost_1\ntitle: Ghost\nslug: phantom\nstatus: published\n---\n",
        );
        assert!(
            store
                .reload_entry_file(Path::new("content/collections/ghost/en/phantom.md"))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(store.load().generation, gen_before_unreg);
        assert!(store.load().entry("ghost_1").is_none());

        // 4. Disabled site file (collection only enables `en`, file is in `fr/`) returns Ok(None).
        write(
            dir.path(),
            "content/collections/articles/fr/disabled.md",
            "---\nid: fr_disabled\ntitle: Disabled\nslug: disabled\nstatus: published\n---\n",
        );
        assert!(
            store
                .reload_entry_file(Path::new("content/collections/articles/fr/disabled.md"))
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(store.load().generation, gen_before_unreg);
        assert!(store.load().entry("fr_disabled").is_none());
    }

    #[tokio::test]
    async fn failed_reload_full_does_not_corrupt_has_disk_config_and_preserves_valid_echoes() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());

        // Open with an explicit custom config and NO `config/stoke.yaml` on disk (`has_disk_config == false`).
        let mut custom_cfg = StokeConfig::default();
        custom_cfg.brand.name = "Explicit Custom Brand".to_owned();
        let store = ContentStore::open(dir.path(), custom_cfg).await.unwrap();
        assert_eq!(store.config().brand.name, "Explicit Custom Brand");

        // Create a malformed `config/stoke.yaml` and trigger `reload_full()` -> must fail without flipping `has_disk_config`.
        write(dir.path(), "config/stoke.yaml", "brand: [\nunclosed yaml");
        assert!(store.reload_full().await.is_err());
        assert_eq!(store.config().brand.name, "Explicit Custom Brand");

        // Remove the malformed `config/stoke.yaml` and recover with `reload_full()`.
        // Because `has_disk_config` was NOT corrupted to `true`, explicit custom config MUST be preserved!
        fs::remove_file(dir.path().join("config/stoke.yaml")).unwrap();
        store.reload_full().await.unwrap();
        assert_eq!(
            store.config().brand.name,
            "Explicit Custom Brand",
            "failed reload_full must not corrupt has_disk_config and overwrite explicit config with defaults"
        );

        // Also verify reload_full keeps valid self-echoes matching `next` while evicting contradicting ones.
        let mut input = UpsertEntryInput::new("articles", "keep-echo");
        input.id = Some("art_echo".to_owned());
        input
            .data
            .insert("title".to_owned(), FieldValue::String("Echo Keep".to_owned()));
        let saved = store.upsert_entry(input).await.unwrap();
        assert!(store.is_self_echo(&saved.source_path, Some(&saved.content_hash)));

        // Record a contradicting stale echo for another path.
        let stale_path = PathBuf::from("content/collections/authors/alice.md");
        store.record_self_write(&stale_path, "contradicting_hash");
        assert!(store.is_self_echo(&stale_path, Some("contradicting_hash")));

        store.reload_full().await.unwrap();
        assert!(
            store.is_self_echo(&saved.source_path, Some(&saved.content_hash)),
            "valid in-flight self-echo matching reloaded graph must be preserved"
        );
        assert!(
            !store.is_self_echo(&stale_path, Some("contradicting_hash")),
            "contradicting self-echo must be evicted on reload_full"
        );
    }

    #[tokio::test]
    async fn failed_save_blueprint_save_global_and_delete_entry_clear_self_echo() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        // 1. Failed save_blueprint (target file path is a directory -> atomic rename fails).
        let bp_rel = PathBuf::from("blueprints/collections/broken/broken.yaml");
        fs::create_dir_all(dir.path().join(&bp_rel)).unwrap();
        let bp = Blueprint {
            handle: "broken".to_owned(),
            namespace: "collections/broken".to_owned(),
            title: "Broken".to_owned(),
            description: None,
            icon: None,
            color: None,
            sections: IndexMap::new(),
        };
        let mut expected_bp_yaml =
            serde_saphyr::to_string_with_options(&bp, frontmatter_serializer_options()).unwrap();
        if !expected_bp_yaml.ends_with('\n') {
            expected_bp_yaml.push('\n');
        }
        let bp_hash = blake3::hash(expected_bp_yaml.as_bytes())
            .to_hex()
            .to_string();
        assert!(store.save_blueprint(bp, None).await.is_err());
        assert!(
            !store.is_self_echo(&bp_rel, Some(&bp_hash)),
            "failed save_blueprint must clear its self-echo record"
        );

        // 2. Failed save_global (target file path is a directory -> atomic rename fails).
        let global_rel = PathBuf::from("content/globals/broken_site.yaml");
        fs::create_dir_all(dir.path().join(&global_rel)).unwrap();
        let mut g_data = IndexMap::new();
        g_data.insert("title".to_owned(), FieldValue::String("Broken".to_owned()));
        let global = GlobalSet {
            handle: "broken_site".to_owned(),
            site: "default".to_owned(),
            title: Some("Broken".to_owned()),
            blueprint: "globals/broken_site".to_owned(),
            updated_at: Utc::now(),
            data: g_data,
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let expected_g_yaml = serialize_global_yaml(&global, None, &store.load()).unwrap();
        let g_hash = blake3::hash(expected_g_yaml.as_bytes())
            .to_hex()
            .to_string();
        assert!(store.save_global(global, None).await.is_err());
        assert!(
            !store.is_self_echo(&global_rel, Some(&g_hash)),
            "failed save_global must clear its self-echo record"
        );

        // 3. Failed delete_entry (replace entry file on disk with a directory -> remove_file fails).
        let alice_rel = PathBuf::from("content/collections/authors/alice.md");
        let alice_abs = dir.path().join(&alice_rel);
        fs::remove_file(&alice_abs).unwrap();
        fs::create_dir(&alice_abs).unwrap();
        assert!(store.delete_entry("author_alice", None).await.is_err());
        assert!(
            !store.is_self_echo(&alice_rel, None),
            "failed delete_entry must clear its self-echo record"
        );
    }

    #[tokio::test]
    async fn disk_etag_mismatch_rejects_external_edits_without_watcher() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        let existing = store
            .load()
            .entry("author_alice")
            .expect("seeded author")
            .clone();
        let old_etag = existing.content_hash.clone();
        let entry_path = dir.path().join(&existing.source_path);

        // Simulate an external editor modifying the file on disk while ContentStore's in-memory
        // snapshot is stale (no ContentWatcher running, as in a standalone session).
        let mutated = format!(
            "{}\nExternal human edit on disk.\n",
            fs::read_to_string(&entry_path).unwrap()
        );
        fs::write(&entry_path, &mutated).unwrap();
        let disk_etag = blake3::hash(mutated.as_bytes()).to_hex().to_string();
        assert_ne!(old_etag, disk_etag);

        // 1. upsert_entry with stale expected_etag must fail with EtagMismatch and keep disk edit.
        let mut input = UpsertEntryInput::new("authors", "alice");
        input.id = Some(existing.id.clone());
        input.expected_etag = Some(old_etag.clone());
        input
            .data
            .insert("title".to_owned(), FieldValue::String("Overwritten".to_owned()));
        let err = store
            .upsert_entry(input)
            .await
            .expect_err("stale ETag must fail against modified disk bytes");
        assert!(
            matches!(
                err,
                StoreError::EtagMismatch {
                    ref expected,
                    actual: Some(ref actual)
                } if expected == &old_etag && actual == &disk_etag
            ),
            "expected disk EtagMismatch, got: {err:?}"
        );
        assert_eq!(fs::read_to_string(&entry_path).unwrap(), mutated);

        // 2. delete_entry with stale expected_etag must fail and leave file on disk.
        let del_err = store
            .delete_entry(&existing.id, Some(&old_etag))
            .await
            .expect_err("stale delete ETag must fail against modified disk bytes");
        assert!(
            matches!(
                del_err,
                StoreError::EtagMismatch {
                    ref expected,
                    actual: Some(ref actual)
                } if expected == &old_etag && actual == &disk_etag
            ),
            "expected disk EtagMismatch on delete, got: {del_err:?}"
        );
        assert!(entry_path.is_file());

        // 3. save_navigation with stale expected_etag must also check live disk bytes.
        let nav = NavTree {
            handle: "main".to_owned(),
            site: "default".to_owned(),
            title: Some("Main".to_owned()),
            max_depth: Some(2),
            tree: vec![NavNode {
                id: None,
                title: "Home".to_owned(),
                entry_id: None,
                url: Some("/".to_owned()),
                target: None,
                data: IndexMap::new(),
                children: vec![],
            }],
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let saved_nav = store.save_navigation(nav.clone(), None).await.unwrap();
        let nav_path = dir.path().join(&saved_nav.source_path);
        fs::write(&nav_path, "title: Edited Externally\ntree: []\n").unwrap();
        let nav_err = store
            .save_navigation(nav, Some(&saved_nav.content_hash))
            .await
            .expect_err("stale nav ETag must fail against modified disk bytes");
        assert!(matches!(nav_err, StoreError::EtagMismatch { .. }));
    }

    #[tokio::test]
    async fn save_navigation_omits_null_and_empty_node_fields() {
        let dir = TempDir::new().unwrap();
        seed_store_workspace(dir.path());
        let store = ContentStore::open_from_disk(dir.path()).await.unwrap();

        let nav = NavTree {
            handle: "main".to_owned(),
            site: "default".to_owned(),
            title: Some("Main Navigation".to_owned()),
            max_depth: Some(2),
            tree: vec![
                NavNode {
                    id: None,
                    title: "Home".to_owned(),
                    entry_id: Some("author_alice".to_owned()),
                    url: None,
                    target: None,
                    data: IndexMap::new(),
                    children: vec![],
                },
                NavNode {
                    id: None,
                    title: "Articles".to_owned(),
                    entry_id: None,
                    url: Some("/articles".to_owned()),
                    target: None,
                    data: IndexMap::new(),
                    children: vec![],
                },
            ],
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };

        let saved = store.save_navigation(nav, None).await.unwrap();
        let raw = fs::read_to_string(dir.path().join(&saved.source_path)).unwrap();
        assert!(
            !raw.contains("id: null"),
            "saved nav YAML must omit null id:\n{raw}"
        );
        assert!(
            !raw.contains("url: null"),
            "saved nav YAML must omit null url:\n{raw}"
        );
        assert!(
            !raw.contains("entry_id: null"),
            "saved nav YAML must omit null entry_id:\n{raw}"
        );
        assert!(
            !raw.contains("target: null"),
            "saved nav YAML must omit null target:\n{raw}"
        );
        assert!(
            !raw.contains("data: {}"),
            "saved nav YAML must omit empty data:\n{raw}"
        );
        assert!(
            !raw.contains("children: []"),
            "saved nav YAML must omit empty children:\n{raw}"
        );

        // Reload and re-save produces a zero-byte diff.
        let reloaded = NavTree::load_from_file(
            dir.path(),
            &posix_path(&saved.source_path),
            "main",
            "default",
        )
        .unwrap();
        let resaved = store
            .save_navigation(reloaded, Some(&saved.content_hash))
            .await
            .unwrap();
        assert_eq!(resaved.content_hash, saved.content_hash);
    }

    #[tokio::test]
    async fn update_config_records_self_write_echo_before_writing_disk() {
        let dir = TempDir::new().unwrap();
        let store = ContentStore::open(dir.path().to_path_buf(), StokeConfig::default())
            .await
            .unwrap();

        let (updated, digest, _gen) = store
            .update_config(|cfg| {
                cfg.brand.name = "Echo Guard Brand".to_owned();
                Ok(())
            })
            .await
            .unwrap();

        assert_eq!(updated.brand.name, "Echo Guard Brand");
        assert!(
            store.is_self_echo(Path::new("config/stoke.yaml"), Some(&digest)),
            "update_config must retain matching config/stoke.yaml self-write echo to avoid ContentWatcher double-reload"
        );
    }

    #[tokio::test]
    async fn update_config_does_not_bake_active_env_overrides_into_stoke_yaml() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config/stoke.yaml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        fs::write(
            &config_path,
            "brand:\n  name: Disk Brand\n  accent_hex: \"#1B1B1F\"\n  cp_prefix: /cp\nai:\n  enabled: false\n",
        )
        .unwrap();

        let env_lookup = |key: &str| match key {
            "STOKE_AI_ENABLED" => Some("true".to_owned()),
            "STOKE_CACHE_ENABLED" => Some("true".to_owned()),
            _ => None,
        };
        let initial_effective =
            StokeConfig::load_from_file_with_env(&config_path, env_lookup).unwrap();
        assert!(initial_effective.ai.enabled);
        assert!(initial_effective.cache.enabled);

        let store = ContentStore::open(dir.path().to_path_buf(), initial_effective)
            .await
            .unwrap();
        store.set_config_env_lookup(Arc::new(env_lookup));

        let (effective, _digest, _gen) = store
            .update_config(|cfg| {
                cfg.brand.name = "Updated Brand".to_owned();
                Ok(())
            })
            .await
            .unwrap();

        // Reloaded effective config still reflects active transient env overrides.
        assert_eq!(effective.brand.name, "Updated Brand");
        assert!(effective.ai.enabled);
        assert!(effective.cache.enabled);

        // On-disk `config/stoke.yaml` preserves the disk baseline (`ai.enabled: false`,
        // `cache.enabled: false`) and NEVER bakes transient env overrides into YAML!
        let persisted_without_env =
            StokeConfig::load_from_file_with_env(&config_path, |_| None).unwrap();
        assert_eq!(persisted_without_env.brand.name, "Updated Brand");
        assert!(
            !persisted_without_env.ai.enabled,
            "transient STOKE_AI_ENABLED env override must not be persisted to config/stoke.yaml"
        );
        assert!(
            !persisted_without_env.cache.enabled,
            "transient STOKE_CACHE_ENABLED env override must not be persisted to config/stoke.yaml"
        );
    }

    #[tokio::test]
    async fn update_config_preserves_env_placeholders_and_rejects_masked_invalid_edits() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config/stoke.yaml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        fs::write(
            &config_path,
            r##"brand:
  name: Editorial Brand
  accent_hex: "${CUSTOM_ACCENT:-#1B1B1F}"
  cp_prefix: /cp
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: "${APP_URL:-http://127.0.0.1:8000}"
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: "${CUSTOM_SITE_URL}"
    default: false
git:
  commit_template: "content({collection}): {action} {slug} [$${LITERAL}]"
ai:
  enabled: false
"##,
        )
        .unwrap();

        let env_lookup = |key: &str| match key {
            "APP_URL" => Some("https://mysite.com".to_owned()),
            "CUSTOM_SITE_URL" => Some("https://fr.mysite.com".to_owned()),
            "STOKE_CACHE_ENABLED" => Some("true".to_owned()),
            "STOKE_BRAND_NAME" => Some("Env Override Brand".to_owned()),
            _ => None,
        };
        let initial_effective =
            StokeConfig::load_from_file_with_env(&config_path, env_lookup).unwrap();
        assert_eq!(
            initial_effective.site("default").unwrap().url,
            "https://mysite.com"
        );
        assert_eq!(
            initial_effective.site("fr").unwrap().url,
            "https://fr.mysite.com"
        );
        assert!(initial_effective.cache.enabled);
        assert_eq!(initial_effective.brand.name, "Env Override Brand");

        let store = ContentStore::open(dir.path().to_path_buf(), initial_effective)
            .await
            .unwrap();
        store.set_config_env_lookup(Arc::new(env_lookup));

        // 1. Saving an unrelated AI setting succeeds, preserves all `${...}` and `$${LITERAL}`
        //    placeholders verbatim on disk, keeps `STOKE_*` env overrides out of YAML, and
        //    reflects live env values in the reloaded `StokeConfig`.
        let (effective, _digest, _gen) = store
            .update_config(|cfg| {
                cfg.ai.enabled = true;
                cfg.ai.provider = Some("openai".to_owned());
                Ok(())
            })
            .await
            .unwrap();

        assert!(effective.ai.enabled);
        assert_eq!(effective.ai.provider.as_deref(), Some("openai"));
        assert_eq!(effective.site("default").unwrap().url, "https://mysite.com");
        assert_eq!(effective.site("fr").unwrap().url, "https://fr.mysite.com");
        assert_eq!(effective.brand.accent_hex, "#1B1B1F");
        assert_eq!(effective.brand.name, "Env Override Brand");
        assert!(effective.cache.enabled);
        assert_eq!(
            effective.git.commit_template,
            "content({collection}): {action} {slug} [${LITERAL}]"
        );
        assert_eq!(*store.config(), effective);

        let disk_yaml = fs::read_to_string(&config_path).unwrap();
        assert!(
            disk_yaml.contains("${APP_URL:-http://127.0.0.1:8000}"),
            "expected literal ${{APP_URL:-http://127.0.0.1:8000}} on disk:\n{disk_yaml}"
        );
        assert!(
            disk_yaml.contains("${CUSTOM_SITE_URL}"),
            "expected literal ${{CUSTOM_SITE_URL}} on disk:\n{disk_yaml}"
        );
        assert!(
            disk_yaml.contains("${CUSTOM_ACCENT:-#1B1B1F}"),
            "expected literal ${{CUSTOM_ACCENT:-#1B1B1F}} on disk:\n{disk_yaml}"
        );
        assert!(
            disk_yaml.contains("$${LITERAL}"),
            "expected literal $${{LITERAL}} on disk:\n{disk_yaml}"
        );
        assert!(
            !disk_yaml.contains("https://mysite.com"),
            "expanded APP_URL must not be baked into config/stoke.yaml:\n{disk_yaml}"
        );
        assert!(
            !disk_yaml.contains("https://fr.mysite.com"),
            "expanded CUSTOM_SITE_URL must not be baked into config/stoke.yaml:\n{disk_yaml}"
        );
        assert!(
            !disk_yaml.contains("Env Override Brand"),
            "STOKE_BRAND_NAME env override must not be baked into config/stoke.yaml:\n{disk_yaml}"
        );

        let raw_on_disk = StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert_eq!(
            raw_on_disk.site("default").unwrap().url,
            "${APP_URL:-http://127.0.0.1:8000}"
        );
        assert_eq!(
            raw_on_disk.site("fr").unwrap().url,
            "${CUSTOM_SITE_URL}"
        );
        assert_eq!(raw_on_disk.brand.name, "Editorial Brand");
        assert!(!raw_on_disk.cache.enabled);
        assert!(raw_on_disk.ai.enabled);

        // 2. An invalid edit masked by an active `STOKE_BRAND_NAME` override must be rejected
        //    before writing to disk.
        let err = store
            .update_config(|cfg| {
                cfg.brand.name = "   ".to_owned();
                Ok(())
            })
            .await
            .expect_err("invalid brand.name must fail even when STOKE_BRAND_NAME is set");
        assert!(matches!(err, StoreError::Config(_)));
        assert_eq!(
            fs::read_to_string(&config_path).unwrap(),
            disk_yaml,
            "rejected config edit must not modify config/stoke.yaml on disk"
        );
    }

    #[tokio::test]
    async fn update_config_writes_only_changed_keys_preserving_order_quoting_and_comments() {
        let dir = TempDir::new().unwrap();
        let config_path = dir.path().join("config/stoke.yaml");
        fs::create_dir_all(config_path.parent().unwrap()).unwrap();

        // Deliberately non-default key order (`git` before `brand`, `cp_prefix` before `name`),
        // comments, custom quoting, and zero optional default sections (no `storage.disks`,
        // `media.allowed_mime_types`, `auth`, `ai`, `git.track_media`, or `null`s).
        let initial_yaml = concat!(
            "# Top-level config comment\n",
            "git:\n",
            "  # Keep git before brand\n",
            "  enabled: false\n",
            "  auto_commit: false\n",
            "  branch: main\n",
            "\n",
            "# Studio branding\n",
            "brand:\n",
            "  cp_prefix: /cp\n",
            "  accent_hex: '#1B1B1F' # ink token\n",
            "  name: \"Old Studio\" # display name\n",
            "\n",
            "sites:\n",
            "  # Primary site\n",
            "  - handle: default\n",
            "    name: \"Old Studio\"\n",
            "    locale: en\n",
            "    url_prefix: /\n",
            "    url: \"${APP_URL:-http://127.0.0.1:8000}\"\n",
            "    default: true\n",
        );
        fs::write(&config_path, initial_yaml).unwrap();

        let env_lookup = |key: &str| match key {
            "APP_URL" => Some("http://127.0.0.1:8462".to_owned()),
            _ => None,
        };
        let initial_cfg = StokeConfig::load_from_file_with_env(&config_path, env_lookup).unwrap();
        let store = ContentStore::open(dir.path().to_path_buf(), initial_cfg)
            .await
            .unwrap();
        store.set_config_env_lookup(Arc::new(env_lookup));

        // 1. Change ONLY brand.name -> ONLY that line changes; comments, order, quoting, and
        //    absence of all omitted default fields are strictly preserved.
        let (effective, digest, _gen) = store
            .update_config(|cfg| {
                cfg.brand.name = "New Studio".to_owned();
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(effective.brand.name, "New Studio");
        assert!(store.is_self_echo(Path::new("config/stoke.yaml"), Some(&digest)));

        let after_brand = fs::read_to_string(&config_path).unwrap();
        let expected_after_brand =
            initial_yaml.replace("name: \"Old Studio\" # display name", "name: \"New Studio\" # display name");
        assert_eq!(
            after_brand, expected_after_brand,
            "changing only brand.name must touch only that line"
        );
        for forbidden in [
            "track_media",
            "disks:",
            "auth:",
            "ai:",
            "allowed_mime_types",
            "max_upload_bytes",
            "logo_svg",
            "fallback_site",
            "null",
        ] {
            assert!(
                !after_brand.contains(forbidden),
                "unexpected default '{forbidden}' written into config/stoke.yaml:\n{after_brand}"
            );
        }

        // 2. Enable ONLY ai.enabled -> adds minimal `ai:\n  enabled: true\n` with zero AI defaults.
        store
            .update_config(|cfg| {
                cfg.ai.enabled = true;
                Ok(())
            })
            .await
            .unwrap();
        let after_ai_on = fs::read_to_string(&config_path).unwrap();
        assert_eq!(
            after_ai_on,
            format!("{expected_after_brand}ai:\n  enabled: true\n"),
            "enabling ai.enabled must append only the changed key"
        );

        // 3. Setting ai.enabled BACK to its default (`false`) must persist and reload cleanly.
        let (after_ai_off_cfg, _, _) = store
            .update_config(|cfg| {
                cfg.ai.enabled = false;
                Ok(())
            })
            .await
            .unwrap();
        assert!(!after_ai_off_cfg.ai.enabled);
        let after_ai_off = fs::read_to_string(&config_path).unwrap();
        assert_eq!(
            after_ai_off,
            format!("{expected_after_brand}ai:\n  enabled: false\n"),
            "resetting ai.enabled back to default false must update the key in place"
        );

        // 4. Setting brand.name BACK to its default ("Stoke") must persist and reload cleanly.
        let (after_default_brand, _, _) = store
            .update_config(|cfg| {
                cfg.brand.name = "Stoke".to_owned();
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(after_default_brand.brand.name, "Stoke");
        let after_default_brand_yaml = fs::read_to_string(&config_path).unwrap();
        assert!(after_default_brand_yaml.contains("name: \"Stoke\" # display name"));

        // 5. Changing ONLY sites[0].url updates only that line without adding `fallback_site: null`.
        store
            .update_config(|cfg| {
                cfg.sites[0].url = "https://prod.example.com".to_owned();
                Ok(())
            })
            .await
            .unwrap();
        let after_url = fs::read_to_string(&config_path).unwrap();
        assert!(after_url.contains("url: \"https://prod.example.com\""));
        assert!(!after_url.contains("fallback_site"));
        assert!(!after_url.contains("track_media"));
        assert!(after_url.contains("# Primary site"));

        // 6. No-op update produces a zero-byte diff.
        store.update_config(|_| Ok(())).await.unwrap();
        assert_eq!(fs::read_to_string(&config_path).unwrap(), after_url);

        // 7. Adding, reordering, and removing sites never introduces nulls or unrelated defaults.
        store
            .update_config(|cfg| {
                cfg.sites.push(crate::config::SiteConfig {
                    handle: "fr".to_owned(),
                    name: "French".to_owned(),
                    locale: "fr".to_owned(),
                    og_locale: None,
                    url_prefix: "/fr".to_owned(),
                    url: "https://fr.example.com".to_owned(),
                    default: false,
                    fallback_site: Some("default".to_owned()),
                });
                Ok(())
            })
            .await
            .unwrap();
        let after_add_site = fs::read_to_string(&config_path).unwrap();
        assert!(after_add_site.contains("handle: fr"));
        assert!(after_add_site.contains("fallback_site: default"));
        assert!(!after_add_site.contains("null"));
        assert!(!after_add_site.contains("track_media"));

        store
            .update_config(|cfg| {
                cfg.sites.reverse();
                Ok(())
            })
            .await
            .unwrap();
        let reordered = StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert_eq!(reordered.sites[0].handle, "fr");
        assert_eq!(reordered.sites[1].handle, "default");
        assert!(!fs::read_to_string(&config_path).unwrap().contains("null"));

        // 8. Flow-style YAML falls back cleanly to minimal YAML (still zero unrelated defaults).
        fs::write(
            &config_path,
            "{brand: {name: Flow Brand}, git: {enabled: false}}\n",
        )
        .unwrap();
        store.reload_full().await.unwrap();
        store
            .update_config(|cfg| {
                cfg.brand.name = "Flow Updated".to_owned();
                Ok(())
            })
            .await
            .unwrap();
        let after_flow = fs::read_to_string(&config_path).unwrap();
        assert!(after_flow.contains("Flow Updated"));
        assert!(!after_flow.contains("track_media"));
        assert!(!after_flow.contains("auth:"));
        assert!(!after_flow.contains("ai:"));
        assert!(!after_flow.contains("disks:"));

        // 9. Editing media.presets when `presets` was omitted keeps all default presets intact.
        store
            .update_config(|cfg| {
                cfg.media.presets.insert(
                    "banner".to_owned(),
                    crate::config::MediaPreset {
                        width: Some(1440),
                        height: Some(480),
                        fit: crate::config::MediaFit::Cover,
                        quality: 85,
                        format: Some("webp".to_owned()),
                    },
                );
                Ok(())
            })
            .await
            .unwrap();
        let reloaded_presets = StokeConfig::load_from_file_raw(&config_path).unwrap();
        assert!(reloaded_presets.media.presets.contains_key("thumb"));
        assert!(reloaded_presets.media.presets.contains_key("card"));
        assert!(reloaded_presets.media.presets.contains_key("hero"));
        assert!(reloaded_presets.media.presets.contains_key("og"));
        assert!(reloaded_presets.media.presets.contains_key("banner"));
    }

    #[tokio::test]
    async fn save_global_accepts_inherited_required_fields_on_secondary_site() {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, body: &str| {
            let p = dir.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };
        write(
            "config/stoke.yaml",
            r#"
sites:
  - handle: el
    name: Ελληνικά
    locale: el
    url_prefix: /
    url: https://syllaboom.example
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://syllaboom.example
"#,
        );
        write(
            "blueprints/globals/site.yaml",
            r#"
handle: site
namespace: globals
title: Site Settings
sections:
  main:
    display: Main
    fields:
      - handle: maker_name
        display: Maker Name
        type: text
        required: true
        localizable: false
      - handle: tagline
        display: Tagline
        type: text
        required: true
        localizable: true
"#,
        );

        let cfg =
            StokeConfig::load_from_file_or_default(dir.path().join("config/stoke.yaml")).unwrap();
        let store = ContentStore::open(dir.path(), cfg).await.unwrap();

        // 1. Default site MUST still supply required `maker_name`.
        let mut missing_default = GlobalSet {
            handle: "site".to_owned(),
            site: "el".to_owned(),
            title: None,
            blueprint: "globals/site".to_owned(),
            updated_at: Utc::now(),
            data: IndexMap::from([("tagline".to_owned(), FieldValue::String("Ελληνικά".into()))]),
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        assert!(
            matches!(
                store.save_global(missing_default.clone(), None).await,
                Err(StoreError::ValidationFailed { .. })
            ),
            "default site must reject missing required maker_name"
        );

        // Save complete default-site global.
        missing_default
            .data
            .insert("maker_name".to_owned(), FieldValue::String("Syllaboom".into()));
        store.save_global(missing_default, None).await.unwrap();

        // 2. Secondary site `en` omits non-localizable required `maker_name` -> inherits from `el` and succeeds!
        let en_global = GlobalSet {
            handle: "site".to_owned(),
            site: "en".to_owned(),
            title: None,
            blueprint: "globals/site".to_owned(),
            updated_at: Utc::now(),
            data: IndexMap::from([(
                "tagline".to_owned(),
                FieldValue::String("Learn Greek syllables".into()),
            )]),
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let saved = store
            .save_global(en_global, None)
            .await
            .expect("secondary global inheriting required maker_name should save cleanly");
        assert!(!saved.data.contains_key("maker_name"));

        // Reload graph and verify zero validation errors + effective merged data.
        let graph = store.load();
        let errors: Vec<_> = graph
            .validation_issues
            .iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();
        assert!(errors.is_empty(), "unexpected validation errors: {errors:#?}");
        let effective = graph.build_effective_global_data(&saved);
        assert_eq!(
            effective.get("maker_name"),
            Some(&FieldValue::String("Syllaboom".into()))
        );
        assert_eq!(
            effective.get("tagline"),
            Some(&FieldValue::String("Learn Greek syllables".into()))
        );
    }

    #[tokio::test]
    async fn save_global_does_not_merge_incompatible_link_field_kinds_across_sites() {
        let dir = TempDir::new().unwrap();
        let write = |rel: &str, body: &str| {
            let p = dir.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        };
        write(
            "config/stoke.yaml",
            r#"
sites:
  - handle: el
    name: Greek
    locale: el
    url_prefix: /
    url: https://example.com
    default: true
  - handle: en
    name: English
    locale: en
    url_prefix: /en
    url: https://example.com
"#,
        );
        write(
            "blueprints/globals/nav.yaml",
            r#"
handle: nav
namespace: globals
title: Nav
sections:
  main:
    display: Main
    fields:
      - handle: cta
        display: CTA
        type: link
        required: true
"#,
        );
        write(
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /{slug}\n",
        );
        write(
            "content/collections/pages/en/start.md",
            "---\nid: home_en\nslug: start\nstatus: published\ntitle: Start\n---\n",
        );

        let cfg =
            StokeConfig::load_from_file_or_default(dir.path().join("config/stoke.yaml")).unwrap();
        let store = ContentStore::open(dir.path(), cfg).await.unwrap();

        // Default site sets a `url` link with `new_tab: true`.
        let el_global = GlobalSet {
            handle: "nav".to_owned(),
            site: "el".to_owned(),
            title: None,
            blueprint: "globals/nav".to_owned(),
            updated_at: Utc::now(),
            data: IndexMap::from([(
                "cta".to_owned(),
                FieldValue::Map(IndexMap::from([
                    ("kind".to_owned(), FieldValue::String("url".into())),
                    (
                        "url".to_owned(),
                        FieldValue::String("https://example.com/start".into()),
                    ),
                    ("new_tab".to_owned(), FieldValue::Bool(true)),
                ])),
            )]),
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        store.save_global(el_global, None).await.unwrap();

        // Secondary site switches `cta` to an `entry` link — must replace atomically without
        // leaking `url` or `new_tab` from `el` into validation or merged data.
        let en_global = GlobalSet {
            handle: "nav".to_owned(),
            site: "en".to_owned(),
            title: None,
            blueprint: "globals/nav".to_owned(),
            updated_at: Utc::now(),
            data: IndexMap::from([(
                "cta".to_owned(),
                FieldValue::Map(IndexMap::from([
                    ("kind".to_owned(), FieldValue::String("entry".into())),
                    ("entry_id".to_owned(), FieldValue::String("home_en".into())),
                    ("label".to_owned(), FieldValue::String("Start".into())),
                ])),
            )]),
            source_path: PathBuf::new(),
            content_hash: String::new(),
        };
        let saved = store
            .save_global(en_global, None)
            .await
            .expect("switching Link kind on secondary site global must succeed");
        let graph = store.load();
        let merged = graph.merged_global_data("en", "nav").unwrap();
        match merged.get("cta") {
            Some(FieldValue::Map(m)) => {
                assert_eq!(m.get("kind"), Some(&FieldValue::String("entry".into())));
                assert_eq!(m.get("entry_id"), Some(&FieldValue::String("home_en".into())));
                assert!(!m.contains_key("url"), "stale url leaked from fallback: {m:?}");
                assert!(
                    !m.contains_key("new_tab"),
                    "stale new_tab leaked from fallback: {m:?}"
                );
            }
            other => panic!("expected Link map, got {other:?}"),
        }
        let _ = saved;
    }
}
