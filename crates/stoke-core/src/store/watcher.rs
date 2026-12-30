//! Debounced filesystem watcher with BLAKE3 self-echo suppression (`T1.8`).
//!
//! Watches `content/`, `blueprints/`, `fieldsets/`, `blocks/`, and `config/stoke.yaml`
//! (via `config/` so atomic-rename saves are captured reliably) using `notify-debouncer-full`,
//! suppresses self-initiated `ContentStore` writes/deletes via exact BLAKE3 content hashing
//! against `ContentStore::is_self_echo`, and dispatches incremental single-entry reloads or
//! coalesced full `ContentGraph` rebuilds.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{EventKind, PathOp, RecommendedWatcher, RecursiveMode};
use notify_debouncer_full::{
    DebounceEventResult, Debouncer, RecommendedCache, new_debouncer,
};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::fs::{SafePath, SafePathError};
use crate::store::content_store::{ContentStore, StoreError};
use crate::store::graph::posix_path;

/// Default filesystem event debounce window (100ms).
pub const DEFAULT_DEBOUNCE_DURATION: Duration = Duration::from_millis(100);

/// Top-level workspace directories monitored recursively when present.
const WATCHED_TOP_LEVEL_DIRS: &[&str] = &["content", "blueprints", "fieldsets", "blocks", "config"];

/// Hard cap on bytes read while hashing a changed file for echo suppression (16 MiB).
const MAX_HASH_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Grace window after [`ContentWatcher::start`] during which delayed OS FSEvents notifications
/// for files whose exact BLAKE3 hash already matched the initial loaded snapshot are ignored.
const STARTUP_ECHO_GRACE: Duration = Duration::from_secs(2);

/// Configuration for [`ContentWatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatcherConfig {
    /// Debounce window applied to bursts of OS filesystem notifications.
    pub debounce: Duration,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            debounce: DEFAULT_DEBOUNCE_DURATION,
        }
    }
}

impl WatcherConfig {
    /// Sets the debounce window duration.
    #[must_use]
    pub const fn with_debounce(mut self, debounce: Duration) -> Self {
        self.debounce = debounce;
        self
    }
}

/// Classification of a workspace-relative filesystem path for reload dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchClassification {
    /// Irrelevant, temporary, hidden, swap, or out-of-scope path.
    Ignore,
    /// Single collection entry `.md` or `.yaml` file eligible for incremental reload.
    EntryFile(PathBuf),
    /// Schema, collection config, tree, taxonomy, global, or `config/stoke.yaml` change
    /// requiring a full [`crate::store::ContentGraph`] rebuild.
    FullRebuild,
}

/// Errors returned while constructing or configuring [`ContentWatcher`].
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    /// Underlying `notify` / OS filesystem watcher failure.
    #[error("filesystem watcher error: {0}")]
    Notify(#[from] notify::Error),

    /// Filesystem I/O failure while inspecting or canonicalizing watched paths.
    #[error("I/O error accessing '{path}': {source}")]
    Io {
        /// Offending filesystem path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Sandbox path validation or symlink-escape rejection from [`SafePath`].
    #[error("unsafe watch path: {0}")]
    SafePath(#[from] SafePathError),

    /// Underlying [`ContentStore`] error.
    #[error("content store error: {0}")]
    Store(#[from] StoreError),
}

type SharedDebouncer = Arc<Mutex<Option<Debouncer<RecommendedWatcher, RecommendedCache>>>>;

/// Active debounced filesystem watcher bound to a [`ContentStore`].
///
/// Dropping [`ContentWatcher`] signals the OS debouncer to stop and aborts the background Tokio
/// task so no background tasks leak. Call [`ContentWatcher::stop`] for an orderly async shutdown
/// that waits for any in-flight reload and joins the OS debouncer thread.
#[derive(Debug)]
pub struct ContentWatcher {
    debouncer: SharedDebouncer,
    shutdown_tx: Option<oneshot::Sender<()>>,
    worker_handle: Option<JoinHandle<()>>,
    watched_paths: Vec<PathBuf>,
}

impl ContentWatcher {
    /// Starts a [`ContentWatcher`] using [`WatcherConfig::default()`] (100ms debounce).
    ///
    /// Must be called from within a Tokio runtime context.
    pub fn start(store: Arc<ContentStore>) -> Result<Self, WatcherError> {
        Self::start_with_config(store, WatcherConfig::default())
    }

    /// Starts a [`ContentWatcher`] with custom [`WatcherConfig`].
    ///
    /// Must be called from within a Tokio runtime context.
    pub fn start_with_config(
        store: Arc<ContentStore>,
        config: WatcherConfig,
    ) -> Result<Self, WatcherError> {
        let raw_root = store.root().to_path_buf();
        let canonical_root =
            std::fs::canonicalize(&raw_root).map_err(|source| WatcherError::Io {
                path: raw_root.clone(),
                source,
            })?;
        if !canonical_root.is_dir() {
            return Err(WatcherError::Io {
                path: canonical_root,
                source: std::io::Error::new(
                    ErrorKind::InvalidInput,
                    "watcher workspace root is not a directory",
                ),
            });
        }

        let debounce = config.debounce.max(Duration::from_millis(1));
        let tick_rate = if debounce < Duration::from_millis(4) {
            Some(debounce)
        } else {
            None
        };

        let (event_tx, event_rx) = mpsc::unbounded_channel::<DebounceEventResult>();
        let mut debouncer = new_debouncer(debounce, tick_rate, move |res: DebounceEventResult| {
            let _ = event_tx.send(res);
        })?;

        let mut ops = Vec::new();
        let mut watched_paths = Vec::new();
        let mut watched_top_dirs = HashSet::new();

        for &dir_name in WATCHED_TOP_LEVEL_DIRS {
            let safe_dir = SafePath::resolve(&canonical_root, dir_name)?;
            if safe_dir.as_path().is_dir() {
                let dir_path = safe_dir.into_path_buf();
                ops.push(PathOp::watch_recursive(dir_path.clone()));
                watched_paths.push(dir_path);
                watched_top_dirs.insert(dir_name.to_owned());
            }
        }

        // If any watched top-level directory does not yet exist (e.g., `config/` or `blueprints/`
        // created after startup), watch `canonical_root` non-recursively so we catch its creation
        // without indexing unrelated subdirectories such as `target/`, `.git/`, or `node_modules/`.
        if watched_top_dirs.len() < WATCHED_TOP_LEVEL_DIRS.len() {
            ops.push(PathOp::watch_non_recursive(canonical_root.clone()));
            watched_paths.push(canonical_root.clone());
        }

        if !ops.is_empty() {
            debouncer
                .update_paths(ops)
                .map_err(|err| WatcherError::Notify(err.source))?;
        }

        let startup_baseline = collect_startup_baseline(&store, &canonical_root);
        let started_at = Instant::now();

        let debouncer_shared: SharedDebouncer = Arc::new(Mutex::new(Some(debouncer)));
        let worker_debouncer = Arc::clone(&debouncer_shared);
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        let worker_handle = tokio::spawn(run_watcher_loop(
            store,
            raw_root,
            canonical_root,
            event_rx,
            shutdown_rx,
            worker_debouncer,
            watched_top_dirs,
            startup_baseline,
            started_at,
        ));

        Ok(Self {
            debouncer: debouncer_shared,
            shutdown_tx: Some(shutdown_tx),
            worker_handle: Some(worker_handle),
            watched_paths,
        })
    }

    /// Returns the filesystem paths initially registered with the OS watcher.
    #[must_use]
    pub fn watched_paths(&self) -> &[PathBuf] {
        &self.watched_paths
    }

    /// Gracefully stops the OS debouncer thread and waits for the background worker task to finish.
    pub async fn stop(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }

        let debouncer = self
            .debouncer
            .lock()
            .ok()
            .and_then(|mut guard| guard.take());
        if let Some(debouncer) = debouncer {
            let _ = tokio::task::spawn_blocking(move || debouncer.stop()).await;
        }

        if let Some(handle) = self.worker_handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for ContentWatcher {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.debouncer.lock() {
            // Dropping `Debouncer` signals its background thread non-blockingly so Drop never stalls.
            drop(guard.take());
        }
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.worker_handle.take() {
            handle.abort();
        }
    }
}

/// Converts a filesystem event `path` into a normalized workspace-relative POSIX [`PathBuf`].
///
/// Strips `canonical_root` first (critical on macOS where `/var/folders/...` canonicalizes to
/// `/private/var/folders/...`), falls back to `raw_root`, and finally attempts canonicalizing
/// existing paths or parent directories for symlinked paths. Returns `None` for paths outside
/// the workspace or pointing directly to the workspace root itself.
#[must_use]
pub fn to_workspace_relative(
    path: &Path,
    raw_root: &Path,
    canonical_root: &Path,
) -> Option<PathBuf> {
    if !path.is_absolute() {
        return normalize_relative_path(path);
    }

    if let Ok(stripped) = path.strip_prefix(canonical_root) {
        return normalize_relative_path(stripped);
    }

    if let Ok(stripped) = path.strip_prefix(raw_root) {
        return normalize_relative_path(stripped);
    }

    if let Ok(canonical_path) = std::fs::canonicalize(path)
        && let Ok(stripped) = canonical_path.strip_prefix(canonical_root)
    {
        return normalize_relative_path(stripped);
    }

    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
        && let Ok(canonical_parent) = std::fs::canonicalize(parent)
    {
        let candidate = canonical_parent.join(file_name);
        if let Ok(stripped) = candidate.strip_prefix(canonical_root) {
            return normalize_relative_path(stripped);
        }
    }

    None
}

/// Classifies a workspace-relative path to determine whether to ignore it, incrementally reload
/// a single entry file, or trigger a full [`crate::store::ContentGraph`] rebuild.
#[must_use]
pub fn classify_relative_path(rel_path: &Path) -> WatchClassification {
    let Some(normalized) = normalize_relative_path(rel_path) else {
        return WatchClassification::Ignore;
    };

    let mut parts = Vec::new();
    for comp in normalized.components() {
        match comp {
            Component::Normal(seg) => {
                let Some(seg_str) = seg.to_str() else {
                    return WatchClassification::Ignore;
                };
                if seg_str.is_empty() || seg_str.starts_with('.') {
                    // Ignores `.tmp.*`, `.DS_Store`, `.git/**`, `.#*`, and any hidden path segment.
                    return WatchClassification::Ignore;
                }
                parts.push(seg_str);
            }
            _ => return WatchClassification::Ignore,
        }
    }

    let Some(&first) = parts.first() else {
        return WatchClassification::Ignore;
    };
    if matches!(first, "storage" | "target" | "node_modules") {
        return WatchClassification::Ignore;
    }

    let Some(&filename) = parts.last() else {
        return WatchClassification::Ignore;
    };
    if is_ignored_editor_or_temp_filename(filename) {
        return WatchClassification::Ignore;
    }

    match parts.as_slice() {
        ["config", "stoke.yaml"] => WatchClassification::FullRebuild,
        ["blueprints", ..] | ["fieldsets", ..] | ["blocks", ..]
            if parts.len() >= 2 && filename.ends_with(".yaml") =>
        {
            WatchClassification::FullRebuild
        }
        ["content", "collections", _collection, file] => {
            if *file == "collection.yaml" {
                WatchClassification::FullRebuild
            } else if has_entry_extension(file) {
                WatchClassification::EntryFile(normalized)
            } else {
                WatchClassification::Ignore
            }
        }
        ["content", "collections", _collection, _site, file] => {
            if *file != "collection.yaml" && has_entry_extension(file) {
                WatchClassification::EntryFile(normalized)
            } else {
                WatchClassification::Ignore
            }
        }
        ["content", "trees", ..]
        | ["content", "taxonomies", ..]
        | ["content", "globals", ..]
        | ["content", "forms", ..]
            if parts.len() >= 3 && filename.ends_with(".yaml") =>
        {
            WatchClassification::FullRebuild
        }
        _ => WatchClassification::Ignore,
    }
}

fn normalize_relative_path(path: &Path) -> Option<PathBuf> {
    let mut normalized = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => normalized.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    if normalized.as_os_str().is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn is_ignored_editor_or_temp_filename(filename: &str) -> bool {
    filename.ends_with(".swp")
        || filename.ends_with(".swo")
        || filename.ends_with(".swx")
        || filename.ends_with(".tmp")
        || filename.ends_with('~')
        || (filename.starts_with('#') && filename.ends_with('#'))
}

fn has_entry_extension(filename: &str) -> bool {
    filename.ends_with(".md") || filename.ends_with(".yaml")
}

#[allow(clippy::too_many_arguments)]
async fn run_watcher_loop(
    store: Arc<ContentStore>,
    raw_root: PathBuf,
    canonical_root: PathBuf,
    mut event_rx: mpsc::UnboundedReceiver<DebounceEventResult>,
    mut shutdown_rx: oneshot::Receiver<()>,
    debouncer: SharedDebouncer,
    mut watched_top_dirs: HashSet<String>,
    mut startup_baseline: HashMap<PathBuf, String>,
    started_at: Instant,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown_rx => {
                tracing::debug!("content watcher shutting down via stop signal");
                break;
            }
            maybe_batch = event_rx.recv() => {
                let Some(batch) = maybe_batch else {
                    tracing::debug!("content watcher event channel closed");
                    break;
                };
                if !startup_baseline.is_empty() && started_at.elapsed() > STARTUP_ECHO_GRACE {
                    startup_baseline.clear();
                    startup_baseline.shrink_to_fit();
                }
                handle_debounced_result(
                    batch,
                    &store,
                    &raw_root,
                    &canonical_root,
                    &debouncer,
                    &mut watched_top_dirs,
                    &mut startup_baseline,
                    started_at,
                )
                .await;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_debounced_result(
    batch: DebounceEventResult,
    store: &ContentStore,
    raw_root: &Path,
    canonical_root: &Path,
    debouncer: &SharedDebouncer,
    watched_top_dirs: &mut HashSet<String>,
    startup_baseline: &mut HashMap<PathBuf, String>,
    started_at: Instant,
) {
    let events = match batch {
        Ok(events) => events,
        Err(errors) => {
            for err in errors {
                tracing::warn!(error = %err, "filesystem watcher reported error");
            }
            return;
        }
    };

    let mut needs_full_rebuild = false;
    let mut unique_rel_paths = BTreeSet::new();

    for debounced in events {
        if matches!(debounced.event.kind, EventKind::Access(_)) {
            continue;
        }
        if debounced.event.need_rescan() {
            needs_full_rebuild = true;
        }

        for path in &debounced.event.paths {
            let Some(rel_path) = to_workspace_relative(path, raw_root, canonical_root) else {
                continue;
            };

            if maybe_attach_newly_created_top_dir(
                &rel_path,
                canonical_root,
                debouncer,
                watched_top_dirs,
            ) {
                needs_full_rebuild = true;
            }

            unique_rel_paths.insert(rel_path);
        }
    }

    let mut candidates = Vec::new();
    for rel_path in unique_rel_paths {
        match classify_relative_path(&rel_path) {
            WatchClassification::Ignore => {}
            classification => candidates.push((rel_path, classification)),
        }
    }

    if candidates.is_empty() && !needs_full_rebuild {
        return;
    }

    let hash_root = canonical_root.to_path_buf();
    let candidate_paths: Vec<PathBuf> = candidates.iter().map(|(p, _)| p.clone()).collect();
    let disk_states = tokio::task::spawn_blocking(move || {
        candidate_paths
            .into_iter()
            .map(|rel| compute_file_blake3(&hash_root, &rel))
            .collect::<Vec<_>>()
    })
    .await;

    let disk_states = match disk_states {
        Ok(states) => states,
        Err(err) => {
            tracing::warn!(error = %err, "watcher hashing task failed");
            return;
        }
    };

    let within_startup_grace =
        !startup_baseline.is_empty() && started_at.elapsed() <= STARTUP_ECHO_GRACE;
    let mut current_graph = store.load();

    let mut entry_paths_to_reload = BTreeSet::new();

    for ((rel_path, classification), state) in candidates.into_iter().zip(disk_states) {
        let effective_rel = match &state {
            DiskFileState::FileHash(canonical_rel, _) => canonical_rel.clone(),
            _ => rel_path.clone(),
        };

        let is_echo = match &state {
            DiskFileState::FileHash(_, hash) => {
                if !store.is_self_echo(&effective_rel, Some(hash.as_str())) {
                    false
                } else {
                    match &classification {
                        // Defense-in-depth: only suppress an entry-file write echo when the
                        // active ContentGraph already holds this exact BLAKE3 content hash.
                        // If a ContentStore write is still in flight under `write_lock`, wait
                        // for it to publish and re-check before treating the event as external.
                        WatchClassification::EntryFile(_) => {
                            if graph_has_entry_with_hash(&current_graph, &effective_rel, hash) {
                                true
                            } else {
                                store.wait_for_pending_writes().await;
                                current_graph = store.load();
                                graph_has_entry_with_hash(&current_graph, &effective_rel, hash)
                            }
                        }
                        _ => true,
                    }
                }
            }
            DiskFileState::Missing => {
                if !store.is_self_echo(&effective_rel, None) {
                    false
                } else {
                    match &classification {
                        // Defense-in-depth: only suppress an entry-file delete echo when the
                        // active ContentGraph no longer contains an entry at `effective_rel`.
                        // If a ContentStore delete is still in flight under `write_lock`, wait
                        // for it to publish and re-check before treating the event as external.
                        WatchClassification::EntryFile(_) => {
                            if !graph_has_entry_at_path(&current_graph, &effective_rel) {
                                true
                            } else {
                                store.wait_for_pending_writes().await;
                                current_graph = store.load();
                                !graph_has_entry_at_path(&current_graph, &effective_rel)
                            }
                        }
                        _ => true,
                    }
                }
            }
            DiskFileState::Skip => continue,
            DiskFileState::ExternalUnchecked => false,
        };

        if is_echo {
            // Once ContentStore writes/deletes this file, drop it from startup_baseline so any
            // subsequent external revert back to the original startup bytes will still reload.
            startup_baseline.remove(&effective_rel);
            if effective_rel != rel_path {
                startup_baseline.remove(&rel_path);
            }
            tracing::trace!(
                path = %effective_rel.display(),
                "suppressing self-echo filesystem event"
            );
            continue;
        }

        if within_startup_grace
            && let DiskFileState::FileHash(_, ref hash) = state
            && startup_baseline.get(&effective_rel).map(String::as_str) == Some(hash.as_str())
        {
            let still_matches_store = match &classification {
                WatchClassification::EntryFile(_) => {
                    graph_has_entry_with_hash(&current_graph, &effective_rel, hash)
                }
                _ => true,
            };
            if still_matches_store {
                tracing::trace!(
                    path = %effective_rel.display(),
                    "suppressing delayed pre-startup filesystem event with unchanged BLAKE3 hash"
                );
                continue;
            }
        }

        // File changed externally (or was deleted/created); clear both startup baseline and any
        // prior self-echo record so a rapid external revert (A -> B -> A) or recreate-then-delete
        // is never misclassified as a self-echo.
        startup_baseline.remove(&effective_rel);
        store.clear_self_echo(&effective_rel);
        if effective_rel != rel_path {
            startup_baseline.remove(&rel_path);
            store.clear_self_echo(&rel_path);
        }

        match classification {
            WatchClassification::FullRebuild => {
                needs_full_rebuild = true;
            }
            WatchClassification::EntryFile(_) => {
                entry_paths_to_reload.insert(effective_rel);
            }
            WatchClassification::Ignore => {}
        }
    }

    if needs_full_rebuild {
        if let Err(err) = store.reload_full().await {
            tracing::warn!(
                error = %err,
                "failed to rebuild content graph after filesystem change"
            );
        }
        return;
    }

    for rel_path in entry_paths_to_reload {
        if let Err(err) = store.reload_entry_file(&rel_path).await {
            tracing::warn!(
                path = %rel_path.display(),
                error = %err,
                "failed to reload entry file after filesystem change"
            );
        }
    }
}

/// Collects the initial `(rel_path -> blake3_hash)` baseline for files already loaded by `store`
/// before the OS watcher starts, preventing delayed macOS FSEvents creation notifications from
/// triggering spurious reloads immediately after startup.
fn collect_startup_baseline(
    store: &ContentStore,
    canonical_root: &Path,
) -> HashMap<PathBuf, String> {
    let mut baseline = HashMap::new();
    let graph = store.load();

    // Reuse already-computed BLAKE3 hashes from ContentGraph (zero extra I/O for entries/terms/globals/trees).
    for entry in graph.entries_by_id.values() {
        if let Some(rel) = normalize_relative_path(&entry.source_path) {
            baseline.insert(rel, entry.content_hash.clone());
        }
    }
    for term in graph.terms_by_id.values() {
        if let Some(rel) = normalize_relative_path(&term.source_path) {
            baseline.insert(rel, term.content_hash.clone());
        }
    }
    for global in graph.globals.values() {
        if let Some(rel) = normalize_relative_path(&global.source_path) {
            baseline.insert(rel, global.content_hash.clone());
        }
    }
    for nav in graph.navigations.values() {
        if let Some(rel) = normalize_relative_path(&nav.source_path) {
            baseline.insert(rel, nav.content_hash.clone());
        }
    }
    for tree in graph.trees.values() {
        if let Some(rel) = normalize_relative_path(&tree.source_path) {
            baseline.insert(rel, tree.content_hash.clone());
        }
    }
    for (handle, etag) in &graph.form_etags {
        baseline.insert(
            PathBuf::from(format!("content/forms/{handle}.yaml")),
            etag.clone(),
        );
    }

    // Hash small config, collection/taxonomy manifests, and schema YAML files.
    let mut small_files = vec![PathBuf::from("config/stoke.yaml")];
    for handle in graph.collections.keys() {
        small_files.push(PathBuf::from(format!(
            "content/collections/{handle}/collection.yaml"
        )));
    }
    for handle in graph.taxonomies.keys() {
        small_files.push(PathBuf::from(format!(
            "content/taxonomies/{handle}/taxonomy.yaml"
        )));
    }
    for rel in small_files {
        if let DiskFileState::FileHash(canonical_rel, hash) =
            compute_file_blake3(canonical_root, &rel)
        {
            baseline.insert(canonical_rel, hash);
        }
    }

    for schema_dir in ["blueprints", "fieldsets", "blocks"] {
        collect_yaml_hashes_in_dir(canonical_root, Path::new(schema_dir), &mut baseline);
    }

    baseline
}

fn collect_yaml_hashes_in_dir(
    canonical_root: &Path,
    rel_dir: &Path,
    out: &mut HashMap<PathBuf, String>,
) {
    let rel_posix = posix_path(rel_dir);
    let Ok(safe_dir) = SafePath::resolve(canonical_root, &rel_posix) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(safe_dir.as_path()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        let child_rel = rel_dir.join(name_str);
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_yaml_hashes_in_dir(canonical_root, &child_rel, out);
        } else if file_type.is_file()
            && name_str.ends_with(".yaml")
            && let DiskFileState::FileHash(canonical_rel, hash) =
                compute_file_blake3(canonical_root, &child_rel)
        {
            out.insert(canonical_rel, hash);
        }
    }
}

/// If `rel_path` belongs to one of [`WATCHED_TOP_LEVEL_DIRS`] that did not exist at startup and
/// now exists as a directory, attaches a recursive watch and returns `true` so a full rebuild runs.
fn maybe_attach_newly_created_top_dir(
    rel_path: &Path,
    canonical_root: &Path,
    debouncer: &SharedDebouncer,
    watched_top_dirs: &mut HashSet<String>,
) -> bool {
    if watched_top_dirs.len() >= WATCHED_TOP_LEVEL_DIRS.len() {
        return false;
    }

    let Some(Component::Normal(first)) = rel_path.components().next() else {
        return false;
    };
    let Some(first_str) = first.to_str() else {
        return false;
    };
    if !WATCHED_TOP_LEVEL_DIRS.contains(&first_str) || watched_top_dirs.contains(first_str) {
        return false;
    }

    let safe_dir = match SafePath::resolve(canonical_root, first_str) {
        Ok(safe) => safe,
        Err(err) => {
            tracing::warn!(
                dir = first_str,
                error = %err,
                "refusing to watch unsafe newly created top-level directory"
            );
            return false;
        }
    };

    if !safe_dir.as_path().is_dir() {
        return false;
    }

    if let Ok(mut guard) = debouncer.lock()
        && let Some(active) = guard.as_mut()
    {
        match active.watch(safe_dir.as_path(), RecursiveMode::Recursive) {
            Ok(()) => {
                watched_top_dirs.insert(first_str.to_owned());
                if watched_top_dirs.len() == WATCHED_TOP_LEVEL_DIRS.len() {
                    let _ = active.unwatch(canonical_root);
                }
                true
            }
            Err(err) => {
                tracing::warn!(
                    dir = %safe_dir.as_path().display(),
                    error = %err,
                    "failed to attach recursive watch to newly created directory"
                );
                false
            }
        }
    } else {
        false
    }
}

fn graph_has_entry_with_hash(
    graph: &crate::store::ContentGraph,
    rel_path: &Path,
    expected_hash: &str,
) -> bool {
    let target_posix = posix_path(rel_path);
    graph.entries_by_id.values().any(|entry| {
        posix_path(&entry.source_path) == target_posix && entry.content_hash == expected_hash
    })
}

fn graph_has_entry_at_path(graph: &crate::store::ContentGraph, rel_path: &Path) -> bool {
    let target_posix = posix_path(rel_path);
    graph
        .entries_by_id
        .values()
        .any(|entry| posix_path(&entry.source_path) == target_posix)
}

enum DiskFileState {
    FileHash(PathBuf, String),
    Missing,
    Skip,
    ExternalUnchecked,
}

fn compute_file_blake3(canonical_root: &Path, rel_path: &Path) -> DiskFileState {
    let rel_posix = posix_path(rel_path);
    let safe_path = match SafePath::resolve(canonical_root, &rel_posix) {
        Ok(safe) => safe,
        Err(err) => {
            tracing::warn!(
                path = %rel_path.display(),
                error = %err,
                "ignoring unsafe filesystem watcher path"
            );
            return DiskFileState::Skip;
        }
    };

    let file = match File::open(safe_path.as_path()) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return DiskFileState::Missing,
        Err(err) => {
            tracing::warn!(
                path = %rel_path.display(),
                error = %err,
                "failed to open changed file for BLAKE3 echo check"
            );
            return DiskFileState::ExternalUnchecked;
        }
    };

    match file.metadata() {
        Ok(meta) => {
            if meta.is_dir() {
                return DiskFileState::Skip;
            }
            if meta.len() > MAX_HASH_FILE_BYTES {
                return DiskFileState::ExternalUnchecked;
            }
        }
        Err(err) => {
            tracing::warn!(
                path = %rel_path.display(),
                error = %err,
                "failed to inspect changed file metadata for BLAKE3 echo check"
            );
            return DiskFileState::ExternalUnchecked;
        }
    }

    let mut hasher = blake3::Hasher::new();
    let mut reader = file.take(MAX_HASH_FILE_BYTES + 1);
    let mut buf = [0u8; 8192];
    let mut total_read: u64 = 0;

    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total_read += n as u64;
                if total_read > MAX_HASH_FILE_BYTES {
                    return DiskFileState::ExternalUnchecked;
                }
                hasher.update(&buf[..n]);
            }
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => {
                tracing::warn!(
                    path = %rel_path.display(),
                    error = %err,
                    "failed to read changed file for BLAKE3 echo check"
                );
                return DiskFileState::ExternalUnchecked;
            }
        }
    }

    DiskFileState::FileHash(
        safe_path.relative().to_path_buf(),
        hasher.finalize().to_hex().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Instant;

    use indexmap::IndexMap;
    use tempfile::TempDir;

    use crate::schema::{EntryStatus, FieldValue};
    use crate::store::{StoreEvent, UpsertEntryInput};

    use super::*;

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    fn seed_watcher_workspace(root: &Path) {
        write_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: Stoke Test
sites:
  - handle: default
    name: Default
    locale: en-US
    url: http://localhost:3000
    default: true
"#,
        );
        write_file(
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
"#,
        );
        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\n",
        );
        write_file(
            root,
            "content/collections/articles/hello.md",
            "---\nid: entry_hello\nblueprint: collections/articles/article\ntitle: Hello Initial\nslug: hello\nstatus: published\n---\nInitial body.\n",
        );
    }

    async fn wait_for_generation(
        store: &ContentStore,
        expected_min_gen: u64,
        timeout: Duration,
    ) -> Option<Duration> {
        let start = Instant::now();
        while start.elapsed() <= timeout {
            if store.load().generation >= expected_min_gen {
                return Some(start.elapsed());
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        None
    }

    #[test]
    fn classify_relative_path_distinguishes_entries_rebuilds_and_ignores() {
        // Single-site & multi-site entry files (.md and .yaml) -> EntryFile.
        assert_eq!(
            classify_relative_path(Path::new("content/collections/articles/hello.md")),
            WatchClassification::EntryFile(PathBuf::from("content/collections/articles/hello.md"))
        );
        assert_eq!(
            classify_relative_path(Path::new("content/collections/articles/2026-04-01.hello.yaml")),
            WatchClassification::EntryFile(PathBuf::from(
                "content/collections/articles/2026-04-01.hello.yaml"
            ))
        );
        assert_eq!(
            classify_relative_path(Path::new("content/collections/articles/en/hello.md")),
            WatchClassification::EntryFile(PathBuf::from(
                "content/collections/articles/en/hello.md"
            ))
        );
        assert_eq!(
            classify_relative_path(Path::new("content/collections/articles/de/hallo.yaml")),
            WatchClassification::EntryFile(PathBuf::from(
                "content/collections/articles/de/hallo.yaml"
            ))
        );

        // Schema, collection config, trees, taxonomies, globals, stoke.yaml -> FullRebuild.
        for path in [
            "content/collections/articles/collection.yaml",
            "content/trees/collections/pages.yaml",
            "content/trees/navigations/main.yaml",
            "content/taxonomies/tags/taxonomy.yaml",
            "content/taxonomies/tags/rust.yaml",
            "content/globals/site.yaml",
            "content/globals/en/site.yaml",
            "blueprints/collections/articles/article.yaml",
            "fieldsets/seo.yaml",
            "blocks/hero.yaml",
            "config/stoke.yaml",
        ] {
            assert_eq!(
                classify_relative_path(Path::new(path)),
                WatchClassification::FullRebuild,
                "expected FullRebuild for {path}"
            );
        }

        // Temp files, hidden files, swap files, unrelated dirs, unknown extensions -> Ignore.
        for path in [
            "content/collections/articles/.tmp.01J00000000000000000000000",
            "content/collections/articles/.DS_Store",
            "content/collections/articles/hello.md.swp",
            "content/collections/articles/hello.md~",
            "content/collections/articles/#hello.md#",
            "content/collections/articles/notes.txt",
            "content/collections/articles/en/collection.yaml",
            "content/collections/articles/en/deep/nested.md",
            "content/collections/articles",
            "blueprints/collections/articles/README.md",
            "config/other.yaml",
            ".git/HEAD",
            ".git/objects/ab/cdef",
            "storage/cache/index.html",
            "target/debug/stoke",
            "node_modules/pkg/index.js",
            "public/assets/logo.png",
            "../outside.md",
            "/etc/passwd",
        ] {
            assert_eq!(
                classify_relative_path(Path::new(path)),
                WatchClassification::Ignore,
                "expected Ignore for {path}"
            );
        }
    }

    #[test]
    fn to_workspace_relative_strips_canonical_and_raw_roots() {
        let dir = TempDir::new().unwrap();
        let raw_root = dir.path();
        let canonical_root = fs::canonicalize(raw_root).unwrap();

        let from_canonical = canonical_root.join("content/collections/articles/hello.md");
        assert_eq!(
            to_workspace_relative(&from_canonical, raw_root, &canonical_root),
            Some(PathBuf::from("content/collections/articles/hello.md"))
        );

        let from_raw = raw_root.join("config/stoke.yaml");
        assert_eq!(
            to_workspace_relative(&from_raw, raw_root, &canonical_root),
            Some(PathBuf::from("config/stoke.yaml"))
        );

        // Root itself and outside paths return None.
        assert_eq!(
            to_workspace_relative(&canonical_root, raw_root, &canonical_root),
            None
        );
        assert_eq!(
            to_workspace_relative(Path::new("/etc/hosts"), raw_root, &canonical_root),
            None
        );
    }

    #[tokio::test]
    async fn external_markdown_edit_increments_generation_within_350ms() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let initial_gen = store.load().generation;
        assert_eq!(
            store
                .load()
                .entry("entry_hello")
                .unwrap()
                .data
                .get("title"),
            Some(&FieldValue::String("Hello Initial".to_owned()))
        );

        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        // Allow OS FSEvents stream registration to settle cleanly before performing test edit.
        tokio::time::sleep(Duration::from_millis(50)).await;

        write_file(
            dir.path(),
            "content/collections/articles/hello.md",
            "---\nid: entry_hello\nblueprint: collections/articles/article\ntitle: Hello External Edit\nslug: hello\nstatus: published\n---\nUpdated from external editor.\n",
        );

        let elapsed = wait_for_generation(&store, initial_gen + 1, Duration::from_millis(350))
            .await
            .expect("watcher should increment generation within 350ms of external edit");
        assert!(
            elapsed <= Duration::from_millis(350),
            "reload latency {elapsed:?} exceeded 350ms"
        );

        let reloaded = store.load();
        let entry = reloaded.entry("entry_hello").expect("entry should exist");
        assert_eq!(
            entry.data.get("title"),
            Some(&FieldValue::String("Hello External Edit".to_owned()))
        );
        assert_eq!(
            entry.body_markdown.as_deref(),
            Some("Updated from external editor.\n")
        );

        watcher.stop().await;
    }

    #[tokio::test]
    async fn self_writes_are_suppressed_while_subsequent_external_edit_reloads() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let mut events = store.subscribe();
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 1. Self-initiated mutation through ContentStore::upsert_entry.
        let mut input = UpsertEntryInput::new("articles", "hello");
        input.id = Some("entry_hello".to_owned());
        input.status = EntryStatus::Published;
        input.data = IndexMap::from([
            (
                "title".to_owned(),
                FieldValue::String("Hello From Store".to_owned()),
            ),
            ("slug".to_owned(), FieldValue::String("hello".to_owned())),
        ]);
        input.body_markdown = Some("Written via ContentStore.\n".to_owned());

        let saved = store.upsert_entry(input).await.unwrap();
        let gen_after_upsert = store.load().generation;

        // Wait well past the 100ms debounce window and assert zero double-reload.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut observed_events = Vec::new();
        while let Ok(evt) = events.try_recv() {
            observed_events.push(evt);
        }
        assert_eq!(
            store.load().generation,
            gen_after_upsert,
            "self-write should be suppressed by BLAKE3 echo ring with zero double-reload; events={observed_events:?}"
        );

        // 2. External edit to the exact same file with different content MUST reload within 350ms.
        let target_rel = posix_path(&saved.source_path);
        write_file(
            dir.path(),
            &target_rel,
            "---\nid: entry_hello\nblueprint: collections/articles/article\ntitle: Hello After External Override\nslug: hello\nstatus: published\n---\nExternal content.\n",
        );

        wait_for_generation(&store, gen_after_upsert + 1, Duration::from_millis(350))
            .await
            .expect("external edit after self-write should reload within 350ms");

        let reloaded = store.load();
        assert_eq!(
            reloaded.entry("entry_hello").unwrap().data.get("title"),
            Some(&FieldValue::String(
                "Hello After External Override".to_owned()
            ))
        );

        watcher.stop().await;
    }

    #[tokio::test]
    async fn blueprint_and_config_changes_trigger_full_graph_reload_event() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let mut events = store.subscribe();
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let gen_before_bp = store.load().generation;
        write_file(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
namespace: collections/articles
title: Article Updated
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
      - handle: subtitle
        display: Subtitle
        type: text
"#,
        );

        let bp_event = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(StoreEvent::GraphReloaded { generation }) = events.recv().await
                    && generation > gen_before_bp
                {
                    return generation;
                }
            }
        })
        .await
        .expect("blueprint edit should emit StoreEvent::GraphReloaded");

        assert_eq!(store.load().generation, bp_event);
        assert_eq!(
            store
                .load()
                .blueprints
                .get("collections/articles/article")
                .unwrap()
                .title,
            "Article Updated"
        );

        // Also verify `config/stoke.yaml` triggers full graph reload and updates active config.
        let gen_before_cfg = store.load().generation;
        write_file(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: Stoke Reloaded
sites:
  - handle: default
    name: Default
    locale: en-US
    url: http://localhost:3000
    default: true
"#,
        );

        let cfg_event = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(StoreEvent::GraphReloaded { generation }) = events.recv().await
                    && generation > gen_before_cfg
                {
                    return generation;
                }
            }
        })
        .await
        .expect("config/stoke.yaml edit should emit StoreEvent::GraphReloaded");

        assert_eq!(store.load().generation, cfg_event);
        assert_eq!(store.config().brand.name, "Stoke Reloaded");

        watcher.stop().await;
    }

    #[tokio::test]
    async fn external_entry_delete_removes_entry_and_emits_entry_deleted() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        assert!(store.load().entry("entry_hello").is_some());

        let mut events = store.subscribe();
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        fs::remove_file(dir.path().join("content/collections/articles/hello.md")).unwrap();

        let deleted_event = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(evt @ StoreEvent::EntryDeleted { .. }) = events.recv().await {
                    return evt;
                }
            }
        })
        .await
        .expect("external file deletion should emit StoreEvent::EntryDeleted");

        assert!(matches!(
            deleted_event,
            StoreEvent::EntryDeleted {
                ref entry_id,
                ref collection,
                ..
            } if entry_id == "entry_hello" && collection == "articles"
        ));
        assert!(store.load().entry("entry_hello").is_none());

        watcher.stop().await;
    }

    #[tokio::test]
    async fn self_delete_is_suppressed_and_atomic_rename_config_edit_reloads() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let mut events = store.subscribe();
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 1. Self-initiated delete via ContentStore::delete_entry must NOT double-reload.
        store.delete_entry("entry_hello", None).await.unwrap();
        let gen_after_delete = store.load().generation;

        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            store.load().generation,
            gen_after_delete,
            "self-delete should be suppressed by echo ring"
        );

        // 2. Atomic rename write to `config/stoke.yaml` must trigger a full graph reload.
        let cfg_path = dir.path().join("config/stoke.yaml");
        crate::fs::atomic_write_string(
            &cfg_path,
            "brand:\n  name: Atomic Renamed Brand\nsites:\n  - handle: default\n    name: Default\n    locale: en-US\n    url: http://localhost:3000\n    default: true\n",
        )
        .unwrap();

        let reloaded_gen = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(StoreEvent::GraphReloaded { generation }) = events.recv().await
                    && generation > gen_after_delete
                {
                    return generation;
                }
            }
        })
        .await
        .expect("atomic rename write to config/stoke.yaml should emit GraphReloaded");

        assert_eq!(store.load().generation, reloaded_gen);
        assert_eq!(store.config().brand.name, "Atomic Renamed Brand");

        // Dropping watcher without explicit stop() must clean up without hanging or panicking.
        drop(watcher);
    }

    #[tokio::test]
    async fn missing_top_level_dir_created_after_start_triggers_rebuild() {
        let dir = TempDir::new().unwrap();
        // Start with only `content/` — `config/` and `blueprints/` do not exist yet.
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\n",
        );

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let initial_gen = store.load().generation;
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        write_file(
            dir.path(),
            "config/stoke.yaml",
            "brand:\n  name: Created Later\nsites:\n  - handle: default\n    name: Default\n    locale: en-US\n    url: http://localhost:3000\n    default: true\n",
        );

        wait_for_generation(&store, initial_gen + 1, Duration::from_millis(500))
            .await
            .expect("creating config/stoke.yaml in newly created config/ dir should rebuild");
        assert_eq!(store.config().brand.name, "Created Later");

        watcher.stop().await;
    }

    #[tokio::test]
    async fn external_revert_back_to_self_written_bytes_reloads_within_echo_ttl() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        // 1. Self-write state A via ContentStore::upsert_entry.
        let mut input = UpsertEntryInput::new("articles", "hello");
        input.id = Some("entry_hello".to_owned());
        input.status = EntryStatus::Published;
        input.data = IndexMap::from([
            ("title".to_owned(), FieldValue::String("State A".to_owned())),
            ("slug".to_owned(), FieldValue::String("hello".to_owned())),
        ]);
        input.body_markdown = Some("Body A.\n".to_owned());
        let saved_a = store.upsert_entry(input).await.unwrap();
        let rel = posix_path(&saved_a.source_path);
        let bytes_a = fs::read_to_string(dir.path().join(&rel)).unwrap();
        let gen_a = store.load().generation;

        // Wait past debounce to confirm self-write echo is suppressed.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(store.load().generation, gen_a);

        // 2. External edit to state B (well within 5s echo TTL).
        write_file(
            dir.path(),
            &rel,
            "---\nid: entry_hello\nblueprint: collections/articles/article\ntitle: State B\nslug: hello\nstatus: published\n---\n\nBody B.\n",
        );
        wait_for_generation(&store, gen_a + 1, Duration::from_millis(500))
            .await
            .expect("external edit B should reload");
        assert_eq!(
            store.load().entry("entry_hello").unwrap().data.get("title"),
            Some(&FieldValue::String("State B".to_owned()))
        );
        let gen_b = store.load().generation;

        // 3. External revert back to EXACT self-written bytes A (still well within 5s TTL!).
        write_file(dir.path(), &rel, &bytes_a);
        wait_for_generation(&store, gen_b + 1, Duration::from_millis(500))
            .await
            .expect("external revert A -> B -> A within 5s TTL MUST reload A");
        assert_eq!(
            store.load().entry("entry_hello").unwrap().data.get("title"),
            Some(&FieldValue::String("State A".to_owned()))
        );

        watcher.stop().await;
    }

    #[tokio::test]
    async fn self_delete_then_external_create_then_external_delete_removes_entry_within_echo_ttl() {
        let dir = TempDir::new().unwrap();
        seed_watcher_workspace(dir.path());

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let mut events = store.subscribe();
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let rel = "content/collections/articles/hello.md";

        // 1. Self-delete entry_hello (records None in EchoSuppressionRing).
        store.delete_entry("entry_hello", None).await.unwrap();
        let gen_after_self_del = store.load().generation;
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(store.load().generation, gen_after_self_del);

        // 2. External recreate at the exact same path within 5s TTL.
        write_file(
            dir.path(),
            rel,
            "---\nid: entry_hello\nblueprint: collections/articles/article\ntitle: Recreated\nslug: hello\nstatus: published\n---\n\nBack on disk.\n",
        );
        wait_for_generation(&store, gen_after_self_del + 1, Duration::from_millis(500))
            .await
            .expect("external recreate after self-delete should reload");
        assert!(store.load().entry("entry_hello").is_some());
        let gen_after_recreate = store.load().generation;

        // Drain earlier events before external delete.
        while events.try_recv().is_ok() {}

        // 3. External delete at the same path (still within 5s TTL of step 1's self-delete!).
        fs::remove_file(dir.path().join(rel)).unwrap();
        let deleted_event = tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if let Ok(evt @ StoreEvent::EntryDeleted { generation, .. }) = events.recv().await
                    && generation > gen_after_recreate
                {
                    return evt;
                }
            }
        })
        .await
        .expect("external delete after recreate must NOT be suppressed as old self-delete echo");

        assert!(matches!(
            deleted_event,
            StoreEvent::EntryDeleted { ref entry_id, .. } if entry_id == "entry_hello"
        ));
        assert!(store.load().entry("entry_hello").is_none());

        watcher.stop().await;
    }

    #[tokio::test]
    async fn case_only_rename_with_active_watcher_increments_generation_exactly_once() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "config/stoke.yaml",
            r#"
brand:
  name: Case Rename Test
sites:
  - handle: default
    name: Default
    locale: en-US
    url: http://localhost:3000
    default: true
"#,
        );
        // Blueprint without strict lowercase-only slug field so mixed-case slug "Hello" is valid.
        write_file(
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
        write_file(
            dir.path(),
            "content/collections/notes/collection.yaml",
            "title: Notes\nroute: /notes/{slug}\ndefault_blueprint: collections/notes/note\n",
        );
        write_file(
            dir.path(),
            "content/collections/notes/Hello.md",
            "---\nid: note_case\nblueprint: collections/notes/note\ntitle: Hello V1\nslug: Hello\nstatus: published\n---\nInitial body.\n",
        );

        let store = Arc::new(ContentStore::open_from_disk(dir.path()).await.unwrap());
        let mut events = store.subscribe();
        let watcher = ContentWatcher::start(Arc::clone(&store)).unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;

        let gen_before = store.load().generation;
        let current_etag = store.load().entry("note_case").unwrap().content_hash.clone();

        // Perform case-only rename "Hello" -> "hello" through ContentStore::upsert_entry.
        let mut rename = UpsertEntryInput::new("notes", "hello");
        rename.id = Some("note_case".to_owned());
        rename.status = EntryStatus::Published;
        rename.expected_etag = Some(current_etag);
        rename
            .data
            .insert("title".to_owned(), FieldValue::String("Hello V2".to_owned()));
        rename.body_markdown = Some("Renamed body.\n".to_owned());
        let saved = store.upsert_entry(rename).await.unwrap();
        assert_eq!(
            saved.source_path,
            PathBuf::from("content/collections/notes/hello.md")
        );
        assert_eq!(store.load().generation, gen_before + 1);

        // Wait well past the 100ms debounce window; watcher MUST suppress all self-echoes
        // (including APFS/NTFS events carrying old casing "Hello.md") so generation increments
        // EXACTLY ONCE!
        tokio::time::sleep(Duration::from_millis(350)).await;
        let mut observed_events = Vec::new();
        while let Ok(evt) = events.try_recv() {
            observed_events.push(evt);
        }
        assert_eq!(
            store.load().generation,
            gen_before + 1,
            "case-only rename must increment generation exactly once without duplicate watcher reload; events={observed_events:?}"
        );
        assert_eq!(observed_events.len(), 1);

        watcher.stop().await;
    }
}
