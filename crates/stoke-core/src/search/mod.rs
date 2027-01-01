//! Full-text search abstraction (`SearchIndex`), R1.1 §5.3 query sanitizer, XSS-safe
//! sentinel `<mark>` snippet escaping, and SQLite FTS5 backend (`T1.10`).

pub mod sqlite_fts5;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::pin::Pin;

use serde::{Deserialize, Serialize};

use crate::models::Entry;
use crate::store::{ContentGraph, MAX_LINEAGE_HOPS};

pub use sqlite_fts5::{SqliteFts5Search, sqlite_file_has_table};

/// Object-safe boxed future alias for async [`SearchIndex`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Maximum number of Unicode scalar values accepted from a raw search query (R1.1 §5.3).
pub const MAX_SEARCH_QUERY_CHARS: usize = 256;

/// Maximum number of tokens retained from a sanitized search query (R1.1 §5.3).
pub const MAX_SEARCH_TOKENS: usize = 16;

/// Standard Reciprocal Rank Fusion smoothing constant (`k = 60`).
pub const DEFAULT_RRF_K: f64 = 60.0;

/// A single full-text search hit returned by [`SearchIndex::search`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    /// Matching entry unique ID.
    pub entry_id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Site / locale handle.
    pub site: String,
    /// Indexed entry title.
    pub title: String,
    /// Indexed entry slug.
    pub slug: String,
    /// XSS-safe HTML snippet containing `<mark>...</mark>` match highlights.
    pub snippet: String,
    /// Normalized relevance score where **higher positive values indicate better matches**.
    pub score: f64,
}

/// A single vector-similarity search hit returned by [`SemanticSearchIndex::search_similar`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticHit {
    /// Matching entry unique ID.
    pub entry_id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Site / locale handle.
    pub site: String,
    /// Entry title resolved from the active content graph.
    pub title: String,
    /// Entry URL slug.
    pub slug: String,
    /// XSS-safe HTML-escaped plain-text excerpt.
    pub snippet: String,
    /// Cosine similarity score in `[-1.0, 1.0]` where higher values indicate closer meaning.
    pub score: f64,
}

/// Summary counts returned by [`SemanticSearchIndex::rebuild_all`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticRebuildReport {
    /// Number of entries freshly embedded and persisted.
    pub indexed: usize,
    /// Number of unchanged entries skipped via BLAKE3 `content_hash` + provider/model/dimensions match.
    pub skipped: usize,
    /// Number of stale embedding rows removed because their entries no longer exist.
    pub removed: usize,
}

/// Errors emitted by [`SearchIndex`] and [`SemanticSearchIndex`] backends.
#[derive(Debug, thiserror::Error)]
pub enum SearchError {
    /// Underlying SQLite database error.
    #[error("search database error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    /// Search backend configuration, connection, or worker task error.
    #[error("search backend error: {0}")]
    Backend(String),

    /// Caller-supplied search query could not be processed.
    #[error("invalid search query: {0}")]
    InvalidQuery(String),

    /// Semantic search / AI embeddings are disabled or lack configured provider credentials.
    #[error("semantic search not configured: {0}")]
    NotConfigured(String),
}

/// Async, object-safe full-text search backend trait (`Send + Sync`).
pub trait SearchIndex: Send + Sync {
    /// Inserts or replaces a single entry's full-text document.
    fn index_entry<'a>(&'a self, entry: &'a Entry) -> BoxFuture<'a, Result<(), SearchError>>;

    /// Removes an entry from the search index (optionally scoped to `site`).
    fn remove_entry<'a>(
        &'a self,
        entry_id: &'a str,
        site: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SearchError>>;

    /// Rebuilds the entire search index atomically from `graph`.
    fn rebuild_all<'a>(
        &'a self,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<(), SearchError>>;

    /// Executes a ranked full-text search optionally scoped by `collection` and/or `site`.
    fn search<'a>(
        &'a self,
        query: &'a str,
        collection: Option<&'a str>,
        site: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, SearchError>>;

    /// Executes a ranked full-text search with an optional multi-collection allowlist
    /// (`collections`), pushing membership filters down to the search backend before `limit`
    /// truncation so multi-collection RBAC callers are never starved by higher-ranked hits in
    /// unauthorized collections.
    ///
    /// - `None` means no collection filter.
    /// - `Some(&[])` is an empty allowlist and matches zero entries.
    fn search_scoped<'a>(
        &'a self,
        query: &'a str,
        collections: Option<&'a [&'a str]>,
        site: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SearchHit>, SearchError>> {
        if limit == 0 || collections.is_some_and(<[&str]>::is_empty) {
            return Box::pin(async { Ok(Vec::new()) });
        }

        match collections {
            None => self.search(query, None, site, limit),
            Some([single]) => self.search(query, Some(*single), site, limit),
            Some(cols) => {
                let allowed: HashSet<String> = cols.iter().map(|c| (*c).to_owned()).collect();
                let fetch_limit = limit.saturating_mul(4).min(250.max(limit));
                Box::pin(async move {
                    let hits = self.search(query, None, site, fetch_limit).await?;
                    Ok(hits
                        .into_iter()
                        .filter(|hit| allowed.contains(&hit.collection))
                        .take(limit)
                        .collect())
                })
            }
        }
    }
}

/// Async, object-safe, context-free semantic vector search backend trait (`Send + Sync`).
///
/// Implementations live in the host application (`src/services/semantic_search.rs`) so
/// `stoke-core` and `stoke-mcp` remain completely decoupled from `laravel-rust` and AI SDKs.
pub trait SemanticSearchIndex: Send + Sync {
    /// Returns `true` when semantic embeddings search is enabled and ready to execute.
    fn is_enabled(&self) -> bool {
        false
    }

    /// Embeds (when changed) and persists a single entry's vector representation.
    ///
    /// Returns `Ok(true)` when a new embedding was generated and stored, or `Ok(false)` when the
    /// entry was skipped (unchanged hash or no-op backend).
    fn upsert_entry<'a>(
        &'a self,
        entry: &'a Entry,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<bool, SearchError>>;

    /// Removes stored embeddings for `entry_id` (optionally scoped to `site`), returning the
    /// number of deleted rows.
    fn remove_entry<'a>(
        &'a self,
        entry_id: &'a str,
        site: Option<&'a str>,
    ) -> BoxFuture<'a, Result<usize, SearchError>>;

    /// Rebuilds vector embeddings across `graph`, skipping unchanged entries by BLAKE3
    /// `content_hash` and removing rows for deleted entries.
    fn rebuild_all<'a>(
        &'a self,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<SemanticRebuildReport, SearchError>>;

    /// Searches stored embeddings by semantic similarity, optionally filtering by `collection`,
    /// `site`, and `published_only`, keeping hits with similarity `>= min_similarity` ordered
    /// highest-similarity first.
    fn search_similar<'a>(
        &'a self,
        query: &'a str,
        collection: Option<&'a str>,
        site: Option<&'a str>,
        published_only: bool,
        min_similarity: f64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SemanticHit>, SearchError>>;

    /// Searches stored embeddings by semantic similarity with optional multi-collection and
    /// multi-site allowlists (`collections`, `sites`), pushing membership filters down to the
    /// storage backend before `limit` truncation to prevent RBAC or cross-site starvation.
    ///
    /// - `None` means no filter on that dimension.
    /// - `Some(&[])` is an empty allowlist and matches zero entries.
    fn search_similar_scoped<'a>(
        &'a self,
        query: &'a str,
        collections: Option<&'a [&'a str]>,
        sites: Option<&'a [&'a str]>,
        published_only: bool,
        min_similarity: f64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
        if collections.is_some_and(<[&str]>::is_empty) || sites.is_some_and(<[&str]>::is_empty) {
            if !self.is_enabled() {
                return self.search_similar(query, None, None, published_only, min_similarity, 0);
            }
            return Box::pin(async { Ok(Vec::new()) });
        }

        let single_col = collections.and_then(|c| (c.len() == 1).then_some(c[0]));
        let single_site = sites.and_then(|s| (s.len() == 1).then_some(s[0]));
        let needs_post_filter =
            collections.is_some_and(|c| c.len() > 1) || sites.is_some_and(|s| s.len() > 1);

        if !needs_post_filter {
            return self.search_similar(
                query,
                single_col,
                single_site,
                published_only,
                min_similarity,
                limit,
            );
        }

        let col_set: Option<HashSet<String>> =
            collections.map(|c| c.iter().map(|s| (*s).to_owned()).collect());
        let site_set: Option<HashSet<String>> =
            sites.map(|s| s.iter().map(|v| (*v).to_owned()).collect());
        let fetch_limit = limit.saturating_mul(4).min(250.max(limit));

        Box::pin(async move {
            let hits = self
                .search_similar(
                    query,
                    single_col,
                    single_site,
                    published_only,
                    min_similarity,
                    fetch_limit,
                )
                .await?;
            Ok(hits
                .into_iter()
                .filter(|hit| {
                    col_set
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(&hit.collection))
                        && site_set
                            .as_ref()
                            .is_none_or(|allowed| allowed.contains(&hit.site))
                })
                .take(limit)
                .collect())
        })
    }
}

/// Default context-free no-op [`SemanticSearchIndex`] used when AI embeddings are disabled or
/// in standalone `stoke-core` / `stoke-mcp` tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopSemanticSearch;

impl SemanticSearchIndex for NoopSemanticSearch {
    fn is_enabled(&self) -> bool {
        false
    }

    fn upsert_entry<'a>(
        &'a self,
        _entry: &'a Entry,
        _graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<bool, SearchError>> {
        Box::pin(async { Ok(false) })
    }

    fn remove_entry<'a>(
        &'a self,
        _entry_id: &'a str,
        _site: Option<&'a str>,
    ) -> BoxFuture<'a, Result<usize, SearchError>> {
        Box::pin(async { Ok(0) })
    }

    fn rebuild_all<'a>(
        &'a self,
        _graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<SemanticRebuildReport, SearchError>> {
        Box::pin(async {
            Err(SearchError::NotConfigured(
                "Semantic search is not configured (enable ai.enabled and ai.embeddings.enabled with an embeddings provider)."
                    .to_owned(),
            ))
        })
    }

    fn search_similar<'a>(
        &'a self,
        _query: &'a str,
        _collection: Option<&'a str>,
        _site: Option<&'a str>,
        _published_only: bool,
        _min_similarity: f64,
        _limit: usize,
    ) -> BoxFuture<'a, Result<Vec<SemanticHit>, SearchError>> {
        Box::pin(async {
            Err(SearchError::NotConfigured(
                "Semantic search is not configured (enable ai.enabled and ai.embeddings.enabled with an embeddings provider)."
                    .to_owned(),
            ))
        })
    }
}

/// Merges full-text keyword hits (`fts_hits`) and vector similarity hits (`semantic_hits`) using
/// Reciprocal Rank Fusion (`RRF`, `k = 60.0`), returning up to `limit` merged [`SearchHit`]s
/// ordered highest RRF score first with deterministic tie-breaking by `(entry_id, site)`.
///
/// - Each input list is assumed to be ordered best-first; duplicate `(entry_id, site)` pairs
///   within the same list are deduplicated by keeping their earliest (best) rank so a single list
///   cannot double-count its RRF weight.
/// - When an entry matches in both lists, its scores sum (`1 / (60 + r_fts) + 1 / (60 + r_sem)`)
///   and the FTS5 `<mark>`-highlighted snippet is preserved when non-empty.
#[must_use]
pub fn hybrid_rrf_merge(
    fts_hits: &[SearchHit],
    semantic_hits: &[SemanticHit],
    limit: usize,
) -> Vec<SearchHit> {
    if limit == 0 || (fts_hits.is_empty() && semantic_hits.is_empty()) {
        return Vec::new();
    }

    let mut merged: HashMap<(String, String), SearchHit> =
        HashMap::with_capacity(fts_hits.len().saturating_add(semantic_hits.len()));

    let mut seen_fts: HashSet<(String, String)> = HashSet::with_capacity(fts_hits.len());
    let mut fts_rank = 0usize;
    for hit in fts_hits {
        let key = (hit.entry_id.clone(), hit.site.clone());
        if !seen_fts.insert(key.clone()) {
            continue;
        }
        fts_rank += 1;
        #[allow(clippy::cast_precision_loss)]
        let rrf_score = 1.0 / (DEFAULT_RRF_K + fts_rank as f64);
        merged.insert(
            key,
            SearchHit {
                entry_id: hit.entry_id.clone(),
                collection: hit.collection.clone(),
                site: hit.site.clone(),
                title: hit.title.clone(),
                slug: hit.slug.clone(),
                snippet: hit.snippet.clone(),
                score: rrf_score,
            },
        );
    }

    let mut seen_sem: HashSet<(String, String)> = HashSet::with_capacity(semantic_hits.len());
    let mut sem_rank = 0usize;
    for hit in semantic_hits {
        let key = (hit.entry_id.clone(), hit.site.clone());
        if !seen_sem.insert(key.clone()) {
            continue;
        }
        sem_rank += 1;
        #[allow(clippy::cast_precision_loss)]
        let rrf_score = 1.0 / (DEFAULT_RRF_K + sem_rank as f64);

        merged
            .entry(key)
            .and_modify(|existing| {
                existing.score += rrf_score;
                if existing.snippet.is_empty() && !hit.snippet.is_empty() {
                    existing.snippet = hit.snippet.clone();
                }
                if existing.title.is_empty() && !hit.title.is_empty() {
                    existing.title = hit.title.clone();
                }
                if existing.slug.is_empty() && !hit.slug.is_empty() {
                    existing.slug = hit.slug.clone();
                }
                if existing.collection.is_empty() && !hit.collection.is_empty() {
                    existing.collection = hit.collection.clone();
                }
            })
            .or_insert_with(|| SearchHit {
                entry_id: hit.entry_id.clone(),
                collection: hit.collection.clone(),
                site: hit.site.clone(),
                title: hit.title.clone(),
                slug: hit.slug.clone(),
                snippet: hit.snippet.clone(),
                score: rrf_score,
            });
    }

    let mut ranked: Vec<SearchHit> = merged.into_values().collect();
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.entry_id.cmp(&b.entry_id))
            .then_with(|| a.site.cmp(&b.site))
    });
    ranked.truncate(limit);
    ranked
}

/// A sanitized search query token guaranteed to contain only Unicode alphanumeric characters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchToken {
    /// Clean alphanumeric token text.
    pub text: String,
    /// Whether the user supplied an explicit trailing wildcard `*` on this token.
    pub explicit_prefix: bool,
}

/// Sanitizes an untrusted user/CP/MCP search string into safe tokens per **R1.1 §5.3**:
///
/// 1. Truncates input to [`MAX_SEARCH_QUERY_CHARS`] (`256`) Unicode scalar values.
/// 2. Splits on any character where `!c.is_alphanumeric() && c != '*'`.
/// 3. Records trailing `*` as `explicit_prefix`, strips all non-alphanumeric characters
///    (eliminating quotes, operators, hyphens, parens, colons, etc.), and skips empty tokens.
/// 4. Caps the returned vector at [`MAX_SEARCH_TOKENS`] (`16`) tokens.
#[must_use]
pub fn sanitize_search_tokens(raw: &str) -> Vec<SearchToken> {
    let capped: String = raw.chars().take(MAX_SEARCH_QUERY_CHARS).collect();
    let mut tokens = Vec::new();

    for piece in capped.split(|c: char| !c.is_alphanumeric() && c != '*') {
        if tokens.len() >= MAX_SEARCH_TOKENS {
            break;
        }
        let explicit_prefix = piece.ends_with('*');
        let text: String = piece.chars().filter(|c| c.is_alphanumeric()).collect();
        if !text.is_empty() {
            tokens.push(SearchToken {
                text,
                explicit_prefix,
            });
        }
    }

    tokens
}

/// Compiles sanitized [`SearchToken`]s into an injection-proof SQLite FTS5 `MATCH` expression.
///
/// Every token is wrapped in double quotes (neutralizing `AND`, `OR`, `NOT`, `NEAR`, and column
/// selectors like `title:foo`). Prefix `*` is appended when `explicit_prefix` is true or when
/// `prefix_last_token` is true on the final token.
#[must_use]
pub fn build_fts5_match_query(tokens: &[SearchToken], prefix_last_token: bool) -> String {
    let last_idx = tokens.len().saturating_sub(1);
    tokens
        .iter()
        .enumerate()
        .map(|(idx, tok)| {
            let prefix = tok.explicit_prefix || (prefix_last_token && idx == last_idx);
            if prefix {
                format!("\"{}\"*", tok.text)
            } else {
                format!("\"{}\"", tok.text)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compiles sanitized [`SearchToken`]s into a safe PostgreSQL `to_tsquery('english', $1)` string
/// with exact R1.1 §5.3 parity (`'tok':*` / `'tok'` joined with `" & "`).
#[must_use]
pub fn build_pg_tsquery(tokens: &[SearchToken], prefix_last_token: bool) -> String {
    let last_idx = tokens.len().saturating_sub(1);
    tokens
        .iter()
        .enumerate()
        .map(|(idx, tok)| {
            let prefix = tok.explicit_prefix || (prefix_last_token && idx == last_idx);
            if prefix {
                format!("'{}':*", tok.text)
            } else {
                format!("'{}'", tok.text)
            }
        })
        .collect::<Vec<_>>()
        .join(" & ")
}

/// HTML-escapes an FTS5 / Postgres snippet containing `\u{0002}` / `\u{0003}` match sentinels,
/// then converts those sentinels into `<mark>` and `</mark>` tags so raw source content can
/// never inject XSS markup into search results.
#[must_use]
pub fn sanitize_snippet_with_sentinels(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().saturating_add(16));
    for ch in raw.chars() {
        match ch {
            '\u{0002}' => out.push_str("<mark>"),
            '\u{0003}' => out.push_str("</mark>"),
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            other => out.push(other),
        }
    }
    out
}

/// Extracts `(title, body_text)` from an [`Entry`] for full-text search indexing.
///
/// Uses [`crate::schema::FieldValue::as_plain_text`] across `entry.data` values (skipping
/// disabled Replicator blocks and disabled Aesop sets per R1.1 §4.3) combined with
/// `entry.body_markdown`, stripping non-whitespace C0 control characters and DEL (`0x7F`).
#[must_use]
pub fn extract_searchable_entry_fields(entry: &Entry) -> (String, String) {
    let title = entry
        .data
        .get("title")
        .map(|v| normalize_ws(&v.as_plain_text()))
        .unwrap_or_default();

    let mut body_parts = Vec::new();
    for (key, val) in &entry.data {
        if key == "title" || key == "slug" {
            continue;
        }
        let plain = val.as_plain_text();
        if !plain.is_empty() {
            body_parts.push(plain);
        }
    }

    if let Some(body_md) = entry.body_markdown.as_deref() {
        let normalized = normalize_ws(body_md);
        if !normalized.is_empty() {
            body_parts.push(normalized);
        }
    }

    let body_text = normalize_ws(&body_parts.join(" "));
    (title, body_text)
}

/// Extracts `(title, body_text)` from an [`Entry`] in the context of a [`ContentGraph`],
/// resolving multi-site `origin_id` inherited fields via [`ContentGraph::resolve_entry_field`]
/// and inherited `body_markdown` via [`ContentGraph::resolve_entry_body_markdown`].
///
/// Skips disabled Replicator blocks and disabled Aesop sets per R1.1 §4.3 and strips
/// non-whitespace C0 control characters and DEL (`0x7F`).
#[must_use]
pub fn extract_searchable_entry_fields_in_graph(
    entry: &Entry,
    graph: &ContentGraph,
) -> (String, String) {
    let title = normalize_ws(&graph.resolve_entry_field_ref(entry, "title").as_plain_text());

    let mut seen_handles: HashSet<&str> = HashSet::new();
    seen_handles.insert("title");
    seen_handles.insert("slug");

    let mut body_parts = Vec::new();

    let cached_resolved = graph
        .blueprint_for_entry(entry)
        .and_then(|bp| graph.resolved_fields_for_blueprint(bp));
    if let Some(ref resolved) = cached_resolved {
        for rf in resolved.iter() {
            if seen_handles.insert(rf.field.handle.as_str()) {
                let plain = graph
                    .resolve_entry_field_ref(entry, &rf.field.handle)
                    .as_plain_text();
                if !plain.is_empty() {
                    body_parts.push(plain);
                }
            }
        }
    }

    // Preserve any extra keys present on `entry` or its `origin_id` lineage not declared in a blueprint.
    let mut visited_entries: [&str; MAX_LINEAGE_HOPS + 1] = [""; MAX_LINEAGE_HOPS + 1];
    let mut visited_len = 0usize;
    let mut current = entry;
    visited_entries[visited_len] = current.id.as_str();
    visited_len += 1;
    for hop in 0..=MAX_LINEAGE_HOPS {
        for key in current.data.keys() {
            if seen_handles.insert(key.as_str()) {
                let plain = graph.resolve_entry_field_ref(entry, key).as_plain_text();
                if !plain.is_empty() {
                    body_parts.push(plain);
                }
            }
        }
        if hop == MAX_LINEAGE_HOPS {
            break;
        }
        let Some(oid) = current.origin_id.as_deref() else {
            break;
        };
        if visited_entries[..visited_len].contains(&oid) {
            break;
        }
        visited_entries[visited_len] = oid;
        visited_len += 1;
        let Some(parent) = graph.entries_by_id.get(oid) else {
            break;
        };
        current = parent.as_ref();
    }

    if let Some(body_md) = graph.resolve_entry_body_markdown(entry) {
        let normalized = normalize_ws(body_md);
        if !normalized.is_empty() {
            body_parts.push(normalized);
        }
    }

    let body_text = normalize_ws(&body_parts.join(" "));
    (title, body_text)
}

/// Strips non-whitespace C0 control characters (`< 0x20` when `!c.is_whitespace()`) and DEL (`0x7F`).
///
/// Prevents literal `\u{0002}` / `\u{0003}` bytes in content or slugs from forging `<mark>` tags
/// inside FTS5 snippets.
#[must_use]
pub(crate) fn strip_control_chars(raw: &str) -> String {
    raw.chars()
        .filter(|&ch| !is_forbidden_control_char(ch))
        .collect()
}

const fn is_forbidden_control_char(ch: char) -> bool {
    (ch < '\x20' && !ch.is_whitespace()) || ch == '\x7F'
}

fn normalize_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_ws = true;
    for ch in raw.chars() {
        if is_forbidden_control_char(ch) {
            continue;
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_queries_hyphenated_slugs_operators_and_caps() {
        // Hyphenated slug -> two safe quoted tokens
        let slug_tokens = sanitize_search_tokens("hello-stoke");
        assert_eq!(
            slug_tokens,
            vec![
                SearchToken {
                    text: "hello".to_owned(),
                    explicit_prefix: false,
                },
                SearchToken {
                    text: "stoke".to_owned(),
                    explicit_prefix: false,
                },
            ]
        );
        assert_eq!(build_fts5_match_query(&slug_tokens, false), "\"hello\" \"stoke\"");
        assert_eq!(build_fts5_match_query(&slug_tokens, true), "\"hello\" \"stoke\"*");
        assert_eq!(build_pg_tsquery(&slug_tokens, false), "'hello' & 'stoke'");
        assert_eq!(build_pg_tsquery(&slug_tokens, true), "'hello' & 'stoke':*");

        // Adversarial FTS5 operators & syntax characters neutralized
        let adv = sanitize_search_tokens("OR NOT NEAR \"broken () title:x *foo*bar*");
        assert_eq!(
            build_fts5_match_query(&adv, false),
            "\"OR\" \"NOT\" \"NEAR\" \"broken\" \"title\" \"x\" \"foobar\"*"
        );
        assert_eq!(
            build_pg_tsquery(&adv, false),
            "'OR' & 'NOT' & 'NEAR' & 'broken' & 'title' & 'x' & 'foobar':*"
        );

        // Explicit prefix on non-final token preserved
        let pref = sanitize_search_tokens("rust* cms");
        assert_eq!(build_fts5_match_query(&pref, false), "\"rust\"* \"cms\"");
        assert_eq!(build_fts5_match_query(&pref, true), "\"rust\"* \"cms\"*");

        // Punctuation-only inputs yield empty token vector
        for empty_input in ["", "   ", "---", "\"\"*", "()::!!"] {
            assert!(sanitize_search_tokens(empty_input).is_empty());
        }

        // Token cap at 16
        let many = (0..30).map(|i| format!("w{i}")).collect::<Vec<_>>().join(" ");
        assert_eq!(sanitize_search_tokens(&many).len(), MAX_SEARCH_TOKENS);

        // Input char cap at 256 Unicode scalar values
        let long_input = "a".repeat(300);
        let long_tokens = sanitize_search_tokens(&long_input);
        assert_eq!(long_tokens.len(), 1);
        assert_eq!(long_tokens[0].text.chars().count(), MAX_SEARCH_QUERY_CHARS);
    }

    #[test]
    fn escapes_xss_payloads_while_converting_highlight_sentinels() {
        let raw = "Hello <script>alert(\"x\")</script> & \u{0002}Rust\u{0003} 'cms'";
        let safe = sanitize_snippet_with_sentinels(raw);
        assert_eq!(
            safe,
            "Hello &lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt; &amp; <mark>Rust</mark> &#x27;cms&#x27;"
        );
    }

    fn make_fts(id: &str, site: &str, snippet: &str, score: f64) -> SearchHit {
        SearchHit {
            entry_id: id.to_owned(),
            collection: "articles".to_owned(),
            site: site.to_owned(),
            title: format!("Title {id}"),
            slug: id.to_owned(),
            snippet: snippet.to_owned(),
            score,
        }
    }

    fn make_sem(id: &str, site: &str, snippet: &str, score: f64) -> SemanticHit {
        SemanticHit {
            entry_id: id.to_owned(),
            collection: "articles".to_owned(),
            site: site.to_owned(),
            title: format!("Title {id}"),
            slug: id.to_owned(),
            snippet: snippet.to_owned(),
            score,
        }
    }

    #[test]
    fn hybrid_rrf_merge_boosts_overlapping_hits_preserves_fts_snippets_and_deduplicates() {
        let fts = vec![
            make_fts("only_fts", "default", "Keyword <mark>hit</mark>", 12.0),
            make_fts("both", "default", "Shared <mark>match</mark>", 8.0),
            // Duplicate within the same list must not double-count RRF weight.
            make_fts("only_fts", "default", "Duplicate ignored", 1.0),
        ];
        let sem = vec![
            make_sem("only_sem", "default", "Semantic excerpt", 0.95),
            make_sem("both", "default", "Semantic fallback excerpt", 0.88),
        ];

        let merged = hybrid_rrf_merge(&fts, &sem, 10);
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].entry_id, "both");
        assert_eq!(merged[0].snippet, "Shared <mark>match</mark>");

        let expected_both = (1.0 / 62.0) + (1.0 / 62.0);
        assert!((merged[0].score - expected_both).abs() < 1e-12);

        // `only_fts` (rank 1 in FTS) and `only_sem` (rank 1 in semantic) tie at 1/61 -> deterministic ID sort.
        assert_eq!(merged[1].entry_id, "only_fts");
        assert_eq!(merged[2].entry_id, "only_sem");
        assert!((merged[1].score - (1.0 / 61.0)).abs() < 1e-12);
        assert!((merged[2].score - (1.0 / 61.0)).abs() < 1e-12);

        // Respects limit and zero-limit.
        assert_eq!(hybrid_rrf_merge(&fts, &sem, 2).len(), 2);
        assert!(hybrid_rrf_merge(&fts, &sem, 0).is_empty());

        // Multi-site entries with distinct sites remain distinct keys.
        let multi = hybrid_rrf_merge(
            &[make_fts("shared_id", "en", "", 5.0)],
            &[make_sem("shared_id", "fr", "Bonjour", 0.9)],
            10,
        );
        assert_eq!(multi.len(), 2);
        assert_eq!(multi[0].site, "en");
        assert_eq!(multi[1].site, "fr");
    }

    #[tokio::test]
    async fn noop_semantic_search_reports_disabled_and_fails_queries_cleanly() {
        let noop = NoopSemanticSearch;
        assert!(!noop.is_enabled());
        assert_eq!(noop.remove_entry("e1", None).await.unwrap(), 0);
        let err = noop
            .search_similar("focal points", None, None, true, 0.2, 10)
            .await
            .unwrap_err();
        assert!(matches!(err, SearchError::NotConfigured(_)));
    }

    #[tokio::test]
    async fn scoped_search_traits_do_not_panic_when_limit_exceeds_250() {
        struct RecordingFts;
        impl SearchIndex for RecordingFts {
            fn index_entry<'a>(&'a self, _entry: &'a Entry) -> BoxFuture<'a, Result<(), SearchError>> {
                Box::pin(async { Ok(()) })
            }
            fn remove_entry<'a>(
                &'a self,
                _entry_id: &'a str,
                _site: Option<&'a str>,
            ) -> BoxFuture<'a, Result<(), SearchError>> {
                Box::pin(async { Ok(()) })
            }
            fn rebuild_all<'a>(
                &'a self,
                _graph: &'a ContentGraph,
            ) -> BoxFuture<'a, Result<(), SearchError>> {
                Box::pin(async { Ok(()) })
            }
            fn search<'a>(
                &'a self,
                _query: &'a str,
                _collection: Option<&'a str>,
                _site: Option<&'a str>,
                limit: usize,
            ) -> BoxFuture<'a, Result<Vec<SearchHit>, SearchError>> {
                Box::pin(async move {
                    assert_eq!(limit, 500);
                    Ok(Vec::new())
                })
            }
        }

        let fts = RecordingFts;
        let cols = ["articles", "pages"];
        let hits = fts
            .search_scoped("rust", Some(&cols), None, 500)
            .await
            .expect("limit > 250 must not panic");
        assert!(hits.is_empty());

        let noop = NoopSemanticSearch;
        let sites = ["en", "fr"];
        let err = noop
            .search_similar_scoped("rust", Some(&cols), Some(&sites), true, 0.2, 500)
            .await
            .unwrap_err();
        assert!(matches!(err, SearchError::NotConfigured(_)));
    }
}
