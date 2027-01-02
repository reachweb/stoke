//! Shared workspace `.env`, signing key, and operational DB resolution helpers used by CLI
//! commands that support `--path <DIR>` (`stoke mcp`, `stoke search:reindex`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use laravel::config::database::{ConnectionConfig as DbConnectionConfig, SqliteOptions};
use laravel::context::Context;
use laravel::db;

use crate::app::connection_source_ready;
use crate::state::{AppState, generate_ephemeral_signing_key};

/// Snapshot of the process's true inherited environment captured at binary startup before
/// `laravel::Application::run()` calls `dotenv::export` on CWD's `.env`.
static INHERITED_PROCESS_ENV: OnceLock<HashMap<String, String>> = OnceLock::new();

/// Captures the true inherited process environment once at CLI startup before Laravel exports
/// CWD's `.env` into `std::env`, preventing host CWD `.env` credentials/buckets from leaking into
/// `--path <OTHER_DIR>` commands.
pub(crate) fn capture_inherited_process_env() {
    let _ = INHERITED_PROCESS_ENV.get_or_init(|| std::env::vars().collect());
}

/// Returns the effective inherited process environment for `target_root`, excluding host CWD
/// `.env` variables exported into `std::env` by `Application::run()`.
///
/// When [`capture_inherited_process_env`] ran at startup (real CLI binary), returns that exact
/// pre-dotenv snapshot. Otherwise (unit/integration tests), reads `std::env::vars()` and strips
/// entries matching CWD's `.env` whenever `target_root` differs from CWD.
fn strip_exported_cwd_dotenv(
    env_map: &mut HashMap<String, String>,
    cwd_dotenv: &HashMap<String, String>,
) {
    env_map.retain(|k, v| cwd_dotenv.get(k) != Some(v));
}

pub(crate) fn inherited_process_env_for_workspace(target_root: &Path) -> HashMap<String, String> {
    if let Some(snapshot) = INHERITED_PROCESS_ENV.get() {
        return snapshot.clone();
    }
    let mut env_map: HashMap<String, String> = std::env::vars().collect();
    if let Ok(cwd) = std::env::current_dir()
        && !paths_match(&cwd, target_root)
    {
        let cwd_dotenv = parse_dotenv_file(&cwd.join(".env"));
        strip_exported_cwd_dotenv(&mut env_map, &cwd_dotenv);
    }
    env_map
}

/// Builds the isolated environment map for an external `--path <DIR>` workspace by starting from
/// `<DIR>/.env` and overlaying true inherited process environment variables (excluding host CWD's
/// exported `.env`).
pub(crate) fn merge_workspace_env(
    target_root: &Path,
    target_dotenv: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut merged = target_dotenv.clone();
    for (k, v) in inherited_process_env_for_workspace(target_root) {
        merged.insert(k, v);
    }
    merged
}

/// Compares two workspace paths after canonicalization, falling back to lexical equality when
/// either path does not yet exist on disk.
pub(crate) fn paths_match(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

/// Returns `true` when `target_root` matches either the booted Laravel app's `base_path` or the
/// resolved [`AppState::root()`].
pub(crate) async fn is_same_workspace(target_root: &Path) -> bool {
    let base_path = laravel::config().app.base_path.clone();
    if paths_match(target_root, &base_path) {
        return true;
    }
    laravel::resolve::<AppState>()
        .await
        .is_ok_and(|app_state| paths_match(target_root, app_state.root()))
}

/// Computes a deterministic, collision-resistant connection name scoped to `(prefix, root)`.
pub(crate) fn external_workspace_connection_name(prefix: &str, root: &Path) -> String {
    let canonical = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let hex = blake3::hash(canonical.to_string_lossy().as_bytes()).to_hex();
    format!("{prefix}_{}", &hex[..16])
}

/// Resolves a SQLite path or `sqlite:` URL strictly relative to `root` (never `cwd`),
/// returning a read/write `ConnectionConfig` only when the database file already exists on disk.
pub(crate) fn resolve_existing_sqlite_db_config(
    raw: &str,
    root: &Path,
) -> Option<DbConnectionConfig> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return None;
    }

    let path_str = if let Some(rest) = trimmed.strip_prefix("sqlite:") {
        if rest.contains(":memory:") || rest.contains("mode=memory") {
            return None;
        }
        let path_part = rest.split('?').next().unwrap_or("");
        path_part.strip_prefix("//").unwrap_or(path_part)
    } else {
        trimmed
    };

    if path_str.is_empty() || path_str == ":memory:" {
        return None;
    }

    let candidate = Path::new(path_str);
    let resolved = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    if !resolved.is_file() {
        return None;
    }
    let canonical = std::fs::canonicalize(&resolved).unwrap_or(resolved);
    let opts = SqliteOptions::new()
        .filename(canonical)
        .create_if_missing(false);
    Some(DbConnectionConfig::sqlite(opts))
}

/// Builds a [`DbConnectionConfig`] for an external `--path <DIR>` workspace by inspecting
/// `<root>/.env` and `<root>/storage/stoke.sqlite` without creating missing database files.
pub(crate) fn build_external_workspace_db_config(root: &Path) -> Option<DbConnectionConfig> {
    let dotenv = parse_dotenv_file(&root.join(".env"));
    let db_conn = dotenv
        .get("DB_CONNECTION")
        .map(String::as_str)
        .unwrap_or("sqlite");

    if let Some(url) = dotenv.get("DATABASE_URL").filter(|v| !v.is_empty()) {
        if url.starts_with("sqlite:") {
            return resolve_existing_sqlite_db_config(url, root);
        }
        return Some(DbConnectionConfig::new(url.clone()));
    }

    if db_conn != "sqlite" {
        return None;
    }

    let db_database = dotenv
        .get("DB_DATABASE")
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .unwrap_or("storage/stoke.sqlite");

    resolve_existing_sqlite_db_config(db_database, root)
}

/// Resolves `root`'s operational database once and probes each requested table set in
/// `table_sets` without creating stray SQLite files or tearing down an active pool.
///
/// Returns `Some((connection_opt, probe_results))` when at least one requested table set is
/// present, where:
/// - `connection_opt` is `None` for the application's default connection or `Some(conn_name)`
///   for a registered per-workspace named connection for `--path`.
/// - `probe_results[i]` is `true` iff every table in `table_sets[i]` exists on that connection.
///
/// Returns `None` (and removes any registered external connection so no pool leaks) when no
/// requested table set is present or the database cannot be opened.
pub(crate) async fn probe_workspace_sql_connection(
    root: &Path,
    conn_prefix: &str,
    table_sets: &[&[&str]],
) -> Option<(Option<String>, Vec<bool>)> {
    if table_sets.is_empty() {
        return None;
    }

    let base_path = laravel::config().app.base_path.clone();
    if is_same_workspace(root).await {
        let manager = db::manager();
        let default_name = manager.default_connection_name();
        let cfg = manager.configuration(&default_name).ok()?;
        if !connection_source_ready(&cfg.source, &base_path) {
            return None;
        }
        let conn = manager.connection(&default_name).ok()?;
        let mut results = Vec::with_capacity(table_sets.len());
        for &tables in table_sets {
            results.push(has_all_tables(&conn, tables).await);
        }
        return results.iter().any(|&ok| ok).then_some((None, results));
    }

    let conn_cfg = build_external_workspace_db_config(root)?;
    let conn_name = external_workspace_connection_name(conn_prefix, root);
    let manager = db::manager();
    manager.add_connection(conn_name.clone(), conn_cfg);
    let Ok(conn) = manager.connection(&conn_name) else {
        manager.remove_connection(&conn_name);
        return None;
    };

    let mut results = Vec::with_capacity(table_sets.len());
    for &tables in table_sets {
        results.push(has_all_tables(&conn, tables).await);
    }
    if results.iter().any(|&ok| ok) {
        Some((Some(conn_name), results))
    } else {
        manager.remove_connection(&conn_name);
        None
    }
}

pub(crate) async fn has_all_tables(conn: &db::Connection, tables: &[&str]) -> bool {
    for &table in tables {
        if !conn.schema().has_table(table).await.unwrap_or(false) {
            return false;
        }
    }
    true
}

/// RAII guard registering a temporary named connection on `db::manager()` and removing it
/// (retiring its pools) on drop so repeated `--path` invocations never accumulate pools.
pub(crate) struct ScopedDatabaseConnection {
    name: String,
}

impl ScopedDatabaseConnection {
    pub(crate) fn register(name: String, config: DbConnectionConfig) -> Self {
        db::manager().add_connection(name.clone(), config);
        Self { name }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for ScopedDatabaseConnection {
    fn drop(&mut self) {
        if Context::current().is_some() {
            db::manager().remove_connection(&self.name);
        }
    }
}

pub(crate) fn parse_dotenv_value(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(first) = trimmed.chars().next()
        && (first == '"' || first == '\'')
    {
        let rest = &trimmed[first.len_utf8()..];
        let mut out = String::with_capacity(rest.len());
        let mut chars = rest.chars();
        while let Some(ch) = chars.next() {
            if first == '"' && ch == '\\' {
                if let Some(escaped) = chars.next() {
                    match escaped {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '$' => out.push('$'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                continue;
            }
            if ch == first {
                return out;
            }
            out.push(ch);
        }
        return out;
    }

    // Strip inline `# ...` comments preceded by whitespace on unquoted values while preserving
    // `#` inside tokens like hex colors (`#1B1B1F`) or URL fragments.
    let mut prev_ws = false;
    for (idx, ch) in trimmed.char_indices() {
        if ch == '#' && prev_ws {
            return trimmed[..idx].trim_end().to_owned();
        }
        prev_ws = ch.is_whitespace();
    }
    trimmed.to_owned()
}

pub(crate) fn parse_dotenv_file(path: &Path) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Ok(contents) = std::fs::read_to_string(path) else {
        return map;
    };
    parse_dotenv_str(&contents, &mut map);
    map
}

fn parse_dotenv_str(contents: &str, map: &mut HashMap<String, String>) {
    let bytes = contents.as_bytes();
    let mut pos = 0usize;

    while pos < bytes.len() {
        // Skip leading whitespace and blank lines.
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        // Skip comment lines.
        if bytes[pos] == b'#' {
            while pos < bytes.len() && bytes[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }

        // Read key up to `=` or end of line.
        let line_start = pos;
        let mut eq_pos = None;
        while pos < bytes.len() && bytes[pos] != b'\n' {
            if bytes[pos] == b'=' && eq_pos.is_none() {
                eq_pos = Some(pos);
            }
            pos += 1;
        }
        let Some(eq) = eq_pos else {
            continue;
        };

        let raw_key = contents[line_start..eq].trim();
        let key = raw_key
            .strip_prefix("export ")
            .map(str::trim)
            .unwrap_or(raw_key);
        if key.is_empty() {
            continue;
        }

        // Scan value starting immediately after `=`; support literal multiline quoted values
        // (e.g. multiline double-quoted PEM keys) matching `dotenvy`.
        let mut val_start = eq + 1;
        while val_start < bytes.len() && matches!(bytes[val_start], b' ' | b'\t') {
            val_start += 1;
        }

        if val_start < bytes.len() && matches!(bytes[val_start], b'"' | b'\'') {
            let quote = bytes[val_start];
            let mut cursor = val_start + 1;
            let mut out = String::new();
            let rest = &contents[cursor..];
            let mut chars = rest.char_indices();
            let mut closed_at = None;

            while let Some((rel_idx, ch)) = chars.next() {
                if quote == b'"' && ch == '\\' {
                    if let Some((_, escaped)) = chars.next() {
                        match escaped {
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            '"' => out.push('"'),
                            '\\' => out.push('\\'),
                            '$' => out.push('$'),
                            other => {
                                out.push('\\');
                                out.push(other);
                            }
                        }
                    }
                    continue;
                }
                if ch as u32 == u32::from(quote) {
                    closed_at = Some(cursor + rel_idx + ch.len_utf8());
                    break;
                }
                if ch != '\r' {
                    out.push(ch);
                }
            }

            if let Some(after_quote) = closed_at {
                cursor = after_quote;
                while cursor < bytes.len() && bytes[cursor] != b'\n' {
                    cursor += 1;
                }
                pos = cursor;
            } else {
                pos = bytes.len();
            }
            map.insert(key.to_owned(), out);
        } else {
            let raw_val = contents[val_start..pos].trim_end_matches('\r');
            map.insert(key.to_owned(), parse_dotenv_value(raw_val));
        }
    }
}

pub(crate) fn resolve_workspace_signing_key_with_env(
    merged_env: &HashMap<String, String>,
) -> Arc<[u8]> {
    for key in ["STOKE_MEDIA_SIGNING_KEY", "APP_KEY"] {
        if let Some(val) = merged_env
            .get(key)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            return Arc::from(val.as_bytes());
        }
    }
    generate_ephemeral_signing_key()
}

pub(crate) fn resolve_workspace_asset_url_with_env(
    merged_env: &HashMap<String, String>,
) -> Option<String> {
    let raw = merged_env
        .get("ASSET_URL")
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())?;
    match stoke_templates::sanitize_asset_base_url(&raw) {
        Some(valid) => Some(valid),
        None => {
            tracing::warn!(
                target: "stoke::config",
                "ignoring invalid ASSET_URL (expected clean http:// or https:// base URL without credentials, query, fragment, or traversal)"
            );
            None
        }
    }
}

#[allow(dead_code)]
pub(crate) fn resolve_workspace_signing_key(dotenv: &HashMap<String, String>) -> Arc<[u8]> {
    for key in ["STOKE_MEDIA_SIGNING_KEY", "APP_KEY"] {
        if let Some(val) = std::env::var(key)
            .ok()
            .or_else(|| dotenv.get(key).cloned())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
        {
            return Arc::from(val.as_bytes());
        }
    }
    generate_ephemeral_signing_key()
}

#[allow(dead_code)]
pub(crate) fn resolve_workspace_asset_url(dotenv: &HashMap<String, String>) -> Option<String> {
    let raw = std::env::var("ASSET_URL")
        .ok()
        .or_else(|| dotenv.get("ASSET_URL").cloned())
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())?;
    match stoke_templates::sanitize_asset_base_url(&raw) {
        Some(valid) => Some(valid),
        None => {
            tracing::warn!(
                target: "stoke::config",
                "ignoring invalid ASSET_URL (expected clean http:// or https:// base URL without credentials, query, fragment, or traversal)"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_dotenv_value_unescapes_double_quoted_pem_newlines_only() {
        let double_quoted =
            r#""-----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END PRIVATE KEY-----\n""#;
        assert_eq!(
            parse_dotenv_value(double_quoted),
            "-----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END PRIVATE KEY-----\n"
        );

        let single_quoted = r#"'literal\nnot-newline'"#;
        assert_eq!(parse_dotenv_value(single_quoted), r"literal\nnot-newline");

        assert_eq!(parse_dotenv_value(r#""a\"b\\c\td\re\$f\x""#), "a\"b\\c\td\re$f\\x");
        assert_eq!(parse_dotenv_value("plain # inline comment"), "plain");
        assert_eq!(parse_dotenv_value("#1B1B1F"), "#1B1B1F");
    }

    #[test]
    fn parse_dotenv_file_preserves_multiline_double_quoted_pem_keys() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let env_path = dir.path().join(".env");
        std::fs::write(
            &env_path,
            "# Comment\n\
             STOKE_GIT_GITHUB_APP_PRIVATE_KEY=\"-----BEGIN PRIVATE KEY-----\n\
             MIIEowIBAAKCAQEAline1\n\
             MIIEowIBAAKCAQEAline2\n\
             -----END PRIVATE KEY-----\"\n\
             export STOKE_GIT_TOKEN=ghp_after_multiline # trailing note\n",
        )
        .expect("write .env");

        let parsed = parse_dotenv_file(&env_path);
        assert_eq!(
            parsed.get("STOKE_GIT_GITHUB_APP_PRIVATE_KEY").map(String::as_str),
            Some(
                "-----BEGIN PRIVATE KEY-----\nMIIEowIBAAKCAQEAline1\nMIIEowIBAAKCAQEAline2\n-----END PRIVATE KEY-----"
            )
        );
        assert_eq!(
            parsed.get("STOKE_GIT_TOKEN").map(String::as_str),
            Some("ghp_after_multiline")
        );
    }

    #[test]
    fn strip_exported_cwd_dotenv_prevents_host_bucket_leakage_while_keeping_explicit_overrides() {
        let mut simulated_std_env = HashMap::from([
            ("AWS_BUCKET".to_owned(), "prod-bucket".to_owned()),
            ("AWS_ACCESS_KEY_ID".to_owned(), "prod-key".to_owned()),
            ("STOKE_GIT_TOKEN".to_owned(), "explicit-shell-override".to_owned()),
        ]);
        let host_cwd_dotenv = HashMap::from([
            ("AWS_BUCKET".to_owned(), "prod-bucket".to_owned()),
            ("AWS_ACCESS_KEY_ID".to_owned(), "prod-key".to_owned()),
            ("STOKE_GIT_TOKEN".to_owned(), "prod-dotenv-token".to_owned()),
        ]);
        strip_exported_cwd_dotenv(&mut simulated_std_env, &host_cwd_dotenv);

        let target_dotenv = HashMap::from([
            ("AWS_BUCKET".to_owned(), "staging-bucket".to_owned()),
            ("AWS_ACCESS_KEY_ID".to_owned(), "staging-key".to_owned()),
            ("STOKE_GIT_TOKEN".to_owned(), "staging-dotenv-token".to_owned()),
        ]);
        let mut merged = target_dotenv;
        for (k, v) in simulated_std_env {
            merged.insert(k, v);
        }

        assert_eq!(merged.get("AWS_BUCKET").map(String::as_str), Some("staging-bucket"));
        assert_eq!(merged.get("AWS_ACCESS_KEY_ID").map(String::as_str), Some("staging-key"));
        assert_eq!(
            merged.get("STOKE_GIT_TOKEN").map(String::as_str),
            Some("explicit-shell-override")
        );
    }
}
