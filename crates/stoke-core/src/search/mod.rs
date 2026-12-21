//! Full-text search abstraction (`SearchIndex`), R1.1 §5.3 query sanitizer, XSS-safe
//! sentinel `<mark>` snippet escaping, and SQLite FTS5 backend (`T1.10`).

pub mod sqlite_fts5;

use std::collections::HashSet;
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

/// Errors emitted by [`SearchIndex`] backends.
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
    let title = normalize_ws(&graph.resolve_entry_field(entry, "title").as_plain_text());

    let mut seen_handles: HashSet<String> = HashSet::new();
    seen_handles.insert("title".to_owned());
    seen_handles.insert("slug".to_owned());

    let mut body_parts = Vec::new();

    if let Some(bp) = graph.blueprint_for_entry(entry)
        && let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for rf in resolved {
            if seen_handles.insert(rf.field.handle.clone()) {
                let plain = graph
                    .resolve_entry_field(entry, &rf.field.handle)
                    .as_plain_text();
                if !plain.is_empty() {
                    body_parts.push(plain);
                }
            }
        }
    }

    // Preserve any extra keys present on `entry` or its `origin_id` lineage not declared in a blueprint.
    let mut visited_entries: HashSet<&str> = HashSet::new();
    let mut current = entry;
    visited_entries.insert(current.id.as_str());
    for hop in 0..=MAX_LINEAGE_HOPS {
        for key in current.data.keys() {
            if seen_handles.insert(key.clone()) {
                let plain = graph.resolve_entry_field(entry, key).as_plain_text();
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
        if !visited_entries.insert(oid) {
            break;
        }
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
}
