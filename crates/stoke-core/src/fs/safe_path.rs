//! Sandbox path resolution preventing directory traversal and symlink escapes.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

/// Maximum symlink resolution depth while tracing dangling symlink chains.
const MAX_SYMLINK_HOPS: usize = 40;

/// Errors returned when validating or resolving a path inside a sandbox root.
#[derive(Debug, thiserror::Error)]
pub enum SafePathError {
    /// The supplied relative path was empty (or normalized to empty).
    #[error("path must not be empty")]
    EmptyPath,

    /// The supplied path contained a NUL byte (`\0`).
    #[error("path must not contain null bytes")]
    NullByte,

    /// The supplied path contained a backslash or Windows drive/UNC prefix.
    #[error("path contains disallowed separator or drive prefix: {path:?}")]
    InvalidSeparatorOrPrefix {
        /// The offending raw path string.
        path: String,
    },

    /// The supplied path was absolute rather than relative to the sandbox root.
    #[error("path must be relative to sandbox root: {path:?}")]
    AbsolutePath {
        /// The offending raw path string.
        path: String,
    },

    /// The supplied path attempted parent directory traversal (`..`).
    #[error("path traversal outside sandbox root is forbidden: {path:?}")]
    PathTraversal {
        /// The offending raw path string.
        path: String,
    },

    /// The sandbox root could not be canonicalized.
    #[error("failed to resolve sandbox root {root:?}: {source}")]
    InvalidRoot {
        /// The provided sandbox root path.
        root: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// The sandbox root exists but is not a directory.
    #[error("sandbox root is not a directory: {root:?}")]
    RootNotDirectory {
        /// Canonical path of the non-directory root.
        root: PathBuf,
    },

    /// A symlink (existing or dangling) resolved to a location outside the sandbox root.
    #[error("symlink at {path:?} escapes sandbox root (resolved to {target:?})")]
    SymlinkEscape {
        /// Path of the symlink inside the sandbox.
        path: PathBuf,
        /// Target path outside the sandbox root.
        target: PathBuf,
    },

    /// Symlink resolution exceeded the maximum hop depth (possible cycle).
    #[error("symlink loop detected while resolving {path:?}")]
    SymlinkLoop {
        /// Path where the symlink loop was encountered.
        path: PathBuf,
    },

    /// An unexpected filesystem I/O error occurred while inspecting path components.
    #[error("filesystem error inspecting {path:?}: {source}")]
    Io {
        /// Path being inspected when the error occurred.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },
}

/// A validated filesystem path guaranteed to resolve inside a canonical sandbox root.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SafePath {
    resolved: PathBuf,
    relative: PathBuf,
}

impl SafePath {
    /// Resolves `untrusted_rel_path` strictly inside `root`.
    ///
    /// Handles both existing paths and not-yet-created target paths by canonicalizing
    /// `root` (which must exist and be a directory), validating every component of the
    /// untrusted input, and walking existing ancestors/symlinks to guarantee that no
    /// component (including existing or dangling symlinks) escapes `root`.
    pub fn resolve(root: &Path, untrusted_rel_path: &str) -> Result<Self, SafePathError> {
        let normalized_components = validate_and_normalize_rel(untrusted_rel_path)?;

        let canonical_root =
            std::fs::canonicalize(root).map_err(|source| SafePathError::InvalidRoot {
                root: root.to_path_buf(),
                source,
            })?;

        if !canonical_root.is_dir() {
            return Err(SafePathError::RootNotDirectory {
                root: canonical_root,
            });
        }

        let mut current = canonical_root.clone();
        for segment in normalized_components {
            let candidate = current.join(segment);

            match std::fs::symlink_metadata(&candidate) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        let resolved = resolve_symlink(&candidate)?;
                        if !resolved.starts_with(&canonical_root) {
                            return Err(SafePathError::SymlinkEscape {
                                path: candidate,
                                target: resolved,
                            });
                        }
                        current = resolved;
                    } else {
                        let resolved = std::fs::canonicalize(&candidate).map_err(|source| {
                            SafePathError::Io {
                                path: candidate.clone(),
                                source,
                            }
                        })?;
                        if !resolved.starts_with(&canonical_root) {
                            return Err(SafePathError::SymlinkEscape {
                                path: candidate,
                                target: resolved,
                            });
                        }
                        current = resolved;
                    }
                }
                Err(err) if err.kind() == ErrorKind::NotFound => {
                    // `current` is already verified inside `canonical_root` and `segment`
                    // is a validated `Component::Normal` segment.
                    current = candidate;
                }
                Err(source) => {
                    return Err(SafePathError::Io {
                        path: candidate,
                        source,
                    });
                }
            }
        }

        let relative = current
            .strip_prefix(&canonical_root)
            .map(Path::to_path_buf)
            .map_err(|_| SafePathError::SymlinkEscape {
                path: current.clone(),
                target: current.clone(),
            })?;

        Ok(Self {
            resolved: current,
            relative,
        })
    }

    /// Returns the full resolved filesystem path inside the sandbox root.
    #[must_use]
    pub fn as_path(&self) -> &Path {
        &self.resolved
    }

    /// Returns the normalized path relative to the canonical sandbox root.
    #[must_use]
    pub fn relative(&self) -> &Path {
        &self.relative
    }

    /// Consumes the `SafePath` and returns the full resolved `PathBuf`.
    #[must_use]
    pub fn into_path_buf(self) -> PathBuf {
        self.resolved
    }
}

impl AsRef<Path> for SafePath {
    fn as_ref(&self) -> &Path {
        self.as_path()
    }
}

fn validate_and_normalize_rel(raw: &str) -> Result<Vec<&OsStr>, SafePathError> {
    if raw.is_empty() {
        return Err(SafePathError::EmptyPath);
    }

    if raw.contains('\0') {
        return Err(SafePathError::NullByte);
    }

    if raw.contains('\\') || has_windows_drive_prefix(raw) {
        return Err(SafePathError::InvalidSeparatorOrPrefix {
            path: raw.to_owned(),
        });
    }

    if raw.starts_with('/') || Path::new(raw).is_absolute() {
        return Err(SafePathError::AbsolutePath {
            path: raw.to_owned(),
        });
    }

    let mut normalized = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::Normal(seg) => normalized.push(seg),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(SafePathError::PathTraversal {
                    path: raw.to_owned(),
                });
            }
            Component::RootDir => {
                return Err(SafePathError::AbsolutePath {
                    path: raw.to_owned(),
                });
            }
            Component::Prefix(_) => {
                return Err(SafePathError::InvalidSeparatorOrPrefix {
                    path: raw.to_owned(),
                });
            }
        }
    }

    if normalized.is_empty() {
        return Err(SafePathError::EmptyPath);
    }

    Ok(normalized)
}

fn has_windows_drive_prefix(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn resolve_symlink(link_path: &Path) -> Result<PathBuf, SafePathError> {
    match std::fs::canonicalize(link_path) {
        Ok(resolved) => Ok(resolved),
        Err(err) if err.kind() == ErrorKind::NotFound => {
            resolve_dangling_symlink(link_path, MAX_SYMLINK_HOPS)
        }
        Err(source) => Err(SafePathError::Io {
            path: link_path.to_path_buf(),
            source,
        }),
    }
}

fn resolve_dangling_symlink(
    link_path: &Path,
    remaining_hops: usize,
) -> Result<PathBuf, SafePathError> {
    if remaining_hops == 0 {
        return Err(SafePathError::SymlinkLoop {
            path: link_path.to_path_buf(),
        });
    }

    let target = std::fs::read_link(link_path).map_err(|source| SafePathError::Io {
        path: link_path.to_path_buf(),
        source,
    })?;

    let joined = if target.is_absolute() {
        target
    } else {
        link_path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .join(target)
    };

    let mut resolved = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(seg) => {
                resolved.push(seg);
                match std::fs::symlink_metadata(&resolved) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        resolved = match std::fs::canonicalize(&resolved) {
                            Ok(canon) => canon,
                            Err(err) if err.kind() == ErrorKind::NotFound => {
                                resolve_dangling_symlink(&resolved, remaining_hops - 1)?
                            }
                            Err(source) => {
                                return Err(SafePathError::Io {
                                    path: resolved,
                                    source,
                                });
                            }
                        };
                    }
                    Ok(_) => {
                        resolved =
                            std::fs::canonicalize(&resolved).map_err(|source| {
                                SafePathError::Io {
                                    path: resolved.clone(),
                                    source,
                                }
                            })?;
                    }
                    Err(err) if err.kind() == ErrorKind::NotFound => {}
                    Err(source) => {
                        return Err(SafePathError::Io {
                            path: resolved,
                            source,
                        });
                    }
                }
            }
        }
    }

    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn rejects_empty_and_curdir_only_paths() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            SafePath::resolve(dir.path(), ""),
            Err(SafePathError::EmptyPath)
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), "."),
            Err(SafePathError::EmptyPath)
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), "./."),
            Err(SafePathError::EmptyPath)
        ));
    }

    #[test]
    fn rejects_null_bytes() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            SafePath::resolve(dir.path(), "articles/hello\0.md"),
            Err(SafePathError::NullByte)
        ));
    }

    #[test]
    fn rejects_traversal_sequences() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            SafePath::resolve(dir.path(), "../secret.txt"),
            Err(SafePathError::PathTraversal { .. })
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), "a/../../b"),
            Err(SafePathError::PathTraversal { .. })
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), "collections/articles/../other.md"),
            Err(SafePathError::PathTraversal { .. })
        ));
    }

    #[test]
    fn rejects_absolute_and_windows_paths() {
        let dir = TempDir::new().unwrap();
        assert!(matches!(
            SafePath::resolve(dir.path(), "/etc/passwd"),
            Err(SafePathError::AbsolutePath { .. })
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), r"C:\Windows\System32"),
            Err(SafePathError::InvalidSeparatorOrPrefix { .. })
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), "C:/Windows/System32"),
            Err(SafePathError::InvalidSeparatorOrPrefix { .. })
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), r"\\server\share\file.md"),
            Err(SafePathError::InvalidSeparatorOrPrefix { .. })
        ));
        assert!(matches!(
            SafePath::resolve(dir.path(), r"collections\articles\hello.md"),
            Err(SafePathError::InvalidSeparatorOrPrefix { .. })
        ));
    }

    #[test]
    fn rejects_missing_or_non_directory_root() {
        let dir = TempDir::new().unwrap();
        let missing_root = dir.path().join("does-not-exist");
        assert!(matches!(
            SafePath::resolve(&missing_root, "hello.md"),
            Err(SafePathError::InvalidRoot { .. })
        ));

        let file_root = dir.path().join("not-a-dir.txt");
        fs::write(&file_root, "hi").unwrap();
        assert!(matches!(
            SafePath::resolve(&file_root, "hello.md"),
            Err(SafePathError::RootNotDirectory { .. })
        ));
    }

    #[test]
    fn resolves_existing_and_new_nested_files_with_curdir_stripped() {
        let dir = TempDir::new().unwrap();
        let existing_dir = dir.path().join("collections/articles");
        fs::create_dir_all(&existing_dir).unwrap();
        let existing_file = existing_dir.join("existing.md");
        fs::write(&existing_file, "# Existing").unwrap();

        let canonical_root = fs::canonicalize(dir.path()).unwrap();

        // Existing file with `./` segments normalized.
        let resolved_existing =
            SafePath::resolve(dir.path(), "./collections/./articles/existing.md").unwrap();
        assert_eq!(
            resolved_existing.relative(),
            Path::new("collections/articles/existing.md")
        );
        assert_eq!(
            resolved_existing.as_path(),
            canonical_root.join("collections/articles/existing.md")
        );

        // Brand-new nested file whose parent directories do not exist yet.
        let resolved_new =
            SafePath::resolve(dir.path(), "./collections/pages/sub/./hello.md").unwrap();
        assert_eq!(
            resolved_new.relative(),
            Path::new("collections/pages/sub/hello.md")
        );
        assert_eq!(
            resolved_new.clone().into_path_buf(),
            canonical_root.join("collections/pages/sub/hello.md")
        );
    }

    #[cfg(unix)]
    #[test]
    fn handles_in_root_and_escaping_symlinks() {
        use std::os::unix::fs::symlink;

        let sandbox = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();

        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, "top secret").unwrap();

        // 1. Direct symlink escaping outside root (target exists).
        let escape_link = sandbox.path().join("escape.md");
        symlink(&outside_file, &escape_link).unwrap();
        assert!(matches!(
            SafePath::resolve(sandbox.path(), "escape.md"),
            Err(SafePathError::SymlinkEscape { .. })
        ));

        // 2. Dangling symlink escaping outside root (target does not exist).
        let dangling_outside = outside.path().join("future_secret.md");
        let dangling_link = sandbox.path().join("dangling.md");
        symlink(&dangling_outside, &dangling_link).unwrap();
        assert!(matches!(
            SafePath::resolve(sandbox.path(), "dangling.md"),
            Err(SafePathError::SymlinkEscape { .. })
        ));

        // 3. Nested symlink inside root pointing to an outside directory.
        let nested_dir = sandbox.path().join("collections/articles");
        fs::create_dir_all(&nested_dir).unwrap();
        let nested_escape_dir = nested_dir.join("out");
        symlink(outside.path(), &nested_escape_dir).unwrap();
        assert!(matches!(
            SafePath::resolve(sandbox.path(), "collections/articles/out/new_entry.md"),
            Err(SafePathError::SymlinkEscape { .. })
        ));

        // 4. Dangling relative symlink escaping outside root.
        let rel_dangling = nested_dir.join("rel_dangling.md");
        symlink("../../../../outside_nonexistent.md", &rel_dangling).unwrap();
        assert!(matches!(
            SafePath::resolve(sandbox.path(), "collections/articles/rel_dangling.md"),
            Err(SafePathError::SymlinkEscape { .. })
        ));

        // 5. Valid in-root symlink resolves safely.
        let real_target = nested_dir.join("real.md");
        fs::write(&real_target, "# Real").unwrap();
        let in_root_link = sandbox.path().join("latest.md");
        symlink(&real_target, &in_root_link).unwrap();

        let canonical_root = fs::canonicalize(sandbox.path()).unwrap();
        let safe = SafePath::resolve(sandbox.path(), "latest.md").unwrap();
        assert_eq!(
            safe.as_path(),
            canonical_root.join("collections/articles/real.md")
        );
        assert_eq!(safe.relative(), Path::new("collections/articles/real.md"));

        // 6. Symlink cycle is rejected cleanly without infinite recursion.
        let loop_a = sandbox.path().join("loop_a");
        let loop_b = sandbox.path().join("loop_b");
        symlink(&loop_b, &loop_a).unwrap();
        symlink(&loop_a, &loop_b).unwrap();
        assert!(SafePath::resolve(sandbox.path(), "loop_a").is_err());
    }
}
