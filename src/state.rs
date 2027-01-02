use std::collections::HashMap;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, Utc};
use laravel::config::app::Environment;
use laravel::config::{Config, Env};
use sha2::{Digest as _, Sha256};
use stoke_core::config::{ConfigError, MediaConfig, MediaFit, StokeConfig};
use stoke_core::models::Entry;
use stoke_core::search::{NoopSemanticSearch, SearchError, SemanticSearchIndex, SqliteFts5Search};
use stoke_core::store::{ContentStore, StoreError};
use stoke_git::{GitAuthor, GitService, GitSummary};
use stoke_media::{
    DEFAULT_TRANSFORM_QUALITY, ImageTransformer, LocalMediaDisk, MAX_SIDECAR_BYTES, MediaDisk,
    MediaService, OutputFormat, SvgUploadPolicy, TransformParams, parse_sidecar_yaml, preset_url,
    sidecar_path_for, signed_custom_url,
};
use stoke_templates::{
    DefaultTemplateTranslator, ImageTransformRequest, MediaUrlResolver, ResolvedImageMeta,
    SiteRouter, TemplateEngine, TemplateEngineConfig, TemplateTranslator,
    replace_translation_placeholders,
};
use subtle::ConstantTimeEq;
use tokio::sync::OnceCell;

use crate::compat::cloud::{MediaStorageTarget, ResolvedStorageTopology};
use crate::compat::storage::{LaravelStorageDisk, LocalFsDisk, StokeDisk, into_media_disk};
use crate::http::handlers::media::MediaTransformState;
use crate::http::middleware::html_cache::StaticHtmlCache;
use crate::services::form_spam::HmacFormTokenSigner;
use crate::services::form_uploads::FormUploadService;
use crate::services::preview_store::PreviewStore;

/// Maximum number of concurrent transient draft preview overlays retained in memory.
const MAX_PREVIEW_OVERLAYS: usize = 1024;

/// Maximum byte length for an opaque preview channel token ID (kept well below Reverb's
/// `164`-char wire channel cap when prefixed with `private-cp.preview.`).
pub const MAX_PREVIEW_CHANNEL_TOKEN_LEN: usize = 128;

/// Validates that `token_id` is a safe, dot-free preview channel token (`[A-Za-z0-9_-]{1,128}`).
///
/// Rejects dots (which break `laravel-rust`'s dot-segmented channel matching), whitespace,
/// control characters, and empty/oversized strings.
#[must_use]
pub fn is_valid_preview_channel_token(token_id: &str) -> bool {
    !token_id.is_empty()
        && token_id.len() <= MAX_PREVIEW_CHANNEL_TOKEN_LEN
        && token_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Hashes an opaque session identifier with SHA-256 so raw session IDs are never stored
/// in preview overlays or emitted in debug logs.
#[must_use]
pub fn hash_preview_session_id(session_id: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"stoke.preview.session.v1\n");
    hasher.update(session_id.as_bytes());
    hasher.finalize().into()
}

/// Transient in-memory draft preview overlay stored in [`PreviewOverlayStore`].
///
/// Never touches disk or mutates the live `ArcSwap<ContentGraph>` inside [`ContentStore`].
#[derive(Debug, Clone)]
pub struct PreviewOverlay {
    /// Unique dot-free preview session token identifier (typically a 26-char ULID).
    pub token_id: String,
    /// Authenticated Control Panel user ID who minted this preview session, if any.
    ///
    /// Private Reverb channel `cp.preview.{token}` requires `owner_user_id == Some(user.id)` so
    /// no other user can subscribe to another editor's transient draft preview.
    pub owner_user_id: Option<i64>,
    /// Optional SHA-256 digest of the Control Panel session ID that minted this preview token.
    ///
    /// When set, `cp.preview.{token}` authorization also enforces a constant-time match against
    /// the subscribing request's active session ID so tokens cannot be replayed across sessions
    /// or after logout/login session rotation.
    pub owner_session_hash: Option<[u8; 32]>,
    /// Optional collection handle associated with this preview session (for live RBAC re-checks).
    pub collection: Option<String>,
    /// Optional site handle scope (defaults to the overlay entry's site when present).
    pub site: Option<String>,
    /// Optional normalized URI this preview token authorizes.
    pub uri: Option<String>,
    /// Optional transient in-memory [`Entry`] merged into a cloned graph during preview renders.
    pub entry: Option<Arc<Entry>>,
    /// UTC expiration timestamp after which this overlay is invalid.
    pub expires_at: DateTime<Utc>,
}

/// Thread-safe, bounded in-memory registry of transient draft preview overlays.
#[derive(Debug, Default)]
pub struct PreviewOverlayStore {
    overlays: RwLock<HashMap<String, PreviewOverlay>>,
}

impl PreviewOverlayStore {
    /// Creates an empty [`PreviewOverlayStore`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Mints a new dot-free ULID preview session bound to `owner_user_id` (and optionally to the
    /// active CP `owner_session_id`) and stores it until `Utc::now() + ttl`, returning the opaque
    /// `token_id` safe for `private-cp.preview.{token}`.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn mint_cp_session(
        &self,
        owner_user_id: i64,
        owner_session_id: Option<&str>,
        collection: Option<String>,
        site: Option<String>,
        uri: Option<String>,
        entry: Option<Arc<Entry>>,
        ttl: chrono::Duration,
    ) -> String {
        let token_id = ulid::Ulid::generate().to_string();
        let effective_collection =
            collection.or_else(|| entry.as_ref().map(|item| item.collection.clone()));
        let effective_site = site.or_else(|| entry.as_ref().map(|item| item.site.clone()));
        let owner_session_hash = owner_session_id
            .map(str::trim)
            .filter(|sid| !sid.is_empty())
            .map(hash_preview_session_id);
        self.insert(PreviewOverlay {
            token_id: token_id.clone(),
            owner_user_id: Some(owner_user_id),
            owner_session_hash,
            collection: effective_collection,
            site: effective_site,
            uri,
            entry,
            expires_at: Utc::now() + ttl,
        });
        token_id
    }

    /// Inserts or replaces a transient preview overlay, pruning expired records and bounding memory.
    pub fn insert(&self, overlay: PreviewOverlay) {
        let now = Utc::now();
        let mut guard = self
            .overlays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, existing| existing.expires_at > now);
        if guard.len() >= MAX_PREVIEW_OVERLAYS
            && !guard.contains_key(&overlay.token_id)
            && let Some(evict_key) = guard
                .iter()
                .min_by_key(|(_, item)| item.expires_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&evict_key);
        }
        guard.insert(overlay.token_id.clone(), overlay);
    }

    /// Looks up a non-expired [`PreviewOverlay`] by `token_id` at `now`.
    #[must_use]
    pub fn get(&self, token_id: &str, now: DateTime<Utc>) -> Option<PreviewOverlay> {
        let guard = self
            .overlays
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .get(token_id)
            .filter(|overlay| overlay.expires_at > now)
            .cloned()
    }

    /// Looks up a non-expired [`PreviewOverlay`] only if `token_id` is syntactically valid,
    /// explicitly owned by `user_id` (`overlay.owner_user_id == Some(user_id)`), and (when bound
    /// to a session) matches `session_id` in constant time.
    ///
    /// Fails closed on malformed tokens, expired overlays, unowned public preview tokens,
    /// cross-session replay attempts, or overlays owned by any other user.
    #[must_use]
    pub fn authorize_owner(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<PreviewOverlay> {
        if !is_valid_preview_channel_token(token_id) {
            return None;
        }
        self.get(token_id, now).filter(|overlay| {
            if overlay.owner_user_id != Some(user_id) {
                return false;
            }
            if let Some(expected_hash) = overlay.owner_session_hash {
                let Some(actual_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                let actual_hash = hash_preview_session_id(actual_sid);
                return bool::from(actual_hash.ct_eq(&expected_hash));
            }
            true
        })
    }

    /// Removes and returns a stored preview overlay by `token_id`.
    pub fn remove(&self, token_id: &str) -> Option<PreviewOverlay> {
        let mut guard = self
            .overlays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(token_id)
    }

    /// Updates a CP preview session's transient `entry`, `uri`, and sliding `expires_at` only if
    /// `token_id` is owned by `(user_id, session_id)` and not yet expired.
    ///
    /// Keeps `owner_user_id`, `owner_session_hash`, `collection`, and `site` immutable so a
    /// preview token can never be re-scoped across users, sessions, or collections.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn update_cp_session(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        entry: Option<Arc<Entry>>,
        uri: Option<String>,
        ttl: chrono::Duration,
        now: DateTime<Utc>,
    ) -> Option<PreviewOverlay> {
        if !is_valid_preview_channel_token(token_id) {
            return None;
        }
        let mut guard = self
            .overlays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, existing| existing.expires_at > now);

        let overlay = guard.get_mut(token_id)?;
        if overlay.owner_user_id != Some(user_id) {
            return None;
        }
        if let Some(expected_hash) = overlay.owner_session_hash {
            let actual_sid = session_id.map(str::trim).filter(|s| !s.is_empty())?;
            let actual_hash = hash_preview_session_id(actual_sid);
            if !bool::from(actual_hash.ct_eq(&expected_hash)) {
                return None;
            }
        }
        overlay.entry = entry;
        overlay.uri = uri;
        overlay.expires_at = now + ttl;
        Some(overlay.clone())
    }

    /// Mirrors `overlay` to `laravel::cache` (`stoke:preview_overlay:{token_id}`) when a shared
    /// cache store (`redis` or `database`) is configured (`T12.12`).
    pub async fn mirror_to_shared_cache(&self, overlay: &PreviewOverlay) {
        use laravel::time::ToSpan as _;
        if !crate::services::preview_store::is_shared_cache_store()
            || !is_valid_preview_channel_token(&overlay.token_id)
        {
            return;
        }
        let ttl_secs = (overlay.expires_at - Utc::now()).num_seconds().clamp(1, 3600);
        let key = format!("stoke:preview_overlay:{}", overlay.token_id);
        let wire = CachedPreviewOverlay::from_overlay(overlay);
        if let Err(err) = laravel::cache::put(&key, &wire, ttl_secs.seconds()).await {
            tracing::warn!(
                target: "stoke::cp::preview",
                error = %err,
                "failed to mirror preview overlay to shared cache"
            );
        }
    }

    /// Looks up a non-expired [`PreviewOverlay`] by `token_id`, consulting the shared cache
    /// when configured so cross-replica revocations (`Ok(None)`) take effect immediately.
    pub async fn get_shared(&self, token_id: &str, now: DateTime<Utc>) -> Option<PreviewOverlay> {
        if !is_valid_preview_channel_token(token_id) {
            return None;
        }
        if !crate::services::preview_store::is_shared_cache_store() {
            return self.get(token_id, now);
        }
        let key = format!("stoke:preview_overlay:{token_id}");
        match laravel::cache::get::<CachedPreviewOverlay>(&key).await {
            Ok(Some(wire)) => {
                let remote = wire.into_overlay();
                if remote.expires_at <= now {
                    let _ = self.remove(token_id);
                    return None;
                }
                self.insert(remote.clone());
                Some(remote)
            }
            Ok(None) => {
                let _ = self.remove(token_id);
                None
            }
            Err(err) => {
                // Fail closed when shared cache is unavailable so a sibling replica's revocation
                // can never be bypassed by stale local RAM.
                tracing::warn!(
                    target: "stoke::cp::preview",
                    error = %err,
                    "failed reading preview overlay from shared cache; failing closed"
                );
                None
            }
        }
    }

    /// Authorizes `(user_id, session_id)` against local memory or shared cache (`T12.12`),
    /// enforcing constant-time `owner_session_hash` and `owner_user_id` verification fail-closed
    /// and respecting cross-replica revocations (`Ok(None)`).
    pub async fn authorize_owner_shared(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<PreviewOverlay> {
        if !is_valid_preview_channel_token(token_id) {
            return None;
        }
        if !crate::services::preview_store::is_shared_cache_store() {
            return self.authorize_owner(token_id, user_id, session_id, now);
        }
        let key = format!("stoke:preview_overlay:{token_id}");
        match laravel::cache::get::<CachedPreviewOverlay>(&key).await {
            Ok(Some(wire)) => {
                let remote = wire.into_overlay();
                if remote.expires_at <= now || remote.owner_user_id != Some(user_id) {
                    return None;
                }
                if let Some(expected_hash) = remote.owner_session_hash {
                    let actual_sid = session_id.map(str::trim).filter(|s| !s.is_empty())?;
                    let actual_hash = hash_preview_session_id(actual_sid);
                    if !bool::from(actual_hash.ct_eq(&expected_hash)) {
                        return None;
                    }
                }
                self.insert(remote.clone());
                Some(remote)
            }
            Ok(None) => {
                let _ = self.remove_owned(token_id, user_id, session_id, now);
                None
            }
            Err(err) => {
                // Fail closed when shared cache is unavailable so revoked sessions can never be
                // authorized or resurrected via stale local RAM.
                tracing::warn!(
                    target: "stoke::cp::preview",
                    error = %err,
                    "failed authorizing preview overlay from shared cache; failing closed"
                );
                None
            }
        }
    }

    /// Updates a CP preview session in memory (verifying live existence in shared cache first so
    /// concurrent revocations on sibling replicas are never resurrected) and mirrors the updated
    /// overlay back to shared cache.
    #[allow(clippy::too_many_arguments)]
    pub async fn update_cp_session_shared(
        &self,
        token_id: &str,
        user_id: i64,
        session_id: Option<&str>,
        entry: Option<Arc<Entry>>,
        uri: Option<String>,
        ttl: chrono::Duration,
        now: DateTime<Utc>,
    ) -> Option<PreviewOverlay> {
        if crate::services::preview_store::is_shared_cache_store() {
            let _ = self
                .authorize_owner_shared(token_id, user_id, session_id, now)
                .await?;
        } else if self.authorize_owner(token_id, user_id, session_id, now).is_none() {
            return None;
        }
        let updated =
            self.update_cp_session(token_id, user_id, session_id, entry, uri, ttl, now)?;
        self.mirror_to_shared_cache(&updated).await;
        Some(updated)
    }

    /// Removes an owned preview overlay from both local memory and shared cache (verifying
    /// ownership fail-closed BEFORE forgetting shared cache, and propagating shared-cache forget
    /// errors so callers never report false revocation success).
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
        if !crate::services::preview_store::is_shared_cache_store() {
            return Ok(removed_local);
        }
        let key = format!("stoke:preview_overlay:{token_id}");
        if removed_local {
            laravel::cache::forget(&key).await?;
            return Ok(true);
        }
        let owned_remotely = laravel::cache::get::<CachedPreviewOverlay>(&key)
            .await?
            .map(CachedPreviewOverlay::into_overlay)
            .is_some_and(|remote| {
                if remote.expires_at <= now || remote.owner_user_id != Some(user_id) {
                    return false;
                }
                if let Some(expected_hash) = remote.owner_session_hash {
                    let Some(actual_sid) = session_id.map(str::trim).filter(|s| !s.is_empty())
                    else {
                        return false;
                    };
                    let actual_hash = hash_preview_session_id(actual_sid);
                    if !bool::from(actual_hash.ct_eq(&expected_hash)) {
                        return false;
                    }
                }
                true
            });
        if owned_remotely {
            let _ = self.remove(token_id);
            laravel::cache::forget(&key).await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Removes a CP preview session only if owned by `(user_id, session_id)`.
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
            .overlays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.retain(|_, existing| existing.expires_at > now);
        let authorized = guard.get(token_id).is_some_and(|overlay| {
            if overlay.owner_user_id != Some(user_id) {
                return false;
            }
            if let Some(expected_hash) = overlay.owner_session_hash {
                let Some(actual_sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) else {
                    return false;
                };
                let actual_hash = hash_preview_session_id(actual_sid);
                return bool::from(actual_hash.ct_eq(&expected_hash));
            }
            true
        });
        if authorized {
            guard.remove(token_id);
        }
        authorized
    }

    /// Removes all stored preview overlays.
    pub fn clear(&self) {
        let mut guard = self
            .overlays
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
enum CachedFieldValue {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    Date(chrono::NaiveDate),
    DateTime(DateTime<Utc>),
    String(String),
    Aesop(Vec<CachedAesopNode>),
    Replicator(Vec<CachedReplicatorBlock>),
    List(Vec<CachedFieldValue>),
    Map(indexmap::IndexMap<String, CachedFieldValue>),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum CachedAesopNode {
    Prose {
        node: serde_json::Value,
    },
    Set {
        id: String,
        #[serde(rename = "type")]
        block_type: String,
        enabled: bool,
        values: indexmap::IndexMap<String, CachedFieldValue>,
    },
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedReplicatorBlock {
    id: String,
    #[serde(rename = "type")]
    block_type: String,
    enabled: bool,
    values: indexmap::IndexMap<String, CachedFieldValue>,
}

impl CachedFieldValue {
    fn from_value(value: &stoke_core::schema::FieldValue) -> Self {
        use stoke_core::schema::{AesopNode, FieldValue};
        match value {
            FieldValue::Null => Self::Null,
            FieldValue::Bool(b) => Self::Bool(*b),
            FieldValue::Integer(i) => Self::Integer(*i),
            FieldValue::Float(f) => Self::Float(*f),
            FieldValue::Date(d) => Self::Date(*d),
            FieldValue::DateTime(dt) => Self::DateTime(*dt),
            FieldValue::String(s) => Self::String(s.clone()),
            FieldValue::Aesop(nodes) => Self::Aesop(
                nodes
                    .iter()
                    .map(|n| match n {
                        AesopNode::Prose { node } => CachedAesopNode::Prose { node: node.clone() },
                        AesopNode::Set {
                            id,
                            block_type,
                            enabled,
                            values,
                        } => CachedAesopNode::Set {
                            id: id.clone(),
                            block_type: block_type.clone(),
                            enabled: *enabled,
                            values: values
                                .iter()
                                .map(|(k, v)| (k.clone(), Self::from_value(v)))
                                .collect(),
                        },
                    })
                    .collect(),
            ),
            FieldValue::Replicator(blocks) => Self::Replicator(
                blocks
                    .iter()
                    .map(|b| CachedReplicatorBlock {
                        id: b.id.clone(),
                        block_type: b.block_type.clone(),
                        enabled: b.enabled,
                        values: b
                            .values
                            .iter()
                            .map(|(k, v)| (k.clone(), Self::from_value(v)))
                            .collect(),
                    })
                    .collect(),
            ),
            FieldValue::List(items) => Self::List(items.iter().map(Self::from_value).collect()),
            FieldValue::Map(map) => Self::Map(
                map.iter()
                    .map(|(k, v)| (k.clone(), Self::from_value(v)))
                    .collect(),
            ),
        }
    }

    fn into_value(self) -> stoke_core::schema::FieldValue {
        use stoke_core::schema::{AesopNode, FieldValue, ReplicatorBlock};
        match self {
            Self::Null => FieldValue::Null,
            Self::Bool(b) => FieldValue::Bool(b),
            Self::Integer(i) => FieldValue::Integer(i),
            Self::Float(f) => FieldValue::Float(f),
            Self::Date(d) => FieldValue::Date(d),
            Self::DateTime(dt) => FieldValue::DateTime(dt),
            Self::String(s) => FieldValue::String(s),
            Self::Aesop(nodes) => FieldValue::Aesop(
                nodes
                    .into_iter()
                    .map(|n| match n {
                        CachedAesopNode::Prose { node } => AesopNode::Prose { node },
                        CachedAesopNode::Set {
                            id,
                            block_type,
                            enabled,
                            values,
                        } => AesopNode::Set {
                            id,
                            block_type,
                            enabled,
                            values: values
                                .into_iter()
                                .map(|(k, v)| (k, v.into_value()))
                                .collect(),
                        },
                    })
                    .collect(),
            ),
            Self::Replicator(blocks) => FieldValue::Replicator(
                blocks
                    .into_iter()
                    .map(|b| ReplicatorBlock {
                        id: b.id,
                        block_type: b.block_type,
                        enabled: b.enabled,
                        values: b
                            .values
                            .into_iter()
                            .map(|(k, v)| (k, v.into_value()))
                            .collect(),
                    })
                    .collect(),
            ),
            Self::List(items) => {
                FieldValue::List(items.into_iter().map(Self::into_value).collect())
            }
            Self::Map(map) => FieldValue::Map(
                map.into_iter()
                    .map(|(k, v)| (k, v.into_value()))
                    .collect(),
            ),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedEntry {
    id: String,
    collection: String,
    blueprint: String,
    site: String,
    origin_id: Option<String>,
    slug: String,
    uri: Option<String>,
    status: stoke_core::schema::EntryStatus,
    published_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
    updated_by: Option<String>,
    data: indexmap::IndexMap<String, CachedFieldValue>,
    body_markdown: Option<String>,
    source_path: PathBuf,
    content_hash: String,
}

impl CachedEntry {
    fn from_entry(entry: &Entry) -> Self {
        Self {
            id: entry.id.clone(),
            collection: entry.collection.clone(),
            blueprint: entry.blueprint.clone(),
            site: entry.site.clone(),
            origin_id: entry.origin_id.clone(),
            slug: entry.slug.clone(),
            uri: entry.uri.clone(),
            status: entry.status,
            published_at: entry.published_at,
            updated_at: entry.updated_at,
            updated_by: entry.updated_by.clone(),
            data: entry
                .data
                .iter()
                .map(|(k, v)| (k.clone(), CachedFieldValue::from_value(v)))
                .collect(),
            body_markdown: entry.body_markdown.clone(),
            source_path: entry.source_path.clone(),
            content_hash: entry.content_hash.clone(),
        }
    }

    fn into_entry(self) -> Entry {
        Entry {
            id: self.id,
            collection: self.collection,
            blueprint: self.blueprint,
            site: self.site,
            origin_id: self.origin_id,
            slug: self.slug,
            uri: self.uri,
            status: self.status,
            published_at: self.published_at,
            updated_at: self.updated_at,
            updated_by: self.updated_by,
            data: self
                .data
                .into_iter()
                .map(|(k, v)| (k, v.into_value()))
                .collect(),
            body_markdown: self.body_markdown,
            source_path: self.source_path,
            content_hash: self.content_hash,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct CachedPreviewOverlay {
    token_id: String,
    owner_user_id: Option<i64>,
    owner_session_hash: Option<[u8; 32]>,
    collection: Option<String>,
    site: Option<String>,
    uri: Option<String>,
    entry: Option<CachedEntry>,
    expires_at: DateTime<Utc>,
}

impl CachedPreviewOverlay {
    fn from_overlay(overlay: &PreviewOverlay) -> Self {
        Self {
            token_id: overlay.token_id.clone(),
            owner_user_id: overlay.owner_user_id,
            owner_session_hash: overlay.owner_session_hash,
            collection: overlay.collection.clone(),
            site: overlay.site.clone(),
            uri: overlay.uri.clone(),
            entry: overlay.entry.as_deref().map(CachedEntry::from_entry),
            expires_at: overlay.expires_at,
        }
    }

    fn into_overlay(self) -> PreviewOverlay {
        PreviewOverlay {
            token_id: self.token_id,
            owner_user_id: self.owner_user_id,
            owner_session_hash: self.owner_session_hash,
            collection: self.collection,
            site: self.site,
            uri: self.uri,
            entry: self.entry.map(|e| Arc::new(e.into_entry())),
            expires_at: self.expires_at,
        }
    }
}

/// Generation- and time-bounded cached XML response (used per-host for `/sitemap.xml` and
/// per-(site, collection) for `/rss/*.xml`).
#[derive(Debug, Clone)]
pub struct CachedSitemap {
    /// [`stoke_core::store::ContentGraph::generation`] this XML payload was built from.
    pub generation: u64,
    /// UTC timestamp after which this cached entry must be rebuilt (capped at TTL and the
    /// earliest scheduled future `published_at` timestamp).
    pub expires_at: DateTime<Utc>,
    /// Zero-copy rendered XML body.
    pub xml: laravel::axum::body::Bytes,
    /// Lazily pre-compressed gzip payload for `Accept-Encoding: gzip` hits.
    pub gzip_xml: Arc<OnceLock<Option<laravel::axum::body::Bytes>>>,
    /// Unquoted BLAKE3 ETag digest for `If-None-Match` conditional requests.
    pub etag: Arc<str>,
}

/// Cached recursive asset listing + directory list shared by `GET /cp/assets` and `GET /cp/api/search`.
#[derive(Debug, Clone)]
pub struct CachedAssetCatalog {
    pub cached_at: Instant,
    pub epoch: u64,
    pub items: Arc<Vec<stoke_media::AssetItem>>,
    pub dirs: Arc<Vec<String>>,
}

/// Opens a [`ContentStore`] synchronously in a dedicated current-thread Tokio runtime so
/// synchronous `ServiceProvider::register` and unit/integration test constructors never deadlock
/// or panic when already running inside a single-threaded or multi-threaded Tokio runtime.
fn try_open_content_store_sync(
    root_dir: PathBuf,
    config: StokeConfig,
) -> Result<Arc<ContentStore>, StoreError> {
    let handle = std::thread::Builder::new()
        .name("stoke-content-store-init".to_owned())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|source| StoreError::Io {
                    path: root_dir.clone(),
                    source,
                })?;
            rt.block_on(ContentStore::open(root_dir, config))
        })
        .map_err(|source| StoreError::Io {
            path: PathBuf::from("."),
            source,
        })?;

    let store = handle.join().map_err(|_| StoreError::Io {
        path: PathBuf::from("."),
        source: std::io::Error::other("ContentStore initialization thread panicked"),
    })??;

    Ok(Arc::new(store))
}

/// Generates a 256-bit cryptographically random per-process key (used only in local/testing
/// environments when neither `STOKE_MEDIA_SIGNING_KEY` nor `APP_KEY` is configured).
#[must_use]
pub fn generate_ephemeral_signing_key() -> Arc<[u8]> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"stoke-ephemeral-media-signing-key-v1");
    for _ in 0..4 {
        hasher.update(&ulid::Ulid::generate().to_bytes());
    }
    Arc::from(hasher.finalize().as_bytes().as_slice())
}

fn process_ephemeral_signing_key() -> Arc<[u8]> {
    static EPHEMERAL_KEY: OnceLock<Arc<[u8]>> = OnceLock::new();
    Arc::clone(EPHEMERAL_KEY.get_or_init(generate_ephemeral_signing_key))
}

/// Resolves the HMAC-SHA256 signing key from booted Laravel Rust [`Config`] and [`Env`]
/// (after `.env` has been loaded).
///
/// Priority:
/// 1. `STOKE_MEDIA_SIGNING_KEY`
/// 2. `APP_KEY` (`config.app.key`)
/// 3. In `local` or `testing` environments only: a per-process CSPRNG ephemeral key with warning.
/// 4. Outside `local`/`testing`: returns `Err(...)` (fail-closed; never falls back to a static key).
pub fn resolve_media_signing_key_from_config(
    config: &Config,
    env: &Env,
) -> Result<Arc<[u8]>, String> {
    if let Some(val) = env.get::<String>("STOKE_MEDIA_SIGNING_KEY") {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Ok(Arc::from(trimmed.as_bytes()));
        }
    }

    if let Some(key) = config.app.key.as_deref() {
        let trimmed = key.trim();
        if !trimmed.is_empty() {
            return Ok(Arc::from(trimmed.as_bytes()));
        }
    }

    if matches!(config.app.env, Environment::Local | Environment::Testing) {
        tracing::warn!(
            app_env = config.app.env.as_str(),
            "neither STOKE_MEDIA_SIGNING_KEY nor APP_KEY is set; using ephemeral per-process media signing key"
        );
        return Ok(process_ephemeral_signing_key());
    }

    Err(format!(
        "STOKE_MEDIA_SIGNING_KEY or APP_KEY must be configured when APP_ENV={} (refusing to use an ephemeral or fallback media signing key)",
        config.app.env.as_str()
    ))
}

/// Resolves the media signing key directly from process environment variables (used by standalone
/// `AppState::load_from_root` / `AppState::from_config` callers outside `laravel::Application`).
///
/// Outside `cfg!(test)` or `APP_ENV=local|testing`, returns an empty key (`&[]`) so
/// `verify_transform` fails closed rather than ever falling back to a hardcoded public key.
#[must_use]
pub fn resolve_media_signing_key() -> Arc<[u8]> {
    for var in ["STOKE_MEDIA_SIGNING_KEY", "APP_KEY"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Arc::from(trimmed.as_bytes());
            }
        }
    }

    let is_dev_or_test = cfg!(test)
        || std::env::var("APP_ENV")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "local" | "testing"))
            .unwrap_or(false);

    if is_dev_or_test {
        tracing::warn!(
            "neither STOKE_MEDIA_SIGNING_KEY nor APP_KEY is set in process env; using ephemeral per-process media signing key"
        );
        process_ephemeral_signing_key()
    } else {
        tracing::error!(
            "STOKE_MEDIA_SIGNING_KEY and APP_KEY are unset outside local/testing; custom image signing will fail closed (403)"
        );
        Arc::from(&[][..])
    }
}

/// Maximum cached local sidecar entries retained by [`SignedMediaUrlResolver`].
const MAX_LOCAL_SIDECAR_CACHE_ENTRIES: usize = 4_096;

/// Maximum cached remote sidecar entries retained by [`SignedMediaUrlResolver`].
const MAX_REMOTE_SIDECAR_CACHE_ENTRIES: usize = 2_048;

/// TTL for remote (e.g. S3) sidecar metadata cached by [`SignedMediaUrlResolver`].
///
/// Entries are also invalidated immediately on asset upload, metadata edit, or delete via
/// [`AppState::invalidate_media_metadata_cache`].
const REMOTE_SIDECAR_CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
struct LocalSidecarFileFingerprint {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: i64,
}

#[derive(Debug, Clone)]
struct CachedLocalResolvedSidecar {
    path: PathBuf,
    fingerprint: Option<LocalSidecarFileFingerprint>,
    meta: Option<ResolvedImageMeta>,
}

type LocalSidecarCache = Arc<RwLock<HashMap<String, CachedLocalResolvedSidecar>>>;
type RemoteSidecarCache = Arc<RwLock<HashMap<String, (Instant, Option<ResolvedImageMeta>)>>>;

fn stat_local_sidecar_fingerprint(path: &Path) -> Option<LocalSidecarFileFingerprint> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    let (ino, ctime_secs, ctime_nanos) = {
        use std::os::unix::fs::MetadataExt;
        (meta.ino(), meta.ctime(), meta.ctime_nsec())
    };
    Some(LocalSidecarFileFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        ino,
        #[cfg(unix)]
        ctime_secs,
        #[cfg(unix)]
        ctime_nanos,
    })
}

/// Decoupled [`MediaUrlResolver`] implementation bridging `stoke-media` HMAC signing and sidecar
/// metadata lookups into `stoke-templates` without coupling the two crates directly.
///
/// Uses `MediaDisk::local_path` (backed by `laravel::storage::Disk::path` on local/fake disks) as
/// a fingerprint-validated local fast path when `Some(path)`, falling back seamlessly to a
/// bounded, TTL-cached `MediaDisk::get_bytes` lookup for remote object stores such as S3.
#[derive(Clone)]
pub struct SignedMediaUrlResolver {
    disk: Arc<dyn MediaDisk>,
    media_config: Arc<MediaConfig>,
    signing_key: Arc<[u8]>,
    raw_url_prefix: String,
    local_sidecar_cache: LocalSidecarCache,
    remote_sidecar_cache: RemoteSidecarCache,
}

impl std::fmt::Debug for SignedMediaUrlResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignedMediaUrlResolver")
            .field("media_config", &self.media_config)
            .field("signing_key", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl SignedMediaUrlResolver {
    /// Creates a new [`SignedMediaUrlResolver`] backed by a local filesystem `asset_root`.
    #[must_use]
    pub fn new(
        asset_root: impl Into<PathBuf>,
        media_config: Arc<MediaConfig>,
        signing_key: Arc<[u8]>,
    ) -> Self {
        Self::with_disk(
            Arc::new(LocalMediaDisk::new(asset_root)),
            media_config,
            signing_key,
        )
    }

    /// Creates a new [`SignedMediaUrlResolver`] backed by any [`MediaDisk`] (local or S3 via
    /// [`crate::compat::storage::StokeDiskMediaAdapter`]).
    #[must_use]
    pub fn with_disk(
        disk: Arc<dyn MediaDisk>,
        media_config: Arc<MediaConfig>,
        signing_key: Arc<[u8]>,
    ) -> Self {
        Self {
            disk,
            media_config,
            signing_key,
            raw_url_prefix: "/assets".to_owned(),
            local_sidecar_cache: Arc::new(RwLock::new(HashMap::new())),
            remote_sidecar_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Configures the public URL prefix used by [`MediaUrlResolver::resolve_raw_url`]
    /// (e.g., `"/assets"` or an S3 CDN URL prefix).
    #[must_use]
    pub fn with_raw_url_prefix(mut self, prefix: impl Into<String>) -> Self {
        let p = prefix.into();
        if !p.trim().is_empty() {
            self.raw_url_prefix = p.trim().trim_end_matches('/').to_owned();
        }
        self
    }

    /// Invalidates cached local and remote sidecar metadata for a single normalized `asset_path`,
    /// or clears both caches when `asset_path` is `None`.
    pub fn invalidate_sidecar_cache(&self, asset_path: Option<&str>) {
        let normalized = asset_path.and_then(sanitize_asset_rel_path);
        if let Ok(mut guard) = self.local_sidecar_cache.write() {
            match normalized.as_deref() {
                Some(clean) => {
                    guard.remove(clean);
                }
                None => guard.clear(),
            }
        }
        if let Ok(mut guard) = self.remote_sidecar_cache.write() {
            match normalized.as_deref() {
                Some(clean) => {
                    guard.remove(clean);
                }
                None => guard.clear(),
            }
        }
    }
}

impl MediaUrlResolver for SignedMediaUrlResolver {
    fn resolve_url(&self, asset_path: &str, request: &ImageTransformRequest) -> String {
        let Some(clean_path) = sanitize_asset_rel_path(asset_path) else {
            return String::new();
        };

        let has_overrides = request.width.is_some()
            || request.height.is_some()
            || request.fit.is_some()
            || request.format.is_some()
            || request.quality.is_some()
            || request.focal_point.is_some();

        if let Some(preset) = request.preset.as_deref()
            && is_safe_preset_name(preset)
            && preset != "custom"
            && !has_overrides
        {
            return preset_url(preset, &clean_path);
        }

        let base_preset = request
            .preset
            .as_deref()
            .filter(|name| *name != "custom")
            .and_then(|name| self.media_config.presets.get(name));

        let (raw_w, raw_h) = match (request.width, request.height) {
            (Some(w), Some(h)) => (Some(w), Some(h)),
            (Some(w), None) => {
                // When overriding only width on a fixed-aspect preset, scale height proportionally
                // rather than inheriting the raw preset height (which would distort aspect ratio).
                let scaled_h = base_preset.and_then(|p| match (p.width, p.height) {
                    (Some(pw), Some(ph)) if pw > 0 && ph > 0 => Some(scale_dim(w, ph, pw)),
                    _ => None,
                });
                (Some(w), scaled_h)
            }
            (None, Some(h)) => {
                let scaled_w = base_preset.and_then(|p| match (p.width, p.height) {
                    (Some(pw), Some(ph)) if pw > 0 && ph > 0 => Some(scale_dim(h, pw, ph)),
                    _ => None,
                });
                (scaled_w, Some(h))
            }
            (None, None) => (
                base_preset.and_then(|p| p.width),
                base_preset.and_then(|p| p.height),
            ),
        };

        let w = raw_w
            .filter(|&v| v > 0)
            .map(|v| v.min(self.media_config.max_width.max(1)));
        let h = raw_h
            .filter(|&v| v > 0)
            .map(|v| v.min(self.media_config.max_height.max(1)));

        let fit = request
            .fit
            .as_deref()
            .and_then(parse_media_fit)
            .unwrap_or_else(|| base_preset.map_or(MediaFit::Cover, |p| p.fit));

        let fm = request
            .format
            .as_deref()
            .and_then(|s| OutputFormat::from_str(s).ok())
            .or_else(|| {
                base_preset
                    .and_then(|p| p.format.as_deref())
                    .and_then(|s| OutputFormat::from_str(s).ok())
            })
            .unwrap_or(OutputFormat::Webp);

        let q = request
            .quality
            .unwrap_or_else(|| base_preset.map_or(DEFAULT_TRANSFORM_QUALITY, |p| p.quality))
            .clamp(1, 100);

        let focal = request.focal_point.filter(|&[fx, fy]| {
            fx.is_finite()
                && fy.is_finite()
                && (0.0..=1.0).contains(&fx)
                && (0.0..=1.0).contains(&fy)
        });

        let params = TransformParams {
            w,
            h,
            fit,
            fm,
            q,
            focal,
        };

        signed_custom_url(&self.signing_key, &clean_path, &params)
    }

    fn resolve_raw_url(&self, asset_path: &str) -> String {
        stoke_templates::filters::resolve_raw_asset_url_with_prefix(
            asset_path,
            &self.raw_url_prefix,
        )
    }

    fn resolve_metadata(&self, asset_path: &str) -> Option<ResolvedImageMeta> {
        let stripped = {
            let trimmed = asset_path.trim();
            let prefix_with_slash = format!("{}/", self.raw_url_prefix.trim_end_matches('/'));
            if prefix_with_slash != "/" {
                trimmed
                    .strip_prefix(prefix_with_slash.as_str())
                    .unwrap_or(trimmed)
            } else {
                trimmed
            }
        };
        let clean = sanitize_asset_rel_path(stripped)?;
        let sidecar_rel = sidecar_path_for(&clean).ok()?;

        // Prefer `Disk::path()` as a fingerprint-validated local fast path when `Some(path)`,
        // falling back to cached `MediaDisk::get_bytes` for remote object stores (S3 / Laravel Cloud).
        if let Some(local_path) = self.disk.local_path(&sidecar_rel) {
            let current_fp = stat_local_sidecar_fingerprint(&local_path);
            if let Ok(guard) = self.local_sidecar_cache.read()
                && let Some(cached) = guard.get(&clean)
                && cached.path == local_path
                && cached.fingerprint == current_fp
            {
                return cached.meta.clone();
            }

            let resolved = if current_fp.is_some() {
                read_bounded_local_file(&local_path, MAX_SIDECAR_BYTES)
                    .and_then(|buf| parse_resolved_sidecar(&buf))
            } else {
                None
            };

            if let Ok(mut guard) = self.local_sidecar_cache.write() {
                if guard.len() >= MAX_LOCAL_SIDECAR_CACHE_ENTRIES {
                    guard.clear();
                }
                guard.insert(
                    clean,
                    CachedLocalResolvedSidecar {
                        path: local_path,
                        fingerprint: current_fp,
                        meta: resolved.clone(),
                    },
                );
            }
            return resolved;
        }

        let now = Instant::now();
        if let Ok(guard) = self.remote_sidecar_cache.read()
            && let Some((cached_at, cached_meta)) = guard.get(&clean)
            && now.saturating_duration_since(*cached_at) < REMOTE_SIDECAR_CACHE_TTL
        {
            return cached_meta.clone();
        }

        let resolved =
            match read_disk_bytes_sync(&self.disk, &sidecar_rel, MAX_SIDECAR_BYTES as u64) {
                Ok(Some(buf)) => parse_resolved_sidecar(&buf),
                Ok(None) => None,
                Err(err) => {
                    tracing::warn!(
                        asset_path = %clean,
                        sidecar_path = %sidecar_rel,
                        error = %err,
                        "failed to read remote media sidecar metadata"
                    );
                    // Do not cache transient storage errors.
                    return None;
                }
            };

        if let Ok(mut guard) = self.remote_sidecar_cache.write() {
            if guard.len() >= MAX_REMOTE_SIDECAR_CACHE_ENTRIES {
                guard.retain(|_, (ts, _)| {
                    now.saturating_duration_since(*ts) < REMOTE_SIDECAR_CACHE_TTL
                });
                if guard.len() >= MAX_REMOTE_SIDECAR_CACHE_ENTRIES {
                    guard.clear();
                }
            }
            guard.insert(clean, (now, resolved.clone()));
        }

        resolved
    }

    fn preset_dimensions(&self, preset: &str) -> Option<(Option<u32>, Option<u32>)> {
        self.media_config
            .presets
            .get(preset)
            .map(|p| (p.width, p.height))
    }

    fn max_avif_pixels(&self) -> u64 {
        self.media_config
            .max_avif_pixels
            .clamp(1, stoke_core::config::HARD_MAX_AVIF_PIXELS)
    }
}

fn parse_resolved_sidecar(buf: &[u8]) -> Option<ResolvedImageMeta> {
    let raw_yaml = std::str::from_utf8(buf).ok()?;
    let asset_meta = parse_sidecar_yaml(raw_yaml).ok()?;
    Some(ResolvedImageMeta {
        width: asset_meta.width,
        height: asset_meta.height,
        alt: asset_meta.alt_text().map(str::to_owned),
        alt_by_site: asset_meta.alt_by_site().cloned(),
        focal_point: Some(asset_meta.focal_point),
        mime_type: Some(asset_meta.mime),
    })
}

fn read_bounded_local_file(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    // Read bounded bytes directly from the open file handle (closes metadata-to-read TOCTOU).
    let file = File::open(path).ok()?;
    let meta_fs = file.metadata().ok()?;
    if !meta_fs.is_file() || meta_fs.len() > max_bytes as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity(usize::try_from(meta_fs.len()).unwrap_or(0).min(max_bytes));
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    (buf.len() <= max_bytes).then_some(buf)
}

fn read_disk_bytes_sync(
    disk: &Arc<dyn MediaDisk>,
    rel_path: &str,
    max_bytes: u64,
) -> Result<Option<Vec<u8>>, String> {
    let disk = Arc::clone(disk);
    let path = rel_path.to_owned();
    let ctx = laravel::context::Context::current();

    let run_in_ctx = move || async move {
        match ctx {
            Some(c) => c.scope(disk.get_bytes(&path, max_bytes)).await,
            None => disk.get_bytes(&path, max_bytes).await,
        }
    };

    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| handle.block_on(run_in_ctx()))
                .map_err(|err| err.to_string())
        }
        _ => {
            let join = std::thread::Builder::new()
                .name("stoke-media-sidecar-read".to_owned())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|err| format!("failed to build sidecar read runtime: {err}"))?;
                    rt.block_on(run_in_ctx()).map_err(|err| err.to_string())
                })
                .map_err(|err| format!("failed to spawn sidecar read thread: {err}"))?;
            join.join()
                .map_err(|_| "sidecar read thread panicked".to_owned())?
        }
    }
}

fn scale_dim(primary: u32, numerator: u32, denominator: u32) -> u32 {
    if denominator == 0 {
        return primary.max(1);
    }
    let scaled = (f64::from(primary) * f64::from(numerator)) / f64::from(denominator);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    {
        scaled.round().clamp(1.0, f64::from(u32::MAX)) as u32
    }
}

fn sanitize_asset_rel_path(raw: &str) -> Option<String> {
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
    (!segments.is_empty()).then(|| segments.join("/"))
}

fn is_safe_preset_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn parse_media_fit(raw: &str) -> Option<MediaFit> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cover" => Some(MediaFit::Cover),
        "contain" | "scale" => Some(MediaFit::Contain),
        "crop" => Some(MediaFit::Crop),
        "inside" => Some(MediaFit::Inside),
        _ => None,
    }
}

/// Maximum byte size accepted when reading `<root_dir>/lang/<locale>.json` out-of-context.
const MAX_LANG_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Maximum cached locale catalogs retained by [`LaravelTemplateTranslator`].
const MAX_CACHED_LANG_LOCALES: usize = 64;

/// Short TTL avoiding repeated `SafePath::resolve` / `stat` / `read_dir` syscalls per template
/// render (including negative caching when `lang/` or `<locale>.json` does not exist).
const LANG_CACHE_TTL: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
enum OutOfContextLangEntry {
    Simple(String),
    Plural(HashMap<String, String>),
}

#[derive(Debug, Clone)]
struct CachedLangDirIndex {
    checked_at: Instant,
    dir_mtime: Option<SystemTime>,
    /// Case-insensitive, separator-normalized locale stem (`pt_br`) -> actual filename (`pt_BR.json`).
    /// `None` when `lang/` does not exist (negative-cached for `LANG_CACHE_TTL`).
    normalized_files: Option<Arc<HashMap<String, String>>>,
    /// Exact `<stem>.json` filenames present in `lang/` so exact casing wins when both exist.
    exact_files: Option<Arc<std::collections::HashSet<String>>>,
}

#[derive(Debug, Clone)]
struct CachedLangCatalog {
    checked_at: Instant,
    mtime: Option<SystemTime>,
    entries: Option<Arc<HashMap<String, OutOfContextLangEntry>>>,
}

/// Bridges `stoke-templates`'s context-free [`TemplateTranslator`] trait to `laravel::lang`
/// whenever a booted [`laravel::context::Context`] is active, honoring any per-render site
/// `locale` via an RAII restore guard (so `stoke build --static`, Split-Screen Live Preview, and
/// HTTP MCP previews render in the target site's locale without mutating surrounding CP/request
/// locale state).
///
/// When [`laravel::context::Context::current()`] is `None` (e.g., spawned Streamable HTTP MCP
/// `render_route_preview` / `check_broken_links` tasks or standalone `stoke mcp` stdio), reads
/// `<root_dir>/lang/<locale>.json` read-only with short-TTL + mtime-checked caching (including
/// negative caching and case-insensitive locale stem matching) and zero shared `Context`
/// mutation before falling back to [`DefaultTemplateTranslator`].
#[derive(Debug, Clone)]
pub struct LaravelTemplateTranslator {
    root_dir: Option<Arc<PathBuf>>,
    lang_dir_cache: Arc<RwLock<Option<CachedLangDirIndex>>>,
    lang_cache: Arc<RwLock<HashMap<String, CachedLangCatalog>>>,
}

impl Default for LaravelTemplateTranslator {
    fn default() -> Self {
        Self {
            root_dir: None,
            lang_dir_cache: Arc::new(RwLock::new(None)),
            lang_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl LaravelTemplateTranslator {
    /// Creates a [`LaravelTemplateTranslator`] anchored at workspace `root_dir` so out-of-context
    /// renders still resolve `<root_dir>/lang/<locale>.json` translations accurately.
    #[must_use]
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: Some(Arc::new(root_dir.into())),
            lang_dir_cache: Arc::new(RwLock::new(None)),
            lang_cache: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn lookup_out_of_context(
        &self,
        locale: Option<&str>,
        key: &str,
    ) -> Option<OutOfContextLangEntry> {
        let root_dir = self.root_dir.as_deref()?;
        let raw_locale = locale.map(str::trim).filter(|s| !s.is_empty())?;
        for candidate in candidate_locale_tags(raw_locale) {
            if let Some(catalog) = self.load_locale_catalog(root_dir, &candidate)
                && let Some(entry) = catalog.get(key)
            {
                return Some(entry.clone());
            }
        }
        None
    }

    fn resolve_lang_filename(&self, root_dir: &Path, locale_tag: &str) -> Option<String> {
        let now = Instant::now();
        let exact_name = format!("{locale_tag}.json");
        let normalized_key = normalize_locale_stem(locale_tag);

        if let Ok(guard) = self.lang_dir_cache.read()
            && let Some(ref cached) = *guard
            && now.saturating_duration_since(cached.checked_at) < LANG_CACHE_TTL
        {
            if cached
                .exact_files
                .as_ref()
                .is_some_and(|set| set.contains(&exact_name))
            {
                return Some(exact_name);
            }
            return cached
                .normalized_files
                .as_ref()
                .and_then(|map| map.get(&normalized_key).cloned());
        }

        let Ok(safe_lang_dir) = stoke_core::fs::SafePath::resolve(root_dir, "lang") else {
            if let Ok(mut guard) = self.lang_dir_cache.write() {
                *guard = Some(CachedLangDirIndex {
                    checked_at: now,
                    dir_mtime: None,
                    normalized_files: None,
                    exact_files: None,
                });
            }
            return None;
        };
        let lang_dir = safe_lang_dir.as_path();
        let dir_mtime = std::fs::metadata(lang_dir)
            .ok()
            .filter(|m| m.is_dir())
            .and_then(|m| m.modified().ok());

        let Some(current_dir_mtime) = dir_mtime else {
            if let Ok(mut guard) = self.lang_dir_cache.write() {
                *guard = Some(CachedLangDirIndex {
                    checked_at: now,
                    dir_mtime: None,
                    normalized_files: None,
                    exact_files: None,
                });
            }
            return None;
        };

        // If `lang/` mtime is unchanged since the last scan, refresh TTL without re-reading dir.
        if let Ok(mut guard) = self.lang_dir_cache.write()
            && let Some(ref mut cached) = *guard
            && cached.dir_mtime == Some(current_dir_mtime)
            && cached.normalized_files.is_some()
        {
            cached.checked_at = now;
            if cached
                .exact_files
                .as_ref()
                .is_some_and(|set| set.contains(&exact_name))
            {
                return Some(exact_name);
            }
            return cached
                .normalized_files
                .as_ref()
                .and_then(|map| map.get(&normalized_key).cloned());
        }

        let mut filenames: Vec<String> = Vec::new();
        if let Ok(entries) = std::fs::read_dir(lang_dir) {
            for entry in entries.flatten() {
                let Ok(file_name) = entry.file_name().into_string() else {
                    continue;
                };
                if let Some(stem) = file_name.strip_suffix(".json")
                    && is_safe_locale_tag(stem)
                {
                    filenames.push(file_name);
                }
            }
        }
        filenames.sort();

        let mut normalized_map = HashMap::with_capacity(filenames.len());
        let mut exact_set = std::collections::HashSet::with_capacity(filenames.len());
        for file_name in filenames {
            if let Some(stem) = file_name.strip_suffix(".json") {
                normalized_map
                    .entry(normalize_locale_stem(stem))
                    .or_insert_with(|| file_name.clone());
            }
            exact_set.insert(file_name);
        }

        let matched = if exact_set.contains(&exact_name) {
            Some(exact_name)
        } else {
            normalized_map.get(&normalized_key).cloned()
        };

        if let Ok(mut guard) = self.lang_dir_cache.write() {
            *guard = Some(CachedLangDirIndex {
                checked_at: now,
                dir_mtime: Some(current_dir_mtime),
                normalized_files: Some(Arc::new(normalized_map)),
                exact_files: Some(Arc::new(exact_set)),
            });
        }

        matched
    }

    fn load_locale_catalog(
        &self,
        root_dir: &Path,
        locale_tag: &str,
    ) -> Option<Arc<HashMap<String, OutOfContextLangEntry>>> {
        if !is_safe_locale_tag(locale_tag) {
            return None;
        }

        // Check short-TTL cache BEFORE any `SafePath::resolve` or `std::fs::metadata` syscall,
        // including negative cache entries when `lang/` or `<locale>.json` is absent.
        let now = Instant::now();
        let cache_key = normalize_locale_stem(locale_tag);
        if let Ok(guard) = self.lang_cache.read()
            && let Some(cached) = guard.get(&cache_key)
            && now.saturating_duration_since(cached.checked_at) < LANG_CACHE_TTL
        {
            return cached.entries.clone();
        }

        let Some(file_name) = self.resolve_lang_filename(root_dir, locale_tag) else {
            self.store_lang_cache_entry(cache_key, now, None, None);
            return None;
        };

        let safe_path =
            match stoke_core::fs::SafePath::resolve(root_dir, &format!("lang/{file_name}")) {
                Ok(p) => p,
                Err(_) => {
                    self.store_lang_cache_entry(cache_key, now, None, None);
                    return None;
                }
            };
        let current_mtime = std::fs::metadata(safe_path.as_path())
            .ok()
            .filter(|m| m.is_file())
            .and_then(|m| m.modified().ok());

        // If TTL elapsed but file mtime is unchanged, refresh TTL without re-reading JSON.
        if let Ok(mut guard) = self.lang_cache.write()
            && let Some(cached) = guard.get_mut(&cache_key)
            && cached.mtime == current_mtime
        {
            cached.checked_at = now;
            return cached.entries.clone();
        }

        let parsed = current_mtime.and_then(|_| {
            let bytes = read_bounded_local_file(safe_path.as_path(), MAX_LANG_JSON_BYTES)?;
            parse_lang_json_catalog(&bytes).map(Arc::new)
        });

        self.store_lang_cache_entry(cache_key, now, current_mtime, parsed.clone());
        parsed
    }

    fn store_lang_cache_entry(
        &self,
        cache_key: String,
        checked_at: Instant,
        mtime: Option<SystemTime>,
        entries: Option<Arc<HashMap<String, OutOfContextLangEntry>>>,
    ) {
        if let Ok(mut guard) = self.lang_cache.write() {
            if guard.len() >= MAX_CACHED_LANG_LOCALES && !guard.contains_key(&cache_key) {
                guard.clear();
            }
            guard.insert(
                cache_key,
                CachedLangCatalog {
                    checked_at,
                    mtime,
                    entries,
                },
            );
        }
    }
}

fn normalize_locale_stem(tag: &str) -> String {
    tag.replace('-', "_").to_ascii_lowercase()
}

fn is_safe_locale_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 32
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn is_traditional_chinese_subtags(subtags: &[String]) -> bool {
    subtags.first().map(String::as_str) == Some("zh")
        && subtags
            .iter()
            .skip(1)
            .any(|tag| matches!(tag.as_str(), "hant" | "tw" | "hk" | "mo"))
}

fn candidate_locale_tags(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen_norm = Vec::new();
    let mut push_unique = |candidate: String| {
        if is_safe_locale_tag(&candidate) {
            let norm = normalize_locale_stem(&candidate);
            if !seen_norm.iter().any(|existing| existing == &norm) {
                seen_norm.push(norm);
                out.push(candidate);
            }
        }
    };

    push_unique(raw.to_owned());

    // Match `laravel-rust v0.6.0`'s CLDR parent-locale rules for Traditional Chinese:
    // `zh_TW`, `zh_HK`, `zh_MO`, and `zh_Hant_*` fall back to `zh_Hant`, never to Simplified
    // Chinese `zh`.
    let subtags: Vec<String> = raw
        .split(['-', '_'])
        .filter(|part| !part.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    if is_traditional_chinese_subtags(&subtags) {
        push_unique("zh_Hant".to_owned());
        return out;
    }

    // Strip trailing subtags step-by-step (e.g. `zh-Hans-CN` -> `zh-Hans` -> `zh`, `pt-br` -> `pt`).
    let mut current = raw;
    while let Some(idx) = current.rfind(['-', '_']) {
        current = &current[..idx];
        if current.is_empty() {
            break;
        }
        push_unique(current.to_owned());
    }
    out
}

fn parse_lang_json_catalog(bytes: &[u8]) -> Option<HashMap<String, OutOfContextLangEntry>> {
    let raw: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let obj = raw.as_object()?;
    let mut catalog = HashMap::with_capacity(obj.len());
    for (key, value) in obj {
        match value {
            serde_json::Value::String(s) if !s.is_empty() => {
                catalog.insert(key.clone(), OutOfContextLangEntry::Simple(s.clone()));
            }
            serde_json::Value::Object(map) => {
                let mut forms = HashMap::with_capacity(map.len());
                for (form_key, form_val) in map {
                    if let Some(s) = form_val.as_str()
                        && !s.is_empty()
                    {
                        forms.insert(form_key.clone(), s.to_owned());
                    }
                }
                if !forms.is_empty() {
                    catalog.insert(key.clone(), OutOfContextLangEntry::Plural(forms));
                }
            }
            _ => {}
        }
    }
    Some(catalog)
}

fn select_plural_form<'a>(
    locale: Option<&str>,
    count: &str,
    forms: &'a HashMap<String, String>,
) -> Option<&'a str> {
    let trimmed = count.trim();
    if let Some(exact) = forms.get(&format!("={trimmed}")) {
        return Some(exact.as_str());
    }

    let parsed_int = trimmed.parse::<i64>().ok();
    let parsed_f64 = trimmed.parse::<f64>().ok().filter(|v| v.is_finite());
    if parsed_int.is_none()
        && let Some(val) = parsed_f64
        && val.fract() == 0.0
    {
        #[allow(clippy::cast_possible_truncation)]
        let int_approx = val as i64;
        if let Some(exact) = forms.get(&format!("={int_approx}")) {
            return Some(exact.as_str());
        }
    }

    let subtags: Vec<String> = locale
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|l| {
            l.split(['-', '_'])
                .filter(|part| !part.is_empty())
                .map(str::to_ascii_lowercase)
                .collect()
        })
        .unwrap_or_default();
    let primary_lang = subtags.first().map(String::as_str).unwrap_or("en");
    let is_pt_pt = primary_lang == "pt" && subtags.iter().skip(1).any(|tag| tag == "pt");

    let category = match (primary_lang, parsed_int) {
        ("ja" | "zh" | "ko" | "vi" | "th" | "id" | "ms" | "tr", _) => "other",
        ("fr", Some(n)) if n == 0 || n == 1 => "one",
        ("pt", Some(n)) if is_pt_pt => {
            if n == 1 {
                "one"
            } else {
                "other"
            }
        }
        ("pt", Some(n)) if n == 0 || n == 1 => "one",
        ("pt", _) => "other",
        ("cs" | "sk", Some(n)) => {
            let abs = n.unsigned_abs();
            if abs == 1 {
                "one"
            } else if (2..=4).contains(&abs) {
                "few"
            } else {
                "other"
            }
        }
        ("cs" | "sk", None) if parsed_f64.is_some() => "many",
        ("ar", Some(n)) => {
            let abs = n.unsigned_abs();
            let mod100 = abs % 100;
            if abs == 0 {
                "zero"
            } else if abs == 1 {
                "one"
            } else if abs == 2 {
                "two"
            } else if (3..=10).contains(&mod100) {
                "few"
            } else if (11..=99).contains(&mod100) {
                "many"
            } else {
                "other"
            }
        }
        ("ru" | "uk" | "sr" | "hr" | "bs", Some(n)) => {
            let abs = n.unsigned_abs();
            let mod10 = abs % 10;
            let mod100 = abs % 100;
            if mod10 == 1 && mod100 != 11 {
                "one"
            } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
                "few"
            } else {
                "many"
            }
        }
        ("pl", Some(n)) => {
            let abs = n.unsigned_abs();
            let mod10 = abs % 10;
            let mod100 = abs % 100;
            if abs == 1 {
                "one"
            } else if (2..=4).contains(&mod10) && !(12..=14).contains(&mod100) {
                "few"
            } else {
                "many"
            }
        }
        (_, Some(1)) => "one",
        (_, Some(0)) if forms.contains_key("zero") => "zero",
        _ => "other",
    };

    forms
        .get(category)
        .or_else(|| forms.get("other"))
        .map(String::as_str)
}

struct ScopedLocaleGuard {
    previous: Option<String>,
}

impl ScopedLocaleGuard {
    fn enter(target: Option<&str>) -> Self {
        let Some(target) = target.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self { previous: None };
        };
        let current = laravel::lang::locale();
        if current == target {
            return Self { previous: None };
        }
        laravel::lang::set_locale(target);
        Self {
            previous: Some(current),
        }
    }
}

impl Drop for ScopedLocaleGuard {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            laravel::lang::set_locale(previous);
        }
    }
}

impl TemplateTranslator for LaravelTemplateTranslator {
    fn translate(&self, locale: Option<&str>, text: &str, args: &[(&str, String)]) -> String {
        if laravel::context::Context::current().is_none() {
            if let Some(entry) = self.lookup_out_of_context(locale, text) {
                match entry {
                    OutOfContextLangEntry::Simple(translated) => {
                        return replace_translation_placeholders(&translated, args);
                    }
                    OutOfContextLangEntry::Plural(forms) => {
                        if let Some(other) = forms.get("other") {
                            return replace_translation_placeholders(other, args);
                        }
                    }
                }
            }
            return DefaultTemplateTranslator.translate(locale, text, args);
        }
        let _locale_guard = ScopedLocaleGuard::enter(locale);
        let translated = laravel::lang::get!(text);
        replace_translation_placeholders(&translated, args)
    }

    fn choice(
        &self,
        locale: Option<&str>,
        count: &str,
        singular: &str,
        plural: &str,
        args: &[(&str, String)],
    ) -> String {
        if laravel::context::Context::current().is_none() {
            let entry = self
                .lookup_out_of_context(locale, plural)
                .or_else(|| self.lookup_out_of_context(locale, singular));
            if let Some(found) = entry {
                let template = match &found {
                    OutOfContextLangEntry::Simple(s) => Some(s.as_str()),
                    OutOfContextLangEntry::Plural(forms) => {
                        select_plural_form(locale, count, forms)
                    }
                };
                if let Some(tpl) = template {
                    let mut all_args = Vec::with_capacity(args.len() + 1);
                    all_args.extend_from_slice(args);
                    all_args.push(("count", count.to_owned()));
                    return replace_translation_placeholders(tpl, &all_args);
                }
            }
            return DefaultTemplateTranslator.choice(locale, count, singular, plural, args);
        }

        let _locale_guard = ScopedLocaleGuard::enter(locale);
        let has_count_override = args
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("count"));

        if !has_count_override {
            // `count` is a raw MiniJinja number string, so it never contains `:placeholder`.
            let chosen = laravel::lang::choice!(count, singular, plural);
            return replace_translation_placeholders(&chosen, args);
        }

        // Preserve `:count` / `:Count` / `:COUNT` tokens across `laravel::lang::choice!` so a
        // single pass of `replace_translation_placeholders` applies caller-supplied `count` /
        // `Count` / `COUNT` overrides with exact-case precedence and zero double-expansion.
        let sentinel = unique_count_sentinel(singular, plural, args);
        let chosen = laravel::lang::choice!(count, singular, plural, count = sentinel);
        let restored_template = restore_count_placeholders(&chosen, &sentinel);

        let mut all_args = Vec::with_capacity(args.len() + 1);
        all_args.extend_from_slice(args);
        all_args.push(("count", count.to_owned()));
        replace_translation_placeholders(&restored_template, &all_args)
    }
}

fn unique_count_sentinel(singular: &str, plural: &str, args: &[(&str, String)]) -> String {
    let mut index = 0usize;
    loop {
        let candidate = format!("s7k_cnt_4d9f1b2e_{index}");
        let collides = singular.to_ascii_lowercase().contains(&candidate)
            || plural.to_ascii_lowercase().contains(&candidate)
            || args
                .iter()
                .any(|(_, val)| val.to_ascii_lowercase().contains(&candidate));
        if !collides {
            return candidate;
        }
        index += 1;
    }
}

fn restore_count_placeholders(rendered: &str, sentinel: &str) -> String {
    let mut cap = sentinel.to_owned();
    if let Some(first) = cap.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    let upper = sentinel.to_ascii_uppercase();
    rendered
        .replace(sentinel, ":count")
        .replace(&cap, ":Count")
        .replace(&upper, ":COUNT")
}

/// Shared CMS application state registered in the Laravel Rust service container.
///
/// Handlers extract this via `laravel::container::Inject<AppState>` (or resolve it
/// programmatically via `laravel::resolve::<AppState>()`).
#[derive(Debug, Clone)]
pub struct AppState {
    /// Root path of the Stoke workspace/content repository.
    pub root_dir: Arc<PathBuf>,
    /// Loaded and validated CMS configuration (loaded once at boot).
    pub config: Arc<StokeConfig>,
    /// Brand name synced from `config.brand.name`.
    pub brand_name: Arc<str>,
    /// Lock-free in-memory flat-file content store (`ArcSwap<ContentGraph>`).
    pub content_store: Arc<ContentStore>,
    /// Multi-site URI pattern router for stateless public delivery.
    pub site_router: Arc<SiteRouter>,
    /// In-memory transient draft preview overlay registry (zero disk writes).
    pub preview_store: Arc<PreviewOverlayStore>,
    /// Bounded TTL-evicting rendered snapshot cache for Split-Screen Live Preview (`T5.2`).
    pub live_preview_store: Arc<PreviewStore>,
    /// Asset storage and sidecar metadata service.
    pub media_service: Arc<MediaService>,
    /// On-the-fly responsive image transform & BLAKE3 disk cache pipeline.
    pub image_transformer: Arc<ImageTransformer>,
    /// Stateless `/img/{preset}/{*path}` HTTP handler state (transformer + HMAC key).
    pub media_transform_state: MediaTransformState,
    /// Media URL & sidecar metadata resolver shared with [`TemplateEngine`] (supports remote
    /// sidecar cache invalidation on asset mutations).
    media_resolver: Arc<SignedMediaUrlResolver>,
    /// CMS-owned MiniJinja template engine wired with [`SignedMediaUrlResolver`].
    pub templates: Arc<TemplateEngine>,
    /// Generation- and host-keyed in-memory cache for `/sitemap.xml` responses.
    pub sitemap_cache: Arc<RwLock<HashMap<String, CachedSitemap>>>,
    /// Generation- and schedule-aware in-memory cache for `/rss/*.xml` responses.
    pub rss_cache: Arc<RwLock<HashMap<(String, String), CachedSitemap>>>,
    /// Tag-indexed in-memory static HTML response cache for anonymous public pages.
    pub html_cache: Arc<StaticHtmlCache>,
    /// Pure-Rust `gix` read + hardened `git` CLI write service for flat-file content (`T5.6`).
    pub git_service: Arc<GitService>,
    /// Short-TTL cached Git sidebar summary so every CP navigation stays sub-millisecond.
    git_summary_cache: Arc<RwLock<Option<(Instant, GitSummary)>>>,
    /// Monotonic invalidation epoch preventing stale in-flight git refreshes from overwriting
    /// a concurrent `invalidate_git_summary_cache()` call.
    git_summary_epoch: Arc<AtomicU64>,
    /// Singleflight lock coalescing concurrent cold `git_summary_cached()` refreshes.
    git_summary_refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// Cached recursive asset count for CP sidebar & settings (invalidated on asset mutations).
    assets_count_cache: Arc<RwLock<Option<(Instant, usize)>>>,
    /// Cached recursive asset catalog + folder list shared across CP Asset Manager & Global Search.
    asset_catalog_cache: Arc<RwLock<Option<CachedAssetCatalog>>>,
    /// Monotonic invalidation epoch preventing in-flight directory scans from writing stale counts.
    assets_count_epoch: Arc<AtomicU64>,
    /// Bounded on-disk metadata-fingerprinted BLAKE3 ETag cache for local media files so repeat
    /// `GET`, `HEAD`, `304`, and `Range` requests avoid re-reading or re-hashing unchanged files.
    asset_etag_cache: Arc<RwLock<HashMap<PathBuf, (AssetFileFingerprint, String)>>>,
    /// Optional fallback `laravel::context::Context` cell shared with [`LaravelStorageDisk`] so
    /// S3-backed media operations succeed inside spawned tasks (e.g. `rmcp::LocalSessionManager`).
    storage_fallback_context: Arc<OnceLock<laravel::context::Context>>,
    /// Optional pinned `laravel::context::Context` cell for isolated CLI `--path <DIR>` commands
    /// targeting a different workspace's remote buckets (overrides ambient `Context::current()`).
    storage_pinned_context: Arc<OnceLock<laravel::context::Context>>,
    /// Lazily initialized, auto-synced SQLite FTS5 search index backing `/cp/api/search`.
    search_index: Arc<OnceCell<Arc<SqliteFts5Search>>>,
    /// Validated trusted proxy / forwarded-header settings resolved from `.env` + environment.
    trusted_proxies: Arc<TrustedProxySettings>,
    /// Unified boot-time storage topology (`LaravelCloudDisk`, `S3Disk`, or `LocalFsDisk`).
    pub storage_topology: Arc<ResolvedStorageTopology>,
    /// Private & ephemeral visitor form-upload storage service (`T12.3`/`T12.4`).
    pub form_uploads: Arc<FormUploadService>,
    /// Pre-resolved `STOKE_GIT_WEBHOOK_SECRET` (avoiding blocking `.env` disk reads on HTTP requests).
    git_webhook_secret: Arc<Option<String>>,
    /// Async mutex serializing inbound GitHub content-sync webhooks & boot refreshes.
    webhook_sync_lock: Arc<tokio::sync::Mutex<()>>,
    /// Per-replica local-disk commit tip map (`(repo_lower, branch) -> tip_sha`) updated strictly
    /// after THIS replica's disk + `ContentStore` sync completes (never stored in cluster-shared
    /// cache so multi-replica pods and restarted containers cannot split-brain or skip commits).
    webhook_last_synced_tips: Arc<RwLock<HashMap<(String, String), String>>>,
}

/// Lightweight on-disk metadata fingerprint used to cache BLAKE3 ETags for local media files
/// without re-reading or re-hashing unchanged files on `HEAD`, `304`, or repeat `GET`/`Range`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AssetFileFingerprint {
    pub len: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub ctime_secs: i64,
    pub ctime_nanos: u32,
    pub ino: u64,
}

impl AssetFileFingerprint {
    #[must_use]
    pub fn from_metadata(meta: &std::fs::Metadata) -> Self {
        let (mtime_secs, mtime_nanos) = meta
            .modified()
            .ok()
            .map(system_time_to_pair)
            .unwrap_or((0, 0));
        #[cfg(unix)]
        let (ctime_secs, ctime_nanos, ino) = {
            use std::os::unix::fs::MetadataExt as _;
            (
                meta.ctime(),
                meta.ctime_nsec().clamp(0, 999_999_999) as u32,
                meta.ino(),
            )
        };
        #[cfg(not(unix))]
        let (ctime_secs, ctime_nanos, ino) = (0, 0, 0);
        Self {
            len: meta.len(),
            mtime_secs,
            mtime_nanos,
            ctime_secs,
            ctime_nanos,
            ino,
        }
    }
}

fn system_time_to_pair(t: std::time::SystemTime) -> (i64, u32) {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
        Err(err) => {
            let d = err.duration();
            (-(d.as_secs() as i64), d.subsec_nanos())
        }
    }
}

const MAX_ASSET_ETAG_CACHE_ENTRIES: usize = 2048;

/// Resolved `STOKE_TRUSTED_PROXIES` and `STOKE_TRUSTED_FORWARDED_HEADERS` configuration shared
/// between `laravel-rust`'s `TrustProxies` middleware and Stoke's outer trailing-slash layer.
#[derive(Debug, Clone, Default)]
pub struct TrustedProxySettings {
    pub proxies: Vec<String>,
    pub forwarded_headers: Vec<String>,
}

/// Runtime options for constructing [`AppState`].
#[derive(Debug, Clone, Default)]
pub struct AppStateOptions {
    /// Whether public `vite()` may read `public/hot` for local HMR dev mode (`APP_ENV=local`).
    pub allow_vite_hmr: bool,
    /// Optional CDN base URL (`ASSET_URL`) prepended to built public Vite manifest paths (`v0.7.0`).
    pub asset_url: Option<String>,
    /// Validated `.env`-backed trusted proxy configuration (`STOKE_TRUSTED_PROXIES` /
    /// `STOKE_TRUSTED_FORWARDED_HEADERS`) shared with outer HTTP layers.
    pub trusted_proxies: TrustedProxySettings,
    /// Optional resolved storage topology computed during `StokeCoreProvider::config`.
    pub storage_topology: Option<ResolvedStorageTopology>,
    /// Optional pre-resolved `STOKE_GIT_WEBHOOK_SECRET` from `.env` + process environment.
    pub git_webhook_secret: Option<String>,
}

impl AppStateOptions {
    /// Enables or disables Vite HMR (`public/hot`) resolution.
    #[must_use]
    pub const fn with_vite_hmr(mut self, allow: bool) -> Self {
        self.allow_vite_hmr = allow;
        self
    }

    /// Sets an optional CDN base URL (`ASSET_URL`) for production `vite()` manifest assets.
    #[must_use]
    pub fn with_asset_url(mut self, asset_url: Option<String>) -> Self {
        self.asset_url = asset_url;
        self
    }

    /// Sets validated trusted proxy settings resolved from `.env` + process environment.
    #[must_use]
    pub fn with_trusted_proxies(mut self, settings: TrustedProxySettings) -> Self {
        self.trusted_proxies = settings;
        self
    }

    /// Sets the unified boot-time storage topology (`LaravelCloudDisk` / `S3Disk` / `LocalFsDisk`).
    #[must_use]
    pub fn with_storage_topology(mut self, topology: ResolvedStorageTopology) -> Self {
        self.storage_topology = Some(topology);
        self
    }

    /// Sets the pre-resolved `STOKE_GIT_WEBHOOK_SECRET` shared secret (if configured).
    #[must_use]
    pub fn with_git_webhook_secret(mut self, secret: Option<String>) -> Self {
        self.git_webhook_secret = secret
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        self
    }
}

impl AppState {
    /// Load configuration from `<cwd>/config/stoke.yaml` (or defaults) and build state.
    pub fn new() -> Self {
        let root_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::load_from_root(root_dir).unwrap_or_else(|err| {
            panic!("failed to load Stoke configuration: {err}");
        })
    }

    /// Load and validate `config/stoke.yaml` (or zero-config defaults) anchored at `root_dir`.
    pub fn load_from_root(root_dir: impl Into<PathBuf>) -> Result<Self, ConfigError> {
        let root_dir = root_dir.into();
        let config_path = root_dir.join("config/stoke.yaml");
        let config = StokeConfig::load_from_file_or_default(&config_path)?;
        Ok(Self::from_config(root_dir, config))
    }

    /// Build application state from an already-loaded [`StokeConfig`].
    pub fn from_config(root_dir: impl Into<PathBuf>, config: StokeConfig) -> Self {
        let signing_key = resolve_media_signing_key();
        Self::from_config_with_signing_key(root_dir, config, signing_key)
    }

    /// Build application state with an explicit HMAC-SHA256 media signing key, panicking if
    /// [`ContentStore`] or [`TemplateEngine`] initialization fails.
    pub fn from_config_with_signing_key(
        root_dir: impl Into<PathBuf>,
        config: StokeConfig,
        signing_key: Arc<[u8]>,
    ) -> Self {
        Self::try_from_config_with_signing_key(root_dir, config, signing_key)
            .unwrap_or_else(|err| panic!("failed to initialize Stoke AppState: {err}"))
    }

    /// Fallible constructor for [`AppState`] used by `StokeCoreProvider` so initialization errors
    /// propagate cleanly through `ServiceProvider::boot` rather than panicking at startup.
    pub fn try_from_config_with_signing_key(
        root_dir: impl Into<PathBuf>,
        config: StokeConfig,
        signing_key: Arc<[u8]>,
    ) -> Result<Self, String> {
        Self::try_from_config_with_options(root_dir, config, signing_key, AppStateOptions::default())
    }

    /// Fallible constructor for [`AppState`] with an explicit Vite HMR flag (`allow_vite_hmr`
    /// must only be enabled when `APP_ENV=local`).
    pub fn try_from_config_with_signing_key_and_hmr(
        root_dir: impl Into<PathBuf>,
        config: StokeConfig,
        signing_key: Arc<[u8]>,
        allow_vite_hmr: bool,
    ) -> Result<Self, String> {
        Self::try_from_config_with_options(
            root_dir,
            config,
            signing_key,
            AppStateOptions::default().with_vite_hmr(allow_vite_hmr),
        )
    }

    /// Fallible constructor for [`AppState`] with explicit runtime [`AppStateOptions`] (Vite HMR
    /// and optional CDN `ASSET_URL`).
    pub fn try_from_config_with_options(
        root_dir: impl Into<PathBuf>,
        config: StokeConfig,
        signing_key: Arc<[u8]>,
        options: AppStateOptions,
    ) -> Result<Self, String> {
        let root_dir = root_dir.into();
        let brand_name: Arc<str> = Arc::from(config.brand.name.as_str());

        let cache_dir = root_dir.join(&config.storage.image_cache_dir);
        let storage_fallback_context = Arc::new(OnceLock::new());
        let storage_pinned_context = Arc::new(OnceLock::new());
        let storage_topology = Arc::new(
            options
                .storage_topology
                .unwrap_or_else(|| ResolvedStorageTopology::from_stoke_config_only(&config)),
        );
        let active_media_disk_name = storage_topology.media.disk_name().to_owned();
        let stoke_disk: Arc<dyn StokeDisk> = match &storage_topology.media {
            MediaStorageTarget::Local {
                root_rel,
                url_prefix,
                ..
            } => {
                let asset_root = if Path::new(root_rel).is_absolute() {
                    PathBuf::from(root_rel)
                } else {
                    root_dir.join(root_rel)
                };
                Arc::new(LocalFsDisk::new(&asset_root).with_url_prefix(url_prefix.clone()))
            }
            MediaStorageTarget::Remote { disk_name, .. } => {
                // Non-local disks (`LaravelCloudDisk` or `S3Disk`) resolve lazily through
                // Laravel's configured storage manager (`LaravelStorageDisk` ->
                // `StokeDiskMediaAdapter`), with fallback/pinned `Context` cells for spawned
                // tasks and external CLI `--path` workspaces.
                Arc::new(LaravelStorageDisk::with_contexts(
                    disk_name.clone(),
                    Arc::clone(&storage_fallback_context),
                    Arc::clone(&storage_pinned_context),
                ))
            }
        };

        let disk = into_media_disk(stoke_disk);
        let media_service = Arc::new(
            MediaService::new(
                active_media_disk_name,
                Arc::clone(&disk),
                config.media.clone(),
            )
            .with_svg_policy(SvgUploadPolicy::Sanitize),
        );
        let image_transformer = Arc::new(ImageTransformer::new(
            Arc::clone(&media_service),
            cache_dir,
            config.media.clone(),
        ));
        let media_transform_state = MediaTransformState::with_public_visibility(
            Arc::clone(&image_transformer),
            signing_key.as_ref(),
            storage_topology.media_is_public,
        );

        let media_resolver = Arc::new(
            SignedMediaUrlResolver::with_disk(
                disk,
                Arc::new(config.media.clone()),
                Arc::clone(&signing_key),
            )
            .with_raw_url_prefix(storage_topology.raw_url_prefix.clone()),
        );
        let template_config = TemplateEngineConfig::default()
            .with_media_resolver(Arc::clone(&media_resolver) as Arc<dyn MediaUrlResolver>)
            .with_translator(Arc::new(LaravelTemplateTranslator::new(root_dir.clone())))
            .with_form_signer(Arc::new(HmacFormTokenSigner::new(signing_key)))
            .with_public_dir(root_dir.join("public"))
            .with_vite_hmr(options.allow_vite_hmr)
            .with_asset_url(options.asset_url);
        let templates = Arc::new(
            TemplateEngine::with_config(root_dir.join("templates"), template_config)
                .map_err(|err| format!("failed to initialize Stoke template engine: {err}"))?,
        );

        let content_store = try_open_content_store_sync(root_dir.clone(), config.clone())
            .map_err(|err| format!("failed to initialize Stoke ContentStore: {err}"))?;
        let site_router = Arc::new(SiteRouter::new());
        let preview_store = Arc::new(PreviewOverlayStore::new());
        let live_preview_store = Arc::new(PreviewStore::new());
        let sitemap_cache = Arc::new(RwLock::new(HashMap::new()));
        let rss_cache = Arc::new(RwLock::new(HashMap::new()));
        let html_cache = Arc::new(StaticHtmlCache::from_config(&config.cache));
        let git_service = build_git_service(
            &root_dir,
            &config.storage,
            storage_topology.media_is_remote,
            &content_store,
        );
        let git_summary_cache = Arc::new(RwLock::new(None));
        let git_summary_epoch = Arc::new(AtomicU64::new(0));
        let git_summary_refresh_lock = Arc::new(tokio::sync::Mutex::new(()));
        let assets_count_cache = Arc::new(RwLock::new(None));
        let asset_catalog_cache = Arc::new(RwLock::new(None));
        let assets_count_epoch = Arc::new(AtomicU64::new(0));
        let asset_etag_cache = Arc::new(RwLock::new(HashMap::new()));
        let search_index = Arc::new(OnceCell::new());
        let trusted_proxies = Arc::new(options.trusted_proxies);
        let form_uploads = Arc::new(FormUploadService::from_topology(
            &root_dir,
            &storage_topology,
            Arc::clone(&storage_fallback_context),
            Arc::clone(&storage_pinned_context),
        ));
        let git_webhook_secret = Arc::new(options.git_webhook_secret);
        let webhook_sync_lock = Arc::new(tokio::sync::Mutex::new(()));
        let webhook_last_synced_tips = Arc::new(RwLock::new(HashMap::new()));

        Ok(Self {
            root_dir: Arc::new(root_dir),
            config: Arc::new(config),
            brand_name,
            content_store,
            site_router,
            preview_store,
            live_preview_store,
            media_service,
            image_transformer,
            media_transform_state,
            media_resolver,
            templates,
            sitemap_cache,
            rss_cache,
            html_cache,
            git_service,
            git_summary_cache,
            git_summary_epoch,
            git_summary_refresh_lock,
            assets_count_cache,
            asset_catalog_cache,
            assets_count_epoch,
            asset_etag_cache,
            storage_fallback_context,
            storage_pinned_context,
            search_index,
            trusted_proxies,
            storage_topology,
            form_uploads,
            git_webhook_secret,
            webhook_sync_lock,
            webhook_last_synced_tips,
        })
    }

    /// Returns the pre-resolved `STOKE_GIT_WEBHOOK_SECRET` (if configured at boot).
    #[must_use]
    pub fn git_webhook_secret(&self) -> Option<&str> {
        self.git_webhook_secret.as_deref()
    }

    /// Returns the async mutex serializing inbound GitHub content-sync webhooks & boot refreshes.
    #[must_use]
    pub fn webhook_sync_lock(&self) -> &Arc<tokio::sync::Mutex<()>> {
        &self.webhook_sync_lock
    }

    /// Returns the last commit SHA synced onto THIS replica's local disk for `(repo, branch)`.
    #[must_use]
    pub fn last_synced_tip(&self, repo_key: &str, branch: &str) -> Option<String> {
        let key = (
            repo_key.trim().to_ascii_lowercase(),
            branch.trim().to_owned(),
        );
        self.webhook_last_synced_tips
            .read()
            .ok()
            .and_then(|map| map.get(&key).cloned())
    }

    /// Records the latest commit SHA synced onto THIS replica's local disk for `(repo, branch)`.
    pub fn record_last_synced_tip(&self, repo_key: &str, branch: &str, tip_sha: &str) {
        let trimmed_tip = tip_sha.trim();
        if trimmed_tip.is_empty() {
            return;
        }
        let key = (
            repo_key.trim().to_ascii_lowercase(),
            branch.trim().to_owned(),
        );
        if let Ok(mut map) = self.webhook_last_synced_tips.write() {
            map.insert(key, trimmed_tip.to_owned());
        }
    }

    /// Returns the validated trusted proxy & forwarded-header settings resolved at boot.
    #[must_use]
    pub fn trusted_proxy_settings(&self) -> &TrustedProxySettings {
        &self.trusted_proxies
    }

    /// Returns `true` when the active default media disk uses a non-local storage driver
    /// (Laravel Cloud Object Storage or S3).
    #[must_use]
    pub fn uses_remote_storage(&self) -> bool {
        self.storage_topology.media_is_remote
    }

    /// Returns `true` when either media assets or private form uploads use remote object storage.
    #[must_use]
    pub fn uses_any_remote_storage(&self) -> bool {
        self.storage_topology.media_is_remote || self.storage_topology.private_uploads_is_remote
    }

    /// Attaches a booted [`laravel::context::Context`] fallback for non-local storage adapters
    /// (such as Laravel Cloud R2 or S3) invoked from spawned tasks that do not inherit task-local
    /// request context.
    ///
    /// No-op on purely local workspaces so `AppState` never retains an unnecessary `Context` ref.
    pub fn attach_storage_context(&self, ctx: laravel::context::Context) {
        if self.uses_any_remote_storage() {
            let _ = self.storage_fallback_context.set(ctx);
        }
    }

    /// Pins an isolated [`laravel::context::Context`] for external CLI `--path <DIR>` commands so
    /// remote storage operations ALWAYS resolve disks against the target workspace's `filesystems`
    /// rather than host CWD's active `Context::current()`.
    pub fn pin_storage_context(&self, ctx: laravel::context::Context) {
        if self.uses_any_remote_storage() {
            let _ = self.storage_pinned_context.set(ctx);
        }
    }

    /// Build application state with an explicit workspace root directory and brand name (tests).
    pub fn with_root(root_dir: impl Into<PathBuf>, brand_name: impl Into<Arc<str>>) -> Self {
        let root_dir = root_dir.into();
        let brand_name = brand_name.into();
        let mut config = StokeConfig::default();
        config.brand.name = brand_name.to_string();

        Self::from_config(root_dir, config)
    }

    /// Returns the raw HMAC-SHA256 signing key bytes shared across media transforms and draft preview tokens.
    #[must_use]
    pub fn signing_key(&self) -> &[u8] {
        self.media_transform_state.signing_key()
    }

    /// Overrides the [`SiteRouter`] instance (e.g. to register custom routes in tests or apps).
    #[must_use]
    pub fn with_site_router(mut self, router: SiteRouter) -> Self {
        self.site_router = Arc::new(router);
        self
    }

    /// Overrides the [`ContentStore`] instance (useful in integration tests).
    #[must_use]
    pub fn with_content_store(mut self, content_store: Arc<ContentStore>) -> Self {
        self.git_service = build_git_service(
            &self.root_dir,
            &self.config.storage,
            self.storage_topology.media_is_remote,
            &content_store,
        );
        self.content_store = content_store;
        self.search_index = Arc::new(OnceCell::new());
        self
    }

    /// Returns the shared, auto-synced [`SqliteFts5Search`] index for Control Panel search
    /// (`GET /cp/api/search`), initializing and hydrating it atomically on first use.
    pub async fn search_index(&self) -> Result<Arc<SqliteFts5Search>, SearchError> {
        let store = Arc::clone(&self.content_store);
        let fts = self
            .search_index
            .get_or_try_init(|| async move {
                let index = Arc::new(SqliteFts5Search::ephemeral_wal().await?);
                let _sync_task = Arc::clone(&index)
                    .hydrate_and_spawn_sync_listener(Arc::clone(&store))
                    .await?;
                Ok::<_, SearchError>(index)
            })
            .await?;
        Ok(Arc::clone(fts))
    }

    /// Returns a [`SemanticSearchIndex`] bound to an explicit booted [`laravel::context::Context`].
    #[must_use]
    pub fn semantic_search_with_context(
        &self,
        ctx: laravel::context::Context,
    ) -> Arc<dyn SemanticSearchIndex> {
        Arc::new(crate::services::semantic_search::LaravelSemanticSearch::from_state(self, ctx))
    }

    /// Returns a [`SemanticSearchIndex`] bound to [`laravel::context::Context::current()`],
    /// falling back cleanly to [`NoopSemanticSearch`] outside a booted Laravel context.
    #[must_use]
    pub fn semantic_search(&self) -> Arc<dyn SemanticSearchIndex> {
        match laravel::context::Context::current() {
            Some(ctx) => self.semantic_search_with_context(ctx),
            None => Arc::new(NoopSemanticSearch),
        }
    }

    /// Overrides the [`StaticHtmlCache`] instance (useful in integration tests).
    #[must_use]
    pub fn with_html_cache(mut self, html_cache: Arc<StaticHtmlCache>) -> Self {
        self.html_cache = html_cache;
        self
    }

    /// Convenience accessor for the workspace root path.
    pub fn root(&self) -> &Path {
        self.root_dir.as_path()
    }

    /// Returns a short-TTL (3s) cached [`GitSummary`] for fast sidebar & header rendering,
    /// coalescing concurrent cold refreshes via singleflight lock so parallel CP requests do not
    /// trigger duplicate `gix` repository scans.
    pub async fn git_summary_cached(&self) -> GitSummary {
        const GIT_SUMMARY_CACHE_TTL: Duration = Duration::from_secs(3);
        let now = Instant::now();
        if let Ok(guard) = self.git_summary_cache.read()
            && let Some((cached_at, ref summary)) = *guard
            && now.saturating_duration_since(cached_at) < GIT_SUMMARY_CACHE_TTL
        {
            return summary.clone();
        }

        let _refresh_guard = self.git_summary_refresh_lock.lock().await;
        let now_after = Instant::now();
        if let Ok(guard) = self.git_summary_cache.read()
            && let Some((cached_at, ref summary)) = *guard
            && now_after.saturating_duration_since(cached_at) < GIT_SUMMARY_CACHE_TTL
        {
            return summary.clone();
        }

        let epoch_before = self.git_summary_epoch.load(Ordering::Acquire);
        let default_branch = self.content_store.config().git.branch.clone();
        let summary = self.git_service.summary(&default_branch).await;
        if let Ok(mut guard) = self.git_summary_cache.write()
            && self.git_summary_epoch.load(Ordering::Acquire) == epoch_before
        {
            *guard = Some((Instant::now(), summary.clone()));
        }
        summary
    }

    /// Invalidates the cached [`GitSummary`] after commits or flat-file mutations.
    pub fn invalidate_git_summary_cache(&self) {
        self.git_summary_epoch.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut guard) = self.git_summary_cache.write() {
            *guard = None;
        }
    }

    /// Synchronously invalidates public HTML cache tags, cached sitemaps, and cached RSS feeds
    /// for an entry mutation or deletion so live public delivery reflects changes immediately.
    pub fn invalidate_entry_caches(&self, entry_id: &str, collection: &str) {
        self.html_cache.invalidate_tag(&format!("entry:{entry_id}"));
        self.html_cache
            .invalidate_tag(&format!("collection:{collection}"));
        if let Ok(mut guard) = self.sitemap_cache.write() {
            guard.clear();
        }
        if let Ok(mut guard) = self.rss_cache.write() {
            guard.clear();
        }
    }

    /// Returns the current asset-count invalidation epoch so callers performing an explicit full
    /// listing can safely populate the cache via [`Self::set_assets_count_cache_if_epoch`].
    #[must_use]
    pub fn assets_count_epoch(&self) -> u64 {
        self.assets_count_epoch.load(Ordering::Acquire)
    }

    /// Returns a cached recursive asset count for fast CP sidebar and settings rendering,
    /// avoiding a recursive filesystem traversal on every `/cp/*` request.
    ///
    /// Cache entries expire after 30 seconds (catching external disk changes) and are invalidated
    /// immediately on asset upload, deletion, move, or rename via
    /// [`Self::invalidate_assets_count_cache`]. Uses [`Self::assets_count_epoch`] so an in-flight
    /// directory scan cannot overwrite a concurrent invalidation with a stale count.
    pub async fn assets_count_cached(&self) -> usize {
        const ASSETS_COUNT_CACHE_TTL: Duration = Duration::from_secs(30);
        let now = Instant::now();
        if let Ok(guard) = self.assets_count_cache.read()
            && let Some((cached_at, count)) = *guard
            && now.saturating_duration_since(cached_at) < ASSETS_COUNT_CACHE_TTL
        {
            return count;
        }

        let epoch_before = self.assets_count_epoch();
        match self.media_service.disk().list_files("", true).await {
            Ok(files) => {
                let count = files
                    .iter()
                    .filter(|path| {
                        !path.is_empty()
                            && !path.ends_with('/')
                            && !stoke_media::is_sidecar_path(path)
                            && !stoke_media::is_reserved_private_path(path)
                            && !path.split('/').any(|seg| seg.starts_with('.'))
                    })
                    .count();
                self.set_assets_count_cache_if_epoch(count, epoch_before);
                count
            }
            Err(err) => {
                // Never poison the 30s sidebar cache with `0` on transient S3/storage failures.
                tracing::warn!(
                    error = %err,
                    "failed to count media assets for CP sidebar (skipping cache write)"
                );
                0
            }
        }
    }

    /// Updates the cached recursive asset count only if no invalidation occurred since
    /// `expected_epoch` was observed (preventing stale cache poisoning from concurrent writes).
    pub fn set_assets_count_cache_if_epoch(&self, count: usize, expected_epoch: u64) {
        if let Ok(mut guard) = self.assets_count_cache.write()
            && self.assets_count_epoch.load(Ordering::Acquire) == expected_epoch
        {
            *guard = Some((Instant::now(), count));
        }
    }

    /// Returns a short-TTL (10s) epoch-guarded recursive asset catalog and directory list shared
    /// across `GET /cp/assets` and `GET /cp/api/search`, eliminating full filesystem/sidecar walks
    /// on every CP asset manager load or command-palette keystroke.
    pub async fn cached_asset_catalog(
        &self,
    ) -> Result<(Arc<Vec<stoke_media::AssetItem>>, Arc<Vec<String>>), stoke_media::MediaError> {
        const ASSET_CATALOG_CACHE_TTL: Duration = Duration::from_secs(10);
        let current_epoch = self.assets_count_epoch();
        let now = Instant::now();
        if let Ok(guard) = self.asset_catalog_cache.read()
            && let Some(ref cached) = *guard
            && cached.epoch == current_epoch
            && now.saturating_duration_since(cached.cached_at) < ASSET_CATALOG_CACHE_TTL
        {
            return Ok((Arc::clone(&cached.items), Arc::clone(&cached.dirs)));
        }

        let (items_res, dirs_res) = tokio::join!(
            self.media_service.list_folder("", true),
            self.media_service.disk().list_directories("", true),
        );
        let items = Arc::new(items_res?);
        let dirs_ok = dirs_res.is_ok();
        let filtered_dirs: Vec<String> = dirs_res
            .unwrap_or_default()
            .into_iter()
            .filter(|dir| {
                !stoke_media::is_sidecar_path(dir)
                    && !stoke_media::is_reserved_private_path(dir)
                    && !dir.split('/').any(|seg| seg.starts_with('.'))
            })
            .collect();
        let dirs = Arc::new(filtered_dirs);

        self.set_assets_count_cache_if_epoch(items.len(), current_epoch);
        if dirs_ok
            && let Ok(mut guard) = self.asset_catalog_cache.write()
            && self.assets_count_epoch.load(Ordering::Acquire) == current_epoch
        {
            *guard = Some(CachedAssetCatalog {
                cached_at: Instant::now(),
                epoch: current_epoch,
                items: Arc::clone(&items),
                dirs: Arc::clone(&dirs),
            });
        }
        Ok((items, dirs))
    }

    /// Invalidates cached sidecar metadata (resolver, transformer, and core augmenter) for
    /// `asset_path` (or all cached sidecars when `None`) after metadata edits, uploads,
    /// replacements, or deletions.
    pub fn invalidate_media_metadata_cache(&self, asset_path: Option<&str>) {
        self.media_resolver.invalidate_sidecar_cache(asset_path);
        self.image_transformer.invalidate_sidecar_cache(asset_path);
        stoke_core::augment::invalidate_local_asset_sidecar_cache();
        if let Ok(mut guard) = self.asset_catalog_cache.write() {
            self.assets_count_epoch.fetch_add(1, Ordering::AcqRel);
            *guard = None;
        }
    }

    /// Invalidates the cached recursive asset count (and sidecar metadata caches) after
    /// upload, delete, move, or rename.
    pub fn invalidate_assets_count_cache(&self) {
        if let Ok(mut guard) = self.assets_count_cache.write() {
            self.assets_count_epoch.fetch_add(1, Ordering::AcqRel);
            *guard = None;
        }
        if let Ok(mut guard) = self.asset_catalog_cache.write() {
            *guard = None;
        }
        if let Ok(mut guard) = self.asset_etag_cache.write() {
            guard.clear();
        }
        self.invalidate_media_metadata_cache(None);
    }

    /// Returns a cached BLAKE3 ETag hex digest for a local media file when its on-disk metadata
    /// fingerprint `(len, mtime, ctime, ino)` still matches.
    #[must_use]
    pub fn cached_asset_etag(
        &self,
        canonical_path: &Path,
        fingerprint: AssetFileFingerprint,
    ) -> Option<String> {
        let guard = self.asset_etag_cache.read().ok()?;
        guard
            .get(canonical_path)
            .filter(|(cached_fp, _)| *cached_fp == fingerprint)
            .map(|(_, etag)| etag.clone())
    }

    /// Stores a computed BLAKE3 ETag hex digest for a local media file in the bounded cache.
    pub fn store_asset_etag(
        &self,
        canonical_path: PathBuf,
        fingerprint: AssetFileFingerprint,
        etag_hex: String,
    ) {
        if let Ok(mut guard) = self.asset_etag_cache.write() {
            if guard.len() >= MAX_ASSET_ETAG_CACHE_ENTRIES && !guard.contains_key(&canonical_path) {
                guard.clear();
            }
            guard.insert(canonical_path, (fingerprint, etag_hex));
        }
    }

    /// Resolves repo-relative Git paths (each asset plus its `.meta/*.yaml` sidecar) when local
    /// media Git tracking is active and safe, returning an empty list when disabled, on remote
    /// disks (e.g. S3), or when the configured media folder is outside safe repo boundaries.
    pub async fn media_git_paths(&self, asset_paths: &[&str]) -> Vec<String> {
        let Some(media_prefix) = self.git_service.allowed_media_prefix_async().await else {
            return Vec::new();
        };
        let mut out = Vec::with_capacity(asset_paths.len() * 2);
        let mut seen = std::collections::HashSet::with_capacity(asset_paths.len() * 2);
        for raw in asset_paths {
            let trimmed = raw.trim().trim_start_matches('/');
            let Ok(norm) = stoke_media::normalize_asset_rel_path(trimmed) else {
                continue;
            };
            let asset_git = format!("{media_prefix}{norm}");
            if seen.insert(asset_git.clone()) {
                out.push(asset_git);
            }
            if let Ok(sidecar_rel) = stoke_media::sidecar_path_for(&norm) {
                let sidecar_git = format!("{media_prefix}{sidecar_rel}");
                if seen.insert(sidecar_git.clone()) {
                    out.push(sidecar_git);
                }
            }
        }
        out
    }

    /// Triggers a best-effort `git.auto_commit` for one or more media asset paths alongside their
    /// matching `.meta/*.yaml` sidecars (pass `[old_path, new_path]` for renames/moves).
    ///
    /// Never fails callers if the workspace is not a Git repo, `git.auto_commit` or
    /// `git.track_media` is `false`, the active disk is remote (e.g. S3), or Git fails.
    pub async fn auto_commit_media_if_enabled(
        &self,
        asset_paths: &[&str],
        action: &str,
        subject: &str,
        author: &GitAuthor,
    ) {
        self.invalidate_git_summary_cache();
        let paths = self.media_git_paths(asset_paths).await;
        if paths.is_empty() {
            return;
        }
        self.auto_commit_if_enabled(&paths, "assets", action, subject, author)
            .await;
    }

    /// Triggers a best-effort `git.auto_commit` (and queued debounced sync / auto-push when
    /// enabled in `config/stoke.yaml`) for `paths`.
    ///
    /// Preserves backward-compatible immediate local commits when `git.queue.enabled == false &&
    /// dispatch_delay_seconds == 0 && !auto_push`, or when called outside a booted Laravel DB
    /// context (e.g. standalone `stoke mcp` over `stdio`). Never fails callers if the workspace
    /// is not a Git repo or `git.auto_commit` is `false`.
    pub async fn auto_commit_if_enabled(
        &self,
        paths: &[String],
        collection: &str,
        action: &str,
        slug: &str,
        author: &GitAuthor,
    ) {
        let git_cfg = self.content_store.config().git.clone();
        self.invalidate_git_summary_cache();
        if !git_cfg.enabled || !git_cfg.auto_commit || paths.is_empty() {
            return;
        }

        let resolved_transport =
            crate::services::git_automation::resolve_effective_transport_for_state(self, &git_cfg)
                .await;
        let use_automation = git_cfg.queue.enabled
            || git_cfg.auto_push
            || resolved_transport == stoke_git::EffectiveGitTransport::GithubApi;

        if use_automation
            && laravel::context::Context::current().is_some()
            && let Ok(automation) =
                laravel::resolve::<crate::services::git_automation::GitAutomationService>().await
        {
            let actor_type = crate::services::git_automation::infer_actor_type(author);
            match Box::pin(automation.enqueue_auto_mutation(
                self,
                &git_cfg,
                paths,
                collection,
                action,
                slug,
                author,
                actor_type,
            ))
            .await
            {
                Ok(_) => {
                    self.invalidate_git_summary_cache();
                    return;
                }
                Err(err) => {
                    tracing::warn!(
                        target: "stoke::git",
                        error = %err,
                        "queued git automation unavailable; falling back to local auto_commit"
                    );
                }
            }
        }

        if resolved_transport == stoke_git::EffectiveGitTransport::GithubApi {
            return;
        }

        if self
            .git_service
            .auto_commit_paths(&git_cfg, paths, collection, action, slug, author)
            .await
            .is_some()
        {
            self.invalidate_git_summary_cache();
        }
    }
}

fn build_git_service(
    root_dir: &Path,
    boot_storage: &stoke_core::config::StorageConfig,
    media_is_remote: bool,
    content_store: &Arc<ContentStore>,
) -> Arc<GitService> {
    let git_root = root_dir.to_path_buf();
    let fixed_storage = boot_storage.clone();
    let store_for_git = Arc::clone(content_store);
    Arc::new(GitService::with_media_prefix_resolver(
        root_dir.to_path_buf(),
        Arc::new(move || {
            if media_is_remote {
                return None;
            }
            // Keep `storage` anchored to boot-time `AppState::media_service` while honoring live
            // hot-reloads of `git.track_media` from `ContentStore`.
            let mut effective = (*store_for_git.config()).clone();
            effective.storage = fixed_storage.clone();
            stoke_git::resolve_allowed_media_prefix(&git_root, &effective)
        }),
    ))
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;
    use stoke_media::{AssetMeta, DEFAULT_FOCAL_POINT, serialize_sidecar_yaml, sidecar_path_for};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn signed_media_url_resolver_bridges_templates_and_media_hmac_without_coupling() {
        let dir = TempDir::new().unwrap();
        let asset_root = dir.path().join("storage/app/public/assets");
        let tpl_root = dir.path().join("templates");
        fs::create_dir_all(&asset_root).unwrap();
        fs::create_dir_all(&tpl_root).unwrap();

        // Write a sidecar `.meta/cover.jpg.yaml` so `resolve_metadata` supplies intrinsic dims & alt.
        let sidecar_rel = sidecar_path_for("heroes/cover.jpg").unwrap();
        let sidecar_abs = asset_root.join(sidecar_rel);
        fs::create_dir_all(sidecar_abs.parent().unwrap()).unwrap();
        let meta = AssetMeta {
            alt: Some(stoke_media::LocalizedText::from("Mountain sunrise")),
            caption: None,
            credit: None,
            focal_point: DEFAULT_FOCAL_POINT,
            width: Some(1600),
            height: Some(900),
            mime: "image/jpeg".to_owned(),
            bytes: 12345,
            content_hash: None,
            updated_at: None,
            custom: Default::default(),
        };
        fs::write(&sidecar_abs, serialize_sidecar_yaml(&meta).unwrap()).unwrap();

        fs::write(
            tpl_root.join("media.html"),
            "PRESET={{ 'heroes/cover.jpg' | image(preset='hero') }}\nCUSTOM={{ 'heroes/cover.jpg' | image(w=400, fm='webp', q=80) }}\nPIC={{ picture('/heroes/cover.jpg', preset='card') }}\nSCALED={{ 'heroes/cover.jpg' | image(preset='hero', w=640) }}",
        )
        .unwrap();

        let state = AppState::with_root(dir.path(), "Stoke");
        let rendered = state
            .templates
            .render_template("media.html", json!({}))
            .unwrap();

        assert!(
            rendered.contains("PRESET=/img/hero/heroes/cover.jpg"),
            "got: {rendered}"
        );
        assert!(
            rendered.contains("CUSTOM=/img/custom/heroes/cover.jpg?"),
            "got: {rendered}"
        );
        assert!(
            rendered.contains("&amp;s="),
            "expected signed URL: {rendered}"
        );
        // Pure preset fallback inside `picture(..., preset='card')` stays `/img/card/...` (not forced to /img/custom),
        // resolves leading `/` metadata cleanly, and emits preset dimensions `800x600` (not source `1600x900`).
        assert!(
            rendered.contains(r#"src="/img/card/heroes/cover.jpg""#)
                && rendered.contains(r#"type="image/avif""#)
                && rendered.contains(r#"type="image/webp""#)
                && rendered.contains(r#"alt="Mountain sunrise""#)
                && rendered.contains(r#"width="800""#)
                && rendered.contains(r#"height="600""#),
            "expected picture with pure preset fallback, AVIF/WebP, sidecar alt, and preset dims: {rendered}"
        );
        // Single-axis width override on `hero` (1920x1080) scales height proportionally to 360 (not 1080).
        assert!(
            rendered.contains(
                "SCALED=/img/custom/heroes/cover.jpg?w=640&amp;h=360&amp;"
            ),
            "expected proportional height 360: {rendered}"
        );
    }

    #[test]
    fn resolve_media_signing_key_from_config_fails_closed_in_production_and_prefers_env() {
        let mut prod_cfg = Config::default();
        prod_cfg.app.env = Environment::Production;
        prod_cfg.app.key = None;
        let empty_env = Env::default();
        assert!(
            resolve_media_signing_key_from_config(&prod_cfg, &empty_env).is_err(),
            "missing key in production must fail closed"
        );

        prod_cfg.app.key = Some("base64:prod-app-key-secret".to_owned());
        let from_app_key = resolve_media_signing_key_from_config(&prod_cfg, &empty_env).unwrap();
        assert_eq!(from_app_key.as_ref(), b"base64:prod-app-key-secret");

        let env_with_dedicated =
            Env::from_iter([("STOKE_MEDIA_SIGNING_KEY", "dedicated-media-secret")]);
        let from_dedicated =
            resolve_media_signing_key_from_config(&prod_cfg, &env_with_dedicated).unwrap();
        assert_eq!(from_dedicated.as_ref(), b"dedicated-media-secret");

        let mut local_cfg = Config::default();
        local_cfg.app.env = Environment::Local;
        local_cfg.app.key = None;
        let ephemeral = resolve_media_signing_key_from_config(&local_cfg, &empty_env).unwrap();
        assert_eq!(ephemeral.len(), 32);
    }

    #[tokio::test]
    async fn assets_count_cache_epoch_rejects_stale_write_after_invalidation() {
        let dir = TempDir::new().unwrap();
        let asset_root = dir.path().join("storage/app/public/assets");
        fs::create_dir_all(&asset_root).unwrap();

        let state = AppState::with_root(dir.path(), "Stoke");
        // Capture epoch before a simulated slow listing, then simulate a concurrent upload/delete
        // invalidating the cache while the slow listing was in flight.
        let stale_epoch = state.assets_count_epoch();
        state.invalidate_assets_count_cache();
        assert_ne!(state.assets_count_epoch(), stale_epoch);

        // Stale writer attempting to store `99` under the pre-invalidation epoch MUST be rejected.
        state.set_assets_count_cache_if_epoch(99, stale_epoch);
        assert_eq!(
            state.assets_count_cached().await,
            0,
            "stale epoch write must not poison assets_count_cache"
        );

        // A fresh write matching the current epoch succeeds until invalidated again.
        let current_epoch = state.assets_count_epoch();
        state.set_assets_count_cache_if_epoch(7, current_epoch);
        assert_eq!(state.assets_count_cached().await, 7);

        state.invalidate_assets_count_cache();
        assert_eq!(state.assets_count_cached().await, 0);
    }

    /// Mock remote [`MediaDisk`] whose `local_path()` always returns `None` (matching real S3)
    /// to verify [`SignedMediaUrlResolver::resolve_metadata`] bridges async sidecar reads cleanly
    /// on both current-thread and multi-threaded Tokio runtimes.
    struct RemoteOnlySidecarDisk {
        sidecar_rel: String,
        sidecar_bytes: std::sync::RwLock<Vec<u8>>,
        reads: std::sync::atomic::AtomicUsize,
        fail_reads: std::sync::atomic::AtomicBool,
    }

    impl MediaDisk for RemoteOnlySidecarDisk {
        fn put<'a>(
            &'a self,
            _path: &'a str,
            _bytes: Vec<u8>,
        ) -> stoke_media::BoxFuture<'a, Result<(), stoke_media::MediaError>> {
            Box::pin(async { Ok(()) })
        }

        fn get_bytes<'a>(
            &'a self,
            path: &'a str,
            _max_bytes: u64,
        ) -> stoke_media::BoxFuture<'a, Result<Option<Vec<u8>>, stoke_media::MediaError>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.fail_reads.load(Ordering::SeqCst) {
                return Box::pin(async {
                    Err(stoke_media::MediaError::Storage(
                        "transient S3 timeout".to_owned(),
                    ))
                });
            }
            let result = (path == self.sidecar_rel)
                .then(|| self.sidecar_bytes.read().expect("read bytes").clone());
            Box::pin(async move { Ok(result) })
        }

        fn exists<'a>(
            &'a self,
            path: &'a str,
        ) -> stoke_media::BoxFuture<'a, Result<bool, stoke_media::MediaError>> {
            let found = path == self.sidecar_rel;
            Box::pin(async move { Ok(found) })
        }

        fn delete<'a>(
            &'a self,
            _path: &'a str,
        ) -> stoke_media::BoxFuture<'a, Result<(), stoke_media::MediaError>> {
            Box::pin(async { Ok(()) })
        }

        fn list_files<'a>(
            &'a self,
            _dir: &'a str,
            _recursive: bool,
        ) -> stoke_media::BoxFuture<'a, Result<Vec<String>, stoke_media::MediaError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn metadata<'a>(
            &'a self,
            _path: &'a str,
        ) -> stoke_media::BoxFuture<
            'a,
            Result<Option<stoke_media::StoredObjectMeta>, stoke_media::MediaError>,
        > {
            Box::pin(async { Ok(None) })
        }

        fn public_url<'a>(
            &'a self,
            path: &'a str,
        ) -> stoke_media::BoxFuture<'a, Result<String, stoke_media::MediaError>> {
            let url = format!("https://cdn.example.com/{path}");
            Box::pin(async move { Ok(url) })
        }
    }

    fn remote_sidecar_resolver_with_disk() -> (SignedMediaUrlResolver, Arc<RemoteOnlySidecarDisk>) {
        let meta = AssetMeta {
            alt: Some(stoke_media::LocalizedText::from("Remote S3 sunrise")),
            caption: None,
            credit: None,
            focal_point: [0.3, 0.7],
            width: Some(1200),
            height: Some(800),
            mime: "image/jpeg".to_owned(),
            bytes: 4096,
            content_hash: None,
            updated_at: None,
            custom: Default::default(),
        };
        let disk = Arc::new(RemoteOnlySidecarDisk {
            sidecar_rel: sidecar_path_for("heroes/remote.jpg").unwrap(),
            sidecar_bytes: std::sync::RwLock::new(
                serialize_sidecar_yaml(&meta).unwrap().into_bytes(),
            ),
            reads: std::sync::atomic::AtomicUsize::new(0),
            fail_reads: std::sync::atomic::AtomicBool::new(false),
        });
        assert!(disk.local_path("heroes/remote.jpg").is_none());
        let resolver = SignedMediaUrlResolver::with_disk(
            Arc::clone(&disk) as Arc<dyn MediaDisk>,
            Arc::new(MediaConfig::default()),
            Arc::from(&b"remote-s3-test-signing-key-32byte"[..]),
        );
        (resolver, disk)
    }

    fn remote_sidecar_resolver() -> SignedMediaUrlResolver {
        remote_sidecar_resolver_with_disk().0
    }

    #[tokio::test]
    async fn signed_media_url_resolver_reads_remote_s3_sidecar_on_current_thread_runtime() {
        let resolver = remote_sidecar_resolver();
        let meta = resolver
            .resolve_metadata("heroes/remote.jpg")
            .expect("remote sidecar metadata");
        assert_eq!(meta.alt.as_deref(), Some("Remote S3 sunrise"));
        assert_eq!(meta.width, Some(1200));
        assert_eq!(meta.height, Some(800));
        assert_eq!(meta.focal_point, Some([0.3, 0.7]));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn signed_media_url_resolver_reads_remote_s3_sidecar_on_multi_thread_runtime() {
        let (resolver, disk) = remote_sidecar_resolver_with_disk();

        // Repeated lookups within TTL hit the remote sidecar cache instead of re-fetching S3.
        for _ in 0..3 {
            let meta = resolver
                .resolve_metadata("heroes/remote.jpg")
                .expect("remote sidecar metadata on multi-thread runtime");
            assert_eq!(meta.alt.as_deref(), Some("Remote S3 sunrise"));
            assert_eq!(meta.width, Some(1200));
            assert_eq!(meta.height, Some(800));
        }
        assert_eq!(
            disk.reads.load(Ordering::SeqCst),
            1,
            "expected remote sidecar cache to coalesce repeated reads to 1 fetch"
        );

        // Invalidation forces the next lookup to re-read updated metadata.
        let updated = AssetMeta {
            alt: Some(stoke_media::LocalizedText::from("Updated S3 sunset")),
            caption: None,
            credit: None,
            focal_point: [0.5, 0.5],
            width: Some(1200),
            height: Some(800),
            mime: "image/jpeg".to_owned(),
            bytes: 4096,
            content_hash: None,
            updated_at: None,
            custom: Default::default(),
        };
        *disk.sidecar_bytes.write().expect("write bytes") =
            serialize_sidecar_yaml(&updated).unwrap().into_bytes();
        resolver.invalidate_sidecar_cache(Some("heroes/remote.jpg"));

        let refreshed = resolver
            .resolve_metadata("heroes/remote.jpg")
            .expect("refreshed remote sidecar");
        assert_eq!(refreshed.alt.as_deref(), Some("Updated S3 sunset"));
        assert_eq!(disk.reads.load(Ordering::SeqCst), 2);

        // Transient storage errors must NOT be cached.
        resolver.invalidate_sidecar_cache(None);
        disk.fail_reads.store(true, Ordering::SeqCst);
        assert!(resolver.resolve_metadata("heroes/remote.jpg").is_none());
        assert_eq!(disk.reads.load(Ordering::SeqCst), 3);

        disk.fail_reads.store(false, Ordering::SeqCst);
        let recovered = resolver
            .resolve_metadata("heroes/remote.jpg")
            .expect("recovered after transient error");
        assert_eq!(recovered.alt.as_deref(), Some("Updated S3 sunset"));
        assert_eq!(disk.reads.load(Ordering::SeqCst), 4);
    }

    #[tokio::test]
    async fn laravel_template_translator_falls_back_outside_context_restores_locale_and_guards_count_overrides()
     {
        let translator = LaravelTemplateTranslator::default();

        // Without a workspace root outside a booted `laravel::context::Context`, falls back cleanly.
        assert_eq!(
            translator.translate(Some("fr"), "Hello, :Name", &[("name", "ada".to_owned())]),
            "Hello, Ada"
        );
        assert_eq!(
            translator.choice(Some("fr"), "1", ":count item", ":count items", &[]),
            "1 item"
        );
        assert_eq!(
            translator.choice(Some("fr"), "3", ":count item", ":count items", &[]),
            "3 items"
        );

        // Inside a booted `laravel::Application` context defaulting to `en`, passing `Some("fr")`
        // translates via `lang/fr.json`, restores the ambient `en` locale afterward, honors exact
        // `Count=...` overrides, and never double-expands `:name` when `count` contains `:name`.
        let dir = TempDir::new().unwrap();
        let lang_dir = dir.path().join("lang");
        fs::create_dir_all(&lang_dir).unwrap();
        fs::write(
            lang_dir.join("fr.json"),
            r#"{
    "Read more": "Lire la suite",
    ":count items for :Name": {
        "=0": "Aucun élément pour :Name",
        "one": ":count élément pour :Name",
        "other": ":count éléments pour :Name"
    },
    ":Count items (:count)": {
        "other": ":Count éléments (:count)"
    }
}"#,
        )
        .unwrap();

        // Out-of-context workspace-rooted translator resolves `<root_dir>/lang/<locale>.json`
        // (including base-locale fallback `fr-CA` -> `fr.json`, plural forms, exact `:Count`
        // overrides, and path traversal rejection) with zero active `laravel::context::Context`.
        assert!(laravel::context::Context::current().is_none());
        let workspace_translator = LaravelTemplateTranslator::new(dir.path());
        assert_eq!(
            workspace_translator.translate(Some("fr"), "Read more", &[]),
            "Lire la suite"
        );
        assert_eq!(
            workspace_translator.translate(Some("fr-CA"), "Read more", &[]),
            "Lire la suite"
        );
        assert_eq!(
            workspace_translator.translate(Some("../etc/passwd"), "Read more", &[]),
            "Read more"
        );
        assert_eq!(
            workspace_translator.choice(
                Some("fr"),
                "0",
                ":count item for :Name",
                ":count items for :Name",
                &[("name", "ada".to_owned())],
            ),
            "Aucun élément pour Ada"
        );
        assert_eq!(
            workspace_translator.choice(
                Some("fr"),
                "1",
                ":count item for :Name",
                ":count items for :Name",
                &[("name", "ada".to_owned())],
            ),
            "1 élément pour Ada"
        );
        assert_eq!(
            workspace_translator.choice(
                Some("fr"),
                "2",
                ":count item for :Name",
                ":count items for :Name",
                &[("count", "2:name".to_owned()), ("name", "ada".to_owned()),],
            ),
            "2:name éléments pour Ada"
        );
        assert_eq!(
            workspace_translator.choice(
                Some("fr"),
                "2",
                ":Count item (:count)",
                ":Count items (:count)",
                &[("Count", "Deux".to_owned())],
            ),
            "Deux éléments (2)"
        );

        let app = laravel::Application::configure()
            .for_testing(dir.path())
            .with_envs([("APP_LOCALE", "en"), ("APP_FALLBACK_LOCALE", "en")])
            .create();

        app.scope(async || {
            assert_eq!(laravel::lang::locale(), "en");
            assert_eq!(
                translator.translate(Some("fr"), "Read more", &[]),
                "Lire la suite"
            );
            assert_eq!(
                laravel::lang::locale(),
                "en",
                "scoped locale override must restore previous ambient locale"
            );
            assert_eq!(
                translator.translate(Some("en"), "Read more", &[]),
                "Read more"
            );

            assert_eq!(
                translator.choice(
                    Some("fr"),
                    "0",
                    ":count item for :Name",
                    ":count items for :Name",
                    &[("name", "ada".to_owned())],
                ),
                "Aucun élément pour Ada"
            );
            assert_eq!(
                translator.choice(
                    Some("fr"),
                    "2",
                    ":count item for :Name",
                    ":count items for :Name",
                    &[("count", "2:name".to_owned()), ("name", "ada".to_owned()),],
                ),
                "2:name éléments pour Ada"
            );
            assert_eq!(
                translator.choice(
                    Some("fr"),
                    "2",
                    ":Count item (:count)",
                    ":Count items (:count)",
                    &[("Count", "Deux".to_owned())],
                ),
                "Deux éléments (2)"
            );
            assert_eq!(laravel::lang::locale(), "en");
        })
        .await;
    }

    #[test]
    fn laravel_template_translator_out_of_context_handles_case_insensitive_stems_empty_values_plural_translate_and_cldr_rules()
     {
        let dir = TempDir::new().unwrap();
        let lang_dir = dir.path().join("lang");
        fs::create_dir_all(&lang_dir).unwrap();

        fs::write(
            lang_dir.join("pt_BR.json"),
            r#"{
    "Read more": "Ler mais",
    "Untranslated": "",
    ":count items": {
        "one": ":count item BR",
        "other": ":count itens BR"
    }
}"#,
        )
        .unwrap();
        fs::write(
            lang_dir.join("pt_PT.json"),
            r#"{
    ":count items": {
        "one": ":count item PT",
        "other": ":count itens PT"
    }
}"#,
        )
        .unwrap();
        fs::write(
            lang_dir.join("cs.json"),
            r#"{
    ":count comments": {
        "one": ":count komentář",
        "few": ":count komentáře",
        "many": ":count komentáře (des)",
        "other": ":count komentářů"
    }
}"#,
        )
        .unwrap();
        fs::write(
            lang_dir.join("ar.json"),
            r#"{
    ":count notes": {
        "zero": "لا ملاحظات",
        "one": "ملاحظة واحدة",
        "two": "ملاحظتان",
        "few": ":count ملاحظات",
        "many": ":count ملاحظة",
        "other": ":count ملاحظة أخرى"
    }
}"#,
        )
        .unwrap();

        let translator = LaravelTemplateTranslator::new(dir.path());

        // Case-insensitive stem matching (`pt-br` -> `pt_BR.json` even on case-sensitive Linux).
        assert_eq!(
            translator.translate(Some("pt-br"), "Read more", &[]),
            "Ler mais"
        );

        // Empty string values in JSON fall back to the key (matching `laravel::lang`).
        assert_eq!(
            translator.translate(Some("pt-br"), "Untranslated", &[]),
            "Untranslated"
        );

        // `translate()` on a plural entry returns its `"other"` form (matching `laravel::lang::get!`).
        assert_eq!(
            translator.translate(Some("pt-br"), ":count items", &[("count", "5".to_owned())]),
            "5 itens BR"
        );

        // `pt_BR` treats `0` as `"one"`, whereas `pt_PT` treats `0` as `"other"`.
        assert_eq!(
            translator.choice(Some("pt-br"), "0", ":count item", ":count items", &[]),
            "0 item BR"
        );
        assert_eq!(
            translator.choice(Some("pt-PT"), "0", ":count item", ":count items", &[]),
            "0 itens PT"
        );
        assert_eq!(
            translator.choice(Some("pt_PT"), "1", ":count item", ":count items", &[]),
            "1 item PT"
        );

        // Czech/Slovak CLDR rules: 1 -> one, 2..=4 -> few, 1.5 -> many, 5 -> other.
        assert_eq!(
            translator.choice(Some("cs"), "1", ":count comment", ":count comments", &[]),
            "1 komentář"
        );
        assert_eq!(
            translator.choice(Some("cs"), "3", ":count comment", ":count comments", &[]),
            "3 komentáře"
        );
        assert_eq!(
            translator.choice(Some("cs"), "1.5", ":count comment", ":count comments", &[]),
            "1.5 komentáře (des)"
        );
        assert_eq!(
            translator.choice(Some("cs"), "5", ":count comment", ":count comments", &[]),
            "5 komentářů"
        );

        // Arabic CLDR rules: 0 -> zero, 1 -> one, 2 -> two, 3..10 -> few, 11..99 -> many, 100 -> other.
        assert_eq!(
            translator.choice(Some("ar"), "0", ":count note", ":count notes", &[]),
            "لا ملاحظات"
        );
        assert_eq!(
            translator.choice(Some("ar"), "1", ":count note", ":count notes", &[]),
            "ملاحظة واحدة"
        );
        assert_eq!(
            translator.choice(Some("ar"), "2", ":count note", ":count notes", &[]),
            "ملاحظتان"
        );
        assert_eq!(
            translator.choice(Some("ar"), "5", ":count note", ":count notes", &[]),
            "5 ملاحظات"
        );
        assert_eq!(
            translator.choice(Some("ar"), "15", ":count note", ":count notes", &[]),
            "15 ملاحظة"
        );

        // Traditional Chinese (`zh_TW`, `zh_HK`, `zh_MO`, `zh_Hant_TW`) falls back to `zh_Hant.json`
        // and NEVER to Simplified Chinese `zh.json` (matching `laravel-rust v0.6.0` #1399).
        fs::write(
            lang_dir.join("zh.json"),
            r#"{"Read more": "阅读更多", "Only Simplified": "仅简体"}"#,
        )
        .unwrap();
        fs::write(
            lang_dir.join("zh_Hant.json"),
            r#"{"Read more": "閱讀更多"}"#,
        )
        .unwrap();
        let zh_translator = LaravelTemplateTranslator::new(dir.path());
        assert_eq!(
            zh_translator.translate(Some("zh_TW"), "Read more", &[]),
            "閱讀更多"
        );
        assert_eq!(
            zh_translator.translate(Some("zh-HK"), "Read more", &[]),
            "閱讀更多"
        );
        assert_eq!(
            zh_translator.translate(Some("zh_Hant_TW"), "Read more", &[]),
            "閱讀更多"
        );
        assert_eq!(
            zh_translator.translate(Some("zh_TW"), "Only Simplified", &[]),
            "Only Simplified"
        );
        assert_eq!(
            zh_translator.translate(Some("zh_Hant_TW"), "Only Simplified", &[]),
            "Only Simplified"
        );
        // Simplified Chinese (`zh_CN`, `zh-Hans-CN`) continues falling back to `zh.json`.
        assert_eq!(
            zh_translator.translate(Some("zh_CN"), "Read more", &[]),
            "阅读更多"
        );
        assert_eq!(
            zh_translator.translate(Some("zh-Hans-CN"), "Only Simplified", &[]),
            "仅简体"
        );
        assert_eq!(
            translator.choice(Some("ar"), "100", ":count note", ":count notes", &[]),
            "100 ملاحظة أخرى"
        );

        // Negative caching: missing `lang/` directory populates `lang_dir_cache` and `lang_cache`
        // so subsequent lookups avoid repeated filesystem probes within `LANG_CACHE_TTL`.
        let no_lang_dir = TempDir::new().unwrap();
        let neg_translator = LaravelTemplateTranslator::new(no_lang_dir.path());
        assert_eq!(neg_translator.translate(Some("de"), "Hello", &[]), "Hello");
        assert!(
            neg_translator
                .lang_cache
                .read()
                .unwrap()
                .get("de")
                .is_some_and(|c| c.entries.is_none()),
            "missing locale must be negative-cached"
        );
        assert!(
            neg_translator
                .lang_dir_cache
                .read()
                .unwrap()
                .as_ref()
                .is_some_and(|c| c.normalized_files.is_none()),
            "missing lang/ directory must be negative-cached"
        );
    }

    #[cfg(unix)]
    #[test]
    fn laravel_template_translator_rejects_symlinked_lang_dir_escaping_root() {
        use std::os::unix::fs::symlink;

        let workspace = TempDir::new().unwrap();
        let external = TempDir::new().unwrap();
        fs::write(
            external.path().join("fr.json"),
            r#"{"Secret": "Leaked Outside Workspace"}"#,
        )
        .unwrap();

        symlink(external.path(), workspace.path().join("lang")).unwrap();

        let translator = LaravelTemplateTranslator::new(workspace.path());
        assert_eq!(
            translator.translate(Some("fr"), "Secret", &[]),
            "Secret",
            "symlinked lang/ escaping root_dir must be rejected and fall back to key"
        );

        // Also verify a real `lang/` directory containing a symlinked locale file pointing
        // outside `root_dir` is rejected cleanly.
        let workspace2 = TempDir::new().unwrap();
        fs::create_dir_all(workspace2.path().join("lang")).unwrap();
        symlink(
            external.path().join("fr.json"),
            workspace2.path().join("lang/fr.json"),
        )
        .unwrap();

        let translator2 = LaravelTemplateTranslator::new(workspace2.path());
        assert_eq!(
            translator2.translate(Some("fr"), "Secret", &[]),
            "Secret",
            "symlinked lang/fr.json escaping root_dir must be rejected"
        );
    }
}
