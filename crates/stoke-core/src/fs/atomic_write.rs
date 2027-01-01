//! Crash-safe atomic file writer using sibling temp files, `fsync`, and atomic rename.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Metadata returned after a successful atomic file write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtomicWriteResult {
    /// Destination path that was written.
    pub path: PathBuf,
    /// Lowercase hexadecimal BLAKE3 digest of the written bytes.
    pub content_hash: String,
    /// Total number of bytes written.
    pub bytes_written: usize,
}

/// Errors that can occur during an atomic file write.
#[derive(Debug, thiserror::Error)]
pub enum AtomicWriteError {
    /// Destination path has no valid file name or parent directory.
    #[error("destination path has no parent directory or file name: {path:?}")]
    MissingParent {
        /// The invalid destination path.
        path: PathBuf,
    },

    /// Failed to create missing parent directories.
    #[error("failed to create parent directory {path:?}: {source}")]
    CreateDir {
        /// Parent directory path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to create the sibling temporary file.
    #[error("failed to create temporary file {path:?}: {source}")]
    TempFileCreate {
        /// Sibling temporary file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed while writing payload bytes to the temporary file.
    #[error("failed to write temporary file {path:?}: {source}")]
    Write {
        /// Sibling temporary file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to apply file permissions on the temporary file.
    #[error("failed to set permissions on temporary file {path:?}: {source}")]
    Permissions {
        /// Sibling temporary file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to `fsync` the temporary file before renaming.
    #[error("failed to sync temporary file {path:?}: {source}")]
    Sync {
        /// Sibling temporary file path.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// Failed to atomically rename the temporary file over the destination path.
    #[error("failed to rename temporary file {from:?} to {to:?}: {source}")]
    Rename {
        /// Sibling temporary file path.
        from: PathBuf,
        /// Final destination path.
        to: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// RAII cleanup guard ensuring sibling `.tmp.<ulid>` files are removed on any failure.
struct TempFileGuard {
    path: PathBuf,
    active: bool,
}

impl TempFileGuard {
    fn new_inactive(path: PathBuf) -> Self {
        Self {
            path,
            active: false,
        }
    }

    fn activate(&mut self) {
        self.active = true;
    }

    fn defuse(&mut self) {
        self.active = false;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Atomically writes UTF-8 text to `path` via sibling temp file + atomic rename, skipping
/// per-file `fsync` calls.
///
/// **Only** intended for regenerable build outputs (such as `stoke build --static` export trees)
/// where a failed run can simply be re-executed; CMS content, blueprints, and configuration must
/// always use [`atomic_write_string`].
pub fn atomic_write_string_unsynced(
    path: &Path,
    contents: &str,
) -> Result<AtomicWriteResult, AtomicWriteError> {
    atomic_write_bytes_unsynced(path, contents.as_bytes())
}

/// Atomically writes raw bytes to `path` via a unique sibling `.tmp.<ulid>` file and atomic
/// rename without per-file or parent-directory `fsync` barriers.
///
/// **Only** intended for regenerable build outputs (such as `stoke build --static`). CMS content,
/// blueprints, and configuration must always use [`atomic_write_bytes`].
pub fn atomic_write_bytes_unsynced(
    path: &Path,
    bytes: &[u8],
) -> Result<AtomicWriteResult, AtomicWriteError> {
    atomic_write_inner(path, bytes, false, false, |file, data| file.write_all(data))
}

/// Atomically writes UTF-8 text to `path`, creating parent directories as needed.
pub fn atomic_write_string(path: &Path, contents: &str) -> Result<AtomicWriteResult, AtomicWriteError> {
    atomic_write_bytes(path, contents.as_bytes())
}

/// Atomically writes UTF-8 text to `path` with owner-only (`0o600`) permissions on Unix,
/// suitable for local secret files such as `.env`.
pub fn atomic_write_string_private(
    path: &Path,
    contents: &str,
) -> Result<AtomicWriteResult, AtomicWriteError> {
    atomic_write_inner(path, contents.as_bytes(), true, true, |file, data| {
        file.write_all(data)
    })
}

/// Atomically writes raw bytes to `path` via a unique sibling `.tmp.<ulid>` file,
/// `fsync`, atomic rename, and best-effort parent directory `fsync` on Unix.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<AtomicWriteResult, AtomicWriteError> {
    atomic_write_inner(path, bytes, false, true, |file, data| file.write_all(data))
}

/// Atomically writes raw bytes to `path` with owner-only (`0o600`) permissions on Unix,
/// suitable for private visitor uploads and exported PII files.
pub fn atomic_write_bytes_private(
    path: &Path,
    bytes: &[u8],
) -> Result<AtomicWriteResult, AtomicWriteError> {
    atomic_write_inner(path, bytes, true, true, |file, data| file.write_all(data))
}

#[cfg(unix)]
fn apply_target_permissions(
    file: &File,
    target_path: &Path,
    tmp_path: &Path,
    private_mode: bool,
) -> Result<(), AtomicWriteError> {
    use std::os::unix::fs::PermissionsExt;

    let permissions = if private_mode {
        std::fs::Permissions::from_mode(0o600)
    } else {
        match std::fs::metadata(target_path) {
            Ok(meta) if meta.is_file() => meta.permissions(),
            Ok(_) => std::fs::Permissions::from_mode(0o644),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::Permissions::from_mode(0o644)
            }
            Err(source) => {
                return Err(AtomicWriteError::Permissions {
                    path: target_path.to_path_buf(),
                    source,
                });
            }
        }
    };

    file.set_permissions(permissions)
        .map_err(|source| AtomicWriteError::Permissions {
            path: tmp_path.to_path_buf(),
            source,
        })
}

fn atomic_write_inner<F>(
    path: &Path,
    bytes: &[u8],
    private_mode: bool,
    durable_sync: bool,
    write_fn: F,
) -> Result<AtomicWriteResult, AtomicWriteError>
where
    F: FnOnce(&mut File, &[u8]) -> std::io::Result<()>,
{
    if path.file_name().is_none() {
        return Err(AtomicWriteError::MissingParent {
            path: path.to_path_buf(),
        });
    }

    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        Some(_) => Path::new("."),
        None => {
            return Err(AtomicWriteError::MissingParent {
                path: path.to_path_buf(),
            });
        }
    };

    std::fs::create_dir_all(parent).map_err(|source| AtomicWriteError::CreateDir {
        path: parent.to_path_buf(),
        source,
    })?;

    let tmp_name = format!(".tmp.{}", ulid::Ulid::generate());
    let tmp_path = parent.join(tmp_name);

    // Declare guard before opening `File` and close `File` in an inner scope so
    // the handle is always closed before `remove_file` runs on any failure.
    let mut guard = TempFileGuard::new_inactive(tmp_path.clone());

    {
        let mut open_opts = OpenOptions::new();
        open_opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            open_opts.mode(0o600);
        }

        let mut file = open_opts
            .open(&tmp_path)
            .map_err(|source| AtomicWriteError::TempFileCreate {
                path: tmp_path.clone(),
                source,
            })?;
        guard.activate();

        write_fn(&mut file, bytes).map_err(|source| AtomicWriteError::Write {
            path: tmp_path.clone(),
            source,
        })?;

        #[cfg(unix)]
        apply_target_permissions(&file, path, &tmp_path, private_mode)?;

        if durable_sync {
            file.sync_all().map_err(|source| AtomicWriteError::Sync {
                path: tmp_path.clone(),
                source,
            })?;
        }
    }

    std::fs::rename(&tmp_path, path).map_err(|source| AtomicWriteError::Rename {
        from: tmp_path.clone(),
        to: path.to_path_buf(),
        source,
    })?;

    guard.defuse();

    // Best-effort parent directory fsync for crash durability on Unix filesystems.
    #[cfg(unix)]
    if durable_sync {
        let _ = File::open(parent).and_then(|dir| dir.sync_all());
    }

    let content_hash = blake3::hash(bytes).to_hex().to_string();

    Ok(AtomicWriteResult {
        path: path.to_path_buf(),
        content_hash,
        bytes_written: bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn list_tmp_files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|entry| {
                let name = entry.ok()?.file_name().to_string_lossy().into_owned();
                name.starts_with(".tmp.").then_some(name)
            })
            .collect()
    }

    #[test]
    fn writes_file_creates_parents_computes_blake3_and_leaves_no_tmp_files() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("collections/articles/hello.md");
        let payload = "---\ntitle: Hello\n---\n\nBody text.\n";

        let res = atomic_write_string(&target, payload).unwrap();

        assert_eq!(res.path, target);
        assert_eq!(res.bytes_written, payload.len());
        assert_eq!(
            res.content_hash,
            blake3::hash(payload.as_bytes()).to_hex().to_string()
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), payload);
        assert!(list_tmp_files(target.parent().unwrap()).is_empty());
    }

    #[test]
    fn atomic_overwrite_replaces_existing_file_cleanly() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("entry.md");

        atomic_write_string(&target, "original content").unwrap();
        let res = atomic_write_bytes(&target, b"updated content").unwrap();

        assert_eq!(fs::read(&target).unwrap(), b"updated content");
        assert_eq!(res.bytes_written, b"updated content".len());
        assert_eq!(
            res.content_hash,
            blake3::hash(b"updated content").to_hex().to_string()
        );
        assert!(list_tmp_files(dir.path()).is_empty());
    }

    #[test]
    fn simulated_write_failure_preserves_old_content_and_cleans_up_temp_file() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("entry.md");
        atomic_write_string(&target, "stable previous content").unwrap();

        let err = atomic_write_inner(
            &target,
            b"partial corrupted bytes",
            false,
            true,
            |file, data| {
            // Write a partial prefix, then simulate an I/O failure before sync/rename.
            file.write_all(&data[..7])?;
            Err(std::io::Error::other("simulated disk full"))
        })
        .unwrap_err();

        assert!(matches!(err, AtomicWriteError::Write { .. }));
        assert_eq!(
            fs::read_to_string(&target).unwrap(),
            "stable previous content"
        );
        assert!(list_tmp_files(dir.path()).is_empty());
    }

    #[test]
    fn rename_failure_cleans_up_temp_file() {
        let dir = TempDir::new().unwrap();
        // Attempting to atomically replace an existing non-empty directory fails on rename.
        let blocking_dir = dir.path().join("blocking_dir");
        fs::create_dir(&blocking_dir).unwrap();
        fs::write(blocking_dir.join("keep.txt"), "keep").unwrap();

        let err = atomic_write_string(&blocking_dir, "cannot replace dir").unwrap_err();
        assert!(matches!(err, AtomicWriteError::Rename { .. }));
        assert!(blocking_dir.is_dir());
        assert!(list_tmp_files(dir.path()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_existing_unix_permissions_and_uses_secure_temp_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let target = dir.path().join("entry.md");

        // Brand-new file gets 0o644 after rename, while temp file was created as 0o600.
        let mut observed_tmp_mode = None;
        atomic_write_inner(&target, b"initial", false, true, |file, data| {
            observed_tmp_mode = Some(file.metadata()?.permissions().mode() & 0o777);
            file.write_all(data)
        })
        .unwrap();
        assert_eq!(observed_tmp_mode, Some(0o600));
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o644
        );

        // Overwriting a 0o600 file preserves 0o600 instead of widening permissions.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        atomic_write_string(&target, "restricted update").unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "restricted update");

        // Overwriting a 0o640 file preserves 0o640.
        fs::set_permissions(&target, fs::Permissions::from_mode(0o640)).unwrap();
        atomic_write_bytes(&target, b"group readable").unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o640
        );

        // Private writes create new secret files with 0o600 permissions.
        let secret = dir.path().join(".env");
        atomic_write_string_private(&secret, "APP_KEY=secret\n").unwrap();
        assert_eq!(
            fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
