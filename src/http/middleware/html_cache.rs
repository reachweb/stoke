//! Bounded, tag-indexed static HTML response cache and middleware (`T2.9`).
//!
//! Caches anonymous public `GET` HTML responses keyed by `(site, normalized_uri)` with:
//! - O(affected keys) reverse-tag invalidation (`entry:{id}`, `collection:{handle}`,
//!   `taxonomy:{handle}`, `site:{handle}`, `globals`, `navs`).
//! - Automatic expiry capped at both configured TTL and the earliest upcoming scheduled
//!   `published_at` timestamp so scheduled posts appear on time.
//! - Reactive invalidation via `StoreEvent` broadcast subscription (`spawn_store_invalidation_listener`).
//! - Strict safety invariants: drafts, `?preview_token=...` (and ANY query string), non-`GET`,
//!   non-`200`, non-HTML, `Set-Cookie`, `Cache-Control: no-store|private`, `X-Robots-Tag: noindex`,
//!   `/cp`, `/api`, `/img`, `/sitemap.xml`, `/robots.txt`, and `/rss/*` are NEVER cached.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError, RwLock};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};
use laravel::axum::body::{Body, Bytes, HttpBody as _, to_bytes};
use laravel::axum::http as axum_http;
use laravel::http::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_ENCODING,
    CONTENT_LENGTH, CONTENT_TYPE, ETAG, HeaderName, HeaderValue, SET_COOKIE, VARY,
    X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Method, Middleware, Next, Request, Response, StatusCode};
use laravel::time::ToSpan as _;
use stoke_core::config::CacheConfig;
use stoke_core::store::{ContentGraph, ContentStore, StoreEvent, normalize_uri};
use stoke_templates::{RouteMatch, SiteRouter};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;

use crate::http::handlers::http_utils::{extract_host, if_none_match_matches};
use crate::http::middleware::response_optimization::{
    accept_encoding_headers_allow_gzip, gzip_compress,
};
use crate::services::preview_store::is_shared_cache_store;
use crate::state::AppState;

/// Shared cache key holding the cross-replica static HTML cache invalidation epoch (`T12.12`).
pub const DISTRIBUTED_HTML_CACHE_EPOCH_KEY: &str = "stoke:html_cache:epoch";

/// Default local memoization window before polling [`DISTRIBUTED_HTML_CACHE_EPOCH_KEY`] again.
const DEFAULT_EPOCH_POLL_INTERVAL: StdDuration = StdDuration::from_secs(2);

/// Default maximum number of HTML responses retained in [`StaticHtmlCache`].
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 4096;

/// Default maximum HTML body size eligible for caching (4 MiB).
pub const DEFAULT_MAX_CACHED_BODY_BYTES: usize = 4 * 1024 * 1024;

/// Default total memory cap across all cached HTML bodies (128 MiB).
pub const DEFAULT_MAX_TOTAL_CACHE_BYTES: usize = 128 * 1024 * 1024;

/// Minimum uncompressed body length worth pre-compressing with gzip.
const MIN_PREGZIP_BYTES: usize = 256;

/// Maximum uncompressed body length eligible for pre-compressed gzip caching (2 MiB).
const MAX_PREGZIP_BYTES: usize = 2 * 1024 * 1024;

/// Response extension attached by `public::resolve` carrying pre-computed cache tags so
/// [`StaticHtmlCacheMiddleware`] skips a duplicate `SiteRouter::resolve` on cache misses.
#[derive(Debug, Clone)]
pub(crate) struct ResolvedRouteCacheTags(pub HashSet<String>);

/// Custom response header indicating static HTML cache disposition (`HIT`, `MISS`, `BYPASS`).
pub const HEADER_X_CACHE: HeaderName = HeaderName::from_static("x-cache");

/// HTTP header carrying search engine indexing directives (`X-Robots-Tag`).
const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");

/// Default `Cache-Control` directive for cached public HTML responses carrying `ETag`.
const PUBLIC_HTML_CACHE_CONTROL: &str = "public, max-age=0, must-revalidate";

/// Cache entry key: `(site_handle, normalized_uri)`.
pub type CacheKey = (String, String);

/// Single cached public HTML response stored inside [`StaticHtmlCache`].
#[derive(Debug, Clone)]
pub struct CachedHtmlResponse {
    /// Zero-copy cached HTML payload bytes (eliminates per-hit memcpy and duplicate buffers).
    pub body: Bytes,
    /// Lazily pre-compressed gzip representation (computed at most once per cached entry).
    gzip_body: Arc<OnceLock<Option<Bytes>>>,
    /// Unquoted strong ETag digest (e.g. BLAKE3 hex).
    pub etag: Arc<str>,
    /// Response `Content-Type` header value (e.g. `"text/html; charset=utf-8"`).
    pub content_type: Arc<str>,
    /// UTC timestamp when this response was inserted into the cache.
    pub cached_at: DateTime<Utc>,
    /// UTC timestamp after which this entry must be treated as expired.
    pub expires_at: DateTime<Utc>,
    /// Dependency invalidation tags attached to this entry.
    pub tags: HashSet<String>,
    /// Monotonic sequence number for deterministic oldest-entry eviction.
    seq: u64,
}

impl CachedHtmlResponse {
    /// Constructs a new [`CachedHtmlResponse`].
    #[must_use]
    pub fn new(
        body: Arc<[u8]>,
        etag: Arc<str>,
        content_type: Arc<str>,
        cached_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        tags: HashSet<String>,
    ) -> Self {
        Self {
            body: Bytes::from_owner(body),
            gzip_body: Arc::new(OnceLock::new()),
            etag,
            content_type,
            cached_at,
            expires_at,
            tags,
            seq: 0,
        }
    }

    fn from_bytes(
        body: Bytes,
        etag: Arc<str>,
        content_type: Arc<str>,
        cached_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        tags: HashSet<String>,
    ) -> Self {
        Self {
            body,
            gzip_body: Arc::new(OnceLock::new()),
            etag,
            content_type,
            cached_at,
            expires_at,
            tags,
            seq: 0,
        }
    }

    fn gzip_bytes(&self) -> Option<&Bytes> {
        let len = self.body.len();
        if !(MIN_PREGZIP_BYTES..=MAX_PREGZIP_BYTES).contains(&len) {
            return None;
        }
        self.gzip_body
            .get_or_init(|| {
                gzip_compress(&self.body)
                    .ok()
                    .filter(|gz| gz.len() < self.body.len())
                    .map(Bytes::from)
            })
            .as_ref()
    }

    /// Worst-case RAM reservation for `StaticHtmlCache` accounting: raw `body.len()` plus an
    /// upper-bound allowance for a lazily populated gzip variant (which is strictly `< body.len()`).
    fn accounted_bytes(&self) -> usize {
        let raw = self.body.len();
        if (MIN_PREGZIP_BYTES..=MAX_PREGZIP_BYTES).contains(&raw) {
            raw.saturating_add(raw / 2)
        } else {
            raw
        }
    }

    /// Returns `true` if this entry is still valid at `now`.
    #[must_use]
    pub fn is_fresh_at(&self, now: DateTime<Utc>) -> bool {
        now < self.expires_at
    }
}

#[derive(Debug, Default)]
struct CacheInner {
    entries: HashMap<CacheKey, Arc<CachedHtmlResponse>>,
    tag_index: HashMap<String, HashSet<CacheKey>>,
    total_bytes: usize,
    /// Highest graph generation that performed a global `clear()`.
    cleared_generation: u64,
    /// Monotonic counter incremented on every global `clear()` (including distributed epoch
    /// flushes) so mid-render misses cannot re-insert stale HTML after an epoch clear.
    clear_seq: u64,
    /// Per-tag highest invalidated graph generation (prevents render-vs-invalidation TOCTOU races).
    tag_invalidated_generation: HashMap<String, u64>,
    next_seq: u64,
}

impl CacheInner {
    fn remove_key(&mut self, key: &CacheKey) -> Option<Arc<CachedHtmlResponse>> {
        let removed = self.entries.remove(key)?;
        self.total_bytes = self.total_bytes.saturating_sub(removed.accounted_bytes());
        for tag in &removed.tags {
            if let Some(bucket) = self.tag_index.get_mut(tag) {
                bucket.remove(key);
                if bucket.is_empty() {
                    self.tag_index.remove(tag);
                }
            }
        }
        Some(removed)
    }

    fn prune_expired(&mut self, now: DateTime<Utc>) -> usize {
        let expired_keys: Vec<CacheKey> = self
            .entries
            .iter()
            .filter(|(_, entry)| !entry.is_fresh_at(now))
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired_keys.len();
        for key in expired_keys {
            self.remove_key(&key);
        }
        count
    }
}

type InFlightCacheTx = watch::Sender<Option<Option<Arc<CachedHtmlResponse>>>>;
type InFlightCacheMap = StdMutex<HashMap<CacheKey, InFlightCacheTx>>;

struct HtmlCacheInFlightGuard {
    map: Arc<InFlightCacheMap>,
    key: CacheKey,
    tx: Option<InFlightCacheTx>,
}

impl HtmlCacheInFlightGuard {
    fn complete(mut self, result: Option<Arc<CachedHtmlResponse>>) {
        // Remove the in-flight key BEFORE notifying waiters so no post-invalidation request can
        // subscribe to an already-completing channel and receive an evicted snapshot.
        if let Ok(mut guard) = self.map.lock() {
            guard.remove(&self.key);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(result));
        }
    }
}

impl Drop for HtmlCacheInFlightGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            // Remove the in-flight key BEFORE notifying waiters (preserving the exact same
            // ordering as `complete()` and avoiding evicting a subsequent leader after `complete`).
            if let Ok(mut guard) = self.map.lock() {
                guard.remove(&self.key);
            }
            let _ = tx.send(Some(None));
        }
    }
}

#[derive(Debug, Clone)]
struct DistributedEpochState {
    last_seen_epoch: Option<String>,
    last_checked: Option<Instant>,
    poll_interval: StdDuration,
    poll_in_flight: bool,
}

impl Default for DistributedEpochState {
    fn default() -> Self {
        Self {
            last_seen_epoch: None,
            last_checked: None,
            poll_interval: DEFAULT_EPOCH_POLL_INTERVAL,
            poll_in_flight: false,
        }
    }
}

struct EpochPollGuard {
    state: Arc<StdMutex<DistributedEpochState>>,
}

impl Drop for EpochPollGuard {
    fn drop(&mut self) {
        let mut guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        guard.poll_in_flight = false;
    }
}

/// Thread-safe, bounded, tag-indexed in-memory cache for anonymous public HTML responses.
#[derive(Debug, Clone)]
pub struct StaticHtmlCache {
    enabled: Arc<AtomicBool>,
    ttl: Duration,
    max_entries: usize,
    max_body_bytes: usize,
    max_total_bytes: usize,
    inner: Arc<RwLock<CacheInner>>,
    in_flight: Arc<InFlightCacheMap>,
    epoch_state: Arc<StdMutex<DistributedEpochState>>,
}

impl StaticHtmlCache {
    /// Creates a new [`StaticHtmlCache`] with explicit enable flag and TTL in seconds.
    #[must_use]
    pub fn new(enabled: bool, ttl_seconds: u64) -> Self {
        let clamped_secs = i64::try_from(ttl_seconds).unwrap_or(i64::MAX / 2).max(1);
        Self {
            enabled: Arc::new(AtomicBool::new(enabled)),
            ttl: Duration::seconds(clamped_secs),
            max_entries: DEFAULT_MAX_CACHE_ENTRIES,
            max_body_bytes: DEFAULT_MAX_CACHED_BODY_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_CACHE_BYTES,
            inner: Arc::new(RwLock::new(CacheInner::default())),
            in_flight: Arc::new(StdMutex::new(HashMap::new())),
            epoch_state: Arc::new(StdMutex::new(DistributedEpochState::default())),
        }
    }

    /// Overrides the local memoization window before polling [`DISTRIBUTED_HTML_CACHE_EPOCH_KEY`]
    /// (useful for deterministic cross-replica tests).
    #[must_use]
    pub fn with_distributed_epoch_poll_interval(self, poll_interval: StdDuration) -> Self {
        if let Ok(mut guard) = self.epoch_state.lock() {
            guard.poll_interval = poll_interval;
        }
        self
    }

    /// Publishes a fresh opaque invalidation token to [`DISTRIBUTED_HTML_CACHE_EPOCH_KEY`] in
    /// shared `laravel::cache` (refreshing the 30-day TTL on every write) so sibling web replicas
    /// flush stale local HTML cache entries without stalling after TTL expiry or Redis restarts (`T12.12`).
    pub async fn bump_distributed_epoch(&self) {
        if !is_shared_cache_store() {
            return;
        }
        let next_token = ulid::Ulid::generate().to_string();
        match laravel::cache::put(DISTRIBUTED_HTML_CACHE_EPOCH_KEY, &next_token, 30.days()).await {
            Ok(()) => {
                let mut guard = self
                    .epoch_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.last_seen_epoch = Some(next_token);
                guard.last_checked = Some(Instant::now());
            }
            Err(err) => {
                tracing::debug!(
                    target: "stoke::html_cache",
                    error = %err,
                    "failed to bump distributed HTML cache invalidation epoch"
                );
            }
        }
    }

    /// Checks [`DISTRIBUTED_HTML_CACHE_EPOCH_KEY`] (throttled locally by `poll_interval` and
    /// guarded by a single-flight flag to prevent thundering herds) and clears this replica's
    /// local HTML cache whenever another replica updated the epoch token or the key disappeared
    /// after a cache flush / Redis restart. Returns `true` if a local flush occurred.
    pub async fn sync_distributed_epoch(&self) -> bool {
        if !is_shared_cache_store() {
            return false;
        }
        {
            let mut guard = self
                .epoch_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.poll_in_flight
                || guard
                    .last_checked
                    .is_some_and(|checked| checked.elapsed() < guard.poll_interval)
            {
                return false;
            }
            guard.poll_in_flight = true;
        }
        let _poll_guard = EpochPollGuard {
            state: Arc::clone(&self.epoch_state),
        };

        let remote_res = laravel::cache::get::<String>(DISTRIBUTED_HTML_CACHE_EPOCH_KEY).await;

        let should_clear = {
            let mut guard = self
                .epoch_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.last_checked = Some(Instant::now());
            match remote_res {
                Ok(Some(remote_token)) => {
                    let changed = guard.last_seen_epoch.as_deref() != Some(remote_token.as_str());
                    if changed {
                        guard.last_seen_epoch = Some(remote_token);
                    }
                    changed
                }
                Ok(None) => {
                    // Key vanished after TTL expiry, `cache:clear`, or Redis restart: flush once
                    // if we had previously synced an epoch, and reset local marker cleanly.
                    guard.last_seen_epoch.take().is_some()
                }
                Err(_) => false,
            }
        };

        if should_clear {
            let cleared = self.clear();
            tracing::debug!(
                target: "stoke::html_cache",
                cleared,
                "flushed local StaticHtmlCache after distributed invalidation epoch changed"
            );
            return true;
        }

        false
    }

    /// Returns the monotonic global clear sequence number for anti-TOCTOU insert validation.
    #[must_use]
    pub fn clear_seq(&self) -> u64 {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clear_seq
    }

    /// Creates a [`StaticHtmlCache`] configured from [`CacheConfig`].
    #[must_use]
    pub fn from_config(config: &CacheConfig) -> Self {
        Self::new(config.enabled, config.ttl_seconds)
    }

    /// Overrides the maximum number of cached responses (clamped to at least 1).
    #[must_use]
    pub fn with_capacity(mut self, max_entries: usize) -> Self {
        self.max_entries = max_entries.max(1);
        self
    }

    /// Overrides the maximum response body size in bytes eligible for caching.
    #[must_use]
    pub fn with_max_body_bytes(mut self, max_body_bytes: usize) -> Self {
        self.max_body_bytes = max_body_bytes;
        self
    }

    /// Returns whether caching is currently enabled.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Dynamically toggles cache enablement (primarily for runtime toggles and tests).
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// Returns the configured maximum TTL for cached responses.
    #[must_use]
    pub const fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Returns the maximum cached response body size in bytes.
    #[must_use]
    pub const fn max_body_bytes(&self) -> usize {
        self.max_body_bytes
    }

    /// Returns the current number of entries stored in the cache.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    /// Returns `true` when the cache holds zero entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Looks up a fresh cached response for `(site, uri)` at `Utc::now()`.
    #[must_use]
    pub fn get(&self, site: &str, uri: &str) -> Option<CachedHtmlResponse> {
        self.get_at(site, uri, Utc::now())
    }

    /// Looks up a fresh cached response for `(site, uri)` at explicit timestamp `now`.
    #[must_use]
    pub fn get_at(&self, site: &str, uri: &str, now: DateTime<Utc>) -> Option<CachedHtmlResponse> {
        self.get_arc_at(site, uri, now)
            .map(|arc| (*arc).clone())
    }

    /// Zero-clone hot-path lookup returning `Arc<CachedHtmlResponse>` without cloning `tags` or body.
    #[must_use]
    pub fn get_arc_at(
        &self,
        site: &str,
        uri: &str,
        now: DateTime<Utc>,
    ) -> Option<Arc<CachedHtmlResponse>> {
        let key = (site.to_owned(), normalize_uri(uri));
        let guard = self.inner.read().unwrap_or_else(PoisonError::into_inner);
        guard
            .entries
            .get(&key)
            .filter(|entry| entry.is_fresh_at(now))
            .cloned()
    }

    /// Inserts or replaces a cached HTML response, maintaining the reverse tag index and
    /// bounded capacity (evicting expired entries first, then oldest).
    pub fn insert(
        &self,
        site: impl Into<String>,
        uri: impl Into<String>,
        entry: CachedHtmlResponse,
    ) {
        let _ = self.insert_internal(site.into(), uri.into(), entry, None, None);
    }

    /// Inserts `entry` only if neither a global clear nor any of `entry.tags` has been
    /// invalidated at a graph generation strictly newer than `snapshot_generation`.
    ///
    /// Returns `true` if inserted, or `false` if rejected as stale/oversized/expired.
    pub fn insert_for_generation(
        &self,
        site: impl Into<String>,
        uri: impl Into<String>,
        entry: CachedHtmlResponse,
        snapshot_generation: u64,
    ) -> bool {
        self.insert_internal(site.into(), uri.into(), entry, Some(snapshot_generation), None)
            .is_some()
    }

    fn insert_internal(
        &self,
        site: String,
        uri: String,
        mut entry: CachedHtmlResponse,
        snapshot_generation: Option<u64>,
        expected_clear_seq: Option<u64>,
    ) -> Option<Arc<CachedHtmlResponse>> {
        let now = Utc::now();
        let raw_bytes = entry.body.len();
        let entry_bytes = entry.accounted_bytes();
        if !entry.is_fresh_at(now)
            || raw_bytes > self.max_body_bytes
            || entry_bytes > self.max_total_bytes
        {
            return None;
        }

        let key = (site, normalize_uri(&uri));
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);

        if let Some(seq) = expected_clear_seq
            && guard.clear_seq != seq
        {
            return None;
        }

        if let Some(gen_id) = snapshot_generation {
            if guard.cleared_generation > gen_id {
                return None;
            }
            if entry.tags.iter().any(|tag| {
                guard
                    .tag_invalidated_generation
                    .get(tag)
                    .is_some_and(|&inv_gen| inv_gen > gen_id)
            }) {
                return None;
            }
        }

        // Remove any previous entry and its reverse-tag references for this key.
        let _ = guard.remove_key(&key);

        if guard.entries.len() >= self.max_entries
            || guard.total_bytes.saturating_add(entry_bytes) > self.max_total_bytes
        {
            guard.prune_expired(now);
            while guard.entries.len() >= self.max_entries
                || guard.total_bytes.saturating_add(entry_bytes) > self.max_total_bytes
            {
                let oldest_key = guard
                    .entries
                    .iter()
                    .min_by_key(|(_, item)| (item.cached_at, item.seq))
                    .map(|(k, _)| k.clone());
                match oldest_key {
                    Some(k) => {
                        let _ = guard.remove_key(&k);
                    }
                    None => break,
                }
            }
        }

        guard.next_seq = guard.next_seq.wrapping_add(1);
        entry.seq = guard.next_seq;
        let arc_entry = Arc::new(entry);

        for tag in &arc_entry.tags {
            guard
                .tag_index
                .entry(tag.clone())
                .or_default()
                .insert(key.clone());
        }
        guard.total_bytes = guard.total_bytes.saturating_add(entry_bytes);
        guard.entries.insert(key, Arc::clone(&arc_entry));
        Some(arc_entry)
    }

    /// Invalidates every cached entry carrying `tag` in O(affected keys), returning the
    /// number of evicted entries.
    pub fn invalidate_tag(&self, tag: &str) -> usize {
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let Some(keys) = guard.tag_index.remove(tag) else {
            return 0;
        };

        let mut removed = 0;
        for key in keys {
            if guard.remove_key(&key).is_some() {
                removed += 1;
            }
        }
        removed
    }

    /// Invalidates all entries matching any of `tags`, recording an optional graph generation
    /// watermark so concurrent stale renders cannot re-insert invalidated pages.
    fn invalidate_tags_at_generation<'a, I>(&self, tags: I, generation: Option<u64>) -> usize
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        let mut affected: HashSet<CacheKey> = HashSet::new();
        for tag in tags {
            if let Some(gen_id) = generation {
                // Keep watermark map bounded so high-cardinality entry IDs cannot grow unboundedly.
                if guard.tag_invalidated_generation.len() >= self.max_entries * 4
                    && !guard.tag_invalidated_generation.contains_key(tag)
                {
                    guard.tag_invalidated_generation.clear();
                    guard.cleared_generation = guard.cleared_generation.max(gen_id);
                } else {
                    let slot = guard
                        .tag_invalidated_generation
                        .entry(tag.to_owned())
                        .or_insert(0);
                    *slot = (*slot).max(gen_id);
                }
            }
            if let Some(keys) = guard.tag_index.remove(tag) {
                affected.extend(keys);
            }
        }

        let mut removed = 0;
        for key in affected {
            if guard.remove_key(&key).is_some() {
                removed += 1;
            }
        }
        removed
    }

    /// Invalidates all entries matching any of `tags`, returning the total evicted count.
    pub fn invalidate_tags<'a, I>(&self, tags: I) -> usize
    where
        I: IntoIterator<Item = &'a str>,
    {
        self.invalidate_tags_at_generation(tags, None)
    }

    /// Removes all entries and clears the reverse tag index, returning the count removed.
    pub fn clear(&self) -> usize {
        self.clear_at_generation(None)
    }

    fn clear_at_generation(&self, generation: Option<u64>) -> usize {
        let mut guard = self.inner.write().unwrap_or_else(PoisonError::into_inner);
        guard.clear_seq = guard.clear_seq.wrapping_add(1);
        if let Some(gen_id) = generation {
            guard.cleared_generation = guard.cleared_generation.max(gen_id);
        }
        guard.tag_invalidated_generation.clear();
        let count = guard.entries.len();
        guard.entries.clear();
        guard.tag_index.clear();
        guard.total_bytes = 0;
        count
    }

    /// Applies deterministic tag invalidation for a [`StoreEvent`], returning the count of
    /// evicted cache entries.
    pub fn invalidate_for_event(&self, event: &StoreEvent) -> usize {
        match event {
            StoreEvent::EntryUpserted {
                entry_id,
                collection,
                generation,
                ..
            }
            | StoreEvent::EntryDeleted {
                entry_id,
                collection,
                generation,
                ..
            } => {
                let entry_tag = format!("entry:{entry_id}");
                let collection_tag = format!("collection:{collection}");
                self.invalidate_tags_at_generation(
                    [entry_tag.as_str(), collection_tag.as_str()],
                    Some(*generation),
                )
            }
            StoreEvent::GlobalSaved { generation, .. } => {
                self.invalidate_tags_at_generation(["globals"], Some(*generation))
            }
            StoreEvent::NavigationSaved { generation, .. } => {
                self.invalidate_tags_at_generation(["navs"], Some(*generation))
            }
            StoreEvent::CollectionSaved {
                handle, generation, ..
            } => {
                let collection_tag = format!("collection:{handle}");
                self.invalidate_tags_at_generation(
                    [collection_tag.as_str(), "navs"],
                    Some(*generation),
                )
            }
            StoreEvent::TreeSaved {
                collection,
                generation,
                ..
            } => {
                let collection_tag = format!("collection:{collection}");
                self.invalidate_tags_at_generation(
                    [collection_tag.as_str(), "navs"],
                    Some(*generation),
                )
            }
            // Any page can print a term's title or link to it, and pages aren't tagged by term.
            StoreEvent::TaxonomySaved { generation, .. }
            | StoreEvent::TaxonomyDeleted { generation, .. }
            | StoreEvent::TermSaved { generation, .. }
            | StoreEvent::TermsDeleted { generation, .. }
            | StoreEvent::FormSaved { generation, .. }
            | StoreEvent::FormDeleted { generation, .. }
            | StoreEvent::BlueprintSaved { generation, .. }
            | StoreEvent::GraphReloaded { generation } => {
                self.clear_at_generation(Some(*generation))
            }
        }
    }
}

/// Spawns a coalescing background worker inside the booted Laravel `Context` that bumps
/// [`DISTRIBUTED_HTML_CACHE_EPOCH_KEY`] whenever `rx` is signaled (`stoke serve`).
///
/// Handles mutations from BOTH active HTTP requests AND out-of-context tasks (Streamable HTTP
/// `/mcp`, `ContentWatcher`, detached AI tasks) without calling `context::on_finish_for` on
/// potentially `Unowned`/`Closed` finish slots.
pub fn spawn_distributed_epoch_worker(
    cache: Arc<StaticHtmlCache>,
    mut rx: watch::Receiver<u64>,
) -> tokio::task::JoinHandle<()> {
    laravel::task::spawn(async move {
        while rx.changed().await.is_ok() {
            // Drain any bursts by taking the latest observed value before bumping once.
            let _ = *rx.borrow_and_update();
            cache.bump_distributed_epoch().await;
        }
    })
}

/// Spawns a background Tokio task subscribing to [`ContentStore::subscribe`] and invalidating
/// `cache` in real time on every [`StoreEvent`].
///
/// Clears the entire cache defensively if the broadcast receiver lags (`RecvError::Lagged`).
pub fn spawn_store_invalidation_listener(
    cache: Arc<StaticHtmlCache>,
    store: &ContentStore,
) -> tokio::task::JoinHandle<()> {
    spawn_store_invalidation_listener_with_epoch_tx(cache, store, None)
}

/// Same as [`spawn_store_invalidation_listener`], optionally forwarding distributed epoch bumps
/// to a coalescing `watch::Sender<u64>` owned by [`spawn_distributed_epoch_worker`] (active during
/// `stoke serve` so Streamable HTTP `/mcp` and `ContentWatcher` mutations also invalidate sibling
/// replicas).
///
/// When `epoch_tx` is `None` (standalone CLI/tests), coalesces shared-cache bumps via one-shot
/// `laravel::task::background` tasks (which allocate their own owned finish queue and never panic
/// on `Unowned`/`Closed` contexts or create a `Context -> ContentStore` cycle).
pub fn spawn_store_invalidation_listener_with_epoch_tx(
    cache: Arc<StaticHtmlCache>,
    store: &ContentStore,
    epoch_tx: Option<watch::Sender<u64>>,
) -> tokio::task::JoinHandle<()> {
    let hook_cache = Arc::clone(&cache);
    let bg_bump_pending = Arc::new(AtomicBool::new(false));
    store.register_event_hook(Arc::new(move |_event, _graph| {
        if let Some(ref tx) = epoch_tx {
            tx.send_modify(|seq| *seq = seq.wrapping_add(1));
        } else if is_shared_cache_store()
            && bg_bump_pending
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let cache_for_bg = Arc::clone(&hook_cache);
            let pending_flag = Arc::clone(&bg_bump_pending);
            let _ = laravel::task::background(async move {
                // Reset the coalescing flag BEFORE performing the async put so any mutation that
                // lands while `bump_distributed_epoch` is in flight schedules a follow-up bump.
                pending_flag.store(false, Ordering::Release);
                cache_for_bg.bump_distributed_epoch().await;
                Ok(())
            });
        }
    }));

    let mut rx = store.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let evicted = cache.invalidate_for_event(&event);
                    tracing::debug!(?event, evicted, "static HTML cache invalidated for StoreEvent");
                }
                Err(RecvError::Lagged(skipped)) => {
                    let cleared = cache.clear();
                    tracing::warn!(
                        skipped,
                        cleared,
                        "static HTML cache cleared after broadcast receiver lagged"
                    );
                }
                Err(RecvError::Closed) => break,
            }
        }
    })
}

/// Computes cache invalidation tags for a matched public route.
#[must_use]
pub fn compute_cache_tags(route_match: &RouteMatch, graph: &ContentGraph) -> HashSet<String> {
    let mut tags = HashSet::with_capacity(6);
    tags.insert("globals".to_owned());
    tags.insert("navs".to_owned());
    tags.insert(format!("site:{}", route_match.site().handle));

    match route_match {
        RouteMatch::Entry { entry, .. } => {
            tags.insert(format!("entry:{}", entry.id));
            tags.insert(format!("collection:{}", entry.collection));
        }
        RouteMatch::CollectionArchive { collection, .. } => {
            tags.insert(format!("collection:{}", collection.handle));
        }
        RouteMatch::TaxonomyIndex { taxonomy, .. }
        | RouteMatch::TaxonomyTerm { taxonomy, .. } => {
            tags.insert(format!("taxonomy:{}", taxonomy.handle));
            for col in graph.collections.values() {
                if col.taxonomies.iter().any(|t| t == &taxonomy.handle) {
                    tags.insert(format!("collection:{}", col.handle));
                }
            }
        }
        RouteMatch::Custom { .. } | RouteMatch::NotFound { .. } => {}
    }

    tags
}

/// Returns the earliest upcoming scheduled publication timestamp (`published_at > now`) among
/// all `Published` entries in `graph` in O(log K) via the pre-sorted graph schedule index.
#[must_use]
pub fn next_scheduled_publish_at(
    graph: &ContentGraph,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    graph.next_scheduled_publish_at(now)
}

/// Computes the effective cache expiration timestamp capped at both `now + ttl` and the earliest
/// upcoming scheduled entry publication time.
#[must_use]
pub fn compute_cache_expiry(
    graph: &ContentGraph,
    now: DateTime<Utc>,
    ttl: Duration,
) -> DateTime<Utc> {
    let ttl_expiry = now + ttl;
    next_scheduled_publish_at(graph, now)
        .map_or(ttl_expiry, |scheduled| scheduled.min(ttl_expiry))
}

/// Returns `true` when `path` belongs to a non-HTML or dynamic endpoint that must NEVER be
/// served from or stored in [`StaticHtmlCache`].
#[must_use]
pub fn is_bypass_path(path: &str, cp_prefix: &str) -> bool {
    let cp = cp_prefix.trim_end_matches('/');
    if !cp.is_empty() && (path == cp || path.starts_with(&format!("{cp}/"))) {
        return true;
    }

    path == "/cp"
        || path.starts_with("/cp/")
        || path == "/api"
        || path.starts_with("/api/")
        || path == "/img"
        || path.starts_with("/img/")
        || path == "/forms"
        || path.starts_with("/forms/")
        || path == "/sitemap.xml"
        || path == "/robots.txt"
        || path.starts_with("/rss/")
        || (path.ends_with(".xml") && path.contains("/rss/"))
        || path == "/up"
}

fn is_response_cacheable(response: &Response) -> bool {
    if response.status() != StatusCode::OK {
        return false;
    }

    let headers = response.headers();
    if headers.contains_key(SET_COOKIE) || headers.contains_key(CONTENT_DISPOSITION) {
        return false;
    }

    let is_html = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("text/html"));
    if !is_html {
        return false;
    }

    for val in headers.get_all(CACHE_CONTROL) {
        if let Ok(raw) = val.to_str() {
            let lower = raw.to_ascii_lowercase();
            if lower.contains("no-store") || lower.contains("private") {
                return false;
            }
        }
    }

    for val in headers.get_all(HEADER_X_ROBOTS_TAG) {
        if let Ok(raw) = val.to_str()
            && raw.to_ascii_lowercase().contains("noindex")
        {
            return false;
        }
    }

    true
}

fn extract_unquoted_etag(headers: &laravel::http::HeaderMap) -> Option<String> {
    let raw = headers.get(ETAG)?.to_str().ok()?.trim();
    let stripped = raw
        .strip_prefix("W/")
        .or_else(|| raw.strip_prefix("w/"))
        .unwrap_or(raw)
        .trim();
    let unquoted = stripped
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(stripped);
    (!unquoted.is_empty()).then(|| unquoted.to_owned())
}

fn build_cache_hit_response(request: &Request, cached: &CachedHtmlResponse) -> Response {
    let quoted_etag = format!("\"{}\"", cached.etag);
    let wants_gzip = !request.headers().contains_key(AUTHORIZATION)
        && accept_encoding_headers_allow_gzip(
            request
                .headers()
                .get_all(ACCEPT_ENCODING)
                .iter()
                .filter_map(|v| v.to_str().ok()),
        );
    let gzip_selected = wants_gzip && cached.gzip_bytes().is_some();
    let representation_etag = if gzip_selected {
        format!("W/{quoted_etag}")
    } else {
        quoted_etag.clone()
    };
    let should_vary_encoding = gzip_selected || cached.body.len() >= 256;

    if if_none_match_matches(request, &cached.etag) {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        let headers = resp.headers_mut();
        headers.insert(
            CACHE_CONTROL,
            HeaderValue::from_static(PUBLIC_HTML_CACHE_CONTROL),
        );
        if should_vary_encoding {
            headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
        }
        if let Ok(etag_hdr) = HeaderValue::from_str(&representation_etag) {
            headers.insert(ETAG, etag_hdr);
        }
        headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        headers.insert(HEADER_X_CACHE, HeaderValue::from_static("HIT"));
        return resp;
    }

    let (body, content_len) = if gzip_selected
        && let Some(gz) = cached.gzip_bytes()
    {
        (Body::from(gz.clone()), gz.len())
    } else {
        (Body::from(cached.body.clone()), cached.body.len())
    };

    let mut http_resp = axum_http::Response::new(body);
    *http_resp.status_mut() = StatusCode::OK;
    let headers = http_resp.headers_mut();
    let ct = HeaderValue::from_str(&cached.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("text/html; charset=utf-8"));
    headers.insert(CONTENT_TYPE, ct);
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(PUBLIC_HTML_CACHE_CONTROL),
    );
    if let Ok(len_hdr) = HeaderValue::from_str(&content_len.to_string()) {
        headers.insert(CONTENT_LENGTH, len_hdr);
    }
    if gzip_selected {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if should_vary_encoding {
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    if let Ok(etag_hdr) = HeaderValue::from_str(&representation_etag) {
        headers.insert(ETAG, etag_hdr);
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(HEADER_X_CACHE, HeaderValue::from_static("HIT"));
    Response::from_http(http_resp)
}

#[derive(Clone)]
struct ExplicitCacheDeps {
    cache: Arc<StaticHtmlCache>,
    store: Arc<ContentStore>,
    router: Arc<SiteRouter>,
    templates: Arc<stoke_templates::TemplateEngine>,
    cp_prefix: Arc<str>,
}

/// Laravel Rust HTTP middleware wrapping stateless public routes with [`StaticHtmlCache`].
///
/// Construct via [`StaticHtmlCacheMiddleware::new()`] to resolve [`AppState`] lazily from the
/// Laravel Rust service container, or via [`StaticHtmlCacheMiddleware::with_components`] to bind
/// explicit cache/store/router/template instances directly.
#[derive(Clone, Default)]
pub struct StaticHtmlCacheMiddleware {
    deps: Option<ExplicitCacheDeps>,
}

impl StaticHtmlCacheMiddleware {
    /// Creates a middleware instance that resolves [`AppState`] from the service container.
    #[must_use]
    pub const fn new() -> Self {
        Self { deps: None }
    }

    /// Creates a middleware instance wired to explicit cache, store, router, and template components.
    #[must_use]
    pub fn with_components(
        cache: Arc<StaticHtmlCache>,
        store: Arc<ContentStore>,
        router: Arc<SiteRouter>,
        templates: Arc<stoke_templates::TemplateEngine>,
    ) -> Self {
        let cp_prefix: Arc<str> = Arc::from(store.config().brand.cp_prefix.as_str());
        Self {
            deps: Some(ExplicitCacheDeps {
                cache,
                store,
                router,
                templates,
                cp_prefix,
            }),
        }
    }

    async fn resolve_deps(&self) -> Option<ExplicitCacheDeps> {
        if let Some(deps) = &self.deps {
            return Some(deps.clone());
        }

        let state = laravel::resolve::<AppState>().await.ok()?;
        Some(ExplicitCacheDeps {
            cache: Arc::clone(&state.html_cache),
            store: Arc::clone(&state.content_store),
            router: Arc::clone(&state.site_router),
            templates: Arc::clone(&state.templates),
            cp_prefix: Arc::from(state.config.brand.cp_prefix.as_str()),
        })
    }
}

impl Middleware for StaticHtmlCacheMiddleware {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let Some(deps) = self.resolve_deps().await else {
            return Ok(next.run(request).await);
        };

        if !deps.cache.is_enabled() {
            return Ok(next.run(request).await);
        }

        let method = request.method().clone();
        let has_query = request.uri().query().is_some();
        let path = request.uri().path().to_owned();
        let host = extract_host(&request).to_owned();

        // Strict safety bypass: non-GET, ANY query string (including ?preview_token=...),
        // requests carrying a one-shot signed form flash cookie (`stoke_form_flash=`),
        // or reserved/non-HTML paths NEVER hit or populate the cache.
        let has_form_flash_cookie = crate::services::form_spam::extract_raw_cookie(
            request.headers(),
            crate::services::form_spam::FORM_FLASH_COOKIE_NAME,
        )
        .is_some();
        if method != Method::GET
            || has_query
            || has_form_flash_cookie
            || is_bypass_path(&path, &deps.cp_prefix)
        {
            let mut resp = next.run(request).await;
            resp.headers_mut()
                .insert(HEADER_X_CACHE, HeaderValue::from_static("BYPASS"));
            return Ok(resp);
        }

        let now = Utc::now();
        let _ = deps.cache.sync_distributed_epoch().await;
        let start_clear_seq = deps.cache.clear_seq();
        let start_graph = deps.store.load();
        let (site, normalized_uri) = SiteRouter::resolve_site(&start_graph, &host, &path);

        if let Some(cached) = deps.cache.get_arc_at(&site.handle, &normalized_uri, now) {
            return Ok(build_cache_hit_response(&request, &cached));
        }

        // Per-key singleflight coalescing on cache misses: if another task is already rendering
        // the exact same anonymous `(site, normalized_uri)`, wait for its cacheable result so
        // cold-cache stampedes only render once; non-cacheable/bypass responses fall through
        // independently so private/cookie responses are never shared.
        let cache_key: CacheKey = (site.handle.clone(), normalized_uri.clone());
        let leader_guard = {
            let mut follower_rx = None;
            let mut maybe_guard = None;
            if let Ok(mut map) = deps.cache.in_flight.lock() {
                if let Some(existing_tx) = map.get(&cache_key) {
                    follower_rx = Some(existing_tx.subscribe());
                } else {
                    let (tx, _rx) = watch::channel(None);
                    map.insert(cache_key.clone(), tx.clone());
                    maybe_guard = Some(HtmlCacheInFlightGuard {
                        map: Arc::clone(&deps.cache.in_flight),
                        key: cache_key.clone(),
                        tx: Some(tx),
                    });
                }
            }
            if let Some(mut rx) = follower_rx {
                let waited = rx
                    .wait_for(Option::is_some)
                    .await
                    .ok()
                    .and_then(|val| val.clone().flatten());
                if let Some(cached) = waited
                    && cached.is_fresh_at(Utc::now())
                {
                    return Ok(build_cache_hit_response(&request, &cached));
                }
            }
            maybe_guard
        };

        // Re-check cache after winning/falling through singleflight in case it just populated.
        if let Some(cached) = deps.cache.get_arc_at(&site.handle, &normalized_uri, Utc::now()) {
            if let Some(guard) = leader_guard {
                guard.complete(Some(Arc::clone(&cached)));
            }
            return Ok(build_cache_hit_response(&request, &cached));
        }

        // Cache MISS: invoke downstream handler.
        let mut response = next.run(request).await;

        if !is_response_cacheable(&response) {
            if let Some(guard) = leader_guard {
                guard.complete(None);
            }
            response
                .headers_mut()
                .insert(HEADER_X_CACHE, HeaderValue::from_static("BYPASS"));
            return Ok(response);
        }

        let max_bytes = deps.cache.max_body_bytes();
        let content_len_too_large = response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<usize>().ok())
            .is_some_and(|len| len > max_bytes);

        let size_hint = response.body().size_hint();
        let body_eligible = !content_len_too_large
            && size_hint.lower() <= max_bytes as u64
            && size_hint
                .exact()
                .is_some_and(|exact| exact <= max_bytes as u64);

        if !body_eligible {
            if let Some(guard) = leader_guard {
                guard.complete(None);
            }
            response
                .headers_mut()
                .insert(HEADER_X_CACHE, HeaderValue::from_static("BYPASS"));
            return Ok(response);
        }

        let (mut parts, body) = response.into_http().into_parts();
        let bytes = match to_bytes(body, max_bytes).await {
            Ok(b) => b,
            Err(err) => {
                return Err(std::io::Error::other(format!(
                    "failed to buffer HTML response body for cache: {err}"
                ))
                .into());
            }
        };

        let mut inserted_arc: Option<Arc<CachedHtmlResponse>> = None;
        let end_graph = deps.store.load();
        if end_graph.generation == start_graph.generation && bytes.len() <= max_bytes {
            let etag: Arc<str> = extract_unquoted_etag(&parts.headers)
                .map(Arc::from)
                .unwrap_or_else(|| {
                    let digest = blake3::hash(&bytes).to_hex();
                    Arc::from(digest.as_str())
                });
            let content_type: Arc<str> = parts
                .headers
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .map_or_else(
                    || Arc::from("text/html; charset=utf-8"),
                    Arc::from,
                );

            // Reuse tags attached by `public::resolve` to avoid a duplicate `SiteRouter::resolve`.
            let tags = if let Some(precomputed) = parts.extensions.remove::<ResolvedRouteCacheTags>()
            {
                precomputed.0
            } else {
                let route_match = deps.router.resolve_request_with_engine_at(
                    &end_graph,
                    &host,
                    &path,
                    false,
                    now,
                    &deps.templates,
                );
                compute_cache_tags(&route_match, &end_graph)
            };
            let expires_at = compute_cache_expiry(&end_graph, now, deps.cache.ttl());

            let cached = CachedHtmlResponse::from_bytes(
                bytes.clone(),
                etag,
                content_type,
                now,
                expires_at,
                tags,
            );
            inserted_arc = deps.cache.insert_internal(
                site.handle,
                normalized_uri,
                cached,
                Some(start_graph.generation),
                Some(start_clear_seq),
            );
        }

        if let Some(guard) = leader_guard {
            guard.complete(inserted_arc);
        }

        parts
            .headers
            .insert(HEADER_X_CACHE, HeaderValue::from_static("MISS"));
        Ok(Response::from_http(axum_http::Response::from_parts(
            parts,
            Body::from(bytes),
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_entry(
        body: &str,
        tags: &[&str],
        cached_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> CachedHtmlResponse {
        let digest = blake3::hash(body.as_bytes()).to_hex();
        CachedHtmlResponse::new(
            Arc::from(body.as_bytes()),
            Arc::from(digest.as_str()),
            Arc::from("text/html; charset=utf-8"),
            cached_at,
            expires_at,
            tags.iter().map(|t| (*t).to_owned()).collect(),
        )
    }

    #[test]
    fn reverse_tag_index_invalidates_only_affected_keys_and_cleans_up() {
        let cache = StaticHtmlCache::new(true, 3600);
        let now = Utc::now();
        let exp = now + Duration::seconds(600);

        cache.insert(
            "default",
            "/articles/one",
            make_entry(
                "<h1>One</h1>",
                &["globals", "navs", "site:default", "entry:e1", "collection:articles"],
                now,
                exp,
            ),
        );
        cache.insert(
            "default",
            "/articles/two",
            make_entry(
                "<h1>Two</h1>",
                &["globals", "navs", "site:default", "entry:e2", "collection:articles"],
                now,
                exp,
            ),
        );
        cache.insert(
            "default",
            "/about",
            make_entry(
                "<h1>About</h1>",
                &["globals", "navs", "site:default", "entry:p1", "collection:pages"],
                now,
                exp,
            ),
        );

        assert_eq!(cache.len(), 3);

        // Single entry tag invalidation leaves siblings intact.
        assert_eq!(cache.invalidate_tag("entry:e1"), 1);
        assert!(cache.get_at("default", "/articles/one", now).is_none());
        assert!(cache.get_at("default", "/articles/two", now).is_some());
        assert!(cache.get_at("default", "/about", now).is_some());

        // EntryUpserted invalidates entry + collection, leaving other collections intact.
        let evicted = cache.invalidate_for_event(&StoreEvent::EntryUpserted {
            entry_id: "e2".to_owned(),
            collection: "articles".to_owned(),
            site: "default".to_owned(),
            generation: 2,
        });
        assert_eq!(evicted, 1);
        assert!(cache.get_at("default", "/articles/two", now).is_none());
        assert!(cache.get_at("default", "/about", now).is_some());

        // GlobalSaved invalidates remaining page carrying `"globals"`.
        let evicted = cache.invalidate_for_event(&StoreEvent::GlobalSaved {
            handle: "site".to_owned(),
            site: "default".to_owned(),
            generation: 3,
        });
        assert_eq!(evicted, 1);
        assert!(cache.is_empty());
    }

    #[test]
    fn bounded_capacity_evicts_expired_then_oldest() {
        let cache = StaticHtmlCache::new(true, 600).with_capacity(2);
        let now = Utc::now();

        cache.insert(
            "default",
            "/expired",
            make_entry("expired", &["globals"], now - Duration::seconds(20), now + Duration::seconds(1)),
        );
        cache.insert(
            "default",
            "/oldest",
            make_entry("oldest", &["globals"], now - Duration::seconds(10), now + Duration::seconds(300)),
        );
        // Both fit within capacity 2.
        assert_eq!(cache.len(), 2);

        // Inserting a third entry evicts the oldest (`/expired` has earliest `cached_at`).
        cache.insert(
            "default",
            "/newest",
            make_entry("newest", &["globals"], now, now + Duration::seconds(300)),
        );
        assert_eq!(cache.len(), 2);
        assert!(cache.get_at("default", "/expired", now).is_none());
        assert!(cache.get_at("default", "/oldest", now).is_some());
        assert!(cache.get_at("default", "/newest", now).is_some());
    }

    #[test]
    fn bypass_path_rules_protect_cp_api_img_and_seo_routes() {
        for path in [
            "/cp",
            "/cp/entries",
            "/admin",
            "/admin/users",
            "/api",
            "/api/v1/content/collections/articles",
            "/img/hero/cover.jpg",
            "/sitemap.xml",
            "/robots.txt",
            "/rss/articles.xml",
            "/fr/rss/articles.xml",
            "/up",
        ] {
            assert!(
                is_bypass_path(path, "/admin"),
                "expected {path} to bypass HTML cache"
            );
        }

        for path in ["/", "/articles", "/articles/hello-stoke", "/tags/rust", "/about"] {
            assert!(
                !is_bypass_path(path, "/admin"),
                "expected {path} to be eligible for HTML cache"
            );
        }
    }

    #[test]
    fn store_event_invalidation_handles_navs_collections_trees_blueprints_and_reload() {
        let cache = StaticHtmlCache::new(true, 600);
        let now = Utc::now();
        let exp = now + Duration::seconds(300);

        cache.insert("default", "/a", make_entry("a", &["navs"], now, exp));
        assert_eq!(
            cache.invalidate_for_event(&StoreEvent::NavigationSaved {
                handle: "main".to_owned(),
                site: "default".to_owned(),
                generation: 1,
            }),
            1
        );

        cache.insert("default", "/b", make_entry("b", &["collection:docs"], now, exp));
        assert_eq!(
            cache.invalidate_for_event(&StoreEvent::TreeSaved {
                collection: "docs".to_owned(),
                site: "default".to_owned(),
                generation: 2,
            }),
            1
        );

        cache.insert("default", "/c", make_entry("c", &["site:default"], now, exp));
        assert_eq!(
            cache.invalidate_for_event(&StoreEvent::BlueprintSaved {
                key: "collections/docs/doc".to_owned(),
                generation: 3,
            }),
            1
        );

        cache.insert("default", "/d", make_entry("d", &["site:default"], now, exp));
        assert_eq!(
            cache.invalidate_for_event(&StoreEvent::GraphReloaded { generation: 4 }),
            1
        );
        assert!(cache.is_empty());

        // An article page can print a term's title without being tagged with the taxonomy.
        cache.insert("default", "/e", make_entry("e", &["collection:articles"], now, exp));
        assert_eq!(
            cache.invalidate_for_event(&StoreEvent::TermSaved {
                taxonomy: "tags".to_owned(),
                term_id: "tags:default:rust".to_owned(),
                site: "default".to_owned(),
                generation: 5,
            }),
            1
        );
    }

    #[test]
    fn insert_for_generation_rejects_stale_render_after_concurrent_invalidation() {
        let cache = StaticHtmlCache::new(true, 600);
        let now = Utc::now();
        let exp = now + Duration::seconds(300);

        // Concurrent mutation invalidates `entry:e1` at generation 2 before render from gen 1 inserts.
        cache.invalidate_for_event(&StoreEvent::EntryUpserted {
            entry_id: "e1".to_owned(),
            collection: "articles".to_owned(),
            site: "default".to_owned(),
            generation: 2,
        });

        let stale = make_entry("stale", &["entry:e1", "collection:articles", "globals"], now, exp);
        assert!(
            !cache.insert_for_generation("default", "/articles/e1", stale, 1),
            "stale render from generation 1 must be rejected after generation 2 invalidation"
        );
        assert!(cache.get("default", "/articles/e1").is_none());

        let fresh = make_entry("fresh", &["entry:e1", "collection:articles", "globals"], now, exp);
        assert!(
            cache.insert_for_generation("default", "/articles/e1", fresh, 2),
            "fresh render from generation 2 must be accepted"
        );
        assert!(cache.get("default", "/articles/e1").is_some());
    }

    #[test]
    fn in_flight_guard_drop_after_complete_preserves_subsequent_leader_entry() {
        let map: Arc<InFlightCacheMap> = Arc::new(StdMutex::new(HashMap::new()));
        let key: CacheKey = ("default".to_owned(), "/articles/race".to_owned());

        let (tx1, _rx1) = watch::channel(None);
        map.lock().unwrap().insert(key.clone(), tx1.clone());
        let guard1 = HtmlCacheInFlightGuard {
            map: Arc::clone(&map),
            key: key.clone(),
            tx: Some(tx1),
        };

        // Simulate leader 1 completing, removing `key`, and leader 2 immediately registering `tx2`
        // BEFORE leader 1's guard finishes dropping.
        guard1.complete(None);
        let (tx2, _rx2) = watch::channel(None);
        map.lock().unwrap().insert(key.clone(), tx2);

        assert!(
            map.lock().unwrap().contains_key(&key),
            "leader 2's active in-flight entry must not be removed"
        );

        // Dropping an uncompleted guard must remove the key AND notify waiters with `Some(None)`.
        let (tx3, rx3) = watch::channel(None);
        map.lock().unwrap().insert(key.clone(), tx3.clone());
        {
            let _guard3 = HtmlCacheInFlightGuard {
                map: Arc::clone(&map),
                key: key.clone(),
                tx: Some(tx3),
            };
        }
        assert!(!map.lock().unwrap().contains_key(&key));
        assert!(matches!(*rx3.borrow(), Some(None)));
    }
}
