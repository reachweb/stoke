//! Pre-migration online SQLite backup helper (`VACUUM INTO`) for `stoke upgrade`.
//!
//! Creates a consistent, self-contained single-file SQLite snapshot inside
//! `<workspace>/storage/backups/` (works safely on WAL-mode databases without copying `-wal`/`-shm`
//! sidecars) and restricts file permissions to owner-only (`0o600`) on Unix.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::Utc;
use rusqlite::{Connection as SqliteConnection, OpenFlags};
use serde::{Deserialize, Serialize};
use stoke_core::fs::SafePath;

/// Outcome status of the pre-migration database backup step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupStatus {
    /// Consistent SQLite backup was created on disk.
    Created,
    /// Dry-run mode: a SQLite backup would be created before migrating.
    WouldCreate,
    /// Backup was not needed or skipped (`--no-backup`, no pending migrations, Postgres, `:memory:`, or missing DB).
    Skipped,
}

/// Structured summary of the pre-migration backup step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupReport {
    /// Outcome status.
    pub status: BackupStatus,
    /// Workspace-relative or absolute path to the backup file (when created or planned).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Size of the written backup file in bytes (when created).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// Human-readable reason when skipped or advisory note (e.g., PostgreSQL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl BackupReport {
    /// Convenience constructor for a skipped backup with explanation.
    #[must_use]
    pub fn skipped(reason: impl Into<String>) -> Self {
        Self {
            status: BackupStatus::Skipped,
            path: None,
            bytes: None,
            reason: Some(reason.into()),
        }
    }
}

/// Computes a unique, collision-free relative backup path under `storage/backups/`.
pub fn plan_sqlite_backup_rel_path(_workspace_root: &Path, target_version: &str) -> String {
    let ts = Utc::now().format("%Y%m%dT%H%M%SZ");
    let clean_ver: String = target_version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ulid_full = ulid::Ulid::generate().to_string();
    let suffix = ulid_full
        .get(ulid_full.len().saturating_sub(8)..)
        .unwrap_or(&ulid_full)
        .to_ascii_lowercase();
    format!("storage/backups/stoke-pre-upgrade-{ts}-{suffix}-v{clean_ver}.sqlite")
}

/// Creates a consistent online SQLite backup of `source_db` inside `<workspace_root>/storage/backups/`
/// via SQLite's `VACUUM INTO ?1` statement and sets `0o600` Unix permissions on the resulting file.
pub async fn create_sqlite_backup(
    workspace_root: &Path,
    source_db: &Path,
    target_version: &str,
) -> Result<BackupReport, String> {
    let rel_path = plan_sqlite_backup_rel_path(workspace_root, target_version);
    let backups_dir_safe = SafePath::resolve(workspace_root, "storage/backups")
        .map_err(|err| format!("unsafe backup directory path: {err}"))?;
    let dest_safe = SafePath::resolve(workspace_root, &rel_path)
        .map_err(|err| format!("unsafe backup file path: {err}"))?;

    let backups_dir = backups_dir_safe.as_path().to_path_buf();
    let dest_path = dest_safe.as_path().to_path_buf();
    let src_path = source_db.to_path_buf();
    let rel_for_report = rel_path.clone();

    let bytes = tokio::task::spawn_blocking(move || {
        create_sqlite_backup_sync(&src_path, &backups_dir, &dest_path)
    })
    .await
    .map_err(|err| format!("SQLite backup task failed: {err}"))??;

    Ok(BackupReport {
        status: BackupStatus::Created,
        path: Some(rel_for_report),
        bytes: Some(bytes),
        reason: None,
    })
}

fn create_sqlite_backup_sync(
    source_db: &Path,
    backups_dir: &Path,
    dest_path: &Path,
) -> Result<u64, String> {
    if !source_db.is_file() {
        return Err(format!(
            "SQLite database '{}' does not exist",
            source_db.display()
        ));
    }
    fs::create_dir_all(backups_dir).map_err(|err| {
        format!(
            "failed to create backup directory '{}': {err}",
            backups_dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(backups_dir, fs::Permissions::from_mode(0o700)).map_err(|err| {
            format!(
                "failed to set private 0700 permissions on backup directory '{}': {err}",
                backups_dir.display()
            )
        })?;
    }

    // Stage `VACUUM INTO` inside an atomic 0700 temporary directory so the snapshot is never
    // exposed with default umask permissions while SQLite writes it, and is cleaned up
    // automatically on any error.
    let staging_dir = tempfile::Builder::new()
        .prefix(".stoke-backup-")
        .tempdir_in(backups_dir)
        .map_err(|err| {
            format!(
                "failed to create private staging directory in '{}': {err}",
                backups_dir.display()
            )
        })?;
    let staged_snapshot = staging_dir.path().join("snapshot.sqlite");
    let staged_str = staged_snapshot.to_str().ok_or_else(|| {
        format!(
            "backup staging path '{}' is not valid UTF-8 for SQLite VACUUM INTO",
            staged_snapshot.display()
        )
    })?;

    // Open read-write (without CREATE) so WAL-mode databases can safely attach their shared
    // memory index (-shm) and take a consistent snapshot via `VACUUM INTO`.
    let conn = SqliteConnection::open_with_flags(source_db, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|err| {
            format!(
                "failed to open SQLite database '{}' for backup: {err}",
                source_db.display()
            )
        })?;
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|err| format!("failed to configure SQLite backup busy timeout: {err}"))?;
    conn.execute("VACUUM INTO ?1", [staged_str]).map_err(|err| {
        format!(
            "failed to create SQLite backup at '{}': {err}",
            dest_path.display()
        )
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&staged_snapshot, fs::Permissions::from_mode(0o600)).map_err(|err| {
            format!(
                "failed to set private permissions on SQLite backup '{}': {err}",
                dest_path.display()
            )
        })?;
    }

    if let Ok(file) = fs::File::open(&staged_snapshot) {
        let _ = file.sync_all();
    }

    // Atomically publish without clobbering any pre-existing file (`hard_link` returns
    // `AlreadyExists` atomically; fall back to `rename` only on filesystems without hard links).
    match fs::hard_link(&staged_snapshot, dest_path) {
        Ok(()) => {}
        Err(err)
            if matches!(
                err.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            fs::rename(&staged_snapshot, dest_path).map_err(|rename_err| {
                format!(
                    "failed to move SQLite backup into '{}': {rename_err}",
                    dest_path.display()
                )
            })?;
        }
        Err(err) => {
            return Err(format!(
                "failed to publish SQLite backup at '{}': {err}",
                dest_path.display()
            ));
        }
    }

    let meta = fs::metadata(dest_path).map_err(|err| {
        format!(
            "failed to stat SQLite backup '{}': {err}",
            dest_path.display()
        )
    })?;
    Ok(meta.len())
}

/// Resolves a SQLite file path from a raw `sqlite:` URL or filesystem path relative to `root`.
/// Returns `None` for `:memory:` or non-SQLite URLs.
#[must_use]
pub fn resolve_sqlite_file_path(raw: &str, root: &Path) -> Option<PathBuf> {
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
    } else if trimmed.contains("://") {
        // Non-sqlite URI scheme (postgres://, mysql://, etc.).
        return None;
    } else {
        trimmed
    };

    if path_str.is_empty() || path_str == ":memory:" {
        return None;
    }

    let candidate = Path::new(path_str);
    if candidate.is_absolute() {
        Some(candidate.to_path_buf())
    } else {
        Some(root.join(candidate))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn create_sqlite_backup_produces_consistent_wal_snapshot_with_private_permissions() {
        let dir = TempDir::new().expect("temp dir");
        let db_path = dir.path().join("storage/stoke.sqlite");
        fs::create_dir_all(db_path.parent().unwrap()).unwrap();

        {
            let conn = SqliteConnection::open(&db_path).expect("open sqlite");
            conn.pragma_update(None, "journal_mode", "WAL")
                .expect("wal mode");
            conn.execute_batch(
                "CREATE TABLE demo (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
                 INSERT INTO demo (name) VALUES ('before-upgrade');",
            )
            .expect("seed db");
        }

        let report = create_sqlite_backup(dir.path(), &db_path, "0.3.0")
            .await
            .expect("backup succeeds");
        assert_eq!(report.status, BackupStatus::Created);
        let rel = report.path.expect("backup path");
        assert!(rel.starts_with("storage/backups/stoke-pre-upgrade-"));
        assert!(rel.ends_with("-v0.3.0.sqlite"));
        assert!(report.bytes.unwrap_or(0) > 0);

        let abs = dir.path().join(&rel);
        assert!(abs.is_file());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let dir_mode = fs::metadata(dir.path().join("storage/backups"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700, "backup directory must be owner-only 0700");
            let mode = fs::metadata(&abs).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "SQLite backup must be owner-only 0600");
        }

        // No temporary staging directory may remain behind, and a second immediate backup in the
        // same second must get a distinct filename without colliding.
        let second = create_sqlite_backup(dir.path(), &db_path, "0.3.0")
            .await
            .expect("second immediate backup succeeds");
        assert_ne!(second.path.as_deref(), Some(rel.as_str()));
        let entries: Vec<String> = fs::read_dir(dir.path().join("storage/backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries.len(), 2, "expected 2 backups and 0 temp dirs: {entries:?}");
        assert!(entries.iter().all(|name| !name.starts_with(".stoke-backup-")));

        // Verify the backed-up SQLite database opens cleanly and preserves all rows.
        let verify = SqliteConnection::open(&abs).expect("open backup");
        let name: String = verify
            .query_row("SELECT name FROM demo LIMIT 1", [], |row| row.get(0))
            .expect("read row");
        assert_eq!(name, "before-upgrade");
    }

    #[test]
    fn resolve_sqlite_file_path_handles_relative_absolute_urls_and_memory() {
        let root = Path::new("/srv/site");
        assert_eq!(
            resolve_sqlite_file_path("storage/stoke.sqlite", root),
            Some(PathBuf::from("/srv/site/storage/stoke.sqlite"))
        );
        assert_eq!(
            resolve_sqlite_file_path("sqlite:///var/lib/stoke.sqlite?mode=rwc", root),
            Some(PathBuf::from("/var/lib/stoke.sqlite"))
        );
        assert_eq!(
            resolve_sqlite_file_path("sqlite::memory:", root),
            None
        );
        assert_eq!(
            resolve_sqlite_file_path("postgres://user:pass@localhost/stoke", root),
            None
        );
    }
}
