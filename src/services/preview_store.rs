//! Bounded, TTL-evicting in-memory Split-Screen Live Preview snapshot store (`T5.2`).
//!
//! Stores transient rendered HTML, validation warnings, render timing, and structured template
//! errors per authenticated CP preview session token (`token_id`).
//!
//! Security & durability invariants:
//! - **Zero disk I/O / zero live graph mutation:** Snapshots live strictly in bounded RAM.
//! - **Fail-closed ownership & session isolation:** Every snapshot records `owner_user_id` and
//!   optional constant-time `owner_session_hash` (via [`hash_preview_session_id`]); cross-user
//!   (including super-admin) and cross-session reads/updates/deletes return `None` / `false`.
//! - **Stale-preview resilience (`frame:7fnm3b0owy`):** When a subsequent render fails with a
//!   template error, the store preserves the last successfully rendered HTML (`html`,
//!   `last_good_version`, `last_good_at`) alongside `render_error` so editors keep their scroll
//!   position and visual reference while fixing the issue.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Duration, Utc};
use laravel::context::Context;
use laravel::time::ToSpan as _;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::state::{hash_preview_session_id, is_valid_preview_channel_token};

/// Cache key prefix for shared-cache Live Preview snapshots across web replicas (`T12.12`).
pub const SHARED_PREVIEW_CACHE_PREFIX: &str = "stoke:preview:";

/// Returns `true` when an active Laravel context is configured with a cross-replica shared
/// cache store (`redis` or `database`).
#[must_use]
pub fn is_shared_cache_store() -> bool {
    if Context::current().is_none() {
        return false;
    }
    matches!(
        laravel::config().cache.default.as_str(),
        "redis" | "database"
    )
}

/// Default sliding TTL for an active Control Panel Live Preview session (30 minutes).
pub const DEFAULT_PREVIEW_TTL: Duration = Duration::minutes(30);

/// Maximum number of concurrent Live Preview snapshots retained in memory.
pub const MAX_PREVIEW_SNAPSHOTS: usize = 512;

/// Maximum rendered HTML size accepted into the in-memory preview cache (4 MiB).
pub const MAX_PREVIEW_HTML_BYTES: usize = 4 * 1024 * 1024;

/// Blueprint validation warning or non-blocking diagnostic surfaced alongside Live Preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewWarning {
    /// Dot-separated field path (e.g. `"data.title"`, `"data.blocks.0.heading"`).
    pub field_path: Option<String>,
    /// Machine-readable rule identifier (e.g. `"required"`, `"max_length"`).
    pub rule: String,
    /// Human-readable validation explanation.
    pub message: String,
}

/// Structured template/render error displayed in `frame:7fnm3b0owy` without losing the stale preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewRenderError {
    /// Workspace-relative template path (e.g. `"templates/articles/show.html"`).
    pub template: Option<String>,
    /// 1-based line number reported by MiniJinja, if available.
    pub line: Option<usize>,
    /// Developer-friendly diagnostic message (e.g. `"undefined variable: related_entries"`).
    pub message: String,
    /// RFC 3339 UTC timestamp when the render error occurred.
    pub occurred_at: String,
}

/// Server-verified metadata for another entry referenced during a Live Preview render
/// (via `collection()`, `entry_by_id()`, `entries` relations, or `stoke_entry()`), enabling
/// click-through editing in a Control Panel `SlideoutDrawer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewReferencedEntry {
    pub id: String,
    pub collection: String,
    pub collection_title: String,
    pub blueprint_title: String,
    pub title: String,
    pub site: String,
    pub status: String,
    pub uri: Option<String>,
    pub local_uri: Option<String>,
    pub public_url: Option<String>,
    pub edit_url: String,
    pub json_url: String,
    pub can_edit: bool,
}

/// Immutable snapshot of a single Live Preview session's latest render state.
#[derive(Debug, Clone)]
pub struct PreviewSnapshot {
    /// Dot-free ULID preview session token (`private-cp.preview.{token_id}`).
    pub token_id: String,
    /// Authenticated CP user ID owning this preview session.
    pub owner_user_id: i64,
    /// Optional SHA-256 hash of the CP session ID that minted this preview session.
    pub owner_session_hash: Option<[u8; 32]>,
    /// Owning collection handle (immutable per session to prevent cross-collection hijacking).
    pub collection: String,
    /// Optional entry ID being edited (`None` for brand-new unsaved entries in create mode).
    pub entry_id: Option<String>,
    /// Site handle for this preview session.
    pub site: String,
    /// Computed public URI for the transient entry (e.g. `"/articles/field-types-every-day"`).
    pub uri: Option<String>,
    /// Monotonically increasing snapshot version incremented on every render attempt.
    pub version: u64,
    /// Latest successfully rendered HTML (preserved across subsequent render failures).
    pub html: Option<Arc<String>>,
    /// Snapshot version corresponding to [`Self::html`] (`0` if no render succeeded yet).
    pub last_good_version: u64,
    /// UTC timestamp of the last successful render (`None` if no render succeeded yet).
    pub last_good_at: Option<DateTime<Utc>>,
    /// Last render duration in microseconds.
    pub render_us: u64,
    /// BLAKE3 fingerprint of template + `<head>` stylesheet/script structure for reload decisions.
    pub layout_signature: String,
    /// Non-blocking Blueprint validation diagnostics computed on the transient draft.
    pub warnings: Vec<PreviewWarning>,
    /// Present when the latest render failed (while [`Self::html`] retains the last good render).
    pub render_error: Option<PreviewRenderError>,
    /// Whether the transient draft differs from the persisted on-disk entry.
    pub is_unsaved_overlay: bool,
    /// RBAC-filtered entries referenced during the latest successful render (`collection()`,
    /// `entry_by_id()`, `entries` relations, `stoke_entry()`). Preserved alongside `html` on
    /// subsequent render errors.
    pub referenced_entries: Vec<PreviewReferencedEntry>,
    /// UTC timestamp of the latest render attempt.
    pub updated_at: DateTime<Utc>,
    /// Sliding UTC expiration timestamp.
    pub expires_at: DateTime<Utc>,
}

impl PreviewSnapshot {
    /// Returns `true` when this snapshot belongs to `user_id` and (if session-bound) matches
    /// `session_id` in constant time.
    #[must_use]
    pub fn matches_owner(&self, user_id: i64, session_id: Option<&str>) -> bool {
        if self.owner_user_id != user_id {
            return false;
        }
        if let Some(expected_hash) = self.owner_session_hash {
            let Some(actual_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return false;
            };
            let actual_hash = hash_preview_session_id(actual_sid);
            return bool::from(actual_hash.ct_eq(&expected_hash));
        }
        true
    }

    /// Returns `true` if either a template render error or Blueprint validation warnings exist.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.render_error.is_some() || !self.warnings.is_empty()
    }
}

/// Parameters required to record a successful preview render into [`PreviewStore`].
#[derive(Debug, Clone)]
pub struct RecordPreviewSuccess {
    pub token_id: String,
    pub owner_user_id: i64,
    pub owner_session_hash: Option<[u8; 32]>,
    pub collection: String,
    pub entry_id: Option<String>,
    pub site: String,
    pub uri: Option<String>,
    pub html: String,
    pub render_us: u64,
    pub layout_signature: String,
    pub warnings: Vec<PreviewWarning>,
    pub is_unsaved_overlay: bool,
    pub referenced_entries: Vec<PreviewReferencedEntry>,
    pub ttl: Duration,
}

/// Parameters required to record a failed preview render while preserving the last good HTML.
#[derive(Debug, Clone)]
pub struct RecordPreviewError {
    pub token_id: String,
    pub owner_user_id: i64,
    pub owner_session_hash: Option<[u8; 32]>,
    pub collection: String,
    pub entry_id: Option<String>,
    pub site: String,
    pub uri: Option<String>,
    pub render_us: u64,
    pub warnings: Vec<PreviewWarning>,
    pub render_error: PreviewRenderError,
    pub is_unsaved_overlay: bool,
    pub ttl: Duration,
}

/// Thread-safe, bounded, TTL-evicting in-memory cache of rendered Live Preview snapshots.
#[derive(Debug)]
pub struct PreviewStore {
    max_entries: usize,
    snapshots: RwLock<HashMap<String, PreviewSnapshot>>,
}

impl Default for PreviewStore {
    fn default() -> Self {
        Self::with_capacity(MAX_PREVIEW_SNAPSHOTS)
    }
}

impl PreviewStore {
    /// Creates an empty [`PreviewStore`] with [`MAX_PREVIEW_SNAPSHOTS`] capacity.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty [`PreviewStore`] with an explicit entry cap (min `1`).
    #[must_use]
    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            snapshots: RwLock::new(HashMap::new()),
        }
    }

    /// Stores a newly rendered HTML snapshot, incrementing `version` atomically, pruning expired
    /// records, and enforcing [`Self::max_entries`] by evicting the soonest-expiring record.
    ///
    /// If `input.html` exceeds [`MAX_PREVIEW_HTML_BYTES`], records a render error instead of
    /// buffering unbounded HTML in memory.
    #[must_use]
    pub fn record_success(&self, input: RecordPreviewSuccess, now: DateTime<Utc>) -> PreviewSnapshot {
        if input.html.len() > MAX_PREVIEW_HTML_BYTES {
            return self.record_error(
                RecordPreviewError {
                    token_id: input.token_id,
                    owner_user_id: input.owner_user_id,
                    owner_session_hash: input.owner_session_hash,
                    collection: input.collection,
                    entry_id: input.entry_id,
                    site: input.site,
                    uri: input.uri,
                    render_us: input.render_us,
                    warnings: input.warnings,
                    render_error: PreviewRenderError {
                        template: None,
                        line: None,
                        message: format!(
                            "Rendered preview HTML ({} bytes) exceeded the {MAX_PREVIEW_HTML_BYTES}-byte safety limit.",
                            input.html.len()
                        ),
                        occurred_at: now.to_rfc3339(),
                    },
                    is_unsaved_overlay: input.is_unsaved_overlay,
                    ttl: input.ttl,
                },
                now,
            );
        }

        let mut guard = self
            .snapshots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_and_bound(&mut guard, &input.token_id, self.max_entries, now);

        let next_version = guard
            .get(&input.token_id)
            .map_or(1, |existing| existing.version.saturating_add(1));

        let snapshot = PreviewSnapshot {
            token_id: input.token_id.clone(),
            owner_user_id: input.owner_user_id,
            owner_session_hash: input.owner_session_hash,
            collection: input.collection,
            entry_id: input.entry_id,
            site: input.site,
            uri: input.uri,
            version: next_version,
            html: Some(Arc::new(input.html)),
            last_good_version: next_version,
            last_good_at: Some(now),
            render_us: input.render_us,
            layout_signature: input.layout_signature,
            warnings: input.warnings,
            render_error: None,
            is_unsaved_overlay: input.is_unsaved_overlay,
            referenced_entries: input.referenced_entries,
            updated_at: now,
            expires_at: now + input.ttl,
        };
        guard.insert(input.token_id, snapshot.clone());
        snapshot
    }

    /// Records a template render failure while preserving the last successfully rendered HTML
    /// (if any) so the preview pane remains visible and marked stale (`frame:7fnm3b0owy`).
    #[must_use]
    pub fn record_error(&self, input: RecordPreviewError, now: DateTime<Utc>) -> PreviewSnapshot {
        let mut guard = self
            .snapshots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_and_bound(&mut guard, &input.token_id, self.max_entries, now);

        let existing = guard.get(&input.token_id);
        let next_version = existing.map_or(1, |prev| prev.version.saturating_add(1));
        let prev_html = existing.and_then(|prev| prev.html.clone());
        let prev_good_version = existing.map_or(0, |prev| prev.last_good_version);
        let prev_good_at = existing.and_then(|prev| prev.last_good_at);
        let prev_layout_sig = existing
            .map(|prev| prev.layout_signature.clone())
            .unwrap_or_default();
        let prev_referenced = existing
            .map(|prev| prev.referenced_entries.clone())
            .unwrap_or_default();

        let snapshot = PreviewSnapshot {
            token_id: input.token_id.clone(),
            owner_user_id: input.owner_user_id,
            owner_session_hash: input.owner_session_hash,
            collection: input.collection,
            entry_id: input.entry_id,
            site: input.site,
            uri: input.uri,
            version: next_version,
            html: prev_html,
            last_good_version: prev_good_version,
            last_good_at: prev_good_at,
            render_us: input.render_us,
            layout_signature: prev_layout_sig,
            warnings: input.warnings,
            render_error: Some(input.render_error),
            is_unsaved_overlay: input.is_unsaved_overlay,
            referenced_entries: prev_referenced,
            updated_at: now,
            expires_at: now + input.ttl,
        };
        guard.insert(input.token_id, snapshot.clone());
        snapshot
    }

    /// Looks up a non-expired [`PreviewSnapshot`] strictly owned by `(user_id, session_id)`.
    ///
    /// Fails closed on malformed tokens, expired snapshots, different users, or different sessions.
    #[must_use]
    pub fn get_owned(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<PreviewSnapshot> {
        if !is_valid_preview_channel_token(token_id) {
            return None;
        }
        let guard = self
            .snapshots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(token_id)
            .filter(|snap| snap.expires_at > now && snap.matches_owner(user_id, session_id))
            .cloned()
    }

    /// Removes a snapshot only if it is owned by `(user_id, session_id)`.
    pub fn remove_owned(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> bool {
        if !is_valid_preview_channel_token(token_id) {
            return false;
        }
        let mut guard = self
            .snapshots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, snap| snap.expires_at > now);
        let can_remove = guard
            .get(token_id)
            .is_some_and(|snap| snap.matches_owner(user_id, session_id));
        if can_remove {
            guard.remove(token_id);
        }
        can_remove
    }

    /// Returns the number of currently retained (non-expired) snapshots.
    #[must_use]
    pub fn len(&self) -> usize {
        let now = Utc::now();
        let guard = self
            .snapshots
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.values().filter(|s| s.expires_at > now).count()
    }

    /// Returns `true` when no non-expired snapshots are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Clears all snapshots (test helper).
    pub fn clear(&self) {
        let mut guard = self
            .snapshots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }

    /// Mirrors `snapshot` into the shared `laravel::cache` store (`stoke:preview:{token_id}`)
    /// when `CACHE_STORE` is shared (`redis` or `database`) so another web replica can serve the
    /// Live Preview iframe seamlessly (`T12.12`).
    pub async fn mirror_to_shared_cache(&self, snapshot: &PreviewSnapshot) {
        if !is_shared_cache_store() || !is_valid_preview_channel_token(&snapshot.token_id) {
            return;
        }
        let ttl_secs = (snapshot.expires_at - Utc::now())
            .num_seconds()
            .clamp(1, DEFAULT_PREVIEW_TTL.num_seconds().max(60));
        let key = format!("{SHARED_PREVIEW_CACHE_PREFIX}{}", snapshot.token_id);
        let wire = CachedPreviewSnapshot::from_snapshot(snapshot);
        if let Err(err) = laravel::cache::put(&key, &wire, ttl_secs.seconds()).await {
            tracing::debug!(
                target: "stoke::cp::preview",
                error = %err,
                "failed to mirror preview snapshot to shared cache"
            );
        }
    }

    /// Hydrates a newer snapshot from shared cache into local memory before recording a follow-up
    /// render or error on a sibling replica, preserving strictly monotonic `version` numbers and
    /// `last_good_html` across pods (`T12.12`).
    pub async fn hydrate_from_shared_cache(
        &self,
        token_id: &str,
        owner_user_id: i64,
        owner_session_hash: Option<[u8; 32]>,
        now: DateTime<Utc>,
    ) {
        if !is_shared_cache_store() || !is_valid_preview_channel_token(token_id) {
            return;
        }
        let key = format!("{SHARED_PREVIEW_CACHE_PREFIX}{token_id}");
        let Ok(Some(wire)) = laravel::cache::get::<CachedPreviewSnapshot>(&key).await else {
            return;
        };
        let remote = wire.into_snapshot();
        if remote.expires_at <= now || remote.owner_user_id != owner_user_id {
            return;
        }
        if let Some(expected_hash) = remote.owner_session_hash {
            let Some(actual_hash) = owner_session_hash else {
                return;
            };
            if !bool::from(actual_hash.ct_eq(&expected_hash)) {
                return;
            }
        }
        let mut guard = self
            .snapshots
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_and_bound(&mut guard, token_id, self.max_entries, now);
        let should_update = guard.get(token_id).is_none_or(|cur| {
            remote.version > cur.version
                || (remote.version == cur.version && remote.updated_at > cur.updated_at)
        });
        if should_update {
            guard.insert(token_id.to_owned(), remote);
        }
    }

    /// Looks up a non-expired [`PreviewSnapshot`] owned by `(user_id, session_id)`, transparently
    /// hydrating from `laravel::cache` when `CACHE_STORE` is shared across replicas (`T12.12`).
    ///
    /// Preserves fail-closed `owner_user_id` and constant-time `owner_session_hash` checks on
    /// both local and shared-cache hits, and evicts stale local snapshots if the shared cache
    /// definitively reports the session was revoked (`Ok(None)`).
    pub async fn get_owned_shared(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<PreviewSnapshot> {
        if !is_valid_preview_channel_token(token_id) {
            return None;
        }
        let local = self.get_owned(token_id, user_id, session_id, now);
        if !is_shared_cache_store() {
            return local;
        }

        let key = format!("{SHARED_PREVIEW_CACHE_PREFIX}{token_id}");
        let chosen = match laravel::cache::get::<CachedPreviewSnapshot>(&key).await {
            Ok(Some(wire)) => {
                let snap = wire.into_snapshot();
                if snap.expires_at <= now || !snap.matches_owner(user_id, session_id) {
                    return None;
                }
                match local {
                    Some(l)
                        if l.version > snap.version
                            || (l.version == snap.version && l.updated_at > snap.updated_at) =>
                    {
                        Some(l)
                    }
                    _ => Some(snap),
                }
            }
            Ok(None) => {
                // Shared cache definitively has no entry (expired or revoked on a sibling replica):
                // evict any stale local copy fail-closed.
                if local.is_some() {
                    let _ = self.remove_owned(token_id, user_id, session_id, now);
                }
                return None;
            }
            Err(err) => {
                // Fail closed on shared-cache read errors so a sibling replica's revocation can
                // never be bypassed by stale local RAM.
                tracing::warn!(
                    target: "stoke::cp::preview",
                    error = %err,
                    "failed reading preview snapshot from shared cache; failing closed"
                );
                return None;
            }
        };

        if let Some(ref snap) = chosen {
            let mut guard = self
                .snapshots
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            prune_and_bound(&mut guard, token_id, self.max_entries, now);
            let should_update = guard.get(token_id).is_none_or(|cur| {
                snap.version > cur.version
                    || (snap.version == cur.version && snap.updated_at > cur.updated_at)
            });
            if should_update {
                guard.insert(token_id.to_owned(), snap.clone());
            }
        }

        chosen
    }

    /// Removes a snapshot owned by `(user_id, session_id)` from local memory AND shared cache
    /// (verifying ownership fail-closed BEFORE forgetting the shared cache entry, and propagating
    /// shared-cache forget failures so callers never falsely report revocation success).
    pub async fn remove_owned_shared(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool, laravel::Error> {
        if !is_valid_preview_channel_token(token_id) {
            return Ok(false);
        }
        let removed_local = self.remove_owned(token_id, user_id, session_id, now);
        if !is_shared_cache_store() {
            return Ok(removed_local);
        }

        let key = format!("{SHARED_PREVIEW_CACHE_PREFIX}{token_id}");
        if removed_local {
            laravel::cache::forget(&key).await?;
            return Ok(true);
        }

        let owned_remotely = laravel::cache::get::<CachedPreviewSnapshot>(&key)
            .await?
            .map(CachedPreviewSnapshot::into_snapshot)
            .is_some_and(|snap| snap.expires_at > now && snap.matches_owner(user_id, session_id));
        if owned_remotely {
            laravel::cache::forget(&key).await?;
            return Ok(true);
        }

        Ok(false)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedPreviewSnapshot {
    token_id: String,
    owner_user_id: i64,
    owner_session_hash: Option<[u8; 32]>,
    collection: String,
    entry_id: Option<String>,
    site: String,
    uri: Option<String>,
    version: u64,
    html: Option<String>,
    last_good_version: u64,
    last_good_at: Option<DateTime<Utc>>,
    render_us: u64,
    layout_signature: String,
    warnings: Vec<PreviewWarning>,
    render_error: Option<PreviewRenderError>,
    is_unsaved_overlay: bool,
    referenced_entries: Vec<PreviewReferencedEntry>,
    updated_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

impl CachedPreviewSnapshot {
    fn from_snapshot(snap: &PreviewSnapshot) -> Self {
        Self {
            token_id: snap.token_id.clone(),
            owner_user_id: snap.owner_user_id,
            owner_session_hash: snap.owner_session_hash,
            collection: snap.collection.clone(),
            entry_id: snap.entry_id.clone(),
            site: snap.site.clone(),
            uri: snap.uri.clone(),
            version: snap.version,
            html: snap.html.as_deref().cloned(),
            last_good_version: snap.last_good_version,
            last_good_at: snap.last_good_at,
            render_us: snap.render_us,
            layout_signature: snap.layout_signature.clone(),
            warnings: snap.warnings.clone(),
            render_error: snap.render_error.clone(),
            is_unsaved_overlay: snap.is_unsaved_overlay,
            referenced_entries: snap.referenced_entries.clone(),
            updated_at: snap.updated_at,
            expires_at: snap.expires_at,
        }
    }

    fn into_snapshot(self) -> PreviewSnapshot {
        PreviewSnapshot {
            token_id: self.token_id,
            owner_user_id: self.owner_user_id,
            owner_session_hash: self.owner_session_hash,
            collection: self.collection,
            entry_id: self.entry_id,
            site: self.site,
            uri: self.uri,
            version: self.version,
            html: self.html.map(Arc::new),
            last_good_version: self.last_good_version,
            last_good_at: self.last_good_at,
            render_us: self.render_us,
            layout_signature: self.layout_signature,
            warnings: self.warnings,
            render_error: self.render_error,
            is_unsaved_overlay: self.is_unsaved_overlay,
            referenced_entries: self.referenced_entries,
            updated_at: self.updated_at,
            expires_at: self.expires_at,
        }
    }
}

fn prune_and_bound(
    map: &mut HashMap<String, PreviewSnapshot>,
    incoming_key: &str,
    max_entries: usize,
    now: DateTime<Utc>,
) {
    map.retain(|_, existing| existing.expires_at > now);
    while map.len() >= max_entries && !map.contains_key(incoming_key) {
        let Some(evict_key) = map
            .iter()
            .min_by_key(|(_, item)| item.expires_at)
            .map(|(k, _)| k.clone())
        else {
            break;
        };
        map.remove(&evict_key);
    }
}

/// Computes a deterministic layout signature from the resolved template path and `<head>`
/// stylesheet/script declarations so clients can detect when an iframe needs a full reload vs.
/// `Idiomorph` DOM morph.
#[must_use]
pub fn compute_layout_signature(template: &str, html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let head_slice = match (lower.find("<head"), lower.find("</head>")) {
        (Some(start), Some(end)) if end > start => &html[start..end],
        _ => "",
    };

    let mut hasher = blake3::Hasher::new();
    hasher.update(b"stoke.preview.layout.v1\n");
    hasher.update(template.as_bytes());
    hasher.update(b"\n");

    // Extract `<link` and `<script` tags from `<head>` to fingerprint layout resources without
    // churning on dynamic `<title>` or `<meta name="description">` edits.
    let head_lower = head_slice.to_ascii_lowercase();
    let mut cursor = 0;
    while cursor < head_lower.len() {
        let next_link = head_lower[cursor..].find("<link");
        let next_script = head_lower[cursor..].find("<script");
        let next_pos = match (next_link, next_script) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(rel_start) = next_pos else {
            break;
        };
        let tag_start = cursor + rel_start;
        if head_lower[tag_start..].starts_with("<script") {
            let tag_end = head_lower[tag_start..]
                .find("</script>")
                .map_or(head_slice.len(), |idx| tag_start + idx + "</script>".len());
            hasher.update(&head_slice.as_bytes()[tag_start..tag_end]);
            hasher.update(b"\n");
            cursor = tag_end;
        } else {
            let tag_end = head_lower[tag_start..]
                .find('>')
                .map_or(head_slice.len(), |idx| tag_start + idx + 1);
            let tag_raw = &head_slice[tag_start..tag_end];
            if tag_raw.to_ascii_lowercase().contains("stylesheet") {
                hasher.update(tag_raw.as_bytes());
                hasher.update(b"\n");
            }
            cursor = tag_end;
        }
    }

    hasher.finalize().to_hex()[..16].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_hash(sid: &str) -> Option<[u8; 32]> {
        Some(hash_preview_session_id(sid))
    }

    #[test]
    fn preserves_last_good_html_across_render_errors_and_increments_version() {
        let store = PreviewStore::new();
        let now = Utc::now();

        let ok_snap = store.record_success(
            RecordPreviewSuccess {
                token_id: "01JPREV0000000000000000001".to_owned(),
                owner_user_id: 7,
                owner_session_hash: session_hash("sess-alpha"),
                collection: "articles".to_owned(),
                entry_id: Some("entry-1".to_owned()),
                site: "default".to_owned(),
                uri: Some("/articles/hello".to_owned()),
                html: "<html><body><h1>Draft v1</h1></body></html>".to_owned(),
                render_us: 1200,
                layout_signature: "sig-a".to_owned(),
                warnings: Vec::new(),
                is_unsaved_overlay: true,
                referenced_entries: Vec::new(),
                ttl: DEFAULT_PREVIEW_TTL,
            },
            now,
        );
        assert_eq!(ok_snap.version, 1);
        assert_eq!(ok_snap.last_good_version, 1);
        assert!(ok_snap.render_error.is_none());

        let err_snap = store.record_error(
            RecordPreviewError {
                token_id: "01JPREV0000000000000000001".to_owned(),
                owner_user_id: 7,
                owner_session_hash: session_hash("sess-alpha"),
                collection: "articles".to_owned(),
                entry_id: Some("entry-1".to_owned()),
                site: "default".to_owned(),
                uri: Some("/articles/hello".to_owned()),
                render_us: 450,
                warnings: Vec::new(),
                render_error: PreviewRenderError {
                    template: Some("templates/articles/show.html".to_owned()),
                    line: Some(24),
                    message: "undefined variable: related_entries".to_owned(),
                    occurred_at: (now + Duration::seconds(40)).to_rfc3339(),
                },
                is_unsaved_overlay: true,
                ttl: DEFAULT_PREVIEW_TTL,
            },
            now + Duration::seconds(40),
        );

        assert_eq!(err_snap.version, 2);
        assert_eq!(err_snap.last_good_version, 1);
        assert_eq!(
            err_snap.html.as_deref().map(String::as_str),
            Some("<html><body><h1>Draft v1</h1></body></html>")
        );
        assert!(err_snap.render_error.is_some());
        assert!(err_snap.has_errors());
    }

    #[test]
    fn enforces_fail_closed_owner_session_and_ttl_isolation() {
        let store = PreviewStore::new();
        let now = Utc::now();
        let token = "01JPREV0000000000000000002";

        let _ = store.record_success(
            RecordPreviewSuccess {
                token_id: token.to_owned(),
                owner_user_id: 42,
                owner_session_hash: session_hash("sess-owner"),
                collection: "articles".to_owned(),
                entry_id: None,
                site: "default".to_owned(),
                uri: Some("/articles/draft".to_owned()),
                html: "<p>Secret draft</p>".to_owned(),
                render_us: 500,
                layout_signature: "sig".to_owned(),
                warnings: Vec::new(),
                is_unsaved_overlay: true,
                referenced_entries: Vec::new(),
                ttl: Duration::minutes(5),
            },
            now,
        );

        // Correct user + correct session succeeds.
        assert!(store.get_owned(token, 42, Some("sess-owner"), now).is_some());

        // Different user fails closed.
        assert!(store.get_owned(token, 99, Some("sess-owner"), now).is_none());

        // Same user on a different session fails closed.
        assert!(store.get_owned(token, 42, Some("sess-other"), now).is_none());
        assert!(store.get_owned(token, 42, None, now).is_none());

        // Expired snapshot fails closed.
        assert!(
            store
                .get_owned(token, 42, Some("sess-owner"), now + Duration::minutes(6))
                .is_none()
        );
    }

    #[test]
    fn bounds_capacity_by_evicting_earliest_expiring_snapshot() {
        let store = PreviewStore::with_capacity(2);
        let now = Utc::now();

        for (idx, ttl_secs) in [(1, 60), (2, 300), (3, 180)] {
            let _ = store.record_success(
                RecordPreviewSuccess {
                    token_id: format!("01JPREV000000000000000000{idx}"),
                    owner_user_id: 1,
                    owner_session_hash: None,
                    collection: "articles".to_owned(),
                    entry_id: None,
                    site: "default".to_owned(),
                    uri: None,
                    html: format!("<p>{idx}</p>"),
                    render_us: 100,
                    layout_signature: "sig".to_owned(),
                    warnings: Vec::new(),
                    is_unsaved_overlay: true,
                    referenced_entries: Vec::new(),
                    ttl: Duration::seconds(ttl_secs),
                },
                now,
            );
        }

        assert_eq!(store.len(), 2);
        assert!(store.get_owned("01JPREV0000000000000000001", 1, None, now).is_none());
        assert!(store.get_owned("01JPREV0000000000000000002", 1, None, now).is_some());
        assert!(store.get_owned("01JPREV0000000000000000003", 1, None, now).is_some());
    }

    #[test]
    fn layout_signature_ignores_title_edits_but_detects_stylesheet_or_script_changes() {
        let html_a = r#"<!doctype html><html><head><title>Title A</title><link rel="stylesheet" href="/app.css"></head><body>A</body></html>"#;
        let html_b = r#"<!doctype html><html><head><title>Title B</title><link rel="stylesheet" href="/app.css"></head><body>B</body></html>"#;
        let html_c = r#"<!doctype html><html><head><title>Title B</title><link rel="stylesheet" href="/dark.css"></head><body>B</body></html>"#;

        let sig_a = compute_layout_signature("articles/show.html", html_a);
        let sig_b = compute_layout_signature("articles/show.html", html_b);
        let sig_c = compute_layout_signature("articles/show.html", html_c);
        let sig_d = compute_layout_signature("pages/show.html", html_a);

        assert_eq!(sig_a, sig_b);
        assert_ne!(sig_a, sig_c);
        assert_ne!(sig_a, sig_d);
    }
}
