//! SQLite FTS5 (`porter unicode61`) full-text search backend with BM25 ranking,
//! transactional upserts, XSS-safe `<mark>` snippets, and reactive [`StoreEvent`] sync.

use std::collections::HashSet;
use std::sync::Arc;

use sqlx::sqlite::SqlitePoolOptions;
use sqlx::{Row, SqlitePool};
use tokio::sync::broadcast;

use crate::models::Entry;
use crate::search::{
    BoxFuture, SearchError, SearchHit, SearchIndex, build_fts5_match_query,
    extract_searchable_entry_fields, extract_searchable_entry_fields_in_graph,
    sanitize_search_tokens, sanitize_snippet_with_sentinels, strip_control_chars,
};
use crate::store::{ContentGraph, ContentStore, MAX_LINEAGE_HOPS, StoreEvent};

/// Exact FTS5 virtual table DDL matching `database/migrations/2026_12_03_000006_create_content_fts5.rs`.
const CREATE_CONTENT_FTS_SQL: &str = "CREATE VIRTUAL TABLE IF NOT EXISTS content_fts USING fts5(\
    entry_id UNINDEXED, \
    collection UNINDEXED, \
    site UNINDEXED, \
    title, \
    slug, \
    body_text, \
    tokenize='porter unicode61'\
)";

/// Ranked FTS5 query using BM25 weights `(0.0, 0.0, 0.0, 10.0, 5.0, 1.0)` for
/// `(entry_id, collection, site, title, slug, body_text)` and `\u{0002}`/`\u{0003}` sentinels.
const SEARCH_FTS_SQL: &str = "SELECT entry_id, collection, site, title, slug, \
       snippet(content_fts, -1, char(2), char(3), '...', 24) AS raw_snippet, \
       -bm25(content_fts, 0.0, 0.0, 0.0, 10.0, 5.0, 1.0) AS score \
FROM content_fts \
WHERE content_fts MATCH ?1 \
  AND (?2 IS NULL OR collection = ?2) \
  AND (?3 IS NULL OR site = ?3) \
ORDER BY bm25(content_fts, 0.0, 0.0, 0.0, 10.0, 5.0, 1.0) ASC, entry_id ASC \
LIMIT ?4";

/// SQLite FTS5 implementation of [`SearchIndex`].
#[derive(Debug, Clone)]
pub struct SqliteFts5Search {
    pool: SqlitePool,
}

impl SqliteFts5Search {
    /// Connects to a SQLite database at `database_url` and ensures `content_fts` exists.
    pub async fn connect(database_url: &str) -> Result<Self, SearchError> {
        let pool = SqlitePoolOptions::new().connect(database_url).await?;
        Self::from_pool(pool).await
    }

    /// Creates an isolated in-memory SQLite FTS5 index backed by a single persistent connection.
    pub async fn in_memory() -> Result<Self, SearchError> {
        let pool = SqlitePoolOptions::new()
            .min_connections(1)
            .max_connections(1)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect("sqlite::memory:")
            .await?;
        Self::from_pool(pool).await
    }

    /// Wraps an existing [`SqlitePool`] and ensures the `content_fts` virtual table exists.
    pub async fn from_pool(pool: SqlitePool) -> Result<Self, SearchError> {
        let instance = Self { pool };
        instance.ensure_schema().await?;
        Ok(instance)
    }

    /// Returns a reference to the underlying [`SqlitePool`].
    #[must_use]
    pub const fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    async fn ensure_schema(&self) -> Result<(), SearchError> {
        sqlx::query(CREATE_CONTENT_FTS_SQL)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn upsert_fts_row(
        &self,
        entry: &Entry,
        title: &str,
        body_text: &str,
    ) -> Result<(), SearchError> {
        let clean_slug = strip_control_chars(&entry.slug);
        let mut tx = self.pool.begin().await?;

        sqlx::query("DELETE FROM content_fts WHERE entry_id = ?1 AND site = ?2")
            .bind(&entry.id)
            .bind(&entry.site)
            .execute(&mut *tx)
            .await?;

        sqlx::query(
            "INSERT INTO content_fts (entry_id, collection, site, title, slug, body_text) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )
        .bind(&entry.id)
        .bind(&entry.collection)
        .bind(&entry.site)
        .bind(title)
        .bind(&clean_slug)
        .bind(body_text)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(())
    }

    /// Inserts or replaces a single entry's full-text document using multi-site field and body
    /// inheritance resolved against `graph`.
    pub async fn index_entry_in_graph(
        &self,
        entry: &Entry,
        graph: &ContentGraph,
    ) -> Result<(), SearchError> {
        let (title, body_text) = extract_searchable_entry_fields_in_graph(entry, graph);
        self.upsert_fts_row(entry, &title, &body_text).await
    }

    async fn reindex_descendants(
        &self,
        graph: &ContentGraph,
        ancestor_id: &str,
    ) -> Result<(), SearchError> {
        // Re-index any localized entries whose `origin_id` lineage includes `ancestor_id`.
        let mut descendant_ids: Vec<&String> = graph
            .entries_by_id
            .iter()
            .filter(|(id, candidate)| {
                id.as_str() != ancestor_id && entry_inherits_from(graph, candidate, ancestor_id)
            })
            .map(|(id, _)| id)
            .collect();
        descendant_ids.sort();
        for desc_id in descendant_ids {
            if let Some(desc_entry) = graph.entry(desc_id) {
                self.index_entry_in_graph(desc_entry, graph).await?;
            }
        }
        Ok(())
    }

    /// Applies a single [`StoreEvent`] to the FTS5 index using the latest snapshot from `store`.
    pub async fn apply_store_event(
        &self,
        event: &StoreEvent,
        store: &ContentStore,
    ) -> Result<(), SearchError> {
        match event {
            StoreEvent::EntryUpserted { entry_id, site, .. } => {
                let graph = store.load();
                if let Some(entry) = graph.entry(entry_id) {
                    self.index_entry_in_graph(entry, &graph).await?;
                    self.reindex_descendants(&graph, entry_id).await
                } else {
                    self.remove_entry(entry_id, Some(site)).await?;
                    self.reindex_descendants(&graph, entry_id).await
                }
            }
            StoreEvent::EntryDeleted { entry_id, site, .. } => {
                let graph = store.load();
                self.remove_entry(entry_id, Some(site)).await?;
                self.reindex_descendants(&graph, entry_id).await
            }
            StoreEvent::GraphReloaded { .. } | StoreEvent::BlueprintSaved { .. } => {
                let graph = store.load();
                self.rebuild_all(&graph).await
            }
            StoreEvent::CollectionSaved { .. }
            | StoreEvent::GlobalSaved { .. }
            | StoreEvent::NavigationSaved { .. }
            | StoreEvent::TreeSaved { .. } => Ok(()),
        }
    }

    /// Spawns a background Tokio task subscribing to [`ContentStore::subscribe`] and keeping
    /// the FTS5 index automatically synchronized on every entry mutation or graph reload.
    ///
    /// Subscribes eagerly before spawning so events emitted immediately after this call returns
    /// are never missed. Holds only a [`std::sync::Weak`] reference to `store` so dropping the
    /// external `Arc<ContentStore>` cleanly closes the broadcast channel and stops the task.
    /// On broadcast lag (`RecvError::Lagged`), triggers a full `rebuild_all`.
    #[must_use]
    pub fn spawn_sync_listener(
        self: Arc<Self>,
        store: Arc<ContentStore>,
    ) -> tokio::task::JoinHandle<()> {
        let mut rx = store.subscribe();
        let weak_store = Arc::downgrade(&store);
        drop(store);

        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let Some(store) = weak_store.upgrade() else {
                            break;
                        };
                        if let Err(err) = self.apply_store_event(&event, &store).await {
                            tracing::warn!(
                                error = %err,
                                ?event,
                                "failed to apply StoreEvent to SQLite FTS5 search index"
                            );
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        let Some(store) = weak_store.upgrade() else {
                            break;
                        };
                        tracing::warn!(
                            skipped,
                            "SQLite FTS5 search listener lagged; rebuilding full index"
                        );
                        let graph = store.load();
                        if let Err(err) = self.rebuild_all(&graph).await {
                            tracing::warn!(
                                error = %err,
                                "failed to rebuild SQLite FTS5 index after broadcast lag"
                            );
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        })
    }
}

impl SearchIndex for SqliteFts5Search {
    fn index_entry<'a>(&'a self, entry: &'a Entry) -> BoxFuture<'a, Result<(), SearchError>> {
        Box::pin(async move {
            let (title, body_text) = extract_searchable_entry_fields(entry);
            self.upsert_fts_row(entry, &title, &body_text).await
        })
    }

    fn remove_entry<'a>(
        &'a self,
        entry_id: &'a str,
        site: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SearchError>> {
        Box::pin(async move {
            if let Some(site_handle) = site {
                sqlx::query("DELETE FROM content_fts WHERE entry_id = ?1 AND site = ?2")
                    .bind(entry_id)
                    .bind(site_handle)
                    .execute(&self.pool)
                    .await?;
            } else {
                sqlx::query("DELETE FROM content_fts WHERE entry_id = ?1")
                    .bind(entry_id)
                    .execute(&self.pool)
                    .await?;
            }
            Ok(())
        })
    }

    fn rebuild_all<'a>(
        &'a self,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<(), SearchError>> {
        Box::pin(async move {
            let mut entry_ids: Vec<&String> = graph.entries_by_id.keys().collect();
            entry_ids.sort();

            let mut tx = self.pool.begin().await?;
            sqlx::query("DELETE FROM content_fts")
                .execute(&mut *tx)
                .await?;

            for id in entry_ids {
                if let Some(entry) = graph.entries_by_id.get(id) {
                    let (title, body_text) = extract_searchable_entry_fields_in_graph(entry, graph);
                    let clean_slug = strip_control_chars(&entry.slug);
                    sqlx::query(
                        "INSERT INTO content_fts (entry_id, collection, site, title, slug, body_text) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    )
                    .bind(&entry.id)
                    .bind(&entry.collection)
                    .bind(&entry.site)
                    .bind(&title)
                    .bind(&clean_slug)
                    .bind(&body_text)
                    .execute(&mut *tx)
                    .await?;
                }
            }

            tx.commit().await?;
            Ok(())
        })
    }

    fn search<'a>(
        &'a self,
        query: &'a str,
        collection: Option<&'a str>,
        site: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, SearchError>> {
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }

            let tokens = sanitize_search_tokens(query);
            if tokens.is_empty() {
                return Ok(Vec::new());
            }

            let match_expr = build_fts5_match_query(&tokens, true);
            let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

            let rows = sqlx::query(SEARCH_FTS_SQL)
                .bind(&match_expr)
                .bind(collection)
                .bind(site)
                .bind(limit_i64)
                .fetch_all(&self.pool)
                .await?;

            let mut hits = Vec::with_capacity(rows.len());
            for row in rows {
                let raw_snippet: String = row.try_get("raw_snippet")?;
                let raw_score: f64 = row.try_get("score")?;
                let score = if raw_score == 0.0 { 0.0 } else { raw_score };

                hits.push(SearchHit {
                    entry_id: row.try_get("entry_id")?,
                    collection: row.try_get("collection")?,
                    site: row.try_get("site")?,
                    title: row.try_get("title")?,
                    slug: row.try_get("slug")?,
                    snippet: sanitize_snippet_with_sentinels(&raw_snippet),
                    score,
                });
            }

            Ok(hits)
        })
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

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use chrono::Utc;
    use indexmap::IndexMap;
    use tempfile::TempDir;

    use crate::config::StokeConfig;
    use crate::schema::{EntryStatus, FieldValue, ReplicatorBlock};
    use crate::store::UpsertEntryInput;

    use super::*;

    fn make_entry(
        id: &str,
        collection: &str,
        site: &str,
        slug: &str,
        title: &str,
        body: &str,
    ) -> Entry {
        let mut data = IndexMap::new();
        data.insert("title".to_owned(), FieldValue::String(title.to_owned()));
        Entry {
            id: id.to_owned(),
            collection: collection.to_owned(),
            blueprint: format!("collections/{collection}/default"),
            site: site.to_owned(),
            origin_id: None,
            slug: slug.to_owned(),
            uri: Some(format!("/{collection}/{slug}")),
            status: EntryStatus::Published,
            published_at: Some(Utc::now()),
            updated_at: Utc::now(),
            updated_by: None,
            data,
            body_markdown: Some(body.to_owned()),
            source_path: PathBuf::from(format!("content/collections/{collection}/{slug}.md")),
            content_hash: "hash".to_owned(),
        }
    }

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
    }

    #[tokio::test]
    async fn verifies_exact_schema_bm25_weights_stemming_prefix_slugs_and_xss_safety() {
        let search = SqliteFts5Search::in_memory().await.unwrap();

        // 1. Verify exact `content_fts` schema matches Phase 0 migration.
        let ddl: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'content_fts'",
        )
        .fetch_one(search.pool())
        .await
        .unwrap();
        assert!(ddl.contains("entry_id UNINDEXED"));
        assert!(ddl.contains("collection UNINDEXED"));
        assert!(ddl.contains("site UNINDEXED"));
        assert!(ddl.contains("porter unicode61"));

        // 2. Index entries demonstrating BM25 weights (title 10 > slug 5 > body 1),
        //    Porter stemming, prefix match, hyphenated slug, XSS snippet escaping, and disabled blocks.
        let mut title_match = make_entry(
            "e-title",
            "articles",
            "en",
            "overview",
            "Rust Architecture",
            "General overview of modern flat-file publishing.",
        );
        title_match.data.insert(
            "blocks".to_owned(),
            FieldValue::Replicator(vec![
                ReplicatorBlock {
                    id: "b1".to_owned(),
                    block_type: "hero".to_owned(),
                    enabled: true,
                    values: IndexMap::from([(
                        "headline".to_owned(),
                        FieldValue::String("VisibleEnabledToken".to_owned()),
                    )]),
                },
                ReplicatorBlock {
                    id: "b2".to_owned(),
                    block_type: "hero".to_owned(),
                    enabled: false,
                    values: IndexMap::from([(
                        "headline".to_owned(),
                        FieldValue::String("HiddenDisabledToken".to_owned()),
                    )]),
                },
            ]),
        );

        let slug_match = make_entry(
            "e-slug",
            "articles",
            "en",
            "rust-guide",
            "Systems Handbook",
            "A practical handbook for flat-file engines.",
        );
        let body_match = make_entry(
            "e-body",
            "articles",
            "en",
            "notes",
            "Weekly Notes",
            "Building a fast engine with Rust and <script>alert(1)</script> safety.",
        );
        let hyphen_entry = make_entry(
            "e-hyphen",
            "pages",
            "fr",
            "hello-stoke",
            "Bonjour",
            "Introduction francophone.",
        );

        for e in [&title_match, &slug_match, &body_match, &hyphen_entry] {
            search.index_entry(e).await.unwrap();
        }

        // BM25 ranking: title > slug > body, all scores positive!
        let rust_hits = search.search("rust", Some("articles"), Some("en"), 10).await.unwrap();
        assert_eq!(rust_hits.len(), 3);
        assert_eq!(rust_hits[0].entry_id, "e-title");
        assert_eq!(rust_hits[1].entry_id, "e-slug");
        assert_eq!(rust_hits[2].entry_id, "e-body");
        assert!(rust_hits[0].score > rust_hits[1].score);
        assert!(rust_hits[1].score > rust_hits[2].score);
        assert!(rust_hits[2].score > 0.0);

        // Prefix matching (`rus` -> matches `Rust`)
        let prefix_hits = search.search("rus", Some("articles"), Some("en"), 10).await.unwrap();
        assert_eq!(prefix_hits.len(), 3);
        assert_eq!(prefix_hits[0].entry_id, "e-title");

        // Porter stemming (`build` -> matches `Building`)
        let stem_hits = search.search("build", None, None, 10).await.unwrap();
        assert_eq!(stem_hits.len(), 1);
        assert_eq!(stem_hits[0].entry_id, "e-body");

        // XSS `<script>` payload escaped inside `<mark>` snippet
        let xss_hits = search.search("safety", None, None, 10).await.unwrap();
        assert_eq!(xss_hits.len(), 1);
        assert!(xss_hits[0].snippet.contains("<mark>safety</mark>"));
        assert!(xss_hits[0].snippet.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!xss_hits[0].snippet.contains("<script>"));

        // Hyphenated slug query (`hello-stoke`) + collection/site scoping
        let slug_hits = search.search("hello-stoke", Some("pages"), Some("fr"), 10).await.unwrap();
        assert_eq!(slug_hits.len(), 1);
        assert_eq!(slug_hits[0].entry_id, "e-hyphen");
        assert!(
            search
                .search("hello-stoke", Some("articles"), Some("fr"), 10)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            search
                .search("hello-stoke", Some("pages"), Some("en"), 10)
                .await
                .unwrap()
                .is_empty()
        );

        // Disabled Replicator blocks are NOT indexed; enabled blocks ARE indexed.
        assert_eq!(
            search.search("VisibleEnabledToken", None, None, 10).await.unwrap().len(),
            1
        );
        assert!(
            search
                .search("HiddenDisabledToken", None, None, 10)
                .await
                .unwrap()
                .is_empty()
        );

        // Adversarial FTS5 operator injection never errors
        let adv_hits = search
            .search("OR NOT NEAR \"broken () title:x", None, None, 10)
            .await
            .unwrap();
        assert!(adv_hits.is_empty());

        // Empty / punctuation-only / limit=0 queries return empty cleanly
        assert!(search.search("   --- \"\" ", None, None, 10).await.unwrap().is_empty());
        assert!(search.search("rust", None, None, 0).await.unwrap().is_empty());

        // Transactional upsert replaces without creating duplicate rows
        let updated_title = make_entry(
            "e-title",
            "articles",
            "en",
            "overview",
            "Updated Rust Guide",
            "Fresh body copy.",
        );
        search.index_entry(&updated_title).await.unwrap();
        let row_count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM content_fts WHERE entry_id = 'e-title'")
                .fetch_one(search.pool())
                .await
                .unwrap();
        assert_eq!(row_count, 1);

        // Remove entry
        search.remove_entry("e-title", Some("en")).await.unwrap();
        let after_del: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM content_fts WHERE entry_id = 'e-title'")
                .fetch_one(search.pool())
                .await
                .unwrap();
        assert_eq!(after_del, 0);
    }

    #[tokio::test]
    async fn live_store_event_listener_syncs_upserts_and_deletes_automatically() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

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
"#,
        );
        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\n",
        );

        let store = Arc::new(
            ContentStore::open(root.to_path_buf(), StokeConfig::default())
                .await
                .unwrap(),
        );
        let search = Arc::new(SqliteFts5Search::in_memory().await.unwrap());
        search.rebuild_all(&store.load()).await.unwrap();

        let handle = Arc::clone(&search).spawn_sync_listener(Arc::clone(&store));

        // 1. Upsert a new entry via `ContentStore` and wait briefly for listener sync.
        let mut input = UpsertEntryInput::new("articles", "live-sync-test");
        input.id = Some("live-1".to_owned());
        input.status = EntryStatus::Published;
        input.data.insert(
            "title".to_owned(),
            FieldValue::String("Realtime FTS5 Sync".to_owned()),
        );
        input.body_markdown = Some("Indexed automatically via broadcast StoreEvent.".to_owned());
        let saved = store.upsert_entry(input).await.unwrap();

        let mut synced = false;
        for _ in 0..40 {
            let hits = search.search("broadcast", Some("articles"), None, 5).await.unwrap();
            if hits.len() == 1 && hits[0].entry_id == "live-1" {
                synced = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(synced, "expected FTS5 listener to index upserted entry 'live-1'");

        // Verify `SearchIndex` is object-safe (`Arc<dyn SearchIndex>`).
        let dyn_index: Arc<dyn SearchIndex> = Arc::clone(&search) as Arc<dyn SearchIndex>;
        let dyn_hits = dyn_index.search("broadcast", Some("articles"), None, 5).await.unwrap();
        assert_eq!(dyn_hits.len(), 1);
        assert_eq!(dyn_hits[0].entry_id, "live-1");

        // 2. Delete entry via `ContentStore` and verify listener removes it from FTS5.
        store
            .delete_entry(&saved.id, Some(&saved.content_hash))
            .await
            .unwrap();

        let mut removed = false;
        for _ in 0..40 {
            let hits = search.search("broadcast", Some("articles"), None, 5).await.unwrap();
            if hits.is_empty() {
                removed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert!(removed, "expected FTS5 listener to delete removed entry 'live-1'");

        // 3. `GraphReloaded` rebuilds the index cleanly from the latest snapshot.
        search
            .apply_store_event(&StoreEvent::GraphReloaded { generation: 99 }, &store)
            .await
            .unwrap();
        assert!(search.search("broadcast", None, None, 5).await.unwrap().is_empty());

        handle.abort();
    }

    #[tokio::test]
    async fn strips_control_bytes_so_literal_sentinels_cannot_forge_mark_tags() {
        let search = SqliteFts5Search::in_memory().await.unwrap();

        let entry = make_entry(
            "e-ctrl",
            "articles",
            "en",
            "clean\u{0002}spoofed\u{0003}-slug\x7F",
            "Title \u{0002}spoofed\u{0003}\x07 Header",
            "Matching sentineltest with \u{0002}spoofed\u{0003} and unbalanced \u{0002}dangling\x00 text.",
        );
        search.index_entry(&entry).await.unwrap();

        let hits = search
            .search("sentineltest", Some("articles"), Some("en"), 10)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        let hit = &hits[0];

        assert!(
            hit.snippet.contains("<mark>sentineltest</mark>"),
            "real match should still be highlighted: {}",
            hit.snippet
        );
        assert!(
            !hit.snippet.contains("<mark>spoofed</mark>"),
            "literal \\u{{0002}}/\\u{{0003}} must never forge <mark> tags: {}",
            hit.snippet
        );
        assert!(
            !hit.snippet.contains("<mark>dangling"),
            "literal \\u{{0002}} must never inject an unbalanced <mark> tag: {}",
            hit.snippet
        );
        assert_eq!(
            hit.snippet.matches("<mark>").count(),
            hit.snippet.matches("</mark>").count(),
            "snippet <mark> tags must always be balanced: {}",
            hit.snippet
        );
        assert!(!hit.title.contains('\u{0002}') && !hit.title.contains('\u{0003}') && !hit.title.contains('\x07'));
        assert!(!hit.slug.contains('\u{0002}') && !hit.slug.contains('\u{0003}') && !hit.slug.contains('\x7F'));
    }

    #[tokio::test]
    async fn indexes_multisite_inherited_fields_and_rebuilds_on_blueprint_saved() {
        use crate::config::SiteConfig;
        use crate::schema::Blueprint;

        let dir = TempDir::new().unwrap();
        let root = dir.path();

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
      - handle: tagline
        display: Tagline
        type: text
        localizable: false
      - handle: summary
        display: Summary
        type: text
        localizable: true
"#,
        );
        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\nsites:\n  - en\n  - fr\n",
        );
        write_file(
            root,
            "content/collections/articles/origin.md",
            r#"---
id: art-en
title: English Origin
slug: origin
status: published
tagline: SharedOriginTagline
summary: CanonicalOriginSummary
---
InheritedOriginBodyPhrase from English origin.
"#,
        );
        write_file(
            root,
            "content/collections/articles/fr/origin-fr.md",
            r#"---
id: art-fr
origin_id: art-en
title: Origine Francaise
slug: origin-fr
status: published
summary: LocalFrenchOnlySummary
---
"#,
        );

        let config = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "French".to_owned(),
                    locale: "fr".to_owned(),
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let store = ContentStore::open(root.to_path_buf(), config)
            .await
            .unwrap();
        let search = SqliteFts5Search::in_memory().await.unwrap();
        search.rebuild_all(&store.load()).await.unwrap();

        // 1. Localized `fr` entry inherits non-localizable `tagline` and `body_markdown` from `art-en` via `rebuild_all`.
        let tagline_fr = search
            .search("SharedOriginTagline", Some("articles"), Some("fr"), 5)
            .await
            .unwrap();
        assert_eq!(tagline_fr.len(), 1);
        assert_eq!(tagline_fr[0].entry_id, "art-fr");

        let body_fr = search
            .search("InheritedOriginBodyPhrase", Some("articles"), Some("fr"), 5)
            .await
            .unwrap();
        assert_eq!(body_fr.len(), 1);
        assert_eq!(body_fr[0].entry_id, "art-fr");

        // 2. `apply_store_event(EntryUpserted)` also indexes inherited fields for localized entries.
        search.remove_entry("art-fr", Some("fr")).await.unwrap();
        assert!(
            search
                .search("SharedOriginTagline", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .is_empty()
        );
        search
            .apply_store_event(
                &StoreEvent::EntryUpserted {
                    entry_id: "art-fr".to_owned(),
                    collection: "articles".to_owned(),
                    site: "fr".to_owned(),
                    generation: 2,
                },
                &store,
            )
            .await
            .unwrap();
        let reindexed_fr = search
            .search("InheritedOriginBodyPhrase", Some("articles"), Some("fr"), 5)
            .await
            .unwrap();
        assert_eq!(reindexed_fr.len(), 1);
        assert_eq!(reindexed_fr[0].entry_id, "art-fr");

        // 3. Before Blueprint change, `summary` is localizable so `fr` has `LocalFrenchOnlySummary`.
        assert_eq!(
            search
                .search("LocalFrenchOnlySummary", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(
            search
                .search("CanonicalOriginSummary", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .is_empty()
        );

        // Save updated blueprint switching `summary` to `localizable: false`, then apply `BlueprintSaved`.
        let updated_bp = Blueprint::from_yaml_str(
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
      - handle: tagline
        display: Tagline
        type: text
        localizable: false
      - handle: summary
        display: Summary
        type: text
        localizable: false
"#,
        )
        .unwrap();
        store.save_blueprint(updated_bp, None).await.unwrap();

        search
            .apply_store_event(
                &StoreEvent::BlueprintSaved {
                    key: "collections/articles/article".to_owned(),
                    generation: 3,
                },
                &store,
            )
            .await
            .unwrap();

        // Now `fr` inherits `CanonicalOriginSummary` and no longer indexes `LocalFrenchOnlySummary`!
        let canonical_fr = search
            .search("CanonicalOriginSummary", Some("articles"), Some("fr"), 5)
            .await
            .unwrap();
        assert_eq!(canonical_fr.len(), 1);
        assert_eq!(canonical_fr[0].entry_id, "art-fr");
        assert!(
            search
                .search("LocalFrenchOnlySummary", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn deleting_origin_reindexes_localized_descendants_to_drop_inherited_text() {
        use crate::config::SiteConfig;

        let dir = TempDir::new().unwrap();
        let root = dir.path();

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
      - handle: tagline
        display: Tagline
        type: text
        localizable: false
"#,
        );
        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: collections/articles/article\nsites:\n  - en\n  - fr\n",
        );
        write_file(
            root,
            "content/collections/articles/origin.md",
            r#"---
id: art-en
title: English Origin
slug: origin
status: published
tagline: EphemeralOriginTagline
---
EphemeralOriginBodyToken inherited by French descendant.
"#,
        );
        write_file(
            root,
            "content/collections/articles/fr/origin-fr.md",
            r#"---
id: art-fr
origin_id: art-en
title: Titre Francais Unique
slug: origin-fr
status: published
---
"#,
        );

        let config = StokeConfig {
            sites: vec![
                SiteConfig {
                    handle: "en".to_owned(),
                    name: "English".to_owned(),
                    locale: "en".to_owned(),
                    url_prefix: "/".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: true,
                    fallback_site: None,
                },
                SiteConfig {
                    handle: "fr".to_owned(),
                    name: "French".to_owned(),
                    locale: "fr".to_owned(),
                    url_prefix: "/fr".to_owned(),
                    url: "https://example.com".to_owned(),
                    default: false,
                    fallback_site: Some("en".to_owned()),
                },
            ],
            ..StokeConfig::default()
        };

        let store = ContentStore::open(root.to_path_buf(), config)
            .await
            .unwrap();
        let search = SqliteFts5Search::in_memory().await.unwrap();
        search.rebuild_all(&store.load()).await.unwrap();

        // Initially `art-fr` matches inherited tagline and body text from `art-en`.
        assert_eq!(
            search
                .search("EphemeralOriginTagline", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            search
                .search("EphemeralOriginBodyToken", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .len(),
            1
        );

        // Delete `art-en` from the store and apply `StoreEvent::EntryDeleted`.
        let origin_hash = store.load().entry("art-en").unwrap().content_hash.clone();
        store
            .delete_entry("art-en", Some(&origin_hash))
            .await
            .unwrap();

        search
            .apply_store_event(
                &StoreEvent::EntryDeleted {
                    entry_id: "art-en".to_owned(),
                    collection: "articles".to_owned(),
                    site: "en".to_owned(),
                    generation: 2,
                },
                &store,
            )
            .await
            .unwrap();

        // `art-fr` must no longer match deleted origin's inherited fields or body,
        // while still remaining searchable by its own French title.
        assert!(
            search
                .search("EphemeralOriginTagline", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            search
                .search("EphemeralOriginBodyToken", Some("articles"), Some("fr"), 5)
                .await
                .unwrap()
                .is_empty()
        );
        let fr_own = search
            .search("Titre", Some("articles"), Some("fr"), 5)
            .await
            .unwrap();
        assert_eq!(fr_own.len(), 1);
        assert_eq!(fr_own[0].entry_id, "art-fr");
    }

    #[tokio::test]
    async fn sync_listener_terminates_cleanly_when_content_store_is_dropped() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(
            ContentStore::open(dir.path().to_path_buf(), StokeConfig::default())
                .await
                .unwrap(),
        );
        let search = Arc::new(SqliteFts5Search::in_memory().await.unwrap());

        let handle = Arc::clone(&search).spawn_sync_listener(Arc::clone(&store));
        drop(store);

        let result = tokio::time::timeout(Duration::from_secs(2), handle)
            .await
            .expect("sync listener should exit promptly once ContentStore is dropped");
        assert!(result.is_ok(), "sync listener should exit cleanly without panic");
    }
}
