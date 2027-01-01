//! Dual-backend semantic vector search (`LaravelSemanticSearch`) and unique background
//! embedding reindex job (`ReindexEntryEmbeddingJob`) powered by `laravel::ai::embeddings`
//! (`R8.1` Wave 4).
//!
//! - **PostgreSQL (`pgvector`):** persists native `vector(1536)` rows indexed with HNSW and
//!   executes similarity queries through `EntryEmbedding::query().similar_to(...)`.
//! - **SQLite (and fallback drivers):** persists packed little-endian `f32` blobs in
//!   `embedding_blob` and executes exact pure-Rust cosine similarity with strict dimension-match
//!   and finiteness guards.
//! - **Incremental hashing:** computes a BLAKE3 `content_hash` over each entry's extracted
//!   searchable text and skips unchanged `(entry_id, site, content_hash, provider, model, dimensions)`
//!   rows (updating `status`/`collection` metadata in SQL without re-billing the embedding API).
//! - **Fail-closed safety:** checks `ensure_ai_capability(..., AiCapability::Embeddings)`,
//!   daily workspace token budget, and live `ContentGraph` publication visibility (`status ==
//!   Published && published_at <= now`) on every public query.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::context::{self, Context};
use laravel::db::{self, Driver, FromRow, Vector, values};
use laravel::model::update;
use laravel::queue::Queueable;
use laravel::stream::StreamExt as _;
use stoke_core::config::StokeConfig;
use stoke_core::models::Entry;
use stoke_core::schema::EntryStatus;
use stoke_core::search::{
    BoxFuture, MAX_SEARCH_QUERY_CHARS, SearchError, SemanticHit, SemanticRebuildReport,
    SemanticSearchIndex, extract_searchable_entry_fields_in_graph, sanitize_snippet_with_sentinels,
};
use stoke_core::store::{ContentGraph, ContentStore, MAX_LINEAGE_HOPS, StoreEvent};

use crate::compat::ai::{
    AiCapability, AiEnvBaseline, build_ai_config_for_workspace, build_ai_config_from_baseline,
    current_ai_env_baseline, ensure_ai_capability, has_daily_token_budget_remaining,
    provider_name_for_capability,
};
use crate::models::EntryEmbedding;
use crate::state::AppState;

/// Fixed `pgvector` column dimensionality declared by migration `2026_12_22_000014`.
pub const PGVECTOR_EMBEDDING_DIMENSIONS: u32 = 1536;

/// Document chunk size passed to `laravel::ai::embeddings(...).batch(64)`.
pub const EMBEDDING_BATCH_SIZE: usize = 64;

/// Maximum concurrent chunk requests passed to `.concurrency(4)`.
pub const EMBEDDING_CONCURRENCY: usize = 4;

/// Default minimum cosine similarity threshold for semantic search callers.
pub const DEFAULT_SEMANTIC_MIN_SIMILARITY: f64 = 0.2;

/// Maximum Unicode scalar values extracted from a single entry before embedding.
pub const MAX_EMBEDDING_DOCUMENT_CHARS: usize = 24_000;

/// Maximum Unicode scalar values retained in a semantic search snippet.
pub const SEMANTIC_SNIPPET_MAX_CHARS: usize = 180;

/// Number of `entry_embeddings` rows scanned per keyset page on SQLite so memory stays
/// bounded (`O(chunk + limit)`) regardless of corpus size.
pub const SQLITE_VECTOR_SCAN_CHUNK_SIZE: u64 = 256;

fn sanitized_backend_error(context: &str, err: impl std::fmt::Display) -> SearchError {
    SearchError::Backend(format!(
        "{context}: {}",
        crate::services::ai_audit::sanitize_error(&err.to_string())
    ))
}

/// Checks whether a PostgreSQL connection's `entry_embeddings.embedding` column is backed by
/// the native `pgvector` `vector` type.
async fn query_postgres_embedding_col_is_pgvector(
    conn: &db::Connection,
) -> Result<bool, SearchError> {
    if conn.driver() != Driver::Postgres {
        return Ok(false);
    }

    let col_type: Option<String> = db::query!(
        conn,
        "SELECT t.typname::text \
         FROM pg_attribute a \
         JOIN pg_type t ON t.oid = a.atttypid \
         WHERE a.attrelid = to_regclass('entry_embeddings') \
           AND a.attname = 'embedding' \
           AND NOT a.attisdropped \
           AND a.attnum > 0"
    )
    .scalar()
    .await
    .map_err(|err| {
        sanitized_backend_error(
            "failed to inspect PostgreSQL entry_embeddings.embedding column type",
            err,
        )
    })?;

    Ok(col_type
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("vector")))
}

/// Returns `true` when `conn` is PostgreSQL and `entry_embeddings.embedding` uses the native
/// `pgvector` `vector` column type (as opposed to vanilla PostgreSQL `TEXT` + `embedding_blob`
/// cosine fallback).
pub(crate) async fn postgres_uses_pgvector(conn: &laravel::db::Connection) -> bool {
    query_postgres_embedding_col_is_pgvector(conn)
        .await
        .unwrap_or(false)
}

/// Packs a slice of `f32` vector components into little-endian bytes for SQLite `BLOB` storage.
#[must_use]
pub fn pack_f32_le(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(values.len().saturating_mul(4));
    for &v in values {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

/// Unpacks little-endian `f32` bytes back into a vector, returning `None` if `bytes` is empty,
/// not a multiple of 4 bytes, or contains any non-finite (`NaN`/`Inf`) component.
#[must_use]
pub fn unpack_f32_le(bytes: &[u8]) -> Option<Vec<f32>> {
    if bytes.is_empty() {
        return None;
    }
    let (chunks, remainder) = bytes.as_chunks::<4>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(chunks.len());
    for &chunk in chunks {
        let val = f32::from_le_bytes(chunk);
        if !val.is_finite() {
            return None;
        }
        out.push(val);
    }
    Some(out)
}

/// Unpacks little-endian `f32` bytes only when the byte length matches `expected_dims * 4`
/// exactly and every component is finite.
#[must_use]
pub fn unpack_f32_le_expected_dims(bytes: &[u8], expected_dims: usize) -> Option<Vec<f32>> {
    let expected_bytes = expected_dims.checked_mul(4)?;
    if expected_dims == 0 || bytes.len() != expected_bytes {
        return None;
    }
    unpack_f32_le(bytes)
}

/// Computes exact pure-Rust cosine similarity in `f64` precision with strict dimension-match,
/// finiteness, and non-zero norm guards.
///
/// Returns `None` if `a` or `b` is empty, if `a.len() != b.len()`, if any element is `NaN`/`Inf`,
/// or if either vector has zero L2 norm.
#[must_use]
pub fn cosine_similarity_f32(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.is_empty() || a.len() != b.len() {
        return None;
    }

    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;

    for (&x, &y) in a.iter().zip(b.iter()) {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }

    if !dot.is_finite()
        || !norm_a.is_finite()
        || !norm_b.is_finite()
        || norm_a <= 0.0
        || norm_b <= 0.0
    {
        return None;
    }

    let denom = norm_a.sqrt() * norm_b.sqrt();
    if !denom.is_finite() || denom <= 0.0 {
        return None;
    }

    Some((dot / denom).clamp(-1.0, 1.0))
}

/// Zero-allocation cosine similarity between a pre-validated `query` vector (with precomputed
/// squared L2 norm `query_norm_sq`) and a packed little-endian `f32` byte blob from SQLite.
///
/// Avoids allocating a temporary `Vec<f32>` per database row during SQLite vector scans while
/// enforcing exact dimension match, finiteness, and non-zero norm guards.
#[must_use]
pub fn cosine_similarity_f32_le_bytes(
    query: &[f32],
    query_norm_sq: f64,
    doc_le_bytes: &[u8],
) -> Option<f64> {
    if query.is_empty()
        || !query_norm_sq.is_finite()
        || query_norm_sq <= 0.0
        || doc_le_bytes.len() != query.len().checked_mul(4)?
    {
        return None;
    }

    let (chunks, remainder) = doc_le_bytes.as_chunks::<4>();
    if !remainder.is_empty() || chunks.len() != query.len() {
        return None;
    }

    let mut dot = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &chunk) in query.iter().zip(chunks.iter()) {
        let y = f32::from_le_bytes(chunk);
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_b += yf * yf;
    }

    if !dot.is_finite() || !norm_b.is_finite() || norm_b <= 0.0 {
        return None;
    }

    let denom = query_norm_sq.sqrt() * norm_b.sqrt();
    if !denom.is_finite() || denom <= 0.0 {
        return None;
    }

    Some((dot / denom).clamp(-1.0, 1.0))
}

/// Canonical snake_case status label persisted in `entry_embeddings.status`.
#[must_use]
pub const fn entry_status_slug(status: EntryStatus) -> &'static str {
    match status {
        EntryStatus::Draft => "draft",
        EntryStatus::InReview => "in_review",
        EntryStatus::Scheduled => "scheduled",
        EntryStatus::Published => "published",
        EntryStatus::Archived => "archived",
    }
}

/// Extracts `(title, body_text, embedding_document)` for `entry` in the context of `graph`,
/// resolving multi-site `origin_id` inherited fields via `extract_searchable_entry_fields_in_graph`.
#[must_use]
pub fn build_entry_embedding_text(entry: &Entry, graph: &ContentGraph) -> (String, String, String) {
    let (title, body_text) = extract_searchable_entry_fields_in_graph(entry, graph);
    let combined = if !title.is_empty() && !body_text.is_empty() {
        format!("{title}\n\n{body_text}")
    } else if !title.is_empty() {
        title.clone()
    } else if !body_text.is_empty() {
        body_text.clone()
    } else {
        entry.slug.clone()
    };

    let doc_text: String = combined.chars().take(MAX_EMBEDDING_DOCUMENT_CHARS).collect();
    (title, body_text, doc_text)
}

/// Computes a deterministic domain-separated BLAKE3 digest over `(collection, site, doc_text)`
/// for incremental embedding skip detection.
#[must_use]
pub fn compute_embedding_content_hash(collection: &str, site: &str, doc_text: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"stoke.entry_embedding.v1\n");
    hasher.update((collection.len() as u64).to_le_bytes().as_slice());
    hasher.update(collection.as_bytes());
    hasher.update(b"\n");
    hasher.update((site.len() as u64).to_le_bytes().as_slice());
    hasher.update(site.as_bytes());
    hasher.update(b"\n");
    hasher.update(doc_text.as_bytes());
    hasher.finalize().to_hex().to_string()
}

/// Builds an XSS-safe HTML-escaped plain-text snippet for a semantic search hit.
#[must_use]
pub fn build_semantic_snippet(title: &str, body_text: &str, slug: &str) -> String {
    let source = if !body_text.trim().is_empty() {
        body_text.trim()
    } else if !title.trim().is_empty() {
        title.trim()
    } else {
        slug.trim()
    };

    let mut chars = source.chars();
    let excerpt: String = chars.by_ref().take(SEMANTIC_SNIPPET_MAX_CHARS).collect();
    let truncated = chars.next().is_some();
    let plain = if truncated {
        format!("{excerpt}...")
    } else {
        excerpt
    };
    sanitize_snippet_with_sentinels(&plain)
}

fn is_entry_publicly_visible_now(entry: &Entry, now: DateTime<Utc>) -> bool {
    entry.status == EntryStatus::Published && entry.published_at.is_none_or(|dt| dt <= now)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmbeddingStorageMode {
    /// PostgreSQL with native `pgvector` `vector(1536)` column and HNSW cosine index.
    PgVector,
    /// SQLite or vanilla PostgreSQL without `pgvector`: packed little-endian `f32` bytes in
    /// `embedding_blob` (`BLOB` / `BYTEA`).
    Blob,
}

#[derive(Debug, Clone)]
struct EmbeddingTargetInfo {
    provider: String,
    model: String,
    dimensions: u32,
    provider_override: Option<String>,
    model_override: Option<String>,
}

#[derive(Debug, Clone)]
struct PendingDocument {
    entry_id: String,
    collection: String,
    site: String,
    status: String,
    content_hash: String,
    text: String,
}

#[derive(Debug, FromRow)]
struct ExistingEmbeddingMeta {
    id: i64,
    entry_id: String,
    site: String,
    collection: String,
    status: String,
    content_hash: String,
    provider: String,
    model: String,
    dimensions: i32,
    vector_present: i64,
}

#[derive(Debug, FromRow)]
struct ExistingBlobEmbedding {
    id: i64,
    collection: String,
    status: String,
    content_hash: String,
    provider: String,
    model: String,
    dimensions: i32,
    embedding_blob: Option<Vec<u8>>,
}

#[derive(Debug, FromRow)]
struct BlobEmbeddingScanRow {
    id: i64,
    entry_id: String,
    collection: String,
    site: String,
    dimensions: i32,
    embedding_blob: Option<Vec<u8>>,
}

/// `laravel::ai::embeddings`-backed [`SemanticSearchIndex`] supporting PostgreSQL `pgvector`
/// HNSW `similar_to` and SQLite / vanilla PostgreSQL packed little-endian `f32` `BLOB`/`BYTEA`
/// cosine similarity.
///
/// Reads `self.content_store.config()` dynamically via `ArcSwap` by default so live CP Settings /
/// `config/stoke.yaml` reloads take effect immediately (including on long-lived HTTP `/mcp`
/// runtimes).
#[derive(Clone)]
pub struct LaravelSemanticSearch {
    ctx: Context,
    content_store: Arc<ContentStore>,
    config_override: Option<Arc<StokeConfig>>,
    connection: Option<String>,
    ai_env_baseline: Option<AiEnvBaseline>,
    host_ai_snapshot: Option<Ai>,
    ai_config_override: Option<Ai>,
    storage_mode: Arc<tokio::sync::OnceCell<EmbeddingStorageMode>>,
}

impl std::fmt::Debug for LaravelSemanticSearch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let cfg = self.active_config();
        f.debug_struct("LaravelSemanticSearch")
            .field("enabled", &cfg.ai.embeddings.enabled)
            .field("dimensions", &cfg.ai.embeddings.dimensions)
            .field("connection", &self.connection)
            .field("has_config_override", &self.config_override.is_some())
            .finish_non_exhaustive()
    }
}

impl LaravelSemanticSearch {
    /// Creates a new [`LaravelSemanticSearch`] reading live `config/stoke.yaml` updates directly
    /// from `content_store` via `ArcSwap`.
    #[must_use]
    pub fn from_store(ctx: Context, content_store: Arc<ContentStore>) -> Self {
        let ai_env_baseline = current_ai_env_baseline();
        let host_ai_snapshot = Context::current().map(|_| laravel::config().section::<Ai>().clone());
        Self {
            ctx,
            content_store,
            config_override: None,
            connection: None,
            ai_env_baseline,
            host_ai_snapshot,
            ai_config_override: None,
            storage_mode: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    /// Creates a new [`LaravelSemanticSearch`] bound to a booted Laravel [`Context`] with an
    /// explicit [`StokeConfig`] override (for standalone/CLI tests that pin a fixed config).
    #[must_use]
    pub fn new(
        ctx: Context,
        stoke_config: Arc<StokeConfig>,
        content_store: Arc<ContentStore>,
    ) -> Self {
        Self::from_store(ctx, content_store).with_config_override(stoke_config)
    }

    /// Creates a [`LaravelSemanticSearch`] from [`AppState`] and an explicit [`Context`] that
    /// reads `state.content_store.config()` dynamically on every call.
    #[must_use]
    pub fn from_state(state: &AppState, ctx: Context) -> Self {
        Self::from_store(ctx, Arc::clone(&state.content_store))
    }

    /// Creates a [`LaravelSemanticSearch`] from [`AppState`] using [`Context::current()`],
    /// returning `None` when called outside a booted Laravel application context.
    #[must_use]
    pub fn from_state_in_current_context(state: &AppState) -> Option<Self> {
        Context::current().map(|ctx| Self::from_state(state, ctx))
    }

    /// Pins an explicit [`StokeConfig`] override instead of reading `content_store.config()` live.
    #[must_use]
    pub fn with_config_override(mut self, stoke_config: Arc<StokeConfig>) -> Self {
        self.config_override = Some(stoke_config);
        self
    }

    /// Scopes all SQL queries and writes to a named connection registered on `db::manager()`
    /// (used when `stoke search:reindex --path <DIR>` or `stoke mcp --path <DIR>` targets an
    /// external workspace).
    #[must_use]
    pub fn with_connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self.storage_mode = Arc::new(tokio::sync::OnceCell::new());
        self
    }

    /// Supplies a workspace-specific [`Ai`] provider configuration (used for `--path <DIR>`).
    #[must_use]
    pub fn with_ai_config(mut self, ai_config: Ai) -> Self {
        self.ai_config_override = Some(ai_config);
        self
    }

    fn active_config(&self) -> Arc<StokeConfig> {
        self.config_override
            .as_ref()
            .map(Arc::clone)
            .unwrap_or_else(|| self.content_store.config())
    }

    async fn run_scoped<T, Fut>(&self, fut: Fut) -> Result<T, SearchError>
    where
        Fut: Future<Output = Result<T, SearchError>>,
    {
        let ctx = self.ctx.clone();
        let conn_name = self.connection.clone();
        ctx.scope(async move {
            if let Some(name) = conn_name {
                db::manager().using_connection(&name, fut).await
            } else {
                fut.await
            }
        })
        .await
    }

    fn resolve_target_in_scope(&self) -> Result<(Arc<StokeConfig>, EmbeddingTargetInfo), SearchError> {
        let stoke_config = self.active_config();
        let cfg = laravel::config();
        let host_ai = cfg.section::<Ai>();
        let effective_ai = match self.ai_config_override.as_ref() {
            Some(ai) => ai.clone(),
            None => build_ai_config_for_workspace(host_ai, &stoke_config)
                .map_err(SearchError::NotConfigured)?,
        };

        ensure_ai_capability(&stoke_config, &effective_ai, AiCapability::Embeddings)
            .map_err(|err| SearchError::NotConfigured(err.to_string()))?;

        let provider = provider_name_for_capability(&effective_ai, AiCapability::Embeddings)
            .trim()
            .to_owned();
        let model = effective_ai
            .provider(&provider)
            .and_then(|cfg| cfg.embedding_model())
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .ok_or_else(|| {
                SearchError::NotConfigured(format!(
                    "AI provider '{provider}' has no configured embedding model."
                ))
            })?
            .to_owned();

        let dimensions = stoke_config.ai.embeddings.dimensions;
        if dimensions == 0 {
            return Err(SearchError::Backend(
                "ai.embeddings.dimensions must be greater than zero".to_owned(),
            ));
        }

        let provider_override = (provider != host_ai.default_embeddings).then(|| provider.clone());
        let host_model = host_ai
            .provider(&provider)
            .and_then(|cfg| cfg.embedding_model())
            .unwrap_or("");
        let model_override =
            (provider_override.is_some() || model != host_model).then(|| model.clone());

        Ok((
            stoke_config,
            EmbeddingTargetInfo {
                provider,
                model,
                dimensions,
                provider_override,
                model_override,
            },
        ))
    }

    async fn detect_storage_mode(conn: &db::Connection) -> Result<EmbeddingStorageMode, SearchError> {
        if query_postgres_embedding_col_is_pgvector(conn).await? {
            Ok(EmbeddingStorageMode::PgVector)
        } else {
            Ok(EmbeddingStorageMode::Blob)
        }
    }

    async fn active_connection_and_storage_mode(
        &self,
    ) -> Result<(db::Connection, EmbeddingStorageMode), SearchError> {
        let conn = if let Some(ref name) = self.connection {
            db::manager().connection(name)
        } else {
            db::default_connection()
        }
        .map_err(|err| sanitized_backend_error("database connection unavailable", err))?;

        let has_table = conn
            .schema()
            .has_table("entry_embeddings")
            .await
            .map_err(|err| {
                sanitized_backend_error("failed to inspect entry_embeddings schema", err)
            })?;
        if !has_table {
            return Err(SearchError::NotConfigured(
                "Table 'entry_embeddings' is not migrated yet (run `stoke migrate --force`)."
                    .to_owned(),
            ));
        }

        let mode = *self
            .storage_mode
            .get_or_try_init(|| Self::detect_storage_mode(&conn))
            .await?;
        Ok((conn, mode))
    }

    fn validate_storage_dimensions(mode: EmbeddingStorageMode, dims: u32) -> Result<(), SearchError> {
        if mode == EmbeddingStorageMode::PgVector && dims != PGVECTOR_EMBEDDING_DIMENSIONS {
            return Err(SearchError::Backend(format!(
                "PostgreSQL pgvector entry_embeddings column requires {PGVECTOR_EMBEDDING_DIMENSIONS} dimensions, but ai.embeddings.dimensions is {dims}"
            )));
        }
        Ok(())
    }

    async fn check_daily_budget(&self, stoke_config: &StokeConfig) -> Result<(), SearchError> {
        match has_daily_token_budget_remaining(&stoke_config.ai).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(SearchError::Backend(
                "daily workspace AI token budget exhausted".to_owned(),
            )),
            Err(err) => Err(sanitized_backend_error(
                "failed to verify daily AI token budget",
                err,
            )),
        }
    }

    async fn fetch_existing_meta(
        conn: &db::Connection,
        mode: EmbeddingStorageMode,
        expected_dims: u32,
    ) -> Result<Vec<ExistingEmbeddingMeta>, SearchError> {
        let expected_blob_len = i64::from(expected_dims).saturating_mul(4);
        let rows = match mode {
            EmbeddingStorageMode::PgVector => {
                db::query!(
                    conn,
                    "SELECT id, entry_id, site, collection, status, content_hash, provider, model, dimensions, \
                     CASE WHEN embedding IS NOT NULL THEN 1 ELSE 0 END AS vector_present \
                     FROM entry_embeddings"
                )
                .select_as::<ExistingEmbeddingMeta>()
                .await
            }
            EmbeddingStorageMode::Blob => {
                db::query!(
                    conn,
                    "SELECT id, entry_id, site, collection, status, content_hash, provider, model, dimensions, \
                     CASE WHEN embedding_blob IS NOT NULL AND length(embedding_blob) = {expected_blob_len} THEN 1 ELSE 0 END AS vector_present \
                     FROM entry_embeddings"
                )
                .select_as::<ExistingEmbeddingMeta>()
                .await
            }
        }
        .map_err(|err| {
            sanitized_backend_error("failed to query existing entry_embeddings metadata", err)
        })?;
        Ok(rows)
    }

    fn filter_live_docs_for_persist(
        live_graph: &ContentGraph,
        docs: &[PendingDocument],
        vectors: Vec<laravel::ai::Embedding>,
    ) -> (
        Vec<PendingDocument>,
        Vec<laravel::ai::Embedding>,
        Vec<(String, String)>,
    ) {
        let mut valid_docs = Vec::with_capacity(docs.len());
        let mut valid_vectors = Vec::with_capacity(vectors.len());
        let mut deleted_keys = Vec::new();

        for (doc, vector) in docs.iter().zip(vectors) {
            let Some(live_entry) = live_graph
                .entries_by_id
                .get(&doc.entry_id)
                .filter(|e| e.site == doc.site)
            else {
                deleted_keys.push((doc.entry_id.clone(), doc.site.clone()));
                continue;
            };

            let (_title, _body, live_doc_text) =
                build_entry_embedding_text(live_entry, live_graph);
            let live_hash = compute_embedding_content_hash(
                &live_entry.collection,
                &live_entry.site,
                &live_doc_text,
            );
            if live_hash != doc.content_hash {
                // Live entry diverged while HTTP embeddings were in flight; skip stale write.
                continue;
            }

            let mut refreshed = doc.clone();
            refreshed.status = entry_status_slug(live_entry.status).to_owned();
            valid_docs.push(refreshed);
            valid_vectors.push(vector);
        }

        (valid_docs, valid_vectors, deleted_keys)
    }

    async fn prune_deleted_embedding_keys(
        keys: Vec<(String, String)>,
    ) -> Result<usize, SearchError> {
        if keys.is_empty() {
            return Ok(0);
        }
        let deleted = db::transaction(async move |_tx| {
            let mut total = 0u64;
            for (entry_id, site) in keys {
                total += EntryEmbedding::query()
                    .filter(EntryEmbedding::entry_id.eq(&entry_id))
                    .filter(EntryEmbedding::site.eq(&site))
                    .delete()
                    .await?;
            }
            Ok::<_, laravel::Error>(total)
        })
        .await
        .map_err(|err| {
            sanitized_backend_error("failed to prune deleted entry_embeddings rows", err)
        })?;
        Ok(usize::try_from(deleted).unwrap_or(0))
    }

    async fn persist_chunk_upserts(
        mode: EmbeddingStorageMode,
        docs: &[PendingDocument],
        vectors: &[laravel::ai::Embedding],
        provider: &str,
        model: &str,
        expected_dims: u32,
    ) -> Result<(), SearchError> {
        if docs.len() != vectors.len() {
            return Err(SearchError::Backend(format!(
                "embedding count mismatch: expected {}, got {}",
                docs.len(),
                vectors.len()
            )));
        }

        let dims_usize = expected_dims as usize;
        let dims_i32 = i32::try_from(expected_dims).map_err(|_| {
            SearchError::Backend(format!("embedding dimensions overflow i32: {expected_dims}"))
        })?;

        let now = laravel::now().timestamp();
        let mut upsert_rows = Vec::with_capacity(docs.len());
        for (doc, embedding) in docs.iter().zip(vectors.iter()) {
            let slice = embedding.as_slice();
            if slice.len() != dims_usize {
                return Err(SearchError::Backend(format!(
                    "embedding vector dimension mismatch for entry '{}' ({}): expected {dims_usize}, got {}",
                    doc.entry_id,
                    doc.site,
                    slice.len()
                )));
            }
            if !slice.iter().all(|v| v.is_finite()) {
                return Err(SearchError::Backend(format!(
                    "embedding provider returned non-finite vector components for entry '{}' ({})",
                    doc.entry_id, doc.site
                )));
            }

            let row_vals = match mode {
                EmbeddingStorageMode::PgVector => values! {
                    entry_id: doc.entry_id.clone(),
                    collection: doc.collection.clone(),
                    site: doc.site.clone(),
                    status: doc.status.clone(),
                    content_hash: doc.content_hash.clone(),
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                    dimensions: dims_i32,
                    embedding: Some(Vector::from(slice.to_vec())),
                    embedding_blob: Option::<Vec<u8>>::None,
                    created_at: now,
                    updated_at: now,
                },
                // Use `Option::<String>::None` for `embedding` so vanilla PostgreSQL (`TEXT`
                // column without `pgvector`) never receives a `vector` OID parameter.
                EmbeddingStorageMode::Blob => values! {
                    entry_id: doc.entry_id.clone(),
                    collection: doc.collection.clone(),
                    site: doc.site.clone(),
                    status: doc.status.clone(),
                    content_hash: doc.content_hash.clone(),
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                    dimensions: dims_i32,
                    embedding: Option::<String>::None,
                    embedding_blob: Some(pack_f32_le(slice)),
                    created_at: now,
                    updated_at: now,
                },
            };
            upsert_rows.push(row_vals);
        }

        db::transaction(async move |_tx| {
            db::table("entry_embeddings")
                .upsert(
                    upsert_rows,
                    ["entry_id", "site"],
                    [
                        "collection",
                        "status",
                        "content_hash",
                        "provider",
                        "model",
                        "dimensions",
                        "embedding",
                        "embedding_blob",
                        "updated_at",
                    ],
                )
                .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        .map_err(|err| sanitized_backend_error("failed to persist entry_embeddings", err))?;

        Ok(())
    }
}

impl SemanticSearchIndex for LaravelSemanticSearch {
    fn is_enabled(&self) -> bool {
        let stoke_config = self.active_config();
        if !stoke_config.ai.enabled || !stoke_config.ai.embeddings.enabled {
            return false;
        }
        let effective_ai = if let Some(ref ai) = self.ai_config_override {
            ai.clone()
        } else if Context::current().is_some() {
            let cfg = laravel::config();
            match build_ai_config_for_workspace(cfg.section::<Ai>(), &stoke_config) {
                Ok(ai) => ai,
                Err(_) => return false,
            }
        } else if let Some(ref baseline) = self.ai_env_baseline {
            match build_ai_config_from_baseline(baseline, &stoke_config) {
                Ok(ai) => ai,
                Err(_) => return false,
            }
        } else if let Some(ref ai) = self.host_ai_snapshot {
            match build_ai_config_for_workspace(ai, &stoke_config) {
                Ok(ai) => ai,
                Err(_) => return false,
            }
        } else {
            return false;
        };
        ensure_ai_capability(&stoke_config, &effective_ai, AiCapability::Embeddings).is_ok()
    }

    fn upsert_entry<'a>(
        &'a self,
        entry: &'a Entry,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<bool, SearchError>> {
        let entry_id = entry.id.clone();
        let collection = entry.collection.clone();
        let site = entry.site.clone();
        let status = entry_status_slug(entry.status).to_owned();
        let (_title, _body, doc_text) = build_entry_embedding_text(entry, graph);
        let content_hash = compute_embedding_content_hash(&collection, &site, &doc_text);

        Box::pin(async move {
            self.run_scoped(async move {
                let (stoke_config, target) = self.resolve_target_in_scope()?;
                let (_conn, mode) = self.active_connection_and_storage_mode().await?;
                Self::validate_storage_dimensions(mode, target.dimensions)?;

                let dims_i32 = i32::try_from(target.dimensions).map_err(|_| {
                    SearchError::Backend(format!(
                        "embedding dimensions overflow i32: {}",
                        target.dimensions
                    ))
                })?;

                match mode {
                    EmbeddingStorageMode::PgVector => {
                        let existing = EntryEmbedding::query()
                            .filter(EntryEmbedding::entry_id.eq(&entry_id))
                            .filter(EntryEmbedding::site.eq(&site))
                            .first()
                            .await
                            .map_err(|err| {
                                sanitized_backend_error("failed to query entry_embeddings", err)
                            })?;

                        if let Some(mut row_existing) = existing {
                            let vector_valid = row_existing
                                .embedding
                                .as_deref()
                                .is_some_and(|v| v.len() == target.dimensions as usize);
                            if vector_valid
                                && row_existing.content_hash == content_hash
                                && row_existing.provider == target.provider
                                && row_existing.model == target.model
                                && row_existing.dimensions == dims_i32
                            {
                                if row_existing.status != status
                                    || row_existing.collection != collection
                                {
                                    let new_status = status.clone();
                                    let new_collection = collection.clone();
                                    db::transaction(async move |_tx| {
                                        update!(row_existing {
                                            status: new_status,
                                            collection: new_collection,
                                        })
                                        .await?;
                                        Ok::<_, laravel::Error>(())
                                    })
                                    .await
                                    .map_err(|err| {
                                        sanitized_backend_error(
                                            "failed to update entry_embeddings metadata",
                                            err,
                                        )
                                    })?;
                                }
                                return Ok(false);
                            }
                        }
                    }
                    EmbeddingStorageMode::Blob => {
                        let existing: Option<ExistingBlobEmbedding> =
                            db::table("entry_embeddings")
                                .select([
                                    "id",
                                    "collection",
                                    "status",
                                    "content_hash",
                                    "provider",
                                    "model",
                                    "dimensions",
                                    "embedding_blob",
                                ])
                                .filter(EntryEmbedding::entry_id.eq(&entry_id))
                                .filter(EntryEmbedding::site.eq(&site))
                                .first()
                                .await
                                .map_err(|err| {
                                    sanitized_backend_error(
                                        "failed to query entry_embeddings",
                                        err,
                                    )
                                })?;

                        if let Some(row_existing) = existing {
                            let vector_valid = row_existing.embedding_blob.as_deref().is_some_and(
                                |b| {
                                    unpack_f32_le_expected_dims(b, target.dimensions as usize)
                                        .is_some()
                                },
                            );
                            if vector_valid
                                && row_existing.content_hash == content_hash
                                && row_existing.provider == target.provider
                                && row_existing.model == target.model
                                && row_existing.dimensions == dims_i32
                            {
                                if row_existing.status != status
                                    || row_existing.collection != collection
                                {
                                    let row_id = row_existing.id;
                                    let new_status = status.clone();
                                    let new_collection = collection.clone();
                                    let now = laravel::now().timestamp();
                                    db::transaction(async move |_tx| {
                                        db::table("entry_embeddings")
                                            .filter(EntryEmbedding::id.eq(row_id))
                                            .update(values! {
                                                status: new_status,
                                                collection: new_collection,
                                                updated_at: now,
                                            })
                                            .await?;
                                        Ok::<_, laravel::Error>(())
                                    })
                                    .await
                                    .map_err(|err| {
                                        sanitized_backend_error(
                                            "failed to update entry_embeddings metadata",
                                            err,
                                        )
                                    })?;
                                }
                                return Ok(false);
                            }
                        }
                    }
                }

                self.check_daily_budget(&stoke_config).await?;

                let mut pending = laravel::ai::embed(doc_text.as_str())
                    .for_document()
                    .dimensions(target.dimensions);
                if let Some(ref provider) = target.provider_override {
                    pending = pending.provider(provider.clone());
                }
                if let Some(ref model) = target.model_override {
                    pending = pending.model(model.clone());
                }
                pending = if stoke_config.ai.embeddings.cache_ttl_days > 0 {
                    pending.cache()
                } else {
                    pending.without_cache()
                };

                let response = pending.await.map_err(|err| {
                    sanitized_backend_error("embedding generation failed", err)
                })?;

                let doc = PendingDocument {
                    entry_id,
                    collection,
                    site,
                    status,
                    content_hash,
                    text: doc_text,
                };
                // Re-check live `ContentGraph` right before persisting so entries deleted or
                // edited while HTTP embeddings were in flight are pruned/skipped instead of
                // resurrecting deleted rows or overwriting newer content with stale vectors.
                let live_graph = self.content_store.load();
                let (valid_docs, valid_vectors, deleted_keys) =
                    Self::filter_live_docs_for_persist(
                        &live_graph,
                        &[doc],
                        vec![response.embedding],
                    );
                if !deleted_keys.is_empty() {
                    let _ = Self::prune_deleted_embedding_keys(deleted_keys).await?;
                    return Ok(false);
                }
                if valid_docs.is_empty() {
                    return Ok(false);
                }
                // Persist configured `(target.provider, target.model)` consistently so
                // canonicalized/versioned upstream response names (e.g. `models/...`) never
                // break incremental BLAKE3 hash-skip or query-time SQL filters.
                Self::persist_chunk_upserts(
                    mode,
                    &valid_docs,
                    &valid_vectors,
                    &target.provider,
                    &target.model,
                    target.dimensions,
                )
                .await?;

                Ok(true)
            })
            .await
        })
    }

    fn remove_entry<'a>(
        &'a self,
        entry_id: &'a str,
        site: Option<&'a str>,
    ) -> BoxFuture<'a, Result<usize, SearchError>> {
        let entry_id = entry_id.to_owned();
        let site = site.map(str::to_owned);
        Box::pin(async move {
            self.run_scoped(async move {
                let conn = if let Some(ref name) = self.connection {
                    db::manager().connection(name)
                } else {
                    db::default_connection()
                }
                .map_err(|err| sanitized_backend_error("database connection unavailable", err))?;

                if !conn
                    .schema()
                    .has_table("entry_embeddings")
                    .await
                    .unwrap_or(false)
                {
                    return Ok(0);
                }

                let deleted = db::transaction(async move |_tx| {
                    let mut q =
                        EntryEmbedding::query().filter(EntryEmbedding::entry_id.eq(&entry_id));
                    if let Some(ref s) = site {
                        q = q.filter(EntryEmbedding::site.eq(s));
                    }
                    q.delete().await
                })
                .await
                .map_err(|err| {
                    sanitized_backend_error("failed to delete entry_embeddings row", err)
                })?;

                Ok(usize::try_from(deleted).unwrap_or(0))
            })
            .await
        })
    }

    fn rebuild_all<'a>(
        &'a self,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<SemanticRebuildReport, SearchError>> {
        let mut entries: Vec<&Entry> = graph.entries_by_id.values().map(Arc::as_ref).collect();
        entries.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.site.cmp(&b.site)));

        let prepared: Vec<PendingDocument> = entries
            .into_iter()
            .map(|entry| {
                let (_title, _body, doc_text) = build_entry_embedding_text(entry, graph);
                let content_hash =
                    compute_embedding_content_hash(&entry.collection, &entry.site, &doc_text);
                PendingDocument {
                    entry_id: entry.id.clone(),
                    collection: entry.collection.clone(),
                    site: entry.site.clone(),
                    status: entry_status_slug(entry.status).to_owned(),
                    content_hash,
                    text: doc_text,
                }
            })
            .collect();

        Box::pin(async move {
            self.run_scoped(async move {
                let (stoke_config, target) = self.resolve_target_in_scope()?;
                let (conn, mode) = self.active_connection_and_storage_mode().await?;
                Self::validate_storage_dimensions(mode, target.dimensions)?;

                let dims_i32 = i32::try_from(target.dimensions).map_err(|_| {
                    SearchError::Backend(format!(
                        "embedding dimensions overflow i32: {}",
                        target.dimensions
                    ))
                })?;

                let existing_rows =
                    Self::fetch_existing_meta(&conn, mode, target.dimensions).await?;
                let existing_by_key: HashMap<(String, String), ExistingEmbeddingMeta> =
                    existing_rows
                        .into_iter()
                        .map(|r| ((r.entry_id.clone(), r.site.clone()), r))
                        .collect();

                let mut live_keys: HashSet<(String, String)> =
                    HashSet::with_capacity(prepared.len());
                let mut to_embed: Vec<PendingDocument> = Vec::new();
                let mut metadata_updates: Vec<(i64, String, String)> = Vec::new();
                let mut report = SemanticRebuildReport::default();

                for doc in prepared {
                    let key = (doc.entry_id.clone(), doc.site.clone());
                    live_keys.insert(key.clone());

                    if let Some(existing) = existing_by_key.get(&key)
                        && existing.vector_present != 0
                        && existing.content_hash == doc.content_hash
                        && existing.provider == target.provider
                        && existing.model == target.model
                        && existing.dimensions == dims_i32
                    {
                        if existing.status != doc.status || existing.collection != doc.collection {
                            metadata_updates.push((
                                existing.id,
                                doc.collection.clone(),
                                doc.status.clone(),
                            ));
                        }
                        report.skipped += 1;
                        continue;
                    }

                    to_embed.push(doc);
                }

                let stale_ids: Vec<i64> = existing_by_key
                    .iter()
                    .filter(|(key, _)| !live_keys.contains(*key))
                    .map(|(_, row)| row.id)
                    .collect();

                if !metadata_updates.is_empty() || !stale_ids.is_empty() {
                    let removed = db::transaction(async move |_tx| {
                        let now = laravel::now().timestamp();
                        for (id, collection, status) in metadata_updates {
                            EntryEmbedding::query()
                                .filter(EntryEmbedding::id.eq(id))
                                .update()
                                .collection(collection)
                                .status(status)
                                .updated_at(now)
                                .await?;
                        }
                        let mut deleted_total = 0u64;
                        for chunk in stale_ids.chunks(250) {
                            let ids: Vec<i64> = chunk.to_vec();
                            deleted_total += EntryEmbedding::query()
                                .filter(EntryEmbedding::id.is_in(ids))
                                .delete()
                                .await?;
                        }
                        Ok::<_, laravel::Error>(deleted_total)
                    })
                    .await
                    .map_err(|err| {
                        sanitized_backend_error(
                            "failed to synchronize entry_embeddings metadata/deletions",
                            err,
                        )
                    })?;
                    report.removed = usize::try_from(removed).unwrap_or(0);
                }

                if to_embed.is_empty() {
                    return Ok(report);
                }

                self.check_daily_budget(&stoke_config).await?;

                let texts: Vec<String> = to_embed.iter().map(|d| d.text.clone()).collect();
                let mut pending = laravel::ai::embeddings(texts)
                    .for_document()
                    .dimensions(target.dimensions)
                    .batch(EMBEDDING_BATCH_SIZE)
                    .concurrency(EMBEDDING_CONCURRENCY);
                if let Some(ref provider) = target.provider_override {
                    pending = pending.provider(provider.clone());
                }
                if let Some(ref model) = target.model_override {
                    pending = pending.model(model.clone());
                }
                pending = if stoke_config.ai.embeddings.cache_ttl_days > 0 {
                    pending.cache()
                } else {
                    pending.without_cache()
                };

                let mut processed_docs = 0usize;
                let mut stream = pending.stream();
                while let Some(batch_result) = stream.next().await {
                    let batch = batch_result.map_err(|err| {
                        sanitized_backend_error("streaming embeddings batch failed", err)
                    })?;
                    let batch_len = batch.embeddings.len();
                    let start = batch.offset;
                    let end = start.checked_add(batch_len).ok_or_else(|| {
                        SearchError::Backend("embedding batch offset overflow".to_owned())
                    })?;
                    if end > to_embed.len() {
                        return Err(SearchError::Backend(format!(
                            "embedding batch slice {start}..{end} out of bounds for {} documents",
                            to_embed.len()
                        )));
                    }

                    let slice_docs = &to_embed[start..end];
                    // Re-check live `ContentGraph` per chunk so entries deleted or edited while
                    // HTTP embeddings were in flight are pruned/skipped rather than persisted stale.
                    let live_graph = self.content_store.load();
                    let (valid_docs, valid_vectors, deleted_keys) =
                        Self::filter_live_docs_for_persist(&live_graph, slice_docs, batch.embeddings);
                    if !valid_docs.is_empty() {
                        Self::persist_chunk_upserts(
                            mode,
                            &valid_docs,
                            &valid_vectors,
                            &target.provider,
                            &target.model,
                            target.dimensions,
                        )
                        .await?;
                        report.indexed += valid_docs.len();
                    }
                    if !deleted_keys.is_empty() {
                        report.removed +=
                            Self::prune_deleted_embedding_keys(deleted_keys).await?;
                    }
                    processed_docs = processed_docs.saturating_add(batch_len);

                    // Re-check daily token budget between streamed batches so large corpus
                    // rebuilds halt promptly when workspace spend reaches the configured cap.
                    if processed_docs < to_embed.len() {
                        self.check_daily_budget(&stoke_config).await?;
                    }
                }

                Ok(report)
            })
            .await
        })
    }

    fn search_similar<'a>(
        &'a self,
        query: &'a str,
        collection: Option<&'a str>,
        site: Option<&'a str>,
        published_only: bool,
        min_similarity: f64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
        let collections = collection
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()]);
        let sites = site
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.to_owned()]);
        self.search_similar_internal(query, collections, sites, published_only, min_similarity, limit)
    }

    fn search_similar_scoped<'a>(
        &'a self,
        query: &'a str,
        collections: Option<&'a [&'a str]>,
        sites: Option<&'a [&'a str]>,
        published_only: bool,
        min_similarity: f64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
        let collections_owned = collections.map(|slice| {
            slice
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        let sites_owned = sites.map(|slice| {
            slice
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
        self.search_similar_internal(
            query,
            collections_owned,
            sites_owned,
            published_only,
            min_similarity,
            limit,
        )
    }
}

/// Lightweight candidate wrapper ordering scored keys worst-first for a bounded top-`k`
/// [`BinaryHeap`]: `peek()` is the current threshold element and `pop()` always evicts the
/// lowest-scoring (or lexicographically largest on ties) candidate without extracting titles or
/// snippets until the final `<= limit` results are materialized.
#[derive(Debug, Clone)]
struct WorstFirstCandidate {
    score: f64,
    entry_id: String,
    collection: String,
    site: String,
}

impl PartialEq for WorstFirstCandidate {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for WorstFirstCandidate {}

impl PartialOrd for WorstFirstCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WorstFirstCandidate {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.entry_id.cmp(&other.entry_id))
            .then_with(|| self.site.cmp(&other.site))
            .then_with(|| self.collection.cmp(&other.collection))
    }
}

impl LaravelSemanticSearch {
    fn search_similar_internal<'a>(
        &'a self,
        query: &'a str,
        collections: Option<Vec<String>>,
        sites: Option<Vec<String>>,
        published_only: bool,
        min_similarity: f64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
        let trimmed_query: String = query.trim().chars().take(MAX_SEARCH_QUERY_CHARS).collect();

        Box::pin(async move {
            self.run_scoped(async move {
                // Always verify AI embeddings readiness first so disabled workspaces return
                // `SearchError::NotConfigured` consistently.
                let (stoke_config, target) = self.resolve_target_in_scope()?;
                let (_conn, mode) = self.active_connection_and_storage_mode().await?;
                Self::validate_storage_dimensions(mode, target.dimensions)?;

                if !min_similarity.is_finite() {
                    return Err(SearchError::InvalidQuery(
                        "min_similarity must be a finite number".to_owned(),
                    ));
                }
                let clamped_min_sim = min_similarity.clamp(-1.0, 1.0);

                if trimmed_query.is_empty()
                    || limit == 0
                    || collections.as_ref().is_some_and(Vec::is_empty)
                    || sites.as_ref().is_some_and(Vec::is_empty)
                {
                    return Ok(Vec::new());
                }

                self.check_daily_budget(&stoke_config).await?;

                let mut pending = laravel::ai::embed(trimmed_query.as_str())
                    .for_query()
                    .dimensions(target.dimensions);
                if let Some(ref provider) = target.provider_override {
                    pending = pending.provider(provider.clone());
                }
                if let Some(ref model) = target.model_override {
                    pending = pending.model(model.clone());
                }
                pending = if stoke_config.ai.embeddings.cache_ttl_days > 0 {
                    pending.cache()
                } else {
                    pending.without_cache()
                };

                let query_response = pending.await.map_err(|err| {
                    sanitized_backend_error("query embedding generation failed", err)
                })?;

                let query_vec = query_response.embedding.as_slice();
                let expected_dims = target.dimensions as usize;
                if query_vec.len() != expected_dims || !query_vec.iter().all(|v| v.is_finite()) {
                    return Err(SearchError::Backend(format!(
                        "query embedding vector mismatch: expected {expected_dims} finite floats, got {}",
                        query_vec.len()
                    )));
                }

                let dims_i32 = i32::try_from(target.dimensions).map_err(|_| {
                    SearchError::Backend(format!(
                        "embedding dimensions overflow i32: {}",
                        target.dimensions
                    ))
                })?;

                let graph = self.content_store.load();
                let now = Utc::now();

                match mode {
                    EmbeddingStorageMode::PgVector => {
                        let fetch_limit = if published_only {
                            limit.saturating_mul(4).min(250.max(limit))
                        } else {
                            limit.saturating_mul(2).min(250.max(limit))
                        };

                        let mut q = EntryEmbedding::query()
                            .filter(EntryEmbedding::embedding.is_not_null())
                            .filter(EntryEmbedding::dimensions.eq(dims_i32))
                            .filter(EntryEmbedding::provider.eq(&target.provider))
                            .filter(EntryEmbedding::model.eq(&target.model));
                        if let Some(ref cols) = collections {
                            if cols.len() == 1 {
                                q = q.filter(EntryEmbedding::collection.eq(&cols[0]));
                            } else {
                                q = q.filter(EntryEmbedding::collection.is_in(cols.clone()));
                            }
                        }
                        if let Some(ref site_list) = sites {
                            if site_list.len() == 1 {
                                q = q.filter(EntryEmbedding::site.eq(&site_list[0]));
                            } else {
                                q = q.filter(EntryEmbedding::site.is_in(site_list.clone()));
                            }
                        }
                        if published_only {
                            q = q.filter(EntryEmbedding::status.eq("published"));
                        }

                        let rows = q
                            .similar_to(
                                EntryEmbedding::embedding,
                                &query_response,
                                clamped_min_sim,
                            )
                            .limit(u64::try_from(fetch_limit).unwrap_or(u64::MAX))
                            .get()
                            .await
                            .map_err(|err| {
                                sanitized_backend_error(
                                    "PostgreSQL vector similarity query failed",
                                    err,
                                )
                            })?;

                        let mut hits = Vec::with_capacity(rows.len().min(limit));
                        for row in rows {
                            let Some(row_vec) = row.embedding.as_deref() else {
                                continue;
                            };
                            let Some(score) = cosine_similarity_f32(query_vec, row_vec) else {
                                continue;
                            };
                            if score < clamped_min_sim {
                                continue;
                            }
                            if let Some(hit) = materialize_hit_from_key(
                                &row.entry_id,
                                &row.collection,
                                &row.site,
                                score,
                                &graph,
                                published_only,
                                now,
                            ) {
                                hits.push(hit);
                            }
                        }

                        hits.sort_by(|a, b| {
                            b.score
                                .total_cmp(&a.score)
                                .then_with(|| a.entry_id.cmp(&b.entry_id))
                                .then_with(|| a.site.cmp(&b.site))
                        });
                        hits.truncate(limit);
                        Ok(hits)
                    }
                    EmbeddingStorageMode::Blob => {
                        let query_vec_arc = Arc::new(query_vec.to_vec());
                        let mut top_heap: BinaryHeap<WorstFirstCandidate> =
                            BinaryHeap::with_capacity(limit.saturating_add(1));
                        let mut last_id: i64 = 0;

                        loop {
                            let mut q = db::table("entry_embeddings")
                                .select([
                                    "id",
                                    "entry_id",
                                    "collection",
                                    "site",
                                    "dimensions",
                                    "embedding_blob",
                                ])
                                .filter(EntryEmbedding::id.gt(last_id))
                                .filter(EntryEmbedding::embedding_blob.is_not_null())
                                .filter(EntryEmbedding::dimensions.eq(dims_i32))
                                .filter(EntryEmbedding::provider.eq(&target.provider))
                                .filter(EntryEmbedding::model.eq(&target.model));
                            if let Some(ref cols) = collections {
                                if cols.len() == 1 {
                                    q = q.filter(EntryEmbedding::collection.eq(&cols[0]));
                                } else {
                                    q = q.filter(EntryEmbedding::collection.is_in(cols.clone()));
                                }
                            }
                            if let Some(ref site_list) = sites {
                                if site_list.len() == 1 {
                                    q = q.filter(EntryEmbedding::site.eq(&site_list[0]));
                                } else {
                                    q = q.filter(EntryEmbedding::site.is_in(site_list.clone()));
                                }
                            }
                            if published_only {
                                q = q.filter(EntryEmbedding::status.eq("published"));
                            }

                            let chunk: Vec<BlobEmbeddingScanRow> = q
                                .order_by(EntryEmbedding::id.asc())
                                .limit(SQLITE_VECTOR_SCAN_CHUNK_SIZE)
                                .get()
                                .await
                                .map_err(|err| {
                                    sanitized_backend_error(
                                        "entry_embeddings blob scan query failed",
                                        err,
                                    )
                                })?;

                            if chunk.is_empty() {
                                break;
                            }
                            last_id = chunk.last().map_or(last_id, |r| r.id);
                            let is_last_chunk =
                                chunk.len() < usize::try_from(SQLITE_VECTOR_SCAN_CHUNK_SIZE).unwrap_or(256);

                            // Offload zero-allocation streaming cosine math off the Tokio executor.
                            let qv = Arc::clone(&query_vec_arc);
                            let scored = tokio::task::spawn_blocking(move || {
                                let mut query_norm_sq = 0.0_f64;
                                for &x in qv.iter() {
                                    if !x.is_finite() {
                                        return Vec::new();
                                    }
                                    let xf = f64::from(x);
                                    query_norm_sq += xf * xf;
                                }
                                if !query_norm_sq.is_finite() || query_norm_sq <= 0.0 {
                                    return Vec::new();
                                }

                                let mut matches: Vec<(f64, String, String, String)> = Vec::new();
                                for row in chunk {
                                    if row.dimensions != dims_i32 {
                                        continue;
                                    }
                                    let Some(blob) = row.embedding_blob.as_deref() else {
                                        continue;
                                    };
                                    if blob.len() != expected_dims.saturating_mul(4) {
                                        continue;
                                    }
                                    let Some(score) =
                                        cosine_similarity_f32_le_bytes(&qv, query_norm_sq, blob)
                                    else {
                                        continue;
                                    };
                                    if score >= clamped_min_sim {
                                        matches.push((
                                            score,
                                            row.entry_id,
                                            row.collection,
                                            row.site,
                                        ));
                                    }
                                }
                                matches
                            })
                            .await
                            .map_err(|err| {
                                sanitized_backend_error("SQLite vector scoring task panicked", err)
                            })?;

                            for (score, entry_id, col, s) in scored {
                                if top_heap.len() >= limit
                                    && let Some(worst) = top_heap.peek()
                                    && score < worst.score
                                {
                                    continue;
                                }

                                let Some(entry) = graph.entries_by_id.get(&entry_id) else {
                                    continue;
                                };
                                if entry.site != s || entry.collection != col {
                                    continue;
                                }
                                if published_only && !is_entry_publicly_visible_now(entry, now) {
                                    continue;
                                }

                                let candidate = WorstFirstCandidate {
                                    score,
                                    entry_id,
                                    collection: col,
                                    site: s,
                                };
                                if top_heap.len() >= limit {
                                    if let Some(worst) = top_heap.peek()
                                        && candidate >= *worst
                                    {
                                        continue;
                                    }
                                    top_heap.push(candidate);
                                    top_heap.pop();
                                } else {
                                    top_heap.push(candidate);
                                }
                            }

                            if is_last_chunk {
                                break;
                            }
                        }

                        // Materialize titles and snippets strictly for the final `<= limit` top-k entries.
                        let mut hits: Vec<SemanticHit> = Vec::with_capacity(top_heap.len());
                        for candidate in top_heap {
                            if let Some(hit) = materialize_hit_from_key(
                                &candidate.entry_id,
                                &candidate.collection,
                                &candidate.site,
                                candidate.score,
                                &graph,
                                published_only,
                                now,
                            ) {
                                hits.push(hit);
                            }
                        }
                        hits.sort_by(|a, b| {
                            b.score
                                .total_cmp(&a.score)
                                .then_with(|| a.entry_id.cmp(&b.entry_id))
                                .then_with(|| a.site.cmp(&b.site))
                        });
                        Ok(hits)
                    }
                }
            })
            .await
        })
    }
}

fn materialize_hit_from_key(
    entry_id: &str,
    collection: &str,
    site: &str,
    score: f64,
    graph: &ContentGraph,
    published_only: bool,
    now: DateTime<Utc>,
) -> Option<SemanticHit> {
    let entry = graph.entries_by_id.get(entry_id)?;
    if entry.site != site || entry.collection != collection {
        return None;
    }
    if published_only && !is_entry_publicly_visible_now(entry, now) {
        return None;
    }

    let (title, body_text) = extract_searchable_entry_fields_in_graph(entry, graph);
    let display_title = if title.is_empty() {
        entry.slug.clone()
    } else {
        title.clone()
    };
    let snippet = build_semantic_snippet(&display_title, &body_text, &entry.slug);

    Some(SemanticHit {
        entry_id: entry.id.clone(),
        collection: entry.collection.clone(),
        site: entry.site.clone(),
        title: display_title,
        slug: entry.slug.clone(),
        snippet,
        score,
    })
}

/// Unique queued job incrementally reindexing (or pruning on delete) a single `(entry_id, site)`
/// vector embedding on the `"ai"` queue (`R8.1` Wave 4).
///
/// Keyed by `"{entry_id}:{site}"` with `unique_for = 5.minutes()`, collapsing bursts of rapid
/// saves into a single embedding update while respecting `laravel-rust v0.5.0`'s `Option<JobId>`
/// unique-lock absorption semantics.
///
/// **Coalescing note:** If a second save arrives while a worker has already started embedding an
/// older snapshot within the `unique_for` window, the duplicate dispatch is absorbed (`Ok(None)`)
/// to cap embedding churn; a subsequent edit after the window or periodic
/// `stoke search:reindex --semantic` reconciles any missed tail update.
#[derive(Debug, Clone, Queueable)]
pub struct ReindexEntryEmbeddingJob {
    /// Entry unique ID to reindex or delete from `entry_embeddings`.
    pub entry_id: String,
    /// Site handle for the entry.
    pub site: String,
}

impl ReindexEntryEmbeddingJob {
    /// Constructs a new [`ReindexEntryEmbeddingJob`] for `(entry_id, site)`.
    #[must_use]
    pub fn new(entry_id: impl Into<String>, site: impl Into<String>) -> Self {
        Self {
            entry_id: entry_id.into(),
            site: site.into(),
        }
    }
}

#[laravel::queue::job(queue = "ai", tries = 3, unique_for = 5.minutes())]
impl ReindexEntryEmbeddingJob {
    fn unique_id(&self) -> String {
        format!("{}:{}", self.entry_id, self.site)
    }

    async fn handle(self, state: Inject<AppState>) -> laravel::Result<()> {
        let live_config = state.content_store.config();
        if !live_config.ai.embeddings.enabled {
            return Ok(());
        }
        let Some(semantic) = LaravelSemanticSearch::from_state_in_current_context(&state) else {
            return Ok(());
        };

        let graph = state.content_store.load();
        let initial_hash = if let Some(entry) = graph
            .entries_by_id
            .get(&self.entry_id)
            .filter(|e| e.site == self.site)
        {
            if !live_config.ai.enabled {
                return Ok(());
            }
            let (_t, _b, doc_text) = build_entry_embedding_text(entry, &graph);
            let hash = compute_embedding_content_hash(&entry.collection, &entry.site, &doc_text);
            match semantic.upsert_entry(entry, &graph).await {
                Ok(_) => Some(hash),
                Err(SearchError::NotConfigured(msg)) => {
                    tracing::debug!(
                        target: "stoke::search::semantic",
                        entry_id = %self.entry_id,
                        site = %self.site,
                        reason = %msg,
                        "skipping ReindexEntryEmbeddingJob because semantic search is not configured"
                    );
                    return Ok(());
                }
                Err(err) => {
                    return Err(std::io::Error::other(
                        crate::services::ai_audit::sanitize_error(&err.to_string()),
                    )
                    .into());
                }
            }
        } else {
            // Prune deleted entry rows directly from SQL with zero external API calls.
            match semantic.remove_entry(&self.entry_id, Some(&self.site)).await {
                Ok(_) | Err(SearchError::NotConfigured(_)) => None,
                Err(err) => {
                    return Err(std::io::Error::other(
                        crate::services::ai_audit::sanitize_error(&err.to_string()),
                    )
                    .into());
                }
            }
        };

        // Re-check live graph before releasing the `unique_for` lock so a concurrent delete or
        // edit absorbed during execution is reconciled immediately with at most one bounded pass.
        let after_graph = state.content_store.load();
        match after_graph
            .entries_by_id
            .get(&self.entry_id)
            .filter(|e| e.site == self.site)
        {
            None => {
                if initial_hash.is_some() {
                    match semantic.remove_entry(&self.entry_id, Some(&self.site)).await {
                        Ok(_) | Err(SearchError::NotConfigured(_)) => {}
                        Err(err) => {
                            return Err(std::io::Error::other(
                                crate::services::ai_audit::sanitize_error(&err.to_string()),
                            )
                            .into());
                        }
                    }
                }
            }
            Some(after_entry) => {
                let after_cfg = state.content_store.config();
                if after_cfg.ai.enabled && after_cfg.ai.embeddings.enabled {
                    let (_t, _b, after_doc) = build_entry_embedding_text(after_entry, &after_graph);
                    let after_hash = compute_embedding_content_hash(
                        &after_entry.collection,
                        &after_entry.site,
                        &after_doc,
                    );
                    if initial_hash.as_deref() != Some(after_hash.as_str()) {
                        match semantic.upsert_entry(after_entry, &after_graph).await {
                            Ok(_) | Err(SearchError::NotConfigured(_)) => {}
                            Err(err) => {
                                return Err(std::io::Error::other(
                                    crate::services::ai_audit::sanitize_error(&err.to_string()),
                                )
                                .into());
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

/// Unique debounced job reconciling all operational `entry_embeddings` rows against the active
/// [`ContentGraph`] after a full [`StoreEvent::GraphReloaded`] (e.g. external edits, `git pull`,
/// or `config/stoke.yaml` reload) when `ai.embeddings.auto_index_on_save` is enabled.
///
/// Keyed by `"workspace"` with `unique_for = 5.minutes()` so bursts of reloads collapse into a
/// single incremental BLAKE3-hashed `rebuild_all` pass while respecting `Option<JobId>`.
#[derive(Debug, Clone, Queueable)]
pub struct ReconcileSemanticEmbeddingsJob {
    /// `ContentGraph::generation` that triggered this reconciliation pass.
    pub generation: u64,
}

impl ReconcileSemanticEmbeddingsJob {
    /// Constructs a new [`ReconcileSemanticEmbeddingsJob`] for `generation`.
    #[must_use]
    pub const fn new(generation: u64) -> Self {
        Self { generation }
    }
}

#[laravel::queue::job(queue = "ai", tries = 3, unique_for = 5.minutes())]
impl ReconcileSemanticEmbeddingsJob {
    fn unique_id(&self) -> String {
        "workspace".to_owned()
    }

    async fn handle(self, state: Inject<AppState>) -> laravel::Result<()> {
        let live_config = state.content_store.config();
        if !live_config.ai.enabled
            || !live_config.ai.embeddings.enabled
            || !live_config.ai.embeddings.auto_index_on_save
        {
            return Ok(());
        }
        let Some(semantic) = LaravelSemanticSearch::from_state_in_current_context(&state) else {
            return Ok(());
        };

        let graph = state.content_store.load();
        let gen_before = graph.generation;
        match semantic.rebuild_all(&graph).await {
            Ok(report) => {
                tracing::debug!(
                    target: "stoke::search::semantic",
                    generation = self.generation,
                    indexed = report.indexed,
                    skipped = report.skipped,
                    removed = report.removed,
                    "reconciled semantic embeddings after GraphReloaded"
                );
            }
            Err(SearchError::NotConfigured(msg)) => {
                tracing::debug!(
                    target: "stoke::search::semantic",
                    generation = self.generation,
                    reason = %msg,
                    "skipping ReconcileSemanticEmbeddingsJob because semantic search is not configured"
                );
                return Ok(());
            }
            Err(err) => {
                return Err(std::io::Error::other(
                    crate::services::ai_audit::sanitize_error(&err.to_string()),
                )
                .into());
            }
        }

        // If `ContentGraph::generation` advanced while `rebuild_all` was in flight, run one
        // bounded catch-up pass before releasing the `"workspace"` `unique_for` lock.
        let after_graph = state.content_store.load();
        if after_graph.generation != gen_before {
            let after_cfg = state.content_store.config();
            if after_cfg.ai.enabled
                && after_cfg.ai.embeddings.enabled
                && after_cfg.ai.embeddings.auto_index_on_save
            {
                match semantic.rebuild_all(&after_graph).await {
                    Ok(catchup) => {
                        tracing::debug!(
                            target: "stoke::search::semantic",
                            generation_before = gen_before,
                            generation_after = after_graph.generation,
                            indexed = catchup.indexed,
                            skipped = catchup.skipped,
                            removed = catchup.removed,
                            "completed catch-up semantic reconciliation after concurrent graph reload"
                        );
                    }
                    Err(SearchError::NotConfigured(_)) => {}
                    Err(err) => {
                        return Err(std::io::Error::other(
                            crate::services::ai_audit::sanitize_error(&err.to_string()),
                        )
                        .into());
                    }
                }
            }
        }

        Ok(())
    }
}

/// Out-of-context auto-index work item forwarded from [`ContentStore`] hooks (e.g.
/// `ContentWatcher`) into [`spawn_auto_index_out_of_context_worker`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoIndexEvent {
    /// Incrementally upsert or prune a single `(entry_id, site)` embedding.
    Entry {
        /// Entry unique ID.
        entry_id: String,
        /// Site handle.
        site: String,
    },
    /// Reconcile the workspace's `entry_embeddings` after a `StoreEvent::GraphReloaded`.
    Reconcile {
        /// `ContentGraph::generation` that triggered the reload.
        generation: u64,
    },
}

/// Dispatches [`ReindexEntryEmbeddingJob`] for `(entry_id, site)` inside an active Laravel
/// context, safely handling `v0.5.0`'s `Ok(None)` unique-lock absorption without failing callers.
pub async fn dispatch_reindex_entry_embedding(entry_id: String, site: String) {
    let job = ReindexEntryEmbeddingJob::new(entry_id.clone(), site.clone());
    match job.dispatch().await {
        Ok(Some(job_id)) => {
            tracing::debug!(
                target: "stoke::search::semantic",
                entry_id = %entry_id,
                site = %site,
                job_id = %job_id,
                "queued ReindexEntryEmbeddingJob"
            );
        }
        Ok(None) => {
            tracing::debug!(
                target: "stoke::search::semantic",
                entry_id = %entry_id,
                site = %site,
                "ReindexEntryEmbeddingJob absorbed by unique_for lock"
            );
        }
        Err(err) => {
            tracing::warn!(
                target: "stoke::search::semantic",
                entry_id = %entry_id,
                site = %site,
                error = %err,
                "failed to dispatch ReindexEntryEmbeddingJob"
            );
        }
    }
}

/// Dispatches [`ReconcileSemanticEmbeddingsJob`] inside an active Laravel context, respecting
/// `v0.5.0`'s `Option<JobId>` unique-lock absorption.
pub async fn dispatch_reconcile_semantic_embeddings(generation: u64) {
    let job = ReconcileSemanticEmbeddingsJob::new(generation);
    match job.dispatch().await {
        Ok(Some(job_id)) => {
            tracing::debug!(
                target: "stoke::search::semantic",
                generation,
                job_id = %job_id,
                "queued ReconcileSemanticEmbeddingsJob"
            );
        }
        Ok(None) => {
            tracing::debug!(
                target: "stoke::search::semantic",
                generation,
                "ReconcileSemanticEmbeddingsJob absorbed by unique_for lock"
            );
        }
        Err(err) => {
            tracing::warn!(
                target: "stoke::search::semantic",
                generation,
                error = %err,
                "failed to dispatch ReconcileSemanticEmbeddingsJob"
            );
        }
    }
}

fn entry_inherits_from(graph: &ContentGraph, candidate: &Entry, ancestor_id: &str) -> bool {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut current = candidate;
    visited.insert(current.id.as_str());

    for _ in 0..MAX_LINEAGE_HOPS {
        let Some(oid) = current.origin_id.as_deref() else {
            return false;
        };
        if oid == ancestor_id {
            return true;
        }
        if !visited.insert(oid) {
            return false;
        }
        let Some(parent) = graph.entries_by_id.get(oid) else {
            return false;
        };
        current = parent.as_ref();
    }

    false
}

/// Attaches a [`ContentStore`] reactive hook keeping `entry_embeddings` synchronized:
///
/// - On `StoreEvent::EntryDeleted`: always queues SQL row pruning when `ai.embeddings.enabled` is
///   true (independent of `auto_index_on_save`, with zero external API calls), and also queues
///   transitive `origin_id` descendants (up to `MAX_LINEAGE_HOPS`) when `auto_index_on_save` is on.
/// - On `StoreEvent::EntryUpserted`: when `ai.enabled && ai.embeddings.enabled &&
///   ai.embeddings.auto_index_on_save`, queues the entry plus all transitive `origin_id`
///   descendants up to `MAX_LINEAGE_HOPS`.
/// - On `StoreEvent::GraphReloaded`: when `ai.enabled && ai.embeddings.enabled &&
///   ai.embeddings.auto_index_on_save`, dispatches a unique debounced
///   [`ReconcileSemanticEmbeddingsJob`].
///
/// Mirrors `WebhookDispatcher::attach_store_hook`:
/// - Inside an active Laravel context, defers dispatch via `context::on_finish_for` so in-flight
///   requests finish cleanly before pushing queue jobs.
/// - Outside an active context (e.g. external edits detected by `ContentWatcher`), forwards to
///   `out_of_context_tx` when supplied.
pub fn attach_auto_index_store_hook(
    store: &ContentStore,
    out_of_context_tx: Option<tokio::sync::mpsc::Sender<AutoIndexEvent>>,
) {
    store.register_event_hook(Arc::new(move |store_event, graph| {
        if !graph.config.ai.embeddings.enabled {
            return;
        }
        let auto_index =
            graph.config.ai.enabled && graph.config.ai.embeddings.auto_index_on_save;

        match store_event {
            StoreEvent::GraphReloaded { generation } => {
                if !auto_index {
                    return;
                }
                let reload_gen = *generation;
                if Context::current().is_some() {
                    context::on_finish_for(
                        "stoke.semantic_reconcile:workspace",
                        move || async move {
                            dispatch_reconcile_semantic_embeddings(reload_gen).await;
                            Ok(())
                        },
                    );
                } else if let Some(tx) = &out_of_context_tx
                    && let Err(err) = tx.try_send(AutoIndexEvent::Reconcile {
                        generation: reload_gen,
                    })
                {
                    tracing::warn!(
                        target: "stoke::search::semantic",
                        generation = reload_gen,
                        error = %err,
                        "dropped out-of-context semantic reconcile event because channel is full or closed"
                    );
                }
            }
            StoreEvent::EntryUpserted {
                entry_id, site, ..
            } => {
                if !auto_index {
                    return;
                }
                let mut targets: Vec<(String, String)> = vec![(entry_id.clone(), site.clone())];
                for candidate in graph.entries_by_id.values() {
                    if candidate.id != *entry_id
                        && entry_inherits_from(graph, candidate, entry_id)
                    {
                        targets.push((candidate.id.clone(), candidate.site.clone()));
                    }
                }
                targets.sort();
                targets.dedup();
                enqueue_auto_index_targets(targets, out_of_context_tx.as_ref());
            }
            StoreEvent::EntryDeleted {
                entry_id, site, ..
            } => {
                // Always prune deleted entries from SQL when embeddings are enabled, independent
                // of `auto_index_on_save` (requires zero external API calls). Only enqueue
                // transitive descendants when `auto_index_on_save` is enabled.
                let mut targets: Vec<(String, String)> = vec![(entry_id.clone(), site.clone())];
                if auto_index {
                    for candidate in graph.entries_by_id.values() {
                        if candidate.id != *entry_id
                            && entry_inherits_from(graph, candidate, entry_id)
                        {
                            targets.push((candidate.id.clone(), candidate.site.clone()));
                        }
                    }
                    targets.sort();
                    targets.dedup();
                }
                enqueue_auto_index_targets(targets, out_of_context_tx.as_ref());
            }
            _ => {}
        }
    }));
}

fn enqueue_auto_index_targets(
    targets: Vec<(String, String)>,
    out_of_context_tx: Option<&tokio::sync::mpsc::Sender<AutoIndexEvent>>,
) {
    for (entry_id, site) in targets {
        if Context::current().is_some() {
            let finish_key = format!("stoke.semantic_reindex:{entry_id}:{site}");
            context::on_finish_for(&finish_key, move || async move {
                dispatch_reindex_entry_embedding(entry_id, site).await;
                Ok(())
            });
        } else if let Some(tx) = out_of_context_tx
            && let Err(err) = tx.try_send(AutoIndexEvent::Entry {
                entry_id: entry_id.clone(),
                site: site.clone(),
            })
        {
            tracing::warn!(
                target: "stoke::search::semantic",
                entry_id = %entry_id,
                site = %site,
                error = %err,
                "dropped out-of-context auto-index embedding event because channel is full or closed"
            );
        }
    }
}

/// Spawns a bounded background consumer for out-of-context auto-index events (e.g. `ContentWatcher`
/// during `stoke serve`).
pub fn spawn_auto_index_out_of_context_worker(
    mut rx: tokio::sync::mpsc::Receiver<AutoIndexEvent>,
) -> tokio::task::JoinHandle<()> {
    laravel::task::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                AutoIndexEvent::Entry { entry_id, site } => {
                    dispatch_reindex_entry_embedding(entry_id, site).await;
                }
                AutoIndexEvent::Reconcile { generation } => {
                    dispatch_reconcile_semantic_embeddings(generation).await;
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pack_and_unpack_f32_le_round_trips_and_rejects_malformed_blobs() {
        let original = vec![0.0_f32, 1.0, -0.5, 0.123_456_79, -1.0];
        let packed = pack_f32_le(&original);
        assert_eq!(packed.len(), original.len() * 4);

        let unpacked = unpack_f32_le(&packed).expect("valid packed blob");
        assert_eq!(unpacked, original);

        assert_eq!(
            unpack_f32_le_expected_dims(&packed, 5).expect("matching dims"),
            original
        );
        assert!(
            unpack_f32_le_expected_dims(&packed, 4).is_none(),
            "mismatched expected_dims must return None"
        );
        assert!(
            unpack_f32_le_expected_dims(&packed, 6).is_none(),
            "larger expected_dims must return None"
        );
        assert!(unpack_f32_le(&[]).is_none(), "empty blob rejected");
        assert!(
            unpack_f32_le(&[1, 2, 3]).is_none(),
            "non-multiple-of-4 blob rejected"
        );

        let nan_bytes = pack_f32_le(&[1.0, f32::NAN]);
        assert!(unpack_f32_le(&nan_bytes).is_none(), "NaN component rejected");

        let inf_bytes = pack_f32_le(&[1.0, f32::INFINITY]);
        assert!(
            unpack_f32_le(&inf_bytes).is_none(),
            "Infinity component rejected"
        );
    }

    #[test]
    fn cosine_similarity_enforces_exact_dimensions_and_numerical_stability() {
        let sim_identical = cosine_similarity_f32(&[1.0, 2.0, 3.0], &[2.0, 4.0, 6.0]).unwrap();
        assert!((sim_identical - 1.0).abs() < 1e-12);

        let sim_orthogonal = cosine_similarity_f32(&[1.0, 0.0], &[0.0, 1.0]).unwrap();
        assert!(sim_orthogonal.abs() < 1e-12);

        let sim_opposite = cosine_similarity_f32(&[1.0, 0.0], &[-1.0, 0.0]).unwrap();
        assert!((sim_opposite + 1.0).abs() < 1e-12);

        // Strict dimension-match and degenerate-vector guards.
        assert!(cosine_similarity_f32(&[1.0, 0.0], &[1.0, 0.0, 0.0]).is_none());
        assert!(cosine_similarity_f32(&[], &[]).is_none());
        assert!(cosine_similarity_f32(&[0.0, 0.0], &[1.0, 0.0]).is_none());
        assert!(cosine_similarity_f32(&[f32::NAN, 1.0], &[1.0, 0.0]).is_none());
        assert!(cosine_similarity_f32(&[1.0, f32::INFINITY], &[1.0, 0.0]).is_none());
    }

    #[test]
    fn content_hash_is_domain_separated_and_deterministic() {
        let h1 = compute_embedding_content_hash("articles", "default", "Hello world");
        let h2 = compute_embedding_content_hash("articles", "default", "Hello world");
        let h3 = compute_embedding_content_hash("pages", "default", "Hello world");
        let h4 = compute_embedding_content_hash("articles", "de", "Hello world");
        let h5 = compute_embedding_content_hash("articles", "default", "Hello world!");

        assert_eq!(h1, h2);
        assert_ne!(h1, h3);
        assert_ne!(h1, h4);
        assert_ne!(h1, h5);
    }

    #[test]
    fn semantic_snippet_escapes_html_and_truncates_on_char_boundaries() {
        let safe = build_semantic_snippet("Title", "<script>alert('xss')</script> body", "slug");
        assert!(!safe.contains("<script>"));
        assert!(safe.contains("&lt;script&gt;"));

        let long_body = "é".repeat(SEMANTIC_SNIPPET_MAX_CHARS + 25);
        let truncated = build_semantic_snippet("Title", &long_body, "slug");
        assert!(truncated.ends_with("..."));
        assert_eq!(
            truncated.chars().count(),
            SEMANTIC_SNIPPET_MAX_CHARS + 3
        );
    }

    #[test]
    fn worst_first_candidate_heap_retains_exact_top_k_with_deterministic_ties() {
        let mk = |id: &str, site: &str, score: f64| WorstFirstCandidate {
            score,
            entry_id: id.to_owned(),
            collection: "articles".to_owned(),
            site: site.to_owned(),
        };

        let candidates = vec![
            mk("c", "default", 0.50),
            mk("b", "default", 0.80),
            mk("a", "default", 0.80),
            mk("d", "default", 0.95),
            mk("a", "de", 0.80),
            mk("z", "default", 0.30),
        ];

        let limit = 3;
        let mut heap: BinaryHeap<WorstFirstCandidate> = BinaryHeap::with_capacity(limit + 1);
        for candidate in candidates {
            if heap.len() >= limit
                && let Some(worst) = heap.peek()
                && (candidate.score < worst.score || candidate >= *worst)
            {
                continue;
            }
            heap.push(candidate);
            if heap.len() > limit {
                heap.pop();
            }
        }

        let mut top: Vec<WorstFirstCandidate> = heap.into_iter().collect();
        top.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.entry_id.cmp(&b.entry_id))
                .then_with(|| a.site.cmp(&b.site))
        });

        let keys: Vec<(&str, &str)> = top
            .iter()
            .map(|h| (h.entry_id.as_str(), h.site.as_str()))
            .collect();
        assert_eq!(keys, vec![("d", "default"), ("a", "de"), ("a", "default")]);
    }

    #[test]
    fn sanitized_backend_error_redacts_upstream_secrets() {
        let err = sanitized_backend_error(
            "embedding generation failed",
            "401 Unauthorized: Bearer sk-live-secret-1234567890 at https://user:pass123@api.example/v1?api_key=AIzaSySecretKey1234567890",
        );
        let msg = err.to_string();
        assert!(!msg.contains("sk-live-secret-1234567890"), "{msg}");
        assert!(!msg.contains("pass123"), "{msg}");
        assert!(!msg.contains("AIzaSySecretKey1234567890"), "{msg}");
        assert!(msg.contains("Bearer [redacted]"), "{msg}");
        assert!(msg.contains("https://[redacted]@api.example/v1"), "{msg}");
    }
}
