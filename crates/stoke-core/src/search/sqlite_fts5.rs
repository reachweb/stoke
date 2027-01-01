//! SQLite FTS5 (`porter unicode61`) full-text search backend with BM25 ranking,
//! transactional upserts, XSS-safe `<mark>` snippets, and reactive [`StoreEvent`] sync.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, MAIN_DB, OpenFlags, OptionalExtension, TransactionBehavior, params,
    params_from_iter,
};
use tokio::sync::{Mutex, broadcast};

use crate::models::Entry;
use crate::search::{
    BoxFuture, SearchError, SearchHit, SearchIndex, build_fts5_match_query,
    extract_searchable_entry_fields, extract_searchable_entry_fields_in_graph,
    sanitize_search_tokens, sanitize_snippet_with_sentinels, strip_control_chars,
};
use crate::store::{ContentGraph, ContentStore, MAX_LINEAGE_HOPS, StoreEvent};

const DEFAULT_BUSY_TIMEOUT_MS: u64 = 5_000;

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

const DELETE_FTS_BY_ENTRY_SITE_SQL: &str =
    "DELETE FROM content_fts WHERE entry_id = ?1 AND site = ?2";
const DELETE_FTS_BY_ENTRY_SQL: &str = "DELETE FROM content_fts WHERE entry_id = ?1";
const INSERT_FTS_SQL: &str = "INSERT INTO content_fts \
    (entry_id, collection, site, title, slug, body_text) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6)";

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

#[derive(Debug, Clone)]
struct IndexedDocument {
    entry_id: String,
    collection: String,
    site: String,
    title: String,
    slug: String,
    body_text: String,
}

impl IndexedDocument {
    fn from_entry_parts(entry: &Entry, title: String, body_text: String) -> Self {
        Self {
            entry_id: entry.id.clone(),
            collection: entry.collection.clone(),
            site: entry.site.clone(),
            title,
            slug: strip_control_chars(&entry.slug),
            body_text,
        }
    }
}

#[derive(Debug, Clone)]
struct ParsedSqliteUrl {
    path: Option<PathBuf>,
    memory_name: Option<String>,
    in_memory: bool,
    read_only: bool,
    create_if_missing: bool,
    shared_cache: bool,
    busy_timeout_ms: u64,
}

fn percent_decode_path(raw: &str) -> Result<String, SearchError> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(SearchError::Backend(format!(
                    "invalid percent-encoding in SQLite URL path '{raw}'"
                )));
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).map_err(|_| {
                SearchError::Backend(format!(
                    "invalid UTF-8 percent-encoding in SQLite URL path '{raw}'"
                ))
            })?;
            let decoded = u8::from_str_radix(hex, 16).map_err(|_| {
                SearchError::Backend(format!(
                    "invalid hex escape '%{hex}' in SQLite URL path '{raw}'"
                ))
            })?;
            if decoded == 0 {
                return Err(SearchError::Backend(format!(
                    "NUL byte is not allowed in SQLite URL path '{raw}'"
                )));
            }
            out.push(decoded);
            i += 3;
        } else {
            if bytes[i] == 0 {
                return Err(SearchError::Backend(format!(
                    "NUL byte is not allowed in SQLite URL path '{raw}'"
                )));
            }
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| {
        SearchError::Backend(format!(
            "decoded SQLite URL path '{raw}' is not valid UTF-8"
        ))
    })
}

fn strip_windows_leading_slash(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && (bytes[3] == b'/' || bytes[3] == b'\\')
    {
        &path[1..]
    } else {
        path
    }
}

fn parse_sqlite_url(database_url: &str) -> Result<ParsedSqliteUrl, SearchError> {
    let trimmed = database_url.trim();
    if trimmed.is_empty() {
        return Err(SearchError::Backend(
            "SQLite database URL must not be empty".to_owned(),
        ));
    }

    if trimmed == ":memory:" {
        return Ok(ParsedSqliteUrl {
            path: None,
            memory_name: None,
            in_memory: true,
            read_only: false,
            create_if_missing: true,
            shared_cache: false,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
        });
    }

    let rest = if let Some(after_sqlite) = trimmed.strip_prefix("sqlite:") {
        after_sqlite
    } else if let Some(after_file) = trimmed.strip_prefix("file:") {
        after_file
    } else {
        if trimmed.contains("://") {
            return Err(SearchError::Backend(format!(
                "unsupported database URL scheme for SQLite FTS5: '{trimmed}'"
            )));
        }
        return Ok(ParsedSqliteUrl {
            path: Some(PathBuf::from(trimmed)),
            memory_name: None,
            in_memory: false,
            read_only: false,
            create_if_missing: true,
            shared_cache: false,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
        });
    };

    let (raw_path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    let path_part = raw_path.strip_prefix("//").unwrap_or(raw_path);
    // Tolerate `sqlite://file:name?mode=memory&cache=shared` inner `file:` prefix.
    let path_part = path_part.strip_prefix("file:").unwrap_or(path_part);

    let mut explicit_mode = false;
    let mut parsed = if path_part == ":memory:" {
        ParsedSqliteUrl {
            path: None,
            memory_name: None,
            in_memory: true,
            read_only: false,
            create_if_missing: true,
            shared_cache: false,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
        }
    } else if path_part.is_empty() {
        ParsedSqliteUrl {
            path: None,
            memory_name: None,
            in_memory: false,
            read_only: false,
            create_if_missing: true,
            shared_cache: false,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
        }
    } else {
        let decoded = percent_decode_path(path_part)?;
        let normalized_path = strip_windows_leading_slash(&decoded);
        ParsedSqliteUrl {
            path: Some(PathBuf::from(normalized_path)),
            memory_name: Some(decoded),
            in_memory: false,
            read_only: false,
            create_if_missing: true,
            shared_cache: false,
            busy_timeout_ms: DEFAULT_BUSY_TIMEOUT_MS,
        }
    };

    if let Some(query_str) = query {
        for pair in query_str.split('&') {
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "mode" => {
                    explicit_mode = true;
                    match value {
                        "ro" => {
                            parsed.read_only = true;
                            parsed.create_if_missing = false;
                            parsed.in_memory = false;
                        }
                        "rw" => {
                            parsed.read_only = false;
                            parsed.create_if_missing = false;
                            parsed.in_memory = false;
                        }
                        "rwc" => {
                            parsed.read_only = false;
                            parsed.create_if_missing = true;
                            parsed.in_memory = false;
                        }
                        "memory" => {
                            parsed.in_memory = true;
                            parsed.path = None;
                            parsed.read_only = false;
                        }
                        other => {
                            return Err(SearchError::Backend(format!(
                                "unsupported SQLite URL mode '{other}'"
                            )));
                        }
                    }
                }
                "cache" => match value {
                    "shared" => parsed.shared_cache = true,
                    "private" => parsed.shared_cache = false,
                    other => {
                        return Err(SearchError::Backend(format!(
                            "unsupported SQLite URL cache '{other}'"
                        )));
                    }
                },
                "busy_timeout" => {
                    let ms = value.parse::<u64>().map_err(|_| {
                        SearchError::Backend(format!(
                            "invalid SQLite URL busy_timeout '{value}'"
                        ))
                    })?;
                    parsed.busy_timeout_ms = ms;
                }
                _ => {}
            }
        }
    }

    if path_part.is_empty() && !explicit_mode {
        // Bare `sqlite:` / `sqlite://` with no explicit file mode defaults to in-memory.
        parsed.in_memory = true;
    }

    if !parsed.in_memory && parsed.path.is_none() {
        return Err(SearchError::Backend(format!(
            "SQLite URL '{trimmed}' requires a filesystem path when mode is not memory"
        )));
    }

    Ok(parsed)
}

fn open_parsed_connection(parsed: &ParsedSqliteUrl) -> Result<Connection, SearchError> {
    let mut flags = if parsed.read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else if parsed.create_if_missing {
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX
    };
    flags |= if parsed.shared_cache {
        OpenFlags::SQLITE_OPEN_SHARED_CACHE
    } else {
        OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
    };

    let conn = if parsed.in_memory {
        if parsed.shared_cache
            && let Some(ref name) = parsed.memory_name
            && !name.is_empty()
        {
            let uri = format!("file:{name}?mode=memory&cache=shared");
            Connection::open_with_flags(uri, flags | OpenFlags::SQLITE_OPEN_URI)?
        } else {
            Connection::open_in_memory_with_flags(flags)?
        }
    } else {
        let path = parsed.path.as_ref().ok_or_else(|| {
            SearchError::Backend("missing SQLite database file path".to_owned())
        })?;
        Connection::open_with_flags(path, flags)?
    };

    conn.busy_timeout(Duration::from_millis(parsed.busy_timeout_ms))?;
    if !parsed.in_memory {
        if !parsed.read_only
            && let Err(err) = conn.execute_batch("PRAGMA journal_mode = WAL;")
        {
            tracing::warn!(
                error = %err,
                "failed to enable WAL journal mode on SQLite FTS5 connection"
            );
        }
        // WAL-safe performance tuning: `synchronous = NORMAL` avoids redundant WAL fsyncs while
        // preserving crash durability, `temp_store = MEMORY` keeps FTS5 merge sorts in RAM, and
        // `cache_size` / `mmap_size` eliminate repeated page faults under concurrent searches.
        let _ = conn.execute_batch(
            "PRAGMA synchronous = NORMAL; \
             PRAGMA temp_store = MEMORY; \
             PRAGMA cache_size = -16000; \
             PRAGMA mmap_size = 134217728;",
        );
    } else {
        let _ = conn.execute_batch("PRAGMA temp_store = MEMORY;");
    }

    ensure_schema_on_connection(&conn, parsed.read_only)?;
    Ok(conn)
}

/// Opens a dedicated read-only WAL reader connection for concurrent FTS5 queries.
fn open_wal_reader(parsed: &ParsedSqliteUrl) -> Result<Connection, SearchError> {
    let mut ro = parsed.clone();
    ro.read_only = true;
    ro.create_if_missing = false;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | if ro.shared_cache {
            OpenFlags::SQLITE_OPEN_SHARED_CACHE
        } else {
            OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
        };
    let path = ro
        .path
        .as_ref()
        .ok_or_else(|| SearchError::Backend("missing SQLite path for WAL reader".to_owned()))?;
    let conn = Connection::open_with_flags(path, flags)?;
    conn.busy_timeout(Duration::from_millis(ro.busy_timeout_ms))?;
    let _ = conn.execute_batch(
        "PRAGMA query_only = ON; \
         PRAGMA temp_store = MEMORY; \
         PRAGMA cache_size = -16000; \
         PRAGMA mmap_size = 134217728;",
    );
    Ok(conn)
}

/// Checks read-only whether a SQLite database file on disk already contains `table_name`
/// without ever creating or modifying the file.
#[must_use]
pub fn sqlite_file_has_table(path: &std::path::Path, table_name: &str) -> bool {
    if !path.is_file() {
        return false;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = Connection::open_with_flags(path, flags) else {
        return false;
    };
    let _ = conn.busy_timeout(Duration::from_millis(250));
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table_name],
        |row| row.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
    .is_some()
}

fn ensure_schema_on_connection(conn: &Connection, read_only: bool) -> Result<(), SearchError> {
    if read_only {
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'content_fts'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(SearchError::Backend(
                "SQLite FTS5 table 'content_fts' does not exist in read-only database".to_owned(),
            ));
        }
        return Ok(());
    }

    conn.execute_batch(CREATE_CONTENT_FTS_SQL)?;
    Ok(())
}

fn upsert_documents_in_tx(
    conn: &mut Connection,
    docs: &[IndexedDocument],
) -> Result<(), SearchError> {
    if docs.is_empty() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    {
        let mut delete_stmt = tx.prepare_cached(DELETE_FTS_BY_ENTRY_SITE_SQL)?;
        let mut insert_stmt = tx.prepare_cached(INSERT_FTS_SQL)?;
        for doc in docs {
            delete_stmt.execute(params![&doc.entry_id, &doc.site])?;
            insert_stmt.execute(params![
                &doc.entry_id,
                &doc.collection,
                &doc.site,
                &doc.title,
                &doc.slug,
                &doc.body_text
            ])?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Number of concurrent read-only WAL connections maintained for file-backed FTS5 indexes.
const WAL_READER_POOL_SIZE: usize = 4;

/// SQLite FTS5 implementation of [`SearchIndex`] backed directly by bundled `rusqlite`
/// without requiring a booted web framework context.
#[derive(Debug)]
struct EphemeralWalDir {
    dir: PathBuf,
}

impl Drop for EphemeralWalDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// File-backed databases open a dedicated writer connection plus a pool of read-only WAL reader
/// connections so concurrent searches execute in parallel instead of serializing behind one mutex.
#[derive(Debug, Clone)]
pub struct SqliteFts5Search {
    conn: Arc<Mutex<Connection>>,
    read_conns: Arc<Vec<Arc<Mutex<Connection>>>>,
    next_reader: Arc<std::sync::atomic::AtomicUsize>,
    synced_generation: Arc<std::sync::atomic::AtomicU64>,
    _ephemeral_dir: Option<Arc<EphemeralWalDir>>,
}

impl SqliteFts5Search {
    /// Connects to a SQLite database at `database_url` (supporting `sqlite://...`, `sqlite:...`,
    /// `:memory:`, and filesystem paths) and ensures `content_fts` exists.
    pub async fn connect(database_url: &str) -> Result<Self, SearchError> {
        let parsed = parse_sqlite_url(database_url)?;
        let (conn, readers) = tokio::task::spawn_blocking(move || {
            let conn = open_parsed_connection(&parsed)?;
            let mut readers = Vec::new();
            if !parsed.in_memory && parsed.path.is_some() {
                for _ in 0..WAL_READER_POOL_SIZE {
                    if let Ok(r) = open_wal_reader(&parsed) {
                        readers.push(Arc::new(Mutex::new(r)));
                    }
                }
            }
            Ok::<_, SearchError>((conn, readers))
        })
        .await
        .map_err(|err| {
            SearchError::Backend(format!("SQLite FTS5 connect task failed: {err}"))
        })??;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            read_conns: Arc::new(readers),
            next_reader: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            synced_generation: Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)),
            _ephemeral_dir: None,
        })
    }

    /// Creates a process-private temporary WAL-backed SQLite FTS5 index with a 4-connection
    /// concurrent reader pool that cleans up automatically on drop. Falls back to [`Self::in_memory`]
    /// if the OS temp directory is unavailable.
    pub async fn ephemeral_wal() -> Result<Self, SearchError> {
        let temp_setup = tokio::task::spawn_blocking(|| {
            let base = std::env::temp_dir();
            let dir_name = format!(
                "stoke-fts5-{}-{}",
                std::process::id(),
                ulid::Ulid::generate()
            );
            let dir = base.join(dir_name);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir(&dir)?;
            }
            Ok::<_, std::io::Error>(dir)
        })
        .await;

        let Ok(Ok(dir)) = temp_setup else {
            return Self::in_memory().await;
        };
        let db_path = dir.join("search_fts.sqlite");
        let guard = Arc::new(EphemeralWalDir { dir });
        let Some(url) = db_path.to_str() else {
            return Self::in_memory().await;
        };
        match Self::connect(url).await {
            Ok(mut index) => {
                index._ephemeral_dir = Some(guard);
                Ok(index)
            }
            Err(_) => Self::in_memory().await,
        }
    }

    /// Creates an isolated in-memory SQLite FTS5 index backed by a single persistent connection.
    pub async fn in_memory() -> Result<Self, SearchError> {
        let conn = tokio::task::spawn_blocking(|| {
            let conn = Connection::open_in_memory()?;
            conn.busy_timeout(Duration::from_millis(DEFAULT_BUSY_TIMEOUT_MS))?;
            let _ = conn.execute_batch("PRAGMA temp_store = MEMORY;");
            ensure_schema_on_connection(&conn, false)?;
            Ok::<_, SearchError>(conn)
        })
        .await
        .map_err(|err| {
            SearchError::Backend(format!("SQLite FTS5 in-memory init task failed: {err}"))
        })??;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            read_conns: Arc::new(Vec::new()),
            next_reader: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            synced_generation: Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)),
            _ephemeral_dir: None,
        })
    }

    /// Wraps an existing [`rusqlite::Connection`] and ensures the `content_fts` virtual table exists.
    pub async fn from_connection(conn: Connection) -> Result<Self, SearchError> {
        let conn = tokio::task::spawn_blocking(move || {
            let read_only = conn.is_readonly(MAIN_DB).unwrap_or(false);
            ensure_schema_on_connection(&conn, read_only)?;
            Ok::<_, SearchError>(conn)
        })
        .await
        .map_err(|err| {
            SearchError::Backend(format!("SQLite FTS5 schema init task failed: {err}"))
        })??;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
            read_conns: Arc::new(Vec::new()),
            next_reader: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            synced_generation: Arc::new(std::sync::atomic::AtomicU64::new(u64::MAX)),
            _ephemeral_dir: None,
        })
    }

    /// Returns the last [`ContentGraph::generation`] completely synchronized into this FTS5 index,
    /// or `u64::MAX` before initial hydration completes.
    #[must_use]
    pub fn synced_generation(&self) -> u64 {
        self.synced_generation
            .load(std::sync::atomic::Ordering::Acquire)
    }

    fn advance_synced_generation(&self, generation: u64) {
        let mut current = self
            .synced_generation
            .load(std::sync::atomic::Ordering::Acquire);
        loop {
            if current != u64::MAX && generation <= current {
                return;
            }
            match self.synced_generation.compare_exchange_weak(
                current,
                generation,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    /// Lightweight ID-only FTS5 match scan (omitting `snippet()` formatting and `bm25()` sorting)
    /// used to compute exact visibility-filtered total counts when paginated hit collection stops
    /// early.
    pub async fn search_scoped_sites_entry_ids(
        &self,
        query: &str,
        collections: Option<&[&str]>,
        sites: Option<&[&str]>,
    ) -> Result<Vec<(String, String, String)>, SearchError> {
        if collections.is_some_and(<[&str]>::is_empty) || sites.is_some_and(<[&str]>::is_empty) {
            return Ok(Vec::new());
        }
        let tokens = sanitize_search_tokens(query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let match_expr = build_fts5_match_query(&tokens, true);
        let unique_cols: Option<Vec<String>> = collections.map(|cols| {
            let mut out = Vec::with_capacity(cols.len());
            for &c in cols {
                if !out.iter().any(|existing| existing == c) {
                    out.push(c.to_owned());
                }
            }
            out
        });
        let unique_sites: Option<Vec<String>> = sites.map(|ss| {
            let mut out = Vec::with_capacity(ss.len());
            for &s in ss {
                if !out.iter().any(|existing| existing == s) {
                    out.push(s.to_owned());
                }
            }
            out
        });

        self.run_read_blocking(move |conn| {
            let mut sql = String::from(
                "SELECT entry_id, collection, site \
                 FROM content_fts \
                 WHERE content_fts MATCH ?1",
            );
            let mut bound = Vec::new();
            bound.push(SqlValue::Text(match_expr));

            if let Some(cols) = unique_cols {
                sql.push_str(" AND collection IN (");
                for (idx, col) in cols.into_iter().enumerate() {
                    if idx > 0 {
                        sql.push_str(", ");
                    }
                    let param_num = bound.len() + 1;
                    let _ = write!(&mut sql, "?{param_num}");
                    bound.push(SqlValue::Text(col));
                }
                sql.push(')');
            }

            if let Some(ss) = unique_sites {
                sql.push_str(" AND site IN (");
                for (idx, site) in ss.into_iter().enumerate() {
                    if idx > 0 {
                        sql.push_str(", ");
                    }
                    let param_num = bound.len() + 1;
                    let _ = write!(&mut sql, "?{param_num}");
                    bound.push(SqlValue::Text(site));
                }
                sql.push(')');
            }

            let mut stmt = conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(bound))?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push((row.get(0)?, row.get(1)?, row.get(2)?));
            }
            Ok(out)
        })
        .await
    }

    /// Executes an FTS5 BM25 query with optional multi-collection `IN (...)`, multi-site
    /// `IN (...)`, and `LIMIT`/`OFFSET` pagination pushed directly into SQLite on the concurrent
    /// WAL reader pool.
    pub async fn search_scoped_sites(
        &self,
        query: &str,
        collections: Option<&[&str]>,
        sites: Option<&[&str]>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<SearchHit>, SearchError> {
        if limit == 0
            || collections.is_some_and(<[&str]>::is_empty)
            || sites.is_some_and(<[&str]>::is_empty)
        {
            return Ok(Vec::new());
        }
        let tokens = sanitize_search_tokens(query);
        if tokens.is_empty() {
            return Ok(Vec::new());
        }
        let match_expr = build_fts5_match_query(&tokens, true);
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let offset_i64 = i64::try_from(offset).unwrap_or(i64::MAX);

        let unique_cols: Option<Vec<String>> = collections.map(|cols| {
            let mut out = Vec::with_capacity(cols.len());
            for &c in cols {
                if !out.iter().any(|existing| existing == c) {
                    out.push(c.to_owned());
                }
            }
            out
        });
        let unique_sites: Option<Vec<String>> = sites.map(|ss| {
            let mut out = Vec::with_capacity(ss.len());
            for &s in ss {
                if !out.iter().any(|existing| existing == s) {
                    out.push(s.to_owned());
                }
            }
            out
        });

        self.run_read_blocking(move |conn| {
            let mut sql = String::from(
                "SELECT entry_id, collection, site, title, slug, \
                        snippet(content_fts, -1, char(2), char(3), '...', 24) AS raw_snippet, \
                        -bm25(content_fts, 0.0, 0.0, 0.0, 10.0, 5.0, 1.0) AS score \
                 FROM content_fts \
                 WHERE content_fts MATCH ?1",
            );
            let mut bound = Vec::new();
            bound.push(SqlValue::Text(match_expr));

            if let Some(cols) = unique_cols {
                sql.push_str(" AND collection IN (");
                for (idx, col) in cols.into_iter().enumerate() {
                    if idx > 0 {
                        sql.push_str(", ");
                    }
                    let param_num = bound.len() + 1;
                    let _ = write!(&mut sql, "?{param_num}");
                    bound.push(SqlValue::Text(col));
                }
                sql.push(')');
            }

            if let Some(ss) = unique_sites {
                sql.push_str(" AND site IN (");
                for (idx, site) in ss.into_iter().enumerate() {
                    if idx > 0 {
                        sql.push_str(", ");
                    }
                    let param_num = bound.len() + 1;
                    let _ = write!(&mut sql, "?{param_num}");
                    bound.push(SqlValue::Text(site));
                }
                sql.push(')');
            }

            let limit_param = bound.len() + 1;
            bound.push(SqlValue::Integer(limit_i64));
            let offset_param = bound.len() + 1;
            bound.push(SqlValue::Integer(offset_i64));
            let _ = write!(
                &mut sql,
                " ORDER BY bm25(content_fts, 0.0, 0.0, 0.0, 10.0, 5.0, 1.0) ASC, entry_id ASC LIMIT ?{limit_param} OFFSET ?{offset_param}"
            );

            let mut stmt = conn.prepare_cached(&sql)?;
            let mut rows = stmt.query(params_from_iter(bound))?;
            collect_fts_hits(&mut rows)
        })
        .await
    }

    async fn run_blocking<T, F>(&self, op: F) -> Result<T, SearchError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, SearchError> + Send + 'static,
    {
        // Acquire the async mutex BEFORE spawning onto Tokio's blocking pool so concurrent
        // writes suspend asynchronously rather than parking OS blocking threads.
        let mut guard = Arc::clone(&self.conn).lock_owned().await;
        let ephemeral_dir = self._ephemeral_dir.clone();
        tokio::task::spawn_blocking(move || {
            let _keep_dir_alive = ephemeral_dir;
            op(&mut guard)
        })
        .await
        .map_err(|err| SearchError::Backend(format!("SQLite FTS5 worker task failed: {err}")))?
    }

    async fn run_read_blocking<T, F>(&self, op: F) -> Result<T, SearchError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, SearchError> + Send + 'static,
    {
        if self.read_conns.is_empty() {
            return self.run_blocking(op).await;
        }
        let len = self.read_conns.len();
        let start = self
            .next_reader
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            % len;
        let ephemeral_dir = self._ephemeral_dir.clone();
        // Prefer an uncontended reader connection if one is immediately free.
        for offset in 0..len {
            let idx = (start + offset) % len;
            if let Ok(mut guard) = Arc::clone(&self.read_conns[idx]).try_lock_owned() {
                return tokio::task::spawn_blocking(move || {
                    let _keep_dir_alive = ephemeral_dir;
                    op(&mut guard)
                })
                .await
                .map_err(|err| {
                    SearchError::Backend(format!("SQLite FTS5 reader task failed: {err}"))
                })?;
            }
        }
        let mut guard = Arc::clone(&self.read_conns[start]).lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let _keep_dir_alive = ephemeral_dir;
            op(&mut guard)
        })
        .await
        .map_err(|err| SearchError::Backend(format!("SQLite FTS5 reader task failed: {err}")))?
    }

    async fn upsert_documents(&self, docs: Vec<IndexedDocument>) -> Result<(), SearchError> {
        if docs.is_empty() {
            return Ok(());
        }
        self.run_blocking(move |conn| upsert_documents_in_tx(conn, &docs))
            .await
    }

    /// Inserts or replaces a single entry's full-text document using multi-site field and body
    /// inheritance resolved against `graph`.
    pub async fn index_entry_in_graph(
        &self,
        entry: &Entry,
        graph: &ContentGraph,
    ) -> Result<(), SearchError> {
        let (title, body_text) = extract_searchable_entry_fields_in_graph(entry, graph);
        let doc = IndexedDocument::from_entry_parts(entry, title, body_text);
        self.upsert_documents(vec![doc]).await
    }

    fn collect_descendant_documents(
        graph: &ContentGraph,
        ancestor_id: &str,
    ) -> Vec<IndexedDocument> {
        // Fast O(cluster_size) lookup via the precomputed lineage cluster index when `ancestor_id`
        // is present in `graph` (zero work on single-site entries); fall back to full scan only
        // when `ancestor_id` was already deleted from `graph`.
        let mut descendant_ids: Vec<&str> = if let Some(ancestor) = graph.entry(ancestor_id) {
            graph
                .translation_cluster_ids(ancestor)
                .unwrap_or(&[])
                .iter()
                .map(String::as_str)
                .filter(|&id| {
                    id != ancestor_id
                        && graph
                            .entry(id)
                            .is_some_and(|c| entry_inherits_from(graph, c, ancestor_id))
                })
                .collect()
        } else {
            graph
                .entries_by_id
                .iter()
                .filter(|(id, candidate)| {
                    id.as_str() != ancestor_id && entry_inherits_from(graph, candidate, ancestor_id)
                })
                .map(|(id, _)| id.as_str())
                .collect()
        };
        descendant_ids.sort_unstable();

        let mut docs = Vec::with_capacity(descendant_ids.len());
        for desc_id in descendant_ids {
            if let Some(desc_entry) = graph.entry(desc_id) {
                let (title, body_text) =
                    extract_searchable_entry_fields_in_graph(desc_entry, graph);
                docs.push(IndexedDocument::from_entry_parts(
                    desc_entry, title, body_text,
                ));
            }
        }
        docs
    }

    async fn reindex_descendants(
        &self,
        graph: &ContentGraph,
        ancestor_id: &str,
    ) -> Result<(), SearchError> {
        let docs = Self::collect_descendant_documents(graph, ancestor_id);
        self.upsert_documents(docs).await
    }

    /// Applies a single [`StoreEvent`] to the FTS5 index using the latest snapshot from `store`.
    ///
    /// Advances [`Self::synced_generation`] strictly to `event.generation()` (never beyond the
    /// event's own generation) so queued events for newer snapshots cannot be skipped.
    pub async fn apply_store_event(
        &self,
        event: &StoreEvent,
        store: &ContentStore,
    ) -> Result<(), SearchError> {
        self.apply_store_event_inner(event, store, true).await
    }

    async fn apply_store_event_inner(
        &self,
        event: &StoreEvent,
        store: &ContentStore,
        publish_generation: bool,
    ) -> Result<(), SearchError> {
        match event {
            StoreEvent::EntryUpserted { entry_id, site, .. } => {
                let graph = store.load();
                let res = if let Some(entry) = graph.entry(entry_id) {
                    let (title, body_text) =
                        extract_searchable_entry_fields_in_graph(entry, &graph);
                    let mut docs = vec![IndexedDocument::from_entry_parts(
                        entry, title, body_text,
                    )];
                    docs.extend(Self::collect_descendant_documents(&graph, entry_id));
                    self.upsert_documents(docs).await
                } else {
                    self.remove_entry(entry_id, Some(site)).await?;
                    self.reindex_descendants(&graph, entry_id).await
                };
                if res.is_ok() && publish_generation {
                    self.advance_synced_generation(event.generation());
                }
                res
            }
            StoreEvent::EntryDeleted { entry_id, site, .. } => {
                let graph = store.load();
                self.remove_entry(entry_id, Some(site)).await?;
                let res = self.reindex_descendants(&graph, entry_id).await;
                if res.is_ok() && publish_generation {
                    self.advance_synced_generation(event.generation());
                }
                res
            }
            StoreEvent::GraphReloaded { .. } | StoreEvent::BlueprintSaved { .. } => {
                let graph = store.load();
                self.rebuild_all(&graph).await
            }
            StoreEvent::CollectionSaved { .. }
            | StoreEvent::GlobalSaved { .. }
            | StoreEvent::NavigationSaved { .. }
            | StoreEvent::TreeSaved { .. }
            | StoreEvent::TaxonomySaved { .. }
            | StoreEvent::TaxonomyDeleted { .. }
            | StoreEvent::TermSaved { .. }
            | StoreEvent::TermsDeleted { .. }
            | StoreEvent::FormSaved { .. }
            | StoreEvent::FormDeleted { .. } => {
                if publish_generation {
                    self.advance_synced_generation(event.generation());
                }
                Ok(())
            }
        }
    }

    /// Subscribes eagerly to [`ContentStore::subscribe`], snapshots and hydrates the full index via
    /// [`SearchIndex::rebuild_all`] while live events buffer safely in the broadcast receiver, and
    /// spawns the background sync loop ONLY after hydration succeeds.
    ///
    /// Eliminates both the hydration race (where a concurrent write indexed by an already-running
    /// listener could be wiped by `rebuild_all`) and task leaks when `rebuild_all` returns `Err`.
    pub async fn hydrate_and_spawn_sync_listener(
        self: Arc<Self>,
        store: Arc<ContentStore>,
    ) -> Result<tokio::task::JoinHandle<()>, SearchError> {
        let rx = store.subscribe();
        let graph = store.load();
        self.rebuild_all(&graph).await?;
        Ok(self.spawn_sync_loop(rx, store))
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
        let rx = store.subscribe();
        self.spawn_sync_loop(rx, store)
    }

    fn spawn_sync_loop(
        self: Arc<Self>,
        mut rx: broadcast::Receiver<StoreEvent>,
        store: Arc<ContentStore>,
    ) -> tokio::task::JoinHandle<()> {
        let weak_store = Arc::downgrade(&store);
        drop(store);

        tokio::spawn(async move {
            let mut dirty = false;
            loop {
                let mut batch: Vec<StoreEvent> = Vec::new();
                let mut lagged = false;
                let mut closed = false;

                match rx.recv().await {
                    Ok(event) => batch.push(event),
                    Err(broadcast::error::RecvError::Lagged(skipped)) => {
                        tracing::warn!(
                            skipped,
                            "SQLite FTS5 search listener lagged; rebuilding full index"
                        );
                        lagged = true;
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }

                let Some(store) = weak_store.upgrade() else {
                    break;
                };

                // Drain every immediately buffered event and wait briefly for any in-progress
                // multi-event broadcast batch (e.g. `delete_terms`) to finish emitting before
                // advancing `synced_generation`.
                let mut max_batch_gen = batch.iter().map(StoreEvent::generation).max().unwrap_or(0);
                let mut yields = 0u8;
                loop {
                    loop {
                        match rx.try_recv() {
                            Ok(ev) => {
                                max_batch_gen = max_batch_gen.max(ev.generation());
                                batch.push(ev);
                            }
                            Err(broadcast::error::TryRecvError::Lagged(skipped)) => {
                                tracing::warn!(
                                    skipped,
                                    "SQLite FTS5 search listener lagged during batch drain; rebuilding full index"
                                );
                                lagged = true;
                            }
                            Err(broadcast::error::TryRecvError::Empty) => break,
                            Err(broadcast::error::TryRecvError::Closed) => {
                                closed = true;
                                break;
                            }
                        }
                    }
                    if lagged
                        || closed
                        || batch.is_empty()
                        || store.emitted_generation() >= max_batch_gen
                        || yields >= 64
                    {
                        break;
                    }
                    yields += 1;
                    tokio::task::yield_now().await;
                }

                let needs_full_rebuild = lagged
                    || dirty
                    || batch.iter().any(|ev| {
                        matches!(
                            ev,
                            StoreEvent::GraphReloaded { .. } | StoreEvent::BlueprintSaved { .. }
                        )
                    });

                if needs_full_rebuild {
                    let graph = store.load();
                    match self.rebuild_all(&graph).await {
                        Ok(()) => {
                            dirty = false;
                        }
                        Err(err) => {
                            dirty = true;
                            tracing::warn!(
                                error = %err,
                                "failed to rebuild SQLite FTS5 index"
                            );
                        }
                    }
                } else {
                    let mut batch_failed = false;
                    for event in &batch {
                        if let Err(err) = self.apply_store_event_inner(event, &store, false).await {
                            tracing::warn!(
                                error = %err,
                                ?event,
                                "failed to apply StoreEvent to SQLite FTS5 search index"
                            );
                            batch_failed = true;
                            break;
                        }
                    }
                    if batch_failed {
                        dirty = true;
                        let graph = store.load();
                        if self.rebuild_all(&graph).await.is_ok() {
                            dirty = false;
                        }
                    } else if store.emitted_generation() >= max_batch_gen && rx.is_empty() {
                        self.advance_synced_generation(max_batch_gen);
                    }
                }

                if closed {
                    break;
                }
            }
        })
    }
}

impl SearchIndex for SqliteFts5Search {
    fn index_entry<'a>(&'a self, entry: &'a Entry) -> BoxFuture<'a, Result<(), SearchError>> {
        Box::pin(async move {
            let (title, body_text) = extract_searchable_entry_fields(entry);
            let doc = IndexedDocument::from_entry_parts(entry, title, body_text);
            self.upsert_documents(vec![doc]).await
        })
    }

    fn remove_entry<'a>(
        &'a self,
        entry_id: &'a str,
        site: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), SearchError>> {
        let entry_id = entry_id.to_owned();
        let site = site.map(str::to_owned);
        Box::pin(async move {
            self.run_blocking(move |conn| {
                if let Some(site_handle) = site {
                    let mut stmt = conn.prepare_cached(DELETE_FTS_BY_ENTRY_SITE_SQL)?;
                    stmt.execute(params![&entry_id, &site_handle])?;
                } else {
                    let mut stmt = conn.prepare_cached(DELETE_FTS_BY_ENTRY_SQL)?;
                    stmt.execute(params![&entry_id])?;
                }
                Ok(())
            })
            .await
        })
    }

    fn rebuild_all<'a>(
        &'a self,
        graph: &'a ContentGraph,
    ) -> BoxFuture<'a, Result<(), SearchError>> {
        Box::pin(async move {
            let mut entry_ids: Vec<&String> = graph.entries_by_id.keys().collect();
            entry_ids.sort();

            let docs: Vec<IndexedDocument> = crate::parallel::map_in_parallel(&entry_ids, |id| {
                graph.entries_by_id.get(*id).map(|entry| {
                    let (title, body_text) =
                        extract_searchable_entry_fields_in_graph(entry, graph);
                    IndexedDocument::from_entry_parts(entry, title, body_text)
                })
            })
            .into_iter()
            .flatten()
            .collect();

            let target_gen = graph.generation;
            self.run_blocking(move |conn| {
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                {
                    tx.execute("DELETE FROM content_fts", [])?;
                    let mut insert_stmt = tx.prepare_cached(INSERT_FTS_SQL)?;
                    for doc in &docs {
                        insert_stmt.execute(params![
                            &doc.entry_id,
                            &doc.collection,
                            &doc.site,
                            &doc.title,
                            &doc.slug,
                            &doc.body_text
                        ])?;
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
            self.synced_generation
                .store(target_gen, std::sync::atomic::Ordering::Release);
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
        let query = query.to_owned();
        let collection = collection.map(str::to_owned);
        let site = site.map(str::to_owned);
        Box::pin(async move {
            if limit == 0 {
                return Ok(Vec::new());
            }

            let tokens = sanitize_search_tokens(&query);
            if tokens.is_empty() {
                return Ok(Vec::new());
            }

            let match_expr = build_fts5_match_query(&tokens, true);
            let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

            self.run_read_blocking(move |conn| {
                let mut stmt = conn.prepare_cached(SEARCH_FTS_SQL)?;
                let mut rows = stmt.query(params![&match_expr, &collection, &site, limit_i64])?;
                collect_fts_hits(&mut rows)
            })
            .await
        })
    }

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
                let mut unique_cols: Vec<String> = Vec::with_capacity(cols.len());
                for &col in cols {
                    if !unique_cols.iter().any(|existing| existing == col) {
                        unique_cols.push(col.to_owned());
                    }
                }
                if unique_cols.len() == 1 {
                    let single = unique_cols.pop().unwrap();
                    let query = query.to_owned();
                    let site = site.map(str::to_owned);
                    return Box::pin(async move {
                        self.search(&query, Some(single.as_str()), site.as_deref(), limit)
                            .await
                    });
                }

                let query = query.to_owned();
                let site = site.map(str::to_owned);
                Box::pin(async move {
                    let tokens = sanitize_search_tokens(&query);
                    if tokens.is_empty() {
                        return Ok(Vec::new());
                    }

                    let match_expr = build_fts5_match_query(&tokens, true);
                    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);

                    self.run_read_blocking(move |conn| {
                        let mut sql = String::from(
                            "SELECT entry_id, collection, site, title, slug, \
                                    snippet(content_fts, -1, char(2), char(3), '...', 24) AS raw_snippet, \
                                    -bm25(content_fts, 0.0, 0.0, 0.0, 10.0, 5.0, 1.0) AS score \
                             FROM content_fts \
                             WHERE content_fts MATCH ?1 \
                               AND (?2 IS NULL OR site = ?2) \
                               AND collection IN (",
                        );
                        let mut bound = Vec::with_capacity(3 + unique_cols.len());
                        bound.push(SqlValue::Text(match_expr));
                        bound.push(match site {
                            Some(s) => SqlValue::Text(s),
                            None => SqlValue::Null,
                        });
                        for (idx, col) in unique_cols.into_iter().enumerate() {
                            if idx > 0 {
                                sql.push_str(", ");
                            }
                            let _ = write!(&mut sql, "?{}", idx + 3);
                            bound.push(SqlValue::Text(col));
                        }
                        let limit_param = bound.len() + 1;
                        let _ = write!(
                            &mut sql,
                            ") ORDER BY bm25(content_fts, 0.0, 0.0, 0.0, 10.0, 5.0, 1.0) ASC, entry_id ASC LIMIT ?{limit_param}"
                        );
                        bound.push(SqlValue::Integer(limit_i64));

                        let mut stmt = conn.prepare_cached(&sql)?;
                        let mut rows = stmt.query(params_from_iter(bound))?;
                        collect_fts_hits(&mut rows)
                    })
                    .await
                })
            }
        }
    }
}

fn collect_fts_hits(rows: &mut rusqlite::Rows<'_>) -> Result<Vec<SearchHit>, SearchError> {
    let mut hits = Vec::new();
    while let Some(row) = rows.next()? {
        let entry_id: String = row.get(0)?;
        let row_collection: String = row.get(1)?;
        let row_site: String = row.get(2)?;
        let title: String = row.get(3)?;
        let slug: String = row.get(4)?;
        let raw_snippet: String = row.get(5)?;
        let raw_score: f64 = row.get(6)?;
        let score = if raw_score == 0.0 { 0.0 } else { raw_score };

        hits.push(SearchHit {
            entry_id,
            collection: row_collection,
            site: row_site,
            title,
            slug,
            snippet: sanitize_snippet_with_sentinels(&raw_snippet),
            score,
        });
    }
    Ok(hits)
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
        let ddl: String = search
            .run_blocking(|conn| {
                let sql: String = conn.query_row(
                    "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'content_fts'",
                    [],
                    |row| row.get(0),
                )?;
                Ok(sql)
            })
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
        let row_count: i64 = search
            .run_blocking(|conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM content_fts WHERE entry_id = 'e-title'",
                    [],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
            .await
            .unwrap();
        assert_eq!(row_count, 1);

        // Remove entry
        search.remove_entry("e-title", Some("en")).await.unwrap();
        let after_del: i64 = search
            .run_blocking(|conn| {
                let count: i64 = conn.query_row(
                    "SELECT COUNT(*) FROM content_fts WHERE entry_id = 'e-title'",
                    [],
                    |row| row.get(0),
                )?;
                Ok(count)
            })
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

    #[tokio::test]
    async fn connect_supports_memory_file_readonly_percent_encoded_and_rejects_invalid_urls() {
        // 1. In-memory URL variants work identically.
        for url in [":memory:", "sqlite::memory:", "sqlite://:memory:"] {
            let mem = SqliteFts5Search::connect(url).await.unwrap();
            let e = make_entry("e-mem", "articles", "en", "mem-slug", "Memory Entry", "Body text.");
            mem.index_entry(&e).await.unwrap();
            let hits = mem.search("Memory", None, None, 5).await.unwrap();
            assert_eq!(hits.len(), 1, "expected match for {url}");
        }

        // 2. File-backed `sqlite://...` persists across reconnects, supports percent-encoded paths,
        //    and supports `mode=ro` read-only queries.
        let dir = TempDir::new().unwrap();
        let spaced_dir = dir.path().join("fts dir");
        fs::create_dir_all(&spaced_dir).unwrap();
        let db_path = spaced_dir.join("search index.sqlite");
        let encoded_path = db_path.to_string_lossy().replace(' ', "%20");
        let rwc_url = format!("sqlite://{encoded_path}?mode=rwc&busy_timeout=2500");

        let writer = SqliteFts5Search::connect(&rwc_url).await.unwrap();
        let persisted = make_entry(
            "e-file",
            "articles",
            "en",
            "persisted-file",
            "Persisted Rusqlite Index",
            "Survives reconnect across handles.",
        );
        writer.index_entry(&persisted).await.unwrap();
        drop(writer);

        let ro_url = format!("sqlite://{encoded_path}?mode=ro");
        let reader = SqliteFts5Search::connect(&ro_url).await.unwrap();
        let hits = reader.search("Rusqlite", Some("articles"), Some("en"), 5).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entry_id, "e-file");

        // 3. `from_connection` wraps both writable and read-only rusqlite::Connections cleanly.
        let raw_conn = Connection::open_in_memory().unwrap();
        let wrapped = SqliteFts5Search::from_connection(raw_conn).await.unwrap();
        wrapped.index_entry(&persisted).await.unwrap();
        assert_eq!(wrapped.search("Persisted", None, None, 5).await.unwrap().len(), 1);

        let ro_conn =
            Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let ro_wrapped = SqliteFts5Search::from_connection(ro_conn).await.unwrap();
        assert_eq!(ro_wrapped.search("Rusqlite", None, None, 5).await.unwrap().len(), 1);

        // 4. Rejects unsupported schemes, empty URLs, NUL bytes, invalid query options,
        //    and empty path with explicit file mode (`sqlite://?mode=rw`).
        for bad_url in [
            "",
            "   ",
            "postgres://user:pass@localhost/stoke",
            "sqlite::memory:?mode=invalid",
            "sqlite::memory:?cache=bogus",
            "sqlite::memory:?busy_timeout=notanumber",
            "sqlite:///tmp/test%ZZ.sqlite",
            "sqlite:///tmp/null%00byte.sqlite",
            "sqlite://?mode=ro",
            "sqlite://?mode=rw",
            "sqlite://?mode=rwc",
        ] {
            let err = SqliteFts5Search::connect(bad_url).await;
            assert!(err.is_err(), "expected error for invalid SQLite URL '{bad_url}'");
        }

        // 5. `file:` URI with `mode=ro` fails closed instead of creating a literal `file:...` file.
        let missing_file_uri = format!(
            "file:{}?mode=ro",
            dir.path().join("does_not_exist.sqlite").display()
        );
        assert!(SqliteFts5Search::connect(&missing_file_uri).await.is_err());
        assert!(
            !dir.path().join("does_not_exist.sqlite").exists(),
            "read-only file: URI must never create a database file"
        );

        // 6. Named shared-cache in-memory SQLite URLs share the same `content_fts` state.
        let shared_url = format!(
            "sqlite://stoke_shared_fts_{}?mode=memory&cache=shared",
            std::process::id()
        );
        let shared_a = SqliteFts5Search::connect(&shared_url).await.unwrap();
        let shared_b = SqliteFts5Search::connect(&shared_url).await.unwrap();
        let shared_entry = make_entry(
            "e-shared",
            "articles",
            "en",
            "shared-mem",
            "SharedCacheToken",
            "Visible across shared-cache handles.",
        );
        shared_a.index_entry(&shared_entry).await.unwrap();
        let shared_hits = shared_b
            .search("SharedCacheToken", None, None, 5)
            .await
            .unwrap();
        assert_eq!(shared_hits.len(), 1);
        assert_eq!(shared_hits[0].entry_id, "e-shared");

        // 7. Windows drive-letter leading slash normalization.
        assert_eq!(
            strip_windows_leading_slash("/C:/stoke/db.sqlite"),
            "C:/stoke/db.sqlite"
        );
        assert_eq!(
            strip_windows_leading_slash("/var/lib/stoke/db.sqlite"),
            "/var/lib/stoke/db.sqlite"
        );

        // 8. `sqlite_file_has_table` checks table presence read-only without creating files.
        assert!(sqlite_file_has_table(&db_path, "content_fts"));
        assert!(!sqlite_file_has_table(&db_path, "cache_locks"));
        let non_existent = dir.path().join("never-created.sqlite");
        assert!(!sqlite_file_has_table(&non_existent, "cache_locks"));
        assert!(!non_existent.exists());
    }

    #[tokio::test]
    async fn search_scoped_pushes_multi_collection_filter_before_limit_without_starvation() {
        let search = SqliteFts5Search::in_memory().await.unwrap();

        // Seed 80 high-scoring entries in `articles` (title + slug + body match) so any
        // post-LIMIT filter with limit=5 would be completely starved.
        for i in 0..80 {
            let entry = make_entry(
                &format!("art-{i:03}"),
                "articles",
                "en",
                &format!("focal-article-{i}"),
                &format!("Focal Focal Focal Article {i}"),
                "Focal photography notes in forbidden articles collection.",
            );
            search.index_entry(&entry).await.unwrap();
        }

        // Seed 2 lower-scoring matches across two allowed collections (`pages`, `notes`).
        let page = make_entry(
            "page-1",
            "pages",
            "en",
            "studio",
            "Studio Overview",
            "Includes a single focal note in the body.",
        );
        let note = make_entry(
            "note-1",
            "notes",
            "en",
            "field-memo",
            "Field Memo",
            "Another focal observation in notes.",
        );
        let other_site_page = make_entry(
            "page-fr",
            "pages",
            "fr",
            "studio-fr",
            "Studio FR",
            "Focal note in French site.",
        );
        for e in [&page, &note, &other_site_page] {
            search.index_entry(e).await.unwrap();
        }

        // Empty allowlist returns immediately with zero hits.
        assert!(
            search
                .search_scoped("focal", Some(&[]), Some("en"), 10)
                .await
                .unwrap()
                .is_empty()
        );

        // Multi-collection pushdown returns both allowed collections even with limit=5.
        let scoped = search
            .search_scoped("focal", Some(&["pages", "notes"]), Some("en"), 5)
            .await
            .unwrap();
        let ids: Vec<&str> = scoped.iter().map(|h| h.entry_id.as_str()).collect();
        assert_eq!(ids.len(), 2, "expected both allowed hits without starvation: {ids:?}");
        assert!(ids.contains(&"page-1"));
        assert!(ids.contains(&"note-1"));
        assert!(!ids.contains(&"page-fr"));

        // Trait-object dispatch (`Arc<dyn SearchIndex>`) uses the overridden pushdown cleanly.
        let dyn_idx: Arc<dyn SearchIndex> = Arc::new(search);
        let dyn_scoped = dyn_idx
            .search_scoped("focal", Some(&["notes", "pages"]), Some("en"), 5)
            .await
            .unwrap();
        assert_eq!(dyn_scoped.len(), 2);
    }

    #[tokio::test]
    async fn apply_store_event_advances_synced_generation_only_to_event_generation() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\n",
        );
        let store = Arc::new(ContentStore::open(dir.path(), StokeConfig::default()).await.unwrap());
        let search = SqliteFts5Search::ephemeral_wal().await.unwrap();

        #[cfg(unix)]
        if let Some(ref eph) = search._ephemeral_dir {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&eph.dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "ephemeral WAL directory must be 0o700");
        }

        search.rebuild_all(&store.load()).await.unwrap();
        let gen0 = store.load().generation;
        assert_eq!(search.synced_generation(), gen0);

        // Perform two mutations so `store.load().generation == gen0 + 2`.
        let e1 = store
            .upsert_entry(UpsertEntryInput {
                id: None,
                collection: "articles".to_owned(),
                blueprint: None,
                site: None,
                origin_id: None,
                slug: "first".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                data: IndexMap::from([("title".to_owned(), FieldValue::String("Alpha".to_owned()))]),
                body_markdown: Some("alpha token".to_owned()),
                updated_by: None,
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .unwrap();
        let gen1 = store.load().generation;
        let _e2 = store
            .upsert_entry(UpsertEntryInput {
                id: None,
                collection: "articles".to_owned(),
                blueprint: None,
                site: None,
                origin_id: None,
                slug: "second".to_owned(),
                status: EntryStatus::Published,
                published_at: None,
                updated_at: None,
                data: IndexMap::from([("title".to_owned(), FieldValue::String("Beta".to_owned()))]),
                body_markdown: Some("beta token".to_owned()),
                updated_by: None,
                expected_etag: None,
                coercion_options: Default::default(),
            })
            .await
            .unwrap();
        let gen2 = store.load().generation;
        assert_eq!(gen2, gen1 + 1);

        // Applying only the gen1 event must NOT advance `synced_generation` to `gen2`.
        search
            .apply_store_event(
                &StoreEvent::EntryUpserted {
                    entry_id: e1.id.clone(),
                    collection: "articles".to_owned(),
                    site: e1.site.clone(),
                    generation: gen1,
                },
                &store,
            )
            .await
            .unwrap();
        assert_eq!(search.synced_generation(), gen1);
        assert_ne!(search.synced_generation(), gen2);

        // ID-only scan returns matching `(entry_id, collection, site)` triples cleanly.
        let ids = search
            .search_scoped_sites_entry_ids("alpha", Some(&["articles"]), None)
            .await
            .unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].0, e1.id);
    }
}
