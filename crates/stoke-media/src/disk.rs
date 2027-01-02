//! Pure-Rust media disk abstraction, MIME/magic-byte/SVG upload security, backlink checking,
//! and high-level [`MediaService`] manager.
//!
//! This crate intentionally has zero dependency on `laravel-rust` so `stoke mcp` (`stdio`) and
//! unit tests run cleanly without a booted `laravel::context::Context`. Production adapters in
//! the host application bridge `StokeDisk` (`laravel::storage`) to [`MediaDisk`].

use std::fmt::{self, Write as _};
use std::fs;
use std::future::Future;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use chrono::Utc;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use stoke_core::config::MediaConfig;
use stoke_core::fs::{SafePath, SafePathError, atomic_write_bytes, atomic_write_bytes_private};
use stoke_core::store::ContentGraph;
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::warn;

use crate::metadata::{
    AssetMeta, AssetMetaUpdate, DEFAULT_FOCAL_POINT, MAX_SIDECAR_BYTES, asset_meta_etag,
    is_reserved_private_path, is_reserved_temp_name, is_sidecar_path, normalize_asset_rel_path,
    parse_sidecar_yaml, serialize_sidecar_yaml, sidecar_path_for, validate_focal_point,
};
use crate::sniff::{guess_content_type, is_raster_image_mime, normalize_declared_mime};

pub use crate::backlinks::{find_all_asset_backlinks, find_asset_backlinks};
pub use crate::sniff::{mime_matches_allowlist, sniff_mime_type};
pub use crate::svg::{SvgUploadPolicy, inspect_svg_dimensions, sanitize_svg_bytes};

/// Boxed `Send` future alias used by object-safe [`MediaDisk`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const MAX_DIR_DEPTH: usize = 64;

/// Maximum concurrent sidecar/URL fetches during [`MediaService::list_folder`].
const MAX_LIST_CONCURRENCY: usize = 16;

/// Upper sanity cap (512 MiB) when reading an existing stored asset during rename/reconstruction.
const MAX_EXISTING_ASSET_READ_BYTES: u64 = 512 * 1024 * 1024;

/// Errors returned by [`MediaDisk`], sidecar YAML codecs, and [`MediaService`].
#[derive(Debug, Error)]
pub enum MediaError {
    /// Relative path was empty, absolute, contained traversal, control chars, or reserved segments.
    #[error("invalid media path: {0}")]
    InvalidPath(String),

    /// Upload payload or stored object exceeded the configured byte limit.
    #[error("file size ({size} bytes) exceeds maximum allowed ({max_bytes} bytes)")]
    FileTooLarge {
        /// Observed size in bytes.
        size: u64,
        /// Configured byte ceiling.
        max_bytes: u64,
    },

    /// Upload payload was empty (0 bytes).
    #[error("upload payload must not be empty")]
    EmptyUpload,

    /// Detected MIME type is executable/unsafe or not permitted by [`MediaConfig::allowed_mime_types`].
    #[error("disallowed media MIME type `{mime}`")]
    DisallowedMimeType {
        /// Detected MIME type.
        mime: String,
    },

    /// Declared MIME type or filename extension conflicted with sniffed magic bytes.
    #[error("MIME mismatch: declared `{declared}` does not match detected `{detected}`")]
    MimeMismatch {
        /// Caller-declared MIME type or extension-inferred type.
        declared: String,
        /// Magic-byte sniffed MIME type.
        detected: String,
    },

    /// SVG upload was rejected by [`SvgUploadPolicy`] or contained unsafe XSS/XXE constructs.
    #[error("unsafe SVG upload rejected: {0}")]
    UnsafeSvg(String),

    /// Raster image header was corrupt or unreadable by `imagesize`.
    #[error("failed to inspect image dimensions: {0}")]
    UnsupportedImageDimensions(String),

    /// Raster image exceeded configured [`MediaConfig::max_width`] or [`MediaConfig::max_height`].
    #[error(
        "image dimensions ({width}x{height}) exceed maximum allowed ({max_width}x{max_height})"
    )]
    DimensionsExceeded {
        /// Intrinsic image width in pixels.
        width: u32,
        /// Intrinsic image height in pixels.
        height: u32,
        /// Configured maximum width in pixels.
        max_width: u32,
        /// Configured maximum height in pixels.
        max_height: u32,
    },

    /// Focal point coordinates were non-finite or outside `0.0..=1.0`.
    #[error("invalid focal point [{x}, {y}]: coordinates must be finite and within 0.0..=1.0")]
    InvalidFocalPoint {
        /// X coordinate.
        x: f32,
        /// Y coordinate.
        y: f32,
    },

    /// Failed to parse or validate a `.meta/<filename>.yaml` sidecar.
    #[error("failed to parse asset sidecar YAML: {0}")]
    SidecarParse(String),

    /// Failed to serialize an [`AssetMeta`] sidecar to YAML 1.2.
    #[error("failed to serialize asset sidecar YAML: {0}")]
    SidecarSerialize(String),

    /// Target asset was not found on the backing disk.
    #[error("asset not found: `{0}`")]
    AssetNotFound(String),

    /// Destination asset path already exists (e.g., during rename).
    #[error("asset already exists: `{0}`")]
    AssetAlreadyExists(String),

    /// Asset cannot be deleted or renamed because active content references it.
    #[error("asset `{path}` is referenced by {} content item(s)", referencing_entries.len())]
    AssetReferenced {
        /// Normalized relative path of the referenced asset.
        path: String,
        /// Deterministically sorted referencing entry/term/global identifiers.
        referencing_entries: Vec<String>,
    },

    /// Asset metadata sidecar ETag did not match the caller's expected value.
    #[error("asset metadata ETag mismatch for `{path}`: expected `{expected}`, actual `{actual}`")]
    EtagMismatch {
        /// Normalized relative path of the asset.
        path: String,
        /// ETag expected by the caller.
        expected: String,
        /// Actual current sidecar ETag (or `"<none>"` if no sidecar exists).
        actual: String,
    },

    /// Underlying storage backend error.
    #[error("media storage error: {0}")]
    Storage(String),

    /// Underlying filesystem I/O error.
    #[error("media I/O error: {0}")]
    Io(#[from] io::Error),
}

/// Stored object metadata returned by [`MediaDisk::metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObjectMeta {
    /// Object size in bytes.
    pub size: u64,
    /// Best-effort MIME type if known by the storage backend.
    pub content_type: Option<String>,
}

/// Pure-Rust object-safe async storage trait mirroring `src/compat/storage.rs::StokeDisk`.
pub trait MediaDisk: Send + Sync {
    /// Store `bytes` at relative `path`, creating parent directories as needed.
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), MediaError>>;

    /// Read up to `max_bytes` from `path`. Returns `Ok(None)` if missing, or
    /// `Err(MediaError::FileTooLarge)` if the object exceeds `max_bytes`.
    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, MediaError>>;

    /// Return `true` if a file exists at `path`.
    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, MediaError>>;

    /// Delete the file at `path`. Succeeds if the file is already missing.
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), MediaError>>;

    /// Delete several files in a single batch where supported (e.g. S3 `DeleteObjects`).
    /// Missing files succeed silently. Defaults to sequential [`Self::delete`] calls.
    fn delete_many<'a>(&'a self, paths: &'a [String]) -> BoxFuture<'a, Result<(), MediaError>> {
        Box::pin(async move {
            for path in paths {
                self.delete(path).await?;
            }
            Ok(())
        })
    }

    /// List relative file paths under `dir` (pass `""` for the disk root).
    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, MediaError>>;

    /// List relative subdirectory paths under `dir` (pass `""` for the disk root).
    fn list_directories<'a>(
        &'a self,
        _dir: &'a str,
        _recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, MediaError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Create a directory (or S3 folder prefix marker) at relative `path`.
    fn create_directory<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<(), MediaError>> {
        Box::pin(async { Ok(()) })
    }

    /// Optional local host filesystem path for `path` (`""` for disk root), returning `None` for
    /// remote object stores such as S3. Use strictly as an optional local optimization.
    fn local_path(&self, _path: &str) -> Option<PathBuf> {
        None
    }

    /// Inspect object metadata at `path`, returning `Ok(None)` if missing.
    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<StoredObjectMeta>, MediaError>>;

    /// Compute the public URL for `path`.
    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String, MediaError>>;
}

/// Standalone local-filesystem [`MediaDisk`] rooted at a [`PathBuf`].
///
/// Uses [`SafePath`] and [`atomic_write_bytes`] inside `tokio::task::spawn_blocking`,
/// strictly rejecting traversal, backslashes, control characters, Windows drive prefixes,
/// reserved temporary file prefixes, and symlink escapes.
#[derive(Debug, Clone)]
pub struct LocalMediaDisk {
    root: PathBuf,
    url_prefix: String,
    private_permissions: bool,
}

impl LocalMediaDisk {
    /// Create a local disk rooted at `root` with default public URL prefix `"/assets"`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            url_prefix: "/assets".to_owned(),
            private_permissions: false,
        }
    }

    /// When enabled, writes files via [`atomic_write_bytes_private`] (`0o600` owner-only
    /// permissions on Unix) — used for private visitor form uploads (`T12.3`).
    #[must_use]
    pub const fn with_private_permissions(mut self, private: bool) -> Self {
        self.private_permissions = private;
        self
    }

    /// Override the URL prefix returned by [`MediaDisk::public_url`] (e.g. `"/media"`).
    #[must_use]
    pub fn with_url_prefix(mut self, prefix: impl Into<String>) -> Self {
        let trimmed = prefix.into();
        self.url_prefix = trimmed.trim_end_matches('/').to_owned();
        self
    }

    /// The root directory on the host filesystem.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The configured public URL prefix.
    #[must_use]
    pub fn url_prefix(&self) -> &str {
        &self.url_prefix
    }
}

async fn run_blocking<T, F>(op: F) -> Result<T, MediaError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, MediaError> + Send + 'static,
{
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|err| MediaError::Storage(format!("storage blocking task failed: {err}")))?
}

impl MediaDisk for LocalMediaDisk {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, Result<(), MediaError>> {
        let root = self.root.clone();
        let path = path.to_owned();
        let private_permissions = self.private_permissions;
        Box::pin(async move {
            run_blocking(move || {
                validate_storage_segments(&path)?;
                fs::create_dir_all(&root)?;
                let safe = SafePath::resolve(&root, &path).map_err(map_safe_path_error)?;
                ensure_no_reserved_temp_segments(safe.relative(), &path)?;
                let write_res = if private_permissions {
                    atomic_write_bytes_private(safe.as_path(), &bytes)
                } else {
                    atomic_write_bytes(safe.as_path(), &bytes)
                };
                write_res.map_err(|err| MediaError::Storage(err.to_string()))?;
                Ok(())
            })
            .await
        })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, MediaError>> {
        let root = self.root.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let Some(safe) = resolve_if_root_exists(&root, &path)? else {
                    return Ok(None);
                };

                let file = match fs::File::open(safe.as_path()) {
                    Ok(file) => file,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(err.into()),
                };

                let meta = file.metadata()?;
                if !meta.is_file() {
                    return Ok(None);
                }

                if meta.len() > max_bytes {
                    return Err(MediaError::FileTooLarge {
                        size: meta.len(),
                        max_bytes,
                    });
                }

                let initial_cap = usize::try_from(meta.len()).unwrap_or(0).min(1024 * 1024);
                let mut data = Vec::with_capacity(initial_cap);
                file.take(max_bytes.saturating_add(1))
                    .read_to_end(&mut data)?;

                if (data.len() as u64) > max_bytes {
                    return Err(MediaError::FileTooLarge {
                        size: data.len() as u64,
                        max_bytes,
                    });
                }

                Ok(Some(data))
            })
            .await
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, MediaError>> {
        let root = self.root.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let Some(safe) = resolve_if_root_exists(&root, &path)? else {
                    return Ok(false);
                };
                match fs::metadata(safe.as_path()) {
                    Ok(meta) => Ok(meta.is_file()),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
                    Err(err) => Err(err.into()),
                }
            })
            .await
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), MediaError>> {
        let root = self.root.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let Some(safe) = resolve_if_root_exists(&root, &path)? else {
                    return Ok(());
                };
                match fs::remove_file(safe.as_path()) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(err.into()),
                }
            })
            .await
        })
    }

    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, MediaError>> {
        let root = self.root.clone();
        let dir = dir.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let (prefix, start_dir) = if dir.is_empty() {
                    let canonical_root = match fs::canonicalize(&root) {
                        Ok(canon) => canon,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            return Ok(Vec::new());
                        }
                        Err(err) => return Err(err.into()),
                    };
                    if !canonical_root.is_dir() {
                        return Err(MediaError::Storage(format!(
                            "storage root `{}` is not a directory",
                            canonical_root.display()
                        )));
                    }
                    (String::new(), canonical_root)
                } else {
                    let Some(safe) = resolve_if_root_exists(&root, &dir)? else {
                        return Ok(Vec::new());
                    };
                    let prefix = relative_slash_path(safe.relative())?;
                    (prefix, safe.into_path_buf())
                };

                let mut results = Vec::new();
                collect_files(&start_dir, &prefix, recursive, 0, &mut results)?;
                results.sort();
                Ok(results)
            })
            .await
        })
    }

    fn list_directories<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, MediaError>> {
        let root = self.root.clone();
        let dir = dir.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let (prefix, start_dir) = if dir.is_empty() {
                    let canonical_root = match fs::canonicalize(&root) {
                        Ok(canon) => canon,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            return Ok(Vec::new());
                        }
                        Err(err) => return Err(err.into()),
                    };
                    if !canonical_root.is_dir() {
                        return Err(MediaError::Storage(format!(
                            "storage root `{}` is not a directory",
                            canonical_root.display()
                        )));
                    }
                    (String::new(), canonical_root)
                } else {
                    let Some(safe) = resolve_if_root_exists(&root, &dir)? else {
                        return Ok(Vec::new());
                    };
                    let prefix = relative_slash_path(safe.relative())?;
                    (prefix, safe.into_path_buf())
                };

                let mut results = Vec::new();
                collect_directories(&start_dir, &prefix, recursive, 0, &mut results)?;
                results.sort();
                Ok(results)
            })
            .await
        })
    }

    fn create_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), MediaError>> {
        let root = self.root.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                validate_storage_segments(&path)?;
                fs::create_dir_all(&root)?;
                let safe = SafePath::resolve(&root, &path).map_err(map_safe_path_error)?;
                ensure_no_reserved_temp_segments(safe.relative(), &path)?;
                fs::create_dir_all(safe.as_path())?;
                Ok(())
            })
            .await
        })
    }

    fn local_path(&self, path: &str) -> Option<PathBuf> {
        if path.is_empty() {
            return Some(self.root.clone());
        }
        resolve_if_root_exists(&self.root, path)
            .ok()
            .flatten()
            .map(SafePath::into_path_buf)
    }

    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<StoredObjectMeta>, MediaError>> {
        let root = self.root.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let Some(safe) = resolve_if_root_exists(&root, &path)? else {
                    return Ok(None);
                };
                let normalized = relative_slash_path(safe.relative())?;
                let meta = match fs::metadata(safe.as_path()) {
                    Ok(meta) if meta.is_file() => meta,
                    Ok(_) => return Ok(None),
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(err) => return Err(err.into()),
                };

                Ok(Some(StoredObjectMeta {
                    size: meta.len(),
                    content_type: guess_content_type(&normalized).map(str::to_owned),
                }))
            })
            .await
        })
    }

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String, MediaError>> {
        let root = self.root.clone();
        let url_prefix = self.url_prefix.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let normalized = match resolve_if_root_exists(&root, &path)? {
                    Some(safe) => relative_slash_path(safe.relative())?,
                    // `SafePath::resolve` validated path syntax before checking `root`.
                    None => relative_slash_path(Path::new(&path))?,
                };
                let encoded = encode_url_path(&normalized);
                Ok(format!("{url_prefix}/{encoded}"))
            })
            .await
        })
    }
}

fn map_safe_path_error(err: SafePathError) -> MediaError {
    match err {
        SafePathError::EmptyPath
        | SafePathError::NullByte
        | SafePathError::InvalidSeparatorOrPrefix { .. }
        | SafePathError::AbsolutePath { .. }
        | SafePathError::PathTraversal { .. }
        | SafePathError::SymlinkEscape { .. }
        | SafePathError::SymlinkLoop { .. } => MediaError::InvalidPath(err.to_string()),
        SafePathError::InvalidRoot { source, .. } | SafePathError::Io { source, .. } => {
            MediaError::Io(source)
        }
        SafePathError::RootNotDirectory { .. } => MediaError::Storage(err.to_string()),
    }
}

fn validate_storage_segments(raw: &str) -> Result<(), MediaError> {
    if raw.chars().any(char::is_control) {
        return Err(MediaError::InvalidPath(format!(
            "storage path `{}` contains forbidden control characters",
            raw.escape_debug()
        )));
    }
    ensure_no_reserved_temp_segments(Path::new(raw), raw)
}

fn ensure_no_reserved_temp_segments(path: &Path, raw: &str) -> Result<(), MediaError> {
    for component in path.components() {
        if let Component::Normal(segment) = component {
            let seg = segment.to_str().ok_or_else(|| {
                MediaError::InvalidPath(format!(
                    "storage path `{}` must be valid UTF-8",
                    raw.escape_debug()
                ))
            })?;
            if is_reserved_temp_name(seg) {
                return Err(MediaError::InvalidPath(format!(
                    "storage path `{}` uses reserved temporary file prefix",
                    raw.escape_debug()
                )));
            }
        }
    }
    Ok(())
}

fn resolve_if_root_exists(root: &Path, raw: &str) -> Result<Option<SafePath>, MediaError> {
    validate_storage_segments(raw)?;
    match SafePath::resolve(root, raw) {
        Ok(safe) => {
            ensure_no_reserved_temp_segments(safe.relative(), raw)?;
            Ok(Some(safe))
        }
        Err(SafePathError::InvalidRoot { source, .. })
            if source.kind() == io::ErrorKind::NotFound =>
        {
            Ok(None)
        }
        Err(err) => Err(map_safe_path_error(err)),
    }
}

fn relative_slash_path(rel: &Path) -> Result<String, MediaError> {
    let mut parts = Vec::new();
    for component in rel.components() {
        if let Component::Normal(segment) = component {
            let seg = segment.to_str().ok_or_else(|| {
                MediaError::InvalidPath(format!(
                    "non-UTF-8 path segment in storage path `{}`",
                    rel.display()
                ))
            })?;
            parts.push(seg);
        }
    }
    Ok(parts.join("/"))
}

fn encode_url_path(relative_path: &str) -> String {
    let mut encoded = String::with_capacity(relative_path.len());
    for (idx, segment) in relative_path.split('/').enumerate() {
        if idx > 0 {
            encoded.push('/');
        }
        for &byte in segment.as_bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(byte as char);
            } else {
                let _ = write!(&mut encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

fn collect_files(
    dir: &Path,
    prefix: &str,
    recursive: bool,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), MediaError> {
    if depth > MAX_DIR_DEPTH {
        return Err(MediaError::Storage(format!(
            "storage directory depth exceeds maximum of {MAX_DIR_DEPTH}"
        )));
    }

    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if file_type.is_symlink() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            warn!(
                raw_name = %entry.file_name().to_string_lossy(),
                "skipping non-UTF-8 entry in storage directory"
            );
            continue;
        };
        if is_reserved_temp_name(&name) {
            continue;
        }

        let relative = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };

        if file_type.is_dir() {
            // Skip hidden directories (e.g. `.git`, `.Trash`, `.drafts`) except sidecar `.meta`.
            if name.starts_with('.')
                && !name.eq_ignore_ascii_case(crate::metadata::SIDECAR_DIR_NAME)
            {
                continue;
            }
            if recursive {
                collect_files(&entry.path(), &relative, true, depth + 1, out)?;
            }
        } else if file_type.is_file() {
            out.push(relative);
        }
    }

    Ok(())
}

fn collect_directories(
    dir: &Path,
    prefix: &str,
    recursive: bool,
    depth: usize,
    out: &mut Vec<String>,
) -> Result<(), MediaError> {
    if depth > MAX_DIR_DEPTH {
        return Err(MediaError::Storage(format!(
            "storage directory depth exceeds maximum of {MAX_DIR_DEPTH}"
        )));
    }

    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        let file_type = match entry.file_type() {
            Ok(file_type) => file_type,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err.into()),
        };
        if !file_type.is_dir() || file_type.is_symlink() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || is_reserved_temp_name(&name) {
            continue;
        }

        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        out.push(relative.clone());

        if recursive {
            collect_directories(&entry.path(), &relative, true, depth + 1, out)?;
        }
    }

    Ok(())
}

/// Options controlling [`MediaService::sync_metadata`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncMetadataOptions {
    /// Optional relative subfolder to scan (`""` scans the entire disk).
    #[serde(default)]
    pub folder: String,
    /// When `true`, computes and reports planned sidecar changes without writing or deleting files.
    #[serde(default)]
    pub dry_run: bool,
    /// When `true`, rewrites sidecars even if intrinsic fields already match (still preserving editorial metadata).
    #[serde(default)]
    pub force: bool,
    /// When `true`, removes orphaned `.meta/*.yaml` sidecars whose corresponding asset no longer exists.
    #[serde(default)]
    pub prune: bool,
}

/// Asset skipped during [`MediaService::sync_metadata`] due to validation, size, or sidecar error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncSkippedAsset {
    pub path: String,
    pub reason: String,
}

/// Summary report returned by [`MediaService::sync_metadata`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncMetadataReport {
    pub created: Vec<String>,
    pub updated: Vec<String>,
    pub unchanged: Vec<String>,
    pub pruned: Vec<String>,
    pub skipped: Vec<SyncSkippedAsset>,
}

impl SyncMetadataReport {
    /// Returns `true` when any sidecar was (or would be) created, updated, or pruned.
    #[must_use]
    pub fn has_changes(&self) -> bool {
        !self.created.is_empty() || !self.updated.is_empty() || !self.pruned.is_empty()
    }
}

/// Asset item returned by [`MediaService`] operations.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetItem {
    /// Normalized POSIX relative path on the disk (e.g. `"heroes/cover.jpg"`).
    pub path: String,
    /// Owning disk handle (e.g. `"public"`).
    pub disk: String,
    /// Public URL returned by the backing [`MediaDisk`].
    pub url: String,
    /// Sidecar metadata loaded from `<dir>/.meta/<filename>.yaml` if present.
    pub meta: Option<AssetMeta>,
}

enum UploadTarget<'a> {
    Fixed {
        rel_path: &'a str,
        fail_if_exists: bool,
    },
    UniqueInFolder {
        folder: &'a str,
        stem: &'a str,
        ext: &'a str,
    },
}

/// High-level media manager wrapping a [`MediaDisk`] with upload validation, intrinsic
/// dimension extraction, strict YAML 1.2 sidecar persistence, and backlink-safe mutations.
#[derive(Clone)]
pub struct MediaService {
    disk_name: String,
    disk: Arc<dyn MediaDisk>,
    config: MediaConfig,
    svg_policy: SvgUploadPolicy,
    write_lock: Arc<Mutex<()>>,
}

impl fmt::Debug for MediaService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaService")
            .field("disk_name", &self.disk_name)
            .field("config", &self.config)
            .field("svg_policy", &self.svg_policy)
            .finish_non_exhaustive()
    }
}

impl MediaService {
    /// Creates a new [`MediaService`] with [`SvgUploadPolicy::Reject`] enabled by default.
    #[must_use]
    pub fn new(
        disk_name: impl Into<String>,
        disk: Arc<dyn MediaDisk>,
        config: MediaConfig,
    ) -> Self {
        Self {
            disk_name: disk_name.into(),
            disk,
            config,
            svg_policy: SvgUploadPolicy::Reject,
            write_lock: Arc::new(Mutex::new(())),
        }
    }

    /// Configures the SVG upload policy (default: [`SvgUploadPolicy::Reject`]).
    #[must_use]
    pub fn with_svg_policy(mut self, policy: SvgUploadPolicy) -> Self {
        self.svg_policy = policy;
        self
    }

    /// Returns the configured disk name.
    #[must_use]
    pub fn disk_name(&self) -> &str {
        &self.disk_name
    }

    /// Returns a reference to the backing [`MediaDisk`].
    #[must_use]
    pub fn disk(&self) -> &Arc<dyn MediaDisk> {
        &self.disk
    }

    /// Returns the active [`MediaConfig`].
    #[must_use]
    pub fn config(&self) -> &MediaConfig {
        &self.config
    }

    /// Returns the active [`SvgUploadPolicy`].
    #[must_use]
    pub fn svg_policy(&self) -> SvgUploadPolicy {
        self.svg_policy
    }

    /// Validates, inspects, and atomically stores an uploaded asset and its `.meta/<file>.yaml`
    /// sidecar.
    ///
    /// When overwriting an existing asset at `rel_path`, preserves existing editorial metadata
    /// (`alt`, `caption`, `credit`, `focal_point`, `custom`) while refreshing intrinsic file
    /// metadata (`width`, `height`, `mime`, `bytes`, `content_hash`, `updated_at`).
    pub async fn upload(
        &self,
        rel_path: &str,
        bytes: Vec<u8>,
        declared_mime: Option<&str>,
    ) -> Result<AssetItem, MediaError> {
        let (item, _) = self
            .upload_inner(
                UploadTarget::Fixed {
                    rel_path,
                    fail_if_exists: false,
                },
                bytes,
                declared_mime,
                &self.config.allowed_mime_types,
            )
            .await?;
        Ok(item)
    }

    /// Validates, inspects, and atomically creates a NEW asset and its `.meta/<file>.yaml`
    /// sidecar under `write_lock`, failing with [`MediaError::AssetAlreadyExists`] instead of
    /// overwriting if an asset already exists at `rel_path` (eliminating check-then-act races).
    pub async fn upload_new(
        &self,
        rel_path: &str,
        bytes: Vec<u8>,
        declared_mime: Option<&str>,
    ) -> Result<AssetItem, MediaError> {
        let (item, _) = self
            .upload_inner(
                UploadTarget::Fixed {
                    rel_path,
                    fail_if_exists: true,
                },
                bytes,
                declared_mime,
                &self.config.allowed_mime_types,
            )
            .await?;
        Ok(item)
    }

    /// Validates, inspects, and atomically creates a NEW asset in `folder` named `<stem>.<ext>`,
    /// appending `-2`, `-3`, … under `write_lock` if the name is taken so existing files can never
    /// be overwritten and the encoded payload is moved without cloning.
    ///
    /// Returns `(asset, renamed)` where `renamed` is `true` if a collision suffix was appended.
    pub async fn upload_new_unique(
        &self,
        folder: &str,
        stem: &str,
        ext: &str,
        bytes: Vec<u8>,
        declared_mime: Option<&str>,
    ) -> Result<(AssetItem, bool), MediaError> {
        self.upload_inner(
            UploadTarget::UniqueInFolder { folder, stem, ext },
            bytes,
            declared_mime,
            &self.config.allowed_mime_types,
        )
        .await
    }

    /// Validates, inspects, and atomically stores an asset and its `.meta/<file>.yaml` sidecar
    /// against an explicit MIME allowlist (while preserving all `SafePath`, `max_upload_bytes`,
    /// magic-byte sniffing, SVG policy, and raster pixel-cap guards).
    pub async fn upload_with_allowed_mimes(
        &self,
        rel_path: &str,
        bytes: Vec<u8>,
        declared_mime: Option<&str>,
        allowed_mimes: &[String],
    ) -> Result<AssetItem, MediaError> {
        let (item, _) = self
            .upload_inner(
                UploadTarget::Fixed {
                    rel_path,
                    fail_if_exists: false,
                },
                bytes,
                declared_mime,
                allowed_mimes,
            )
            .await?;
        Ok(item)
    }

    async fn upload_inner(
        &self,
        target: UploadTarget<'_>,
        bytes: Vec<u8>,
        declared_mime: Option<&str>,
        allowed_mimes: &[String],
    ) -> Result<(AssetItem, bool), MediaError> {
        let initial_rel = match target {
            UploadTarget::Fixed { rel_path, .. } => rel_path.to_owned(),
            UploadTarget::UniqueInFolder { folder, stem, ext } => {
                if folder.is_empty() {
                    format!("{stem}.{ext}")
                } else {
                    format!("{folder}/{stem}.{ext}")
                }
            }
        };
        let mut normalized_path = normalize_asset_rel_path(&initial_rel)?;
        let mut sidecar_path = sidecar_path_for(&normalized_path)?;

        if bytes.is_empty() {
            return Err(MediaError::EmptyUpload);
        }
        if (bytes.len() as u64) > self.config.max_upload_bytes {
            return Err(MediaError::FileTooLarge {
                size: bytes.len() as u64,
                max_bytes: self.config.max_upload_bytes,
            });
        }

        let file_name = normalized_path
            .rsplit('/')
            .next()
            .unwrap_or(normalized_path.as_str());
        let detected_mime = sniff_mime_type(&bytes, file_name)?;

        if let Some(raw_declared) = declared_mime {
            let normalized_declared = normalize_declared_mime(raw_declared);
            let webm_compat = Path::new(file_name)
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("webm"))
                && matches!(
                    (normalized_declared.as_str(), detected_mime.as_str()),
                    ("audio/webm", "video/webm") | ("video/webm", "audio/webm")
                );
            if normalized_declared != detected_mime && !webm_compat {
                return Err(MediaError::MimeMismatch {
                    declared: raw_declared.to_owned(),
                    detected: detected_mime,
                });
            }
        }

        // Enforce SVG policy even when `image/svg+xml` appears in `allowed_mimes`.
        if detected_mime == "image/svg+xml" && self.svg_policy == SvgUploadPolicy::Reject {
            warn!(path = %normalized_path, "rejected SVG upload under SvgUploadPolicy::Reject");
            return Err(MediaError::UnsafeSvg(
                "SVG uploads are disabled by policy".to_owned(),
            ));
        }

        if !mime_matches_allowlist(&detected_mime, allowed_mimes) {
            return Err(MediaError::DisallowedMimeType {
                mime: detected_mime,
            });
        }

        let final_bytes = if detected_mime == "image/svg+xml" {
            let sanitized = tokio::task::spawn_blocking(move || sanitize_svg_bytes(&bytes))
                .await
                .map_err(|err| {
                    MediaError::Io(std::io::Error::other(format!(
                        "SVG sanitization task panicked: {err}"
                    )))
                })?;
            match sanitized {
                Ok(cleaned) => cleaned,
                Err(err) => {
                    warn!(path = %normalized_path, error = %err, "rejected unsafe SVG upload");
                    return Err(err);
                }
            }
        } else {
            bytes
        };

        let (width, height) = if is_raster_image_mime(&detected_mime) {
            let ((raw_w, raw_h), (eff_w, eff_h)) =
                crate::transform::inspect_oriented_raster_dimensions(&final_bytes)?;
            let pixel_area = u64::from(raw_w).saturating_mul(u64::from(raw_h));
            if eff_w > self.config.max_width
                || eff_h > self.config.max_height
                || pixel_area > crate::transform::HARD_MAX_DECODE_PIXELS
            {
                return Err(MediaError::DimensionsExceeded {
                    width: eff_w,
                    height: eff_h,
                    max_width: self.config.max_width,
                    max_height: self.config.max_height,
                });
            }
            (Some(eff_w), Some(eff_h))
        } else if detected_mime == "image/svg+xml" {
            match inspect_svg_dimensions(&final_bytes) {
                Some((w, h)) => (Some(w), Some(h)),
                None => (None, None),
            }
        } else {
            (None, None)
        };

        let content_hash = blake3::hash(&final_bytes).to_hex().to_string();

        let _guard = self.write_lock.lock().await;

        let (already_exists, renamed) = match target {
            UploadTarget::Fixed { fail_if_exists, .. } => {
                let exists = self.disk.exists(&normalized_path).await?;
                if fail_if_exists && exists {
                    return Err(MediaError::AssetAlreadyExists(normalized_path));
                }
                (exists, false)
            }
            UploadTarget::UniqueInFolder { folder, stem, ext } => {
                if !self.disk.exists(&normalized_path).await? {
                    (false, false)
                } else {
                    let mut chosen: Option<(String, String)> = None;
                    for n in 2..=999usize {
                        let cand_raw = if folder.is_empty() {
                            format!("{stem}-{n}.{ext}")
                        } else {
                            format!("{folder}/{stem}-{n}.{ext}")
                        };
                        let cand_norm = normalize_asset_rel_path(&cand_raw)?;
                        if !self.disk.exists(&cand_norm).await? {
                            let cand_sidecar = sidecar_path_for(&cand_norm)?;
                            chosen = Some((cand_norm, cand_sidecar));
                            break;
                        }
                    }
                    let (chosen_path, chosen_sidecar) = match chosen {
                        Some(pair) => pair,
                        None => {
                            let ts = Utc::now().timestamp_nanos_opt().unwrap_or(0);
                            let short_hash = &content_hash[..8];
                            let cand_raw = if folder.is_empty() {
                                format!("{stem}-{short_hash}-{ts}.{ext}")
                            } else {
                                format!("{folder}/{stem}-{short_hash}-{ts}.{ext}")
                            };
                            let cand_norm = normalize_asset_rel_path(&cand_raw)?;
                            if self.disk.exists(&cand_norm).await? {
                                return Err(MediaError::AssetAlreadyExists(cand_norm));
                            }
                            let cand_sidecar = sidecar_path_for(&cand_norm)?;
                            (cand_norm, cand_sidecar)
                        }
                    };
                    normalized_path = chosen_path;
                    sidecar_path = chosen_sidecar;
                    (false, true)
                }
            }
        };

        let previous_bytes = if already_exists {
            let read_limit = self.existing_asset_read_limit(&normalized_path).await?;
            self.disk.get_bytes(&normalized_path, read_limit).await?
        } else {
            None
        };
        let existing_editorial = if previous_bytes.is_some() {
            match self.get_meta(&normalized_path).await {
                Ok(meta) => meta,
                Err(err) => {
                    warn!(
                        path = %normalized_path,
                        error = %err,
                        "ignoring unreadable existing sidecar during re-upload"
                    );
                    None
                }
            }
        } else {
            None
        };

        let meta = match existing_editorial {
            Some(prev) => AssetMeta {
                alt: prev.alt,
                caption: prev.caption,
                credit: prev.credit,
                focal_point: prev.focal_point,
                width,
                height,
                mime: detected_mime,
                bytes: final_bytes.len() as u64,
                content_hash: Some(content_hash),
                updated_at: Some(Utc::now()),
                custom: prev.custom,
            },
            None => AssetMeta {
                alt: None,
                caption: None,
                credit: None,
                focal_point: DEFAULT_FOCAL_POINT,
                width,
                height,
                mime: detected_mime,
                bytes: final_bytes.len() as u64,
                content_hash: Some(content_hash),
                updated_at: Some(Utc::now()),
                custom: IndexMap::new(),
            },
        };

        let sidecar_yaml = serialize_sidecar_yaml(&meta)?;
        self.disk.put(&normalized_path, final_bytes).await?;
        if let Err(err) = self
            .disk
            .put(&sidecar_path, sidecar_yaml.into_bytes())
            .await
        {
            if let Some(old_bytes) = previous_bytes {
                let _ = self.disk.put(&normalized_path, old_bytes).await;
            } else {
                let _ = self.disk.delete(&normalized_path).await;
            }
            return Err(err);
        }

        let url = self.disk.public_url(&normalized_path).await?;
        Ok((
            AssetItem {
                path: normalized_path,
                disk: self.disk_name.clone(),
                url,
                meta: Some(meta),
            },
            renamed,
        ))
    }

    /// Lists all non-sidecar assets inside `dir` (`""` for root), hydrating optional `.meta/*.yaml`
    /// sidecars and public URLs with bounded concurrency.
    pub async fn list_folder(
        &self,
        dir: &str,
        recursive: bool,
    ) -> Result<Vec<AssetItem>, MediaError> {
        let normalized_dir = normalize_dir_rel_path(dir)?;
        let mut files = self.disk.list_files(&normalized_dir, recursive).await?;
        files.retain(|path| {
            !path.is_empty()
                && !path.ends_with('/')
                && !is_sidecar_path(path)
                && !is_reserved_private_path(path)
                && !has_hidden_path_segment(path)
        });
        files.sort();

        if files.is_empty() {
            return Ok(Vec::new());
        }

        // Poll up to `MAX_LIST_CONCURRENCY` futures concurrently within the calling task
        // (never `tokio::spawn` / `JoinSet::spawn`) so caller task-locals such as
        // `laravel::context::Context` and tracing spans remain active for `LaravelStorageDisk` / S3.
        let mut in_flight: Vec<BoxFuture<'_, Result<(usize, AssetItem), MediaError>>> =
            Vec::with_capacity(MAX_LIST_CONCURRENCY);
        let mut results: Vec<Option<AssetItem>> = vec![None; files.len()];
        let mut next_idx = 0usize;

        while next_idx < files.len() || !in_flight.is_empty() {
            while next_idx < files.len() && in_flight.len() < MAX_LIST_CONCURRENCY {
                let idx = next_idx;
                let path = files[idx].clone();
                let disk = Arc::clone(&self.disk);
                let disk_name = self.disk_name.clone();
                in_flight.push(Box::pin(async move {
                    let meta = match load_meta_from_disk(disk.as_ref(), &path).await {
                        Ok(meta) => meta,
                        Err(err) => {
                            warn!(
                                path = %path,
                                error = %err,
                                "ignoring unreadable asset sidecar during list_folder"
                            );
                            None
                        }
                    };
                    let url = disk.public_url(&path).await?;
                    Ok((
                        idx,
                        AssetItem {
                            path,
                            disk: disk_name,
                            url,
                            meta,
                        },
                    ))
                }));
                next_idx += 1;
            }

            let (idx, item) = std::future::poll_fn(|cx| {
                for i in 0..in_flight.len() {
                    if let std::task::Poll::Ready(res) = in_flight[i].as_mut().poll(cx) {
                        drop(in_flight.swap_remove(i));
                        return std::task::Poll::Ready(res);
                    }
                }
                std::task::Poll::Pending
            })
            .await?;
            results[idx] = Some(item);
        }

        Ok(results.into_iter().flatten().collect())
    }

    /// Reads and parses the `.meta/<filename>.yaml` sidecar for `path`, returning `Ok(None)` when
    /// no sidecar file exists.
    pub async fn get_meta(&self, path: &str) -> Result<Option<AssetMeta>, MediaError> {
        load_meta_from_disk(self.disk.as_ref(), path).await
    }

    /// Updates editable metadata fields on an existing asset without clobbering intrinsic
    /// `width`, `height`, `mime`, `bytes`, or `content_hash`.
    pub async fn update_meta(
        &self,
        path: &str,
        update: AssetMetaUpdate,
    ) -> Result<AssetMeta, MediaError> {
        self.update_meta_with_etag(path, update, None).await
    }

    /// Updates editable metadata fields on an existing asset atomically under `write_lock`,
    /// enforcing optimistic concurrency against `expected_etag` when provided.
    ///
    /// If `expected_etag` is `Some(expected)`, verifies `asset_meta_etag` of the existing sidecar
    /// inside `self.write_lock` and returns [`MediaError::EtagMismatch`] on mismatch without
    /// modifying disk state. When an existing sidecar is present and `update` leaves all editable
    /// fields unchanged, returns the existing sidecar without rewriting disk (preserving exact
    /// ETag and producing a zero-byte Git diff).
    pub async fn update_meta_with_etag(
        &self,
        rel_path: &str,
        update: AssetMetaUpdate,
        expected_etag: Option<&str>,
    ) -> Result<AssetMeta, MediaError> {
        let normalized = normalize_asset_rel_path(rel_path)?;
        if let Some(focal) = update.focal_point {
            validate_focal_point(focal)?;
        }

        let _guard = self.write_lock.lock().await;

        if !self.disk.exists(&normalized).await? {
            return Err(MediaError::AssetNotFound(normalized));
        }

        let existing_opt = self.get_meta(&normalized).await?;

        if let Some(expected) = expected_etag {
            let actual = existing_opt.as_ref().and_then(asset_meta_etag);
            if actual.as_deref() != Some(expected) {
                return Err(MediaError::EtagMismatch {
                    path: normalized,
                    expected: expected.to_owned(),
                    actual: actual.unwrap_or_else(|| "<none>".to_owned()),
                });
            }
        }

        let mut meta = match existing_opt {
            Some(existing) => {
                if update.is_noop_for(&existing) {
                    // Still validate custom values before returning on no-op patches.
                    let mut check = existing.clone();
                    check.apply_update(update)?;
                    return Ok(existing);
                }
                existing
            }
            None => self.reconstruct_intrinsic_meta(&normalized).await?,
        };

        meta.apply_update(update)?;
        let sidecar_yaml = serialize_sidecar_yaml(&meta)?;
        let sidecar_path = sidecar_path_for(&normalized)?;
        self.disk
            .put(&sidecar_path, sidecar_yaml.into_bytes())
            .await?;
        Ok(meta)
    }

    /// Deletes an asset and its `.meta/<filename>.yaml` sidecar.
    ///
    /// When `graph` is provided and `force` is `false`, blocks deletion with
    /// [`MediaError::AssetReferenced`] if any entry, term, or global references the asset.
    pub async fn delete(
        &self,
        path: &str,
        graph: Option<&ContentGraph>,
        force: bool,
    ) -> Result<(), MediaError> {
        let normalized = normalize_asset_rel_path(path)?;
        let sidecar_path = sidecar_path_for(&normalized)?;

        if !force && let Some(content_graph) = graph {
            let referencing_entries =
                find_asset_backlinks(content_graph, &self.disk_name, &normalized);
            if !referencing_entries.is_empty() {
                return Err(MediaError::AssetReferenced {
                    path: normalized,
                    referencing_entries,
                });
            }
        }

        let _guard = self.write_lock.lock().await;

        if !self.disk.exists(&normalized).await? {
            return Err(MediaError::AssetNotFound(normalized));
        }

        self.disk.delete_many(&[normalized, sidecar_path]).await?;
        Ok(())
    }

    /// Renames or moves an asset and its sidecar metadata from `old_path` to `new_path`.
    ///
    /// Validates both paths, blocks with [`MediaError::AssetReferenced`] when referenced in
    /// `graph` unless `force` is `true`, handles case-only renames safely on case-insensitive
    /// filesystems (e.g. macOS APFS), verifies source exists and destination does not collide
    /// with a distinct file, writes bytes & sidecar to `new_path` with rollback on failure, and
    /// removes the old files.
    pub async fn rename(
        &self,
        old_path: &str,
        new_path: &str,
        graph: Option<&ContentGraph>,
        force: bool,
    ) -> Result<AssetItem, MediaError> {
        let old_norm = normalize_asset_rel_path(old_path)?;
        let new_norm = normalize_asset_rel_path(new_path)?;
        let old_sidecar = sidecar_path_for(&old_norm)?;
        let new_sidecar = sidecar_path_for(&new_norm)?;

        let _guard = self.write_lock.lock().await;

        if old_norm == new_norm {
            if !self.disk.exists(&old_norm).await? {
                return Err(MediaError::AssetNotFound(old_norm));
            }
            let meta = self.get_meta(&old_norm).await?;
            let url = self.disk.public_url(&old_norm).await?;
            return Ok(AssetItem {
                path: old_norm,
                disk: self.disk_name.clone(),
                url,
                meta,
            });
        }

        if !self.disk.exists(&old_norm).await? {
            return Err(MediaError::AssetNotFound(old_norm));
        }

        let is_case_only_rename = old_norm.eq_ignore_ascii_case(&new_norm);
        if is_case_only_rename {
            // On case-sensitive disks, verify no distinct file already exists with exact `new_norm`.
            let parent_dir = old_norm.rsplit_once('/').map_or("", |(parent, _)| parent);
            let siblings = self.disk.list_files(parent_dir, false).await?;
            if siblings.iter().any(|p| p == &new_norm) {
                return Err(MediaError::AssetAlreadyExists(new_norm));
            }
        } else if self.disk.exists(&new_norm).await? {
            return Err(MediaError::AssetAlreadyExists(new_norm));
        }

        if !force && let Some(content_graph) = graph {
            let referencing_entries =
                find_asset_backlinks(content_graph, &self.disk_name, &old_norm);
            if !referencing_entries.is_empty() {
                return Err(MediaError::AssetReferenced {
                    path: old_norm,
                    referencing_entries,
                });
            }
        }

        let read_limit = self.existing_asset_read_limit(&old_norm).await?;
        let Some(bytes) = self.disk.get_bytes(&old_norm, read_limit).await? else {
            return Err(MediaError::AssetNotFound(old_norm));
        };

        let mut meta = self.get_meta(&old_norm).await?;
        let sidecar_bytes = if let Some(ref mut m) = meta {
            m.updated_at = Some(Utc::now());
            Some(serialize_sidecar_yaml(m)?.into_bytes())
        } else {
            None
        };

        if is_case_only_rename {
            // Remove old case entry first (under `write_lock`) so case-insensitive filesystems
            // create the entry with exact `new_norm` casing and never delete the newly written file.
            self.disk.delete(&old_norm).await?;
            if let Err(err) = self.disk.delete(&old_sidecar).await {
                warn!(
                    path = %old_sidecar,
                    error = %err,
                    "failed to delete old sidecar during case-only rename"
                );
            }

            if let Err(err) = self.disk.put(&new_norm, bytes.clone()).await {
                let _ = self.disk.put(&old_norm, bytes).await;
                if let Some(ref sc) = sidecar_bytes {
                    let _ = self.disk.put(&old_sidecar, sc.clone()).await;
                }
                return Err(err);
            }

            if let Some(sidecar_payload) = sidecar_bytes
                && let Err(err) = self.disk.put(&new_sidecar, sidecar_payload.clone()).await
            {
                let _ = self.disk.delete(&new_norm).await;
                let _ = self.disk.put(&old_norm, bytes).await;
                let _ = self.disk.put(&old_sidecar, sidecar_payload).await;
                return Err(err);
            }
        } else {
            self.disk.put(&new_norm, bytes).await?;

            if let Some(sidecar_payload) = sidecar_bytes {
                if let Err(err) = self.disk.put(&new_sidecar, sidecar_payload).await {
                    let _ = self.disk.delete(&new_norm).await;
                    return Err(err);
                }
            } else {
                // Avoid attaching any stale orphan sidecar that might exist at the destination.
                let _ = self.disk.delete(&new_sidecar).await;
            }

            if let Err(err) = self.disk.delete(&old_norm).await {
                let _ = self.disk.delete(&new_norm).await;
                let _ = self.disk.delete(&new_sidecar).await;
                return Err(err);
            }
            if let Err(err) = self.disk.delete(&old_sidecar).await {
                warn!(
                    path = %old_sidecar,
                    error = %err,
                    "failed to remove old asset sidecar after rename"
                );
            }
        }

        let url = self.disk.public_url(&new_norm).await?;
        Ok(AssetItem {
            path: new_norm,
            disk: self.disk_name.clone(),
            url,
            meta,
        })
    }

    async fn existing_asset_read_limit(&self, normalized: &str) -> Result<u64, MediaError> {
        let existing_size = self
            .disk
            .metadata(normalized)
            .await?
            .map_or(0, |meta| meta.size);
        Ok(existing_size
            .max(self.config.max_upload_bytes)
            .min(MAX_EXISTING_ASSET_READ_BYTES))
    }

    async fn reconstruct_intrinsic_meta(&self, normalized: &str) -> Result<AssetMeta, MediaError> {
        let read_limit = self.existing_asset_read_limit(normalized).await?;
        let Some(bytes) = self.disk.get_bytes(normalized, read_limit).await? else {
            return Err(MediaError::AssetNotFound(normalized.to_owned()));
        };

        let file_name = normalized.rsplit('/').next().unwrap_or(normalized);
        let mime = match sniff_mime_type(&bytes, file_name) {
            Ok(detected) => detected,
            // Only fall back to extension MIME inference for unrecognized benign binary/text files
            // (e.g. `.woff2`, `.csv`, `.vtt`). Never swallow `MimeMismatch` or executable/HTML/PHP
            // rejections, so spoofed payloads are skipped rather than stamped as safe images.
            Err(MediaError::DisallowedMimeType { ref mime })
                if mime == "application/octet-stream" =>
            {
                guess_content_type(normalized)
                    .unwrap_or("application/octet-stream")
                    .to_owned()
            }
            Err(err) => return Err(err),
        };

        let (width, height) = if is_raster_image_mime(&mime) {
            crate::transform::inspect_oriented_raster_dimensions(&bytes)
                .ok()
                .map(|(_, (eff_w, eff_h))| (Some(eff_w), Some(eff_h)))
                .unwrap_or((None, None))
        } else if mime == "image/svg+xml" {
            match inspect_svg_dimensions(&bytes) {
                Some((w, h)) => (Some(w), Some(h)),
                None => (None, None),
            }
        } else {
            (None, None)
        };

        let content_hash = blake3::hash(&bytes).to_hex().to_string();
        Ok(AssetMeta {
            alt: None,
            caption: None,
            credit: None,
            focal_point: DEFAULT_FOCAL_POINT,
            width,
            height,
            mime,
            bytes: bytes.len() as u64,
            content_hash: Some(content_hash),
            updated_at: Some(Utc::now()),
            custom: IndexMap::new(),
        })
    }

    /// Scans the media disk (or a relative `folder`) and creates or refreshes `.meta/*.yaml`
    /// sidecar files for hand-copied or modified assets while strictly preserving existing
    /// editorial metadata (`alt`, `caption`, `credit`, `focal_point`, `custom`).
    ///
    /// Unchanged assets are left untouched on disk (zero-byte Git diff). Hidden dotfiles
    /// (`.DS_Store`, `.gitkeep`, etc.) and symlinks are automatically ignored.
    pub async fn sync_metadata(
        &self,
        options: SyncMetadataOptions,
    ) -> Result<SyncMetadataReport, MediaError> {
        let normalized_dir = normalize_dir_rel_path(&options.folder)?;
        let _guard = self.write_lock.lock().await;

        let mut all_files = self.disk.list_files(&normalized_dir, true).await?;
        all_files.sort();

        let mut asset_paths = Vec::new();
        let mut sidecar_paths = Vec::new();
        let mut asset_set = std::collections::HashSet::new();

        for path in all_files {
            if path.is_empty() || path.ends_with('/') {
                continue;
            }
            if is_sidecar_path(&path) {
                // Ignore sidecars located under hidden directories (e.g. `.drafts/.meta/foo.yaml`).
                let has_hidden_parent = asset_path_from_sidecar(&path)
                    .is_none_or(|owner| has_hidden_path_segment(&owner));
                if !has_hidden_parent {
                    sidecar_paths.push(path);
                }
                continue;
            }
            if has_hidden_path_segment(&path) {
                continue;
            }
            asset_set.insert(path.clone());
            asset_paths.push(path);
        }

        let mut report = SyncMetadataReport::default();

        for path in asset_paths {
            let normalized = match normalize_asset_rel_path(&path) {
                Ok(n) => n,
                Err(err) => {
                    report.skipped.push(SyncSkippedAsset {
                        path,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };

            let intrinsic = match self.reconstruct_intrinsic_meta(&normalized).await {
                Ok(meta) => meta,
                Err(err) => {
                    report.skipped.push(SyncSkippedAsset {
                        path: normalized,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };

            let mut rebuilt_corrupt_sidecar = false;
            let existing = match load_meta_from_disk(self.disk.as_ref(), &normalized).await {
                Ok(meta) => meta,
                Err(err) => {
                    if options.force {
                        rebuilt_corrupt_sidecar = true;
                        None
                    } else {
                        report.skipped.push(SyncSkippedAsset {
                            path: normalized,
                            reason: format!(
                                "existing sidecar could not be parsed (pass --force to rebuild): {err}"
                            ),
                        });
                        continue;
                    }
                }
            };

            let sidecar_path = match sidecar_path_for(&normalized) {
                Ok(p) => p,
                Err(err) => {
                    report.skipped.push(SyncSkippedAsset {
                        path: normalized,
                        reason: err.to_string(),
                    });
                    continue;
                }
            };

            match existing {
                None => {
                    if !options.dry_run {
                        let yaml = match serialize_sidecar_yaml(&intrinsic) {
                            Ok(y) => y,
                            Err(err) => {
                                report.skipped.push(SyncSkippedAsset {
                                    path: normalized,
                                    reason: err.to_string(),
                                });
                                continue;
                            }
                        };
                        if let Err(err) = self.disk.put(&sidecar_path, yaml.into_bytes()).await {
                            report.skipped.push(SyncSkippedAsset {
                                path: normalized,
                                reason: err.to_string(),
                            });
                            continue;
                        }
                    }
                    if rebuilt_corrupt_sidecar {
                        report.updated.push(normalized);
                    } else {
                        report.created.push(normalized);
                    }
                }
                Some(prev) => {
                    let intrinsic_changed = prev.mime != intrinsic.mime
                        || prev.bytes != intrinsic.bytes
                        || prev.content_hash != intrinsic.content_hash
                        || prev.width != intrinsic.width
                        || prev.height != intrinsic.height;

                    if !options.force && !intrinsic_changed {
                        report.unchanged.push(normalized);
                        continue;
                    }

                    let merged = AssetMeta {
                        alt: prev.alt,
                        caption: prev.caption,
                        credit: prev.credit,
                        focal_point: prev.focal_point,
                        width: intrinsic.width,
                        height: intrinsic.height,
                        mime: intrinsic.mime,
                        bytes: intrinsic.bytes,
                        content_hash: intrinsic.content_hash,
                        updated_at: Some(Utc::now()),
                        custom: prev.custom,
                    };
                    if !options.dry_run {
                        let yaml = match serialize_sidecar_yaml(&merged) {
                            Ok(y) => y,
                            Err(err) => {
                                report.skipped.push(SyncSkippedAsset {
                                    path: normalized,
                                    reason: err.to_string(),
                                });
                                continue;
                            }
                        };
                        if let Err(err) = self.disk.put(&sidecar_path, yaml.into_bytes()).await {
                            report.skipped.push(SyncSkippedAsset {
                                path: normalized,
                                reason: err.to_string(),
                            });
                            continue;
                        }
                    }
                    report.updated.push(normalized);
                }
            }
        }

        if options.prune {
            for sidecar_path in sidecar_paths {
                let Some(raw_owner) = asset_path_from_sidecar(&sidecar_path) else {
                    continue;
                };
                let Ok(owner_path) = normalize_asset_rel_path(&raw_owner) else {
                    continue;
                };
                if asset_set.contains(&owner_path) {
                    continue;
                }
                let owner_exists = match self.disk.exists(&owner_path).await {
                    Ok(exists) => exists,
                    Err(err) => {
                        report.skipped.push(SyncSkippedAsset {
                            path: sidecar_path,
                            reason: format!("could not check owner asset '{owner_path}': {err}"),
                        });
                        continue;
                    }
                };
                if !owner_exists {
                    if !options.dry_run
                        && let Err(err) = self.disk.delete(&sidecar_path).await
                    {
                        report.skipped.push(SyncSkippedAsset {
                            path: sidecar_path,
                            reason: format!("failed to delete orphaned sidecar: {err}"),
                        });
                        continue;
                    }
                    report.pruned.push(sidecar_path);
                }
            }
        }

        Ok(report)
    }
}

fn has_hidden_path_segment(path: &str) -> bool {
    path.split('/').any(|seg| seg.starts_with('.')) || is_reserved_private_path(path)
}

fn asset_path_from_sidecar(sidecar_path: &str) -> Option<String> {
    let trimmed = sidecar_path.trim().trim_start_matches('/');
    let without_yaml = trimmed
        .strip_suffix(".yaml")
        .or_else(|| trimmed.strip_suffix(".YAML"))?;
    let segments: Vec<&str> = without_yaml.split('/').collect();
    if segments.len() < 2 {
        return None;
    }
    let meta_idx = segments.len() - 2;
    if !segments[meta_idx].eq_ignore_ascii_case(crate::metadata::SIDECAR_DIR_NAME) {
        return None;
    }
    let filename = segments[segments.len() - 1];
    if filename.is_empty() {
        return None;
    }
    if meta_idx == 0 {
        Some(filename.to_owned())
    } else {
        Some(format!("{}/{filename}", segments[..meta_idx].join("/")))
    }
}

async fn load_meta_from_disk(
    disk: &dyn MediaDisk,
    path: &str,
) -> Result<Option<AssetMeta>, MediaError> {
    let normalized = normalize_asset_rel_path(path)?;
    let sidecar_path = sidecar_path_for(&normalized)?;
    let Some(raw_bytes) = disk
        .get_bytes(&sidecar_path, MAX_SIDECAR_BYTES as u64)
        .await?
    else {
        return Ok(None);
    };
    let raw_text = String::from_utf8(raw_bytes)
        .map_err(|err| MediaError::SidecarParse(format!("sidecar is not valid UTF-8: {err}")))?;
    parse_sidecar_yaml(&raw_text).map(Some)
}

fn normalize_dir_rel_path(dir: &str) -> Result<String, MediaError> {
    let trimmed = dir.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "." {
        return Ok(String::new());
    }
    normalize_asset_rel_path(trimmed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use stoke_core::config::StokeConfig;
    use stoke_core::schema::FieldValue;
    use tempfile::TempDir;

    /// Builds a valid minimal PNG with exact IHDR width and height.
    fn make_png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB
        bytes.extend_from_slice(&[0, 0, 0, 0]); // CRC placeholder (not validated by imagesize)
        bytes
    }

    /// Builds a valid minimal baseline JPEG with exact SOF0 width and height.
    fn make_jpeg(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&[0xFF, 0xD8]); // SOI
        bytes.extend_from_slice(&[
            0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01,
            0x00, 0x01, 0x00, 0x00,
        ]);
        bytes.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]); // SOF0
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&[0x01, 0x01, 0x11, 0x00]);
        bytes.extend_from_slice(&[0xFF, 0xD9]); // EOI
        bytes
    }

    /// Builds a valid minimal VP8X WebP with exact width and height.
    fn make_webp(width: u32, height: u32) -> Vec<u8> {
        let w = width - 1;
        let h = height - 1;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&22u32.to_le_bytes()); // file size - 8
        bytes.extend_from_slice(b"WEBP");
        bytes.extend_from_slice(b"VP8X");
        bytes.extend_from_slice(&10u32.to_le_bytes());
        bytes.extend_from_slice(&[0, 0, 0, 0]); // flags
        bytes.extend_from_slice(&[
            (w & 0xFF) as u8,
            ((w >> 8) & 0xFF) as u8,
            ((w >> 16) & 0xFF) as u8,
        ]);
        bytes.extend_from_slice(&[
            (h & 0xFF) as u8,
            ((h >> 8) & 0xFF) as u8,
            ((h >> 16) & 0xFF) as u8,
        ]);
        bytes
    }

    /// Builds a valid minimal GIF89a with exact width and height.
    fn make_gif(width: u16, height: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"GIF89a");
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0x80, 0x00, 0x00, 0x3B]);
        bytes
    }

    fn make_pdf() -> Vec<u8> {
        b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n".to_vec()
    }

    fn test_service(dir: &TempDir) -> MediaService {
        let disk = Arc::new(LocalMediaDisk::new(dir.path()));
        MediaService::new("public", disk, MediaConfig::default())
    }

    #[tokio::test]
    async fn uploads_valid_png_jpeg_webp_gif_and_pdf_with_exact_dimensions_and_sidecars() {
        let dir = TempDir::new().unwrap();
        let svc = test_service(&dir);

        let png = svc
            .upload("heroes/banner.png", make_png(1280, 720), Some("image/png"))
            .await
            .unwrap();
        assert_eq!(png.path, "heroes/banner.png");
        assert_eq!(png.url, "/assets/heroes/banner.png");
        let png_meta = png.meta.unwrap();
        assert_eq!(png_meta.width, Some(1280));
        assert_eq!(png_meta.height, Some(720));
        assert_eq!(png_meta.mime, "image/png");
        assert_eq!(png_meta.focal_point, [0.5, 0.5]);
        assert!(
            png_meta
                .content_hash
                .as_deref()
                .is_some_and(|h| h.len() == 64)
        );

        // Verify sidecar file exists on disk at `heroes/.meta/banner.png.yaml` with `mime_type`.
        let sidecar_raw =
            fs::read_to_string(dir.path().join("heroes/.meta/banner.png.yaml")).unwrap();
        assert!(sidecar_raw.contains("mime_type: image/png"));

        let jpg = svc
            .upload("photos/sunset.jpg", make_jpeg(800, 600), Some("image/jpeg"))
            .await
            .unwrap();
        assert_eq!(jpg.meta.as_ref().unwrap().width, Some(800));
        assert_eq!(jpg.meta.as_ref().unwrap().height, Some(600));
        assert_eq!(jpg.meta.as_ref().unwrap().mime, "image/jpeg");

        let webp = svc
            .upload("photos/card.webp", make_webp(640, 480), None)
            .await
            .unwrap();
        assert_eq!(webp.meta.as_ref().unwrap().width, Some(640));
        assert_eq!(webp.meta.as_ref().unwrap().height, Some(480));
        assert_eq!(webp.meta.as_ref().unwrap().mime, "image/webp");

        let gif = svc
            .upload("icons/spinner.gif", make_gif(64, 64), Some("image/gif"))
            .await
            .unwrap();
        assert_eq!(gif.meta.as_ref().unwrap().width, Some(64));
        assert_eq!(gif.meta.as_ref().unwrap().height, Some(64));
        assert_eq!(gif.meta.as_ref().unwrap().mime, "image/gif");

        let pdf = svc
            .upload("docs/brochure.pdf", make_pdf(), Some("application/pdf"))
            .await
            .unwrap();
        assert_eq!(pdf.meta.as_ref().unwrap().width, None);
        assert_eq!(pdf.meta.as_ref().unwrap().height, None);
        assert_eq!(pdf.meta.as_ref().unwrap().mime, "application/pdf");
    }

    #[tokio::test]
    async fn rejects_disguised_executables_scripts_html_and_mime_mismatches() {
        let dir = TempDir::new().unwrap();
        let svc = test_service(&dir);

        // Disguised ELF, Mach-O, Windows PE, shell shebang, and HTML payloads named `.jpg` / `.png`.
        let disguised_payloads: &[(&str, &[u8])] = &[
            ("evil-elf.jpg", b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00"),
            ("evil-macho.png", &[0xCF, 0xFA, 0xED, 0xFE, 0x07, 0x00]),
            ("evil-pe.jpg", b"MZ\x90\x00\x03\x00\x00\x00"),
            ("evil-sh.png", b"#!/bin/sh\nrm -rf /\n"),
            (
                "evil-html.jpg",
                b"<!DOCTYPE html><html><script>alert(1)</script></html>",
            ),
            ("evil-script.png", b"   <script>alert(1)</script>"),
        ];

        for (name, bytes) in disguised_payloads {
            let err = svc.upload(name, bytes.to_vec(), None).await.unwrap_err();
            assert!(
                matches!(err, MediaError::DisallowedMimeType { .. }),
                "expected DisallowedMimeType for {name}, got {err:?}"
            );
        }

        // PNG bytes uploaded with `.pdf` extension -> MimeMismatch.
        let ext_mismatch = svc
            .upload("fake.pdf", make_png(100, 100), None)
            .await
            .unwrap_err();
        assert!(matches!(ext_mismatch, MediaError::MimeMismatch { .. }));

        // PNG bytes declared as `image/jpeg` -> MimeMismatch.
        let declared_mismatch = svc
            .upload("real.png", make_png(100, 100), Some("image/jpeg"))
            .await
            .unwrap_err();
        assert!(matches!(declared_mismatch, MediaError::MimeMismatch { .. }));

        // Empty payload -> EmptyUpload.
        let empty = svc.upload("empty.png", Vec::new(), None).await.unwrap_err();
        assert!(matches!(empty, MediaError::EmptyUpload));
    }

    #[tokio::test]
    async fn rejects_oversized_uploads_oversized_dimensions_traversal_and_meta_paths() {
        let dir = TempDir::new().unwrap();
        let config = MediaConfig {
            max_upload_bytes: 64,
            max_width: 500,
            max_height: 500,
            ..Default::default()
        };
        let svc = MediaService::new("public", Arc::new(LocalMediaDisk::new(dir.path())), config);

        // Oversized upload bytes.
        let mut big_pdf = make_pdf();
        big_pdf.resize(128, b' ');
        assert!(matches!(
            svc.upload("big.pdf", big_pdf, None).await,
            Err(MediaError::FileTooLarge { .. })
        ));

        // Oversized image dimensions (width > 500).
        assert!(matches!(
            svc.upload("huge.png", make_png(1024, 400), None).await,
            Err(MediaError::DimensionsExceeded {
                width: 1024,
                height: 400,
                max_width: 500,
                max_height: 500,
            })
        ));

        // Path traversal & direct `.meta/` upload attempts.
        assert!(matches!(
            svc.upload("../escape.png", make_png(10, 10), None).await,
            Err(MediaError::InvalidPath(_))
        ));
        assert!(matches!(
            svc.upload(".meta/cover.png.yaml", make_png(10, 10), None)
                .await,
            Err(MediaError::InvalidPath(_))
        ));
        assert!(matches!(
            svc.upload("heroes/.meta/cover.png", make_png(10, 10), None)
                .await,
            Err(MediaError::InvalidPath(_))
        ));
    }

    #[tokio::test]
    async fn enforces_svg_reject_and_sanitize_policies() {
        let dir = TempDir::new().unwrap();
        let mut config = MediaConfig::default();
        config.allowed_mime_types.push("image/svg+xml".to_owned());

        let clean_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><!-- icon --><circle cx="12" cy="12" r="10"/></svg>"#;

        // Default `SvgUploadPolicy::Reject` blocks even clean SVGs when in `allowed_mime_types`.
        let reject_svc = MediaService::new(
            "public",
            Arc::new(LocalMediaDisk::new(dir.path())),
            config.clone(),
        );
        assert!(matches!(
            reject_svc
                .upload("logo.svg", clean_svg.to_vec(), None)
                .await,
            Err(MediaError::UnsafeSvg(_))
        ));

        // `SvgUploadPolicy::Sanitize` blocks XSS/XXE/external-href SVGs and accepts clean SVGs.
        let sanitize_svc = reject_svc.with_svg_policy(SvgUploadPolicy::Sanitize);

        let unsafe_svgs: &[(&str, &[u8])] = &[
            (
                "script.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#,
            ),
            (
                "onload.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg" onload="alert(1)"><rect width="10" height="10"/></svg>"#,
            ),
            (
                "xxe.svg",
                br#"<!DOCTYPE svg [<!ENTITY xxe SYSTEM "file:///etc/passwd">]><svg>&xxe;</svg>"#,
            ),
            (
                "js-href.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><a href="javascript:alert(1)"><text>x</text></a></svg>"#,
            ),
            (
                "entity-js.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><a href="&#x6a;avascript:alert(1)"><text>x</text></a></svg>"#,
            ),
            (
                "foreign.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><foreignObject><body xmlns="http://www.w3.org/1999/xhtml">hi</body></foreignObject></svg>"#,
            ),
            (
                "ext-href.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><image xlink:href="https://evil.example/tracker.png"/></svg>"#,
            ),
        ];

        for (name, payload) in unsafe_svgs {
            let err = sanitize_svc
                .upload(name, payload.to_vec(), None)
                .await
                .unwrap_err();
            assert!(
                matches!(err, MediaError::UnsafeSvg(_)),
                "expected UnsafeSvg for {name}, got {err:?}"
            );
        }

        // Clean SVG succeeds under `Sanitize`, stripping XML comments.
        let uploaded = sanitize_svc
            .upload("icons/logo.svg", clean_svg.to_vec(), Some("image/svg+xml"))
            .await
            .unwrap();
        assert_eq!(uploaded.meta.as_ref().unwrap().mime, "image/svg+xml");
        let stored = fs::read_to_string(dir.path().join("icons/logo.svg")).unwrap();
        assert!(!stored.contains("<!-- icon -->"));
        assert!(stored.contains("<circle cx=\"12\" cy=\"12\" r=\"10\"/>"));
    }

    #[tokio::test]
    async fn supports_wildcard_mime_allowlist() {
        let dir = TempDir::new().unwrap();
        let config = MediaConfig {
            allowed_mime_types: vec!["image/*".to_owned()],
            ..Default::default()
        };
        let svc = MediaService::new("public", Arc::new(LocalMediaDisk::new(dir.path())), config);

        assert!(svc.upload("ok.png", make_png(32, 32), None).await.is_ok());
        assert!(matches!(
            svc.upload("doc.pdf", make_pdf(), None).await,
            Err(MediaError::DisallowedMimeType { .. })
        ));
    }

    #[tokio::test]
    async fn list_folder_excludes_sidecars_and_update_meta_persists_focal_point() {
        let dir = TempDir::new().unwrap();
        let svc = test_service(&dir);

        svc.upload("root.png", make_png(100, 100), None)
            .await
            .unwrap();
        svc.upload("heroes/cover.jpg", make_jpeg(1920, 1080), None)
            .await
            .unwrap();
        svc.upload("heroes/sub/nested.webp", make_webp(320, 240), None)
            .await
            .unwrap();

        let mut custom = IndexMap::new();
        custom.insert(
            "photographer".to_owned(),
            FieldValue::String("Grace Hopper".to_owned()),
        );
        let updated = svc
            .update_meta(
                "heroes/cover.jpg",
                AssetMetaUpdate::new()
                    .with_alt(Some("Hero cover image"))
                    .with_caption(Some("Homepage banner"))
                    .with_credit(Some("Stoke Photo"))
                    .with_focal_point([0.2, 0.8])
                    .with_custom(custom.clone()),
            )
            .await
            .unwrap();
        assert_eq!(updated.alt_text(), Some("Hero cover image"));
        assert_eq!(updated.focal_point, [0.2, 0.8]);
        assert_eq!(updated.width, Some(1920));
        assert_eq!(updated.height, Some(1080));
        assert_eq!(updated.custom, custom);

        // Reload via `get_meta`.
        let reloaded = svc.get_meta("heroes/cover.jpg").await.unwrap().unwrap();
        assert_eq!(reloaded.focal_point, [0.2, 0.8]);
        assert_eq!(reloaded.alt_text(), Some("Hero cover image"));

        // Non-recursive root listing only returns `root.png` (no `.meta/*.yaml`).
        let root_items = svc.list_folder("", false).await.unwrap();
        assert_eq!(root_items.len(), 1);
        assert_eq!(root_items[0].path, "root.png");

        // Recursive root listing returns all 3 assets, zero `.meta/*.yaml` sidecars.
        let all_items = svc.list_folder("", true).await.unwrap();
        let paths: Vec<&str> = all_items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(
            paths,
            vec!["heroes/cover.jpg", "heroes/sub/nested.webp", "root.png"]
        );
        assert_eq!(all_items[0].meta.as_ref().unwrap().focal_point, [0.2, 0.8]);
    }

    async fn build_graph_with_asset_refs(asset_path: &str) -> (TempDir, ContentGraph) {
        let project = TempDir::new().unwrap();
        let root = project.path();

        fs::create_dir_all(root.join("blueprints/collections/articles")).unwrap();
        fs::create_dir_all(root.join("blocks")).unwrap();
        fs::create_dir_all(root.join("blueprints/globals")).unwrap();
        fs::create_dir_all(root.join("blueprints/taxonomies/tags")).unwrap();
        fs::create_dir_all(root.join("content/collections/articles")).unwrap();
        fs::create_dir_all(root.join("content/globals")).unwrap();
        fs::create_dir_all(root.join("content/taxonomies/tags")).unwrap();

        fs::write(
            root.join("blocks/hero_banner.yaml"),
            r#"
handle: hero_banner
title: Hero Banner
sections:
  main:
    display: Main
    fields:
      - handle: bg_image
        display: Background Image
        type: asset
        config:
          disk: public
"#,
        )
        .unwrap();

        fs::write(
            root.join("blueprints/collections/articles/article.yaml"),
            r#"
handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: cover
        display: Cover
        type: asset
        config:
          disk: public
      - handle: seo_group
        display: SEO Group
        type: group
        config:
          fields:
            - handle: og_image
              display: OG Image
              type: asset
              config:
                disk: public
      - handle: blocks
        display: Blocks
        type: replicator
        config:
          sets:
            - hero_banner
      - handle: body_aesop
        display: Body
        type: aesop
        config:
          sets:
            - hero_banner
"#,
        )
        .unwrap();

        fs::write(
            root.join("blueprints/globals/brand.yaml"),
            r#"
handle: brand
title: Brand
sections:
  main:
    display: Main
    fields:
      - handle: logo
        display: Logo
        type: asset
        config:
          disk: public
"#,
        )
        .unwrap();

        fs::write(
            root.join("blueprints/taxonomies/tags/tag.yaml"),
            r#"
handle: tag
title: Tag
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: icon
        display: Icon
        type: asset
        config:
          disk: public
"#,
        )
        .unwrap();

        fs::write(
            root.join("content/collections/articles/collection.yaml"),
            "title: Articles\nroute: /articles/{slug}\ndefault_blueprint: article\n",
        )
        .unwrap();

        fs::write(
            root.join("content/taxonomies/tags/taxonomy.yaml"),
            "title: Tags\nroute: /tags/{slug}\ndefault_blueprint: tag\n",
        )
        .unwrap();

        // Entry 1 references the asset via direct `cover` field.
        fs::write(
            root.join("content/collections/articles/direct-ref.md"),
            format!(
                "---\nid: entry-direct\ntitle: Direct Ref\nblueprint: article\ncover: {asset_path}\n---\nHello.\n"
            ),
        )
        .unwrap();

        // Entry 2 references the asset inside a nested `group` field.
        fs::write(
            root.join("content/collections/articles/group-ref.md"),
            format!(
                "---\nid: entry-group\ntitle: Group Ref\nblueprint: article\nseo_group:\n  og_image: {asset_path}\n---\nHello.\n"
            ),
        )
        .unwrap();

        // Entry 3 references the asset inside a `replicator` block.
        fs::write(
            root.join("content/collections/articles/block-ref.md"),
            format!(
                "---\nid: entry-block\ntitle: Block Ref\nblueprint: article\nblocks:\n  - id: blk1\n    type: hero_banner\n    enabled: true\n    bg_image: {asset_path}\n---\nHello.\n"
            ),
        )
        .unwrap();

        // Entry 4 references the asset inside an `aesop` inline set.
        fs::write(
            root.join("content/collections/articles/aesop-ref.md"),
            format!(
                "---\nid: entry-aesop\ntitle: Aesop Ref\nblueprint: article\nbody_aesop:\n  - kind: set\n    id: set1\n    type: hero_banner\n    enabled: true\n    values:\n      bg_image: {asset_path}\n---\nHello.\n"
            ),
        )
        .unwrap();

        // Entry 5 references a different asset.
        fs::write(
            root.join("content/collections/articles/other.md"),
            "---\nid: entry-other\ntitle: Other\nblueprint: article\ncover: heroes/other.png\n---\nHello.\n",
        )
        .unwrap();

        // Global set referencing the asset.
        fs::write(
            root.join("content/globals/brand.yaml"),
            format!("blueprint: brand\nlogo: {asset_path}\n"),
        )
        .unwrap();

        // Taxonomy term referencing the asset.
        fs::write(
            root.join("content/taxonomies/tags/featured.yaml"),
            format!("id: term-featured\ntitle: Featured\nblueprint: tag\nicon: {asset_path}\n"),
        )
        .unwrap();

        let graph = ContentGraph::build(root, StokeConfig::default())
            .await
            .unwrap();
        (project, graph)
    }

    #[tokio::test]
    async fn rename_and_delete_enforce_content_graph_backlinks_unless_forced() {
        let media_dir = TempDir::new().unwrap();
        let svc = test_service(&media_dir);

        svc.upload("heroes/cover.png", make_png(800, 600), None)
            .await
            .unwrap();
        svc.update_meta(
            "heroes/cover.png",
            AssetMetaUpdate::new()
                .with_alt(Some("Keep this alt"))
                .with_focal_point([0.3, 0.7]),
        )
        .await
        .unwrap();
        svc.upload("heroes/unused.png", make_png(200, 200), None)
            .await
            .unwrap();

        let (_project, graph) = build_graph_with_asset_refs("heroes/cover.png").await;

        let expected_refs = vec![
            "entry-aesop",
            "entry-block",
            "entry-direct",
            "entry-group",
            "global:default:brand",
            "term-featured",
        ];

        // Backlink finder locates direct, group, replicator, aesop set, global, and term references.
        let backlinks = find_asset_backlinks(&graph, "public", "heroes/cover.png");
        assert_eq!(backlinks, expected_refs);

        // Rename blocked when referenced and `force: false`.
        let rename_err = svc
            .rename(
                "heroes/cover.png",
                "heroes/cover-v2.png",
                Some(&graph),
                false,
            )
            .await
            .unwrap_err();
        match rename_err {
            MediaError::AssetReferenced {
                path,
                referencing_entries,
            } => {
                assert_eq!(path, "heroes/cover.png");
                assert_eq!(referencing_entries, expected_refs);
            }
            other => panic!("expected AssetReferenced, got {other:?}"),
        }
        assert!(svc.disk().exists("heroes/cover.png").await.unwrap());
        assert!(!svc.disk().exists("heroes/cover-v2.png").await.unwrap());

        // Delete blocked when referenced and `force: false`.
        assert!(matches!(
            svc.delete("heroes/cover.png", Some(&graph), false).await,
            Err(MediaError::AssetReferenced { .. })
        ));

        // Rename succeeds when `force: true`, preserving sidecar metadata and removing old files.
        let moved = svc
            .rename(
                "heroes/cover.png",
                "archive/cover-v2.png",
                Some(&graph),
                true,
            )
            .await
            .unwrap();
        assert_eq!(moved.path, "archive/cover-v2.png");
        assert_eq!(moved.url, "/assets/archive/cover-v2.png");
        assert_eq!(
            moved.meta.as_ref().unwrap().alt_text(),
            Some("Keep this alt")
        );
        assert_eq!(moved.meta.as_ref().unwrap().focal_point, [0.3, 0.7]);
        assert!(!svc.disk().exists("heroes/cover.png").await.unwrap());
        assert!(
            !svc.disk()
                .exists("heroes/.meta/cover.png.yaml")
                .await
                .unwrap()
        );
        assert!(svc.disk().exists("archive/cover-v2.png").await.unwrap());
        assert!(
            svc.disk()
                .exists("archive/.meta/cover-v2.png.yaml")
                .await
                .unwrap()
        );

        // Rename of unreferenced asset succeeds with `force: false`.
        let moved_unused = svc
            .rename(
                "heroes/unused.png",
                "heroes/renamed-unused.png",
                Some(&graph),
                false,
            )
            .await
            .unwrap();
        assert_eq!(moved_unused.path, "heroes/renamed-unused.png");

        // Rename to existing destination fails with AssetAlreadyExists.
        assert!(matches!(
            svc.rename(
                "heroes/renamed-unused.png",
                "archive/cover-v2.png",
                Some(&graph),
                false
            )
            .await,
            Err(MediaError::AssetAlreadyExists(_))
        ));

        // Delete of unreferenced asset removes both file and sidecar.
        svc.delete("heroes/renamed-unused.png", Some(&graph), false)
            .await
            .unwrap();
        assert!(
            !svc.disk()
                .exists("heroes/renamed-unused.png")
                .await
                .unwrap()
        );
        assert!(
            !svc.disk()
                .exists("heroes/.meta/renamed-unused.png.yaml")
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn update_meta_reconstructs_missing_sidecar_and_rejects_missing_asset() {
        let dir = TempDir::new().unwrap();
        let disk = Arc::new(LocalMediaDisk::new(dir.path()));
        // Place a raw PNG directly on the disk without a sidecar.
        disk.put("legacy/photo.png", make_png(640, 360))
            .await
            .unwrap();

        let svc = MediaService::new("public", disk, MediaConfig::default());
        assert!(svc.get_meta("legacy/photo.png").await.unwrap().is_none());

        let updated = svc
            .update_meta(
                "legacy/photo.png",
                AssetMetaUpdate::new()
                    .with_alt(Some("Legacy photo"))
                    .with_focal_point([0.1, 0.9]),
            )
            .await
            .unwrap();
        assert_eq!(updated.mime, "image/png");
        assert_eq!(updated.width, Some(640));
        assert_eq!(updated.height, Some(360));
        assert_eq!(updated.alt_text(), Some("Legacy photo"));
        assert_eq!(updated.focal_point, [0.1, 0.9]);

        assert!(matches!(
            svc.update_meta("missing.png", AssetMetaUpdate::new()).await,
            Err(MediaError::AssetNotFound(_))
        ));
    }

    #[tokio::test]
    async fn local_media_disk_enforces_max_bytes_url_encoding_and_avif_mp4_sniffing() {
        let dir = TempDir::new().unwrap();
        let disk = LocalMediaDisk::new(dir.path()).with_url_prefix("/media/");
        disk.put("folder/my file.png", make_png(16, 16))
            .await
            .unwrap();

        assert_eq!(
            disk.public_url("folder/my file.png").await.unwrap(),
            "/media/folder/my%20file.png"
        );
        assert!(matches!(
            disk.get_bytes("folder/my file.png", 8).await,
            Err(MediaError::FileTooLarge { .. })
        ));
        let meta = disk.metadata("folder/my file.png").await.unwrap().unwrap();
        assert_eq!(meta.content_type.as_deref(), Some("image/png"));

        // Verify AVIF & MP4 ISO BMFF magic-byte sniffing.
        let avif_ftyp = b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00mif1avif";
        assert_eq!(
            sniff_mime_type(avif_ftyp, "hero.avif").unwrap(),
            "image/avif"
        );
        let mp4_ftyp = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isommp41";
        assert_eq!(sniff_mime_type(mp4_ftyp, "clip.mp4").unwrap(), "video/mp4");
        let m4a_ftyp = b"\x00\x00\x00\x18ftypM4A \x00\x00\x02\x00isommp42";
        assert_eq!(
            sniff_mime_type(m4a_ftyp, "episode.m4a").unwrap(),
            "audio/mp4"
        );
        // Compatible-brand M4A (major `isom`, compatible `M4A `, no video brands) -> audio/mp4.
        let m4a_compat_ftyp = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00M4A mp42";
        assert_eq!(
            sniff_mime_type(m4a_compat_ftyp, "narration.m4a").unwrap(),
            "audio/mp4"
        );
        // Video MP4 carrying `avc1` alongside `M4A ` stays video/mp4.
        let mp4_avc_ftyp = b"\x00\x00\x00\x1cftypisom\x00\x00\x02\x00M4A avc1mp42";
        assert_eq!(
            sniff_mime_type(mp4_avc_ftyp, "clip.mp4").unwrap(),
            "video/mp4"
        );
        // Valid WebM EBML header (`DocType = "webm"`).
        let webm_hdr = b"\x1A\x45\xDF\xA3\x87\x42\x82\x84webm";
        assert_eq!(
            sniff_mime_type(webm_hdr, "clip.webm").unwrap(),
            "video/webm"
        );
        assert_eq!(
            sniff_mime_type(webm_hdr, "voice.weba").unwrap(),
            "audio/webm"
        );
        // Matroska EBML (`DocType = "matroska"`) renamed to `.webm` must be rejected!
        let mkv_hdr = b"\x1A\x45\xDF\xA3\x8B\x42\x82\x88matroska";
        assert!(matches!(
            sniff_mime_type(mkv_hdr, "fake.webm"),
            Err(MediaError::DisallowedMimeType { .. })
        ));
        let wav_hdr = b"RIFF\x24\x00\x00\x00WAVEfmt ";
        assert_eq!(sniff_mime_type(wav_hdr, "clip.wav").unwrap(), "audio/wav");
        let mp3_id3 = b"ID3\x03\x00\x00\x00\x00\x00\x00";
        assert_eq!(
            sniff_mime_type(mp3_id3, "narration.mp3").unwrap(),
            "audio/mpeg"
        );
        // UTF-16LE BOM must NOT sniff as MP3.
        assert!(matches!(
            sniff_mime_type(&[0xFF, 0xFE, 0x41, 0x00], "notes.mp3"),
            Err(MediaError::DisallowedMimeType { .. })
        ));
    }

    #[tokio::test]
    async fn upload_new_rejects_existing_asset_without_overwriting() {
        let dir = TempDir::new().unwrap();
        let service = test_service(&dir);
        let png1 = make_png(2, 2);
        let png2 = make_png(4, 4);

        service
            .upload_new("generated/unique.png", png1.clone(), Some("image/png"))
            .await
            .unwrap();
        let err = service
            .upload_new("generated/unique.png", png2, Some("image/png"))
            .await
            .unwrap_err();
        assert!(
            matches!(err, MediaError::AssetAlreadyExists(ref p) if p == "generated/unique.png")
        );

        let stored = service
            .disk()
            .get_bytes("generated/unique.png", 1024 * 1024)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored, png1);
    }

    #[tokio::test]
    async fn svg_allowlist_blocks_slash_tag_bypasses_css_escapes_and_non_svg_namespaces() {
        let dir = TempDir::new().unwrap();
        let config = MediaConfig {
            allowed_mime_types: vec!["image/svg+xml".to_owned()],
            ..Default::default()
        };
        let svc = MediaService::new("public", Arc::new(LocalMediaDisk::new(dir.path())), config)
            .with_svg_policy(SvgUploadPolicy::Sanitize);

        let adversarial_svgs: &[(&str, &[u8])] = &[
            (
                "slash-img.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><img/onerror=alert(1)/></svg>"#,
            ),
            (
                "slash-script.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><script/src=//evil.com/x.js/></svg>"#,
            ),
            (
                "slash-anchor.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><a/href="https://evil.com">click</a></svg>"#,
            ),
            (
                "css-escape-url.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><style>path { fill: u\72 l(https://evil.com/t.png); }</style><path d="M0 0"/></svg>"#,
            ),
            (
                "css-escape-import.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><style>@\69 mport "https://evil.com/x.css";</style><rect width="1" height="1"/></svg>"#,
            ),
            (
                "css-ws-url.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><rect style="background: url (https://evil.com/a.png)" width="1" height="1"/></svg>"#,
            ),
            (
                "xhtml-ns.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xhtml="http://www.w3.org/1999/xhtml"><rect width="1" height="1"/></svg>"#,
            ),
            (
                "xml-base.svg",
                br##"<svg xmlns="http://www.w3.org/2000/svg" xml:base="https://evil.com/"><a href="#x"><rect width="1" height="1"/></a></svg>"##,
            ),
            (
                "double-encoded-js.svg",
                br##"<svg xmlns="http://www.w3.org/2000/svg"><a href="&amp;#x6a;avascript:alert(1)"><text>x</text></a></svg>"##,
            ),
            (
                "unquoted-attr.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><rect width=10 height=10/></svg>"#,
            ),
        ];

        for (name, payload) in adversarial_svgs {
            let err = svc.upload(name, payload.to_vec(), None).await.unwrap_err();
            assert!(
                matches!(err, MediaError::UnsafeSvg(_)),
                "expected UnsafeSvg for adversarial vector {name}, got {err:?}"
            );
        }

        // Clean SVG with safe `<style>` and internal `#grad` `url(...)` succeeds.
        let safe_styled = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10"><defs><linearGradient id="g"><stop offset="0%"/></linearGradient></defs><style>.c { fill: url(#g); }</style><rect class="c" width="10" height="10"/></svg>"#;
        assert!(
            svc.upload("styled.svg", safe_styled.to_vec(), None)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn backlinks_expand_fieldset_imports_inside_group_fields() {
        let project = TempDir::new().unwrap();
        let root = project.path();
        fs::create_dir_all(root.join("fieldsets")).unwrap();
        fs::create_dir_all(root.join("blueprints/collections/pages")).unwrap();
        fs::create_dir_all(root.join("content/collections/pages")).unwrap();

        fs::write(
            root.join("fieldsets/media_meta.yaml"),
            r#"
handle: media_meta
title: Media Meta
fields:
  - handle: share_image
    display: Share Image
    type: asset
    config:
      disk: public
"#,
        )
        .unwrap();

        fs::write(
            root.join("blueprints/collections/pages/page.yaml"),
            r#"
handle: page
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
      - handle: seo_box
        display: SEO Box
        type: group
        config:
          fields:
            - import: media_meta
              prefix: og_
"#,
        )
        .unwrap();

        fs::write(
            root.join("content/collections/pages/collection.yaml"),
            "title: Pages\nroute: /{slug}\ndefault_blueprint: page\n",
        )
        .unwrap();
        fs::write(
            root.join("content/collections/pages/home.md"),
            "---\nid: page-imported-group\ntitle: Home\nblueprint: page\nseo_box:\n  og_share_image: heroes/imported.png\n---\nBody.\n",
        )
        .unwrap();

        let graph = ContentGraph::build(root, StokeConfig::default())
            .await
            .unwrap();
        let refs = find_asset_backlinks(&graph, "public", "heroes/imported.png");
        assert_eq!(refs, vec!["page-imported-group"]);
    }

    #[tokio::test]
    async fn upload_preserves_editorial_meta_accepts_image_jpg_and_supports_case_rename() {
        let dir = TempDir::new().unwrap();
        let svc = test_service(&dir);

        // `image/jpg` alias is normalized cleanly to `image/jpeg`.
        let uploaded = svc
            .upload("heroes/Banner.jpg", make_jpeg(640, 480), Some("image/jpg"))
            .await
            .unwrap();
        assert_eq!(uploaded.meta.as_ref().unwrap().mime, "image/jpeg");

        // Save editorial metadata.
        svc.update_meta(
            "heroes/Banner.jpg",
            AssetMetaUpdate::new()
                .with_alt(Some("Editorial Alt"))
                .with_credit(Some("Studio"))
                .with_focal_point([0.2, 0.8]),
        )
        .await
        .unwrap();

        // Re-uploading a replacement image preserves editorial metadata while refreshing dimensions.
        let replaced = svc
            .upload(
                "heroes/Banner.jpg",
                make_jpeg(1280, 720),
                Some("image/jpeg"),
            )
            .await
            .unwrap();
        let meta = replaced.meta.unwrap();
        assert_eq!(meta.alt_text(), Some("Editorial Alt"));
        assert_eq!(meta.credit.as_deref(), Some("Studio"));
        assert_eq!(meta.focal_point, [0.2, 0.8]);
        assert_eq!(meta.width, Some(1280));
        assert_eq!(meta.height, Some(720));

        // Case-only rename succeeds cleanly even on case-insensitive filesystems (macOS APFS).
        let renamed = svc
            .rename("heroes/Banner.jpg", "heroes/banner.jpg", None, false)
            .await
            .unwrap();
        assert_eq!(renamed.path, "heroes/banner.jpg");
        assert_eq!(
            renamed.meta.as_ref().unwrap().alt_text(),
            Some("Editorial Alt")
        );
        assert!(svc.disk().exists("heroes/banner.jpg").await.unwrap());
        let listed = svc.list_folder("heroes", false).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "heroes/banner.jpg");

        // Lowering `max_upload_bytes` does not block renaming existing older assets.
        let strict_cfg = MediaConfig {
            max_upload_bytes: 4,
            ..Default::default()
        };
        let stricter_svc = MediaService::new("public", Arc::clone(svc.disk()), strict_cfg);
        let moved = stricter_svc
            .rename("heroes/banner.jpg", "heroes/banner-final.jpg", None, false)
            .await
            .unwrap();
        assert_eq!(moved.path, "heroes/banner-final.jpg");
    }

    /// Helper to build a minimal valid WebM container with EBML header (`DocType = "webm"`),
    /// an unknown-size `Segment` (matching browser `MediaRecorder` captures), and `Tracks`
    /// containing the specified `(track_type, codec_id)` entries.
    fn make_webm_with_tracks(tracks: &[(u8, &[u8])]) -> Vec<u8> {
        fn ebml_vint_1b(len: usize) -> u8 {
            let b = u8::try_from(len).expect("len fits in u8");
            assert!(b < 127);
            0x80 | b
        }

        let mut out = Vec::new();
        // EBML header: DocType = "webm"
        out.extend_from_slice(b"\x1A\x45\xDF\xA3\x87\x42\x82\x84webm");
        // Segment (0x18538067) with unknown VINT size (0x01FFFFFFFFFFFFFF)
        out.extend_from_slice(&[
            0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);

        let mut tracks_body = Vec::new();
        for &(track_type, codec_id) in tracks {
            let mut entry_body = Vec::new();
            // TrackType (0x83), size 1
            entry_body.extend_from_slice(&[0x83, 0x81, track_type]);
            // CodecID (0x86)
            entry_body.push(0x86);
            entry_body.push(ebml_vint_1b(codec_id.len()));
            entry_body.extend_from_slice(codec_id);

            // TrackEntry (0xAE)
            tracks_body.push(0xAE);
            tracks_body.push(ebml_vint_1b(entry_body.len()));
            tracks_body.extend_from_slice(&entry_body);
        }

        // Tracks (0x1654AE6B)
        out.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        out.push(ebml_vint_1b(tracks_body.len()));
        out.extend_from_slice(&tracks_body);
        out
    }

    #[tokio::test]
    async fn audio_only_webm_recordings_sniff_and_upload_as_audio_webm_while_video_webm_stays_video()
     {
        let opus_webm = make_webm_with_tracks(&[(2, b"A_OPUS")]);
        let vorbis_webm = make_webm_with_tracks(&[(2, b"A_VORBIS")]);
        let video_webm = make_webm_with_tracks(&[(1, b"V_VP9"), (2, b"A_OPUS")]);

        assert_eq!(
            sniff_mime_type(&opus_webm, "recording.webm").unwrap(),
            "audio/webm"
        );
        assert_eq!(
            sniff_mime_type(&vorbis_webm, "interview.webm").unwrap(),
            "audio/webm"
        );
        assert_eq!(
            sniff_mime_type(&video_webm, "clip.webm").unwrap(),
            "video/webm"
        );
        // Video WebM disguised as `.weba` must fail extension consistency.
        assert!(matches!(
            sniff_mime_type(&video_webm, "disguised.weba"),
            Err(MediaError::MimeMismatch { .. })
        ));

        let dir = TempDir::new().unwrap();
        let audio_only_cfg = MediaConfig {
            allowed_mime_types: vec!["audio/*".to_owned()],
            ..Default::default()
        };
        let audio_svc = MediaService::new(
            "public",
            Arc::new(LocalMediaDisk::new(dir.path())),
            audio_only_cfg,
        );

        // Browser MediaRecorder `.webm` upload with `audio/webm;codecs=opus` succeeds.
        let rec = audio_svc
            .upload(
                "audio/voice-note.webm",
                opus_webm.clone(),
                Some("audio/webm;codecs=opus"),
            )
            .await
            .unwrap();
        assert_eq!(rec.meta.as_ref().unwrap().mime, "audio/webm");

        // OS-guessed `video/webm` declared MIME on audio-only `.webm` still uploads as `audio/webm`.
        let rec2 = audio_svc
            .upload("audio/os-guessed.webm", vorbis_webm, Some("video/webm"))
            .await
            .unwrap();
        assert_eq!(rec2.meta.as_ref().unwrap().mime, "audio/webm");

        // True video `.webm` cannot bypass an `audio/*` allowlist even if declared `audio/webm`.
        let err = audio_svc
            .upload("audio/sneaky-video.webm", video_webm, Some("audio/webm"))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            MediaError::DisallowedMimeType { ref mime } if mime == "video/webm"
        ));
    }

    #[tokio::test]
    async fn webm_ebml_sniffer_fails_closed_against_void_padding_complex_tracks_and_truncated_weba()
    {
        fn encode_ebml_vint_size(val: usize) -> Vec<u8> {
            if val < 127 {
                vec![0x80 | (val as u8)]
            } else if val < 16_383 {
                vec![0x40 | ((val >> 8) as u8), (val & 0xFF) as u8]
            } else {
                vec![
                    0x20 | ((val >> 16) as u8),
                    ((val >> 8) & 0xFF) as u8,
                    (val & 0xFF) as u8,
                ]
            }
        }

        fn make_track_entry(track_type: u8, codec_id: &[u8]) -> Vec<u8> {
            let mut body = Vec::new();
            body.extend_from_slice(&[0x83, 0x81, track_type]);
            body.push(0x86);
            body.extend_from_slice(&encode_ebml_vint_size(codec_id.len()));
            body.extend_from_slice(codec_id);
            let mut entry = vec![0xAE];
            entry.extend_from_slice(&encode_ebml_vint_size(body.len()));
            entry.extend_from_slice(&body);
            entry
        }

        let ebml_and_segment = |segment_body: &[u8]| -> Vec<u8> {
            let mut out = Vec::new();
            // EBML Header (`DocType = "webm"`)
            out.extend_from_slice(b"\x1A\x45\xDF\xA3\x87\x42\x82\x84webm");
            // Unknown-size Segment (`0x18538067`)
            out.extend_from_slice(&[
                0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
            ]);
            out.extend_from_slice(segment_body);
            out
        };

        // (a) Audio track + 63 `Void` (`0xEC`) elements + trailing video track exceeds
        // `MAX_TRACK_ENTRIES` (64), so `Tracks` is incomplete and MUST fail closed to `"video/webm"`.
        let mut padded_tracks_body = Vec::new();
        padded_tracks_body.extend_from_slice(&make_track_entry(2, b"A_OPUS"));
        for _ in 0..63 {
            // Void (0xEC), size 0 (0x80)
            padded_tracks_body.extend_from_slice(&[0xEC, 0x80]);
        }
        padded_tracks_body.extend_from_slice(&make_track_entry(1, b"V_VP9"));
        let mut seg_a = vec![0x16, 0x54, 0xAE, 0x6B];
        seg_a.extend_from_slice(&encode_ebml_vint_size(padded_tracks_body.len()));
        seg_a.extend_from_slice(&padded_tracks_body);
        let padded_video_webm = ebml_and_segment(&seg_a);

        assert_eq!(
            sniff_mime_type(&padded_video_webm, "padded.webm").unwrap(),
            "video/webm"
        );
        assert!(matches!(
            sniff_mime_type(&padded_video_webm, "padded.weba"),
            Err(MediaError::MimeMismatch { ref detected, .. }) if detected == "video/webm"
        ));

        // (b) Matroska `TrackType = 3` (`Complex`, muxed audio+video) MUST sniff as `"video/webm"`.
        let complex_webm = make_webm_with_tracks(&[(3, b"A_OPUS")]);
        assert_eq!(
            sniff_mime_type(&complex_webm, "complex.webm").unwrap(),
            "video/webm"
        );
        assert!(matches!(
            sniff_mime_type(&complex_webm, "complex.weba"),
            Err(MediaError::MimeMismatch { ref detected, .. }) if detected == "video/webm"
        ));

        // (c) `.weba` with 64 KiB `Void` padding before `Tracks` exceeds `MAX_SCAN_BYTES` (64 KiB),
        // so it MUST sniff as `"video/webm"` and fail `.weba` upload under an `audio/*` allowlist.
        let mut seg_c = Vec::new();
        seg_c.push(0xEC); // Void
        let void_len = 64 * 1024;
        seg_c.extend_from_slice(&encode_ebml_vint_size(void_len));
        seg_c.resize(seg_c.len() + void_len, 0u8);
        let audio_track = make_track_entry(2, b"A_OPUS");
        seg_c.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        seg_c.extend_from_slice(&encode_ebml_vint_size(audio_track.len()));
        seg_c.extend_from_slice(&audio_track);
        let huge_void_weba = ebml_and_segment(&seg_c);

        assert_eq!(
            sniff_mime_type(&huge_void_weba, "padded.webm").unwrap(),
            "video/webm"
        );
        assert!(matches!(
            sniff_mime_type(&huge_void_weba, "padded.weba"),
            Err(MediaError::MimeMismatch { ref detected, .. }) if detected == "video/webm"
        ));

        let dir = TempDir::new().unwrap();
        let audio_svc = MediaService::new(
            "public",
            Arc::new(LocalMediaDisk::new(dir.path())),
            MediaConfig {
                allowed_mime_types: vec!["audio/*".to_owned()],
                ..Default::default()
            },
        );
        let upload_err = audio_svc
            .upload("audio/sneaky.weba", huge_void_weba, Some("audio/webm"))
            .await
            .unwrap_err();
        assert!(
            matches!(upload_err, MediaError::MimeMismatch { ref detected, .. } if detected == "video/webm"),
            "expected MimeMismatch rejecting 64 KiB Void-padded .weba, got {upload_err:?}"
        );

        // (d) Genuine audio-only MediaRecorder `.webm` (both definite-size `Tracks` + `Cluster`
        // and unknown-size `Tracks` cleanly terminated by `Cluster`) still sniffs as `"audio/webm"`.
        let mut media_recorder_webm = make_webm_with_tracks(&[(2, b"A_OPUS")]);
        // Append Cluster (`0x1F43B675`) with unknown size + dummy frame bytes.
        media_recorder_webm.extend_from_slice(&[
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xE7, 0x81,
            0x00,
        ]);
        assert_eq!(
            sniff_mime_type(&media_recorder_webm, "recording.webm").unwrap(),
            "audio/webm"
        );

        let mut seg_unknown_tracks = vec![
            0x16, 0x54, 0xAE, 0x6B, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        seg_unknown_tracks.extend_from_slice(&make_track_entry(2, b"A_OPUS"));
        seg_unknown_tracks.extend_from_slice(&[
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        let unknown_tracks_terminated = ebml_and_segment(&seg_unknown_tracks);
        assert_eq!(
            sniff_mime_type(&unknown_tracks_terminated, "streamed.webm").unwrap(),
            "audio/webm"
        );

        // (e) Definite-size `Tracks #1 (A_OPUS)` + duplicate `Tracks #2 (V_VP9)` + `Cluster`
        //     MUST sniff as `"video/webm"` (and reject `.weba`).
        let opus_entry = make_track_entry(2, b"A_OPUS");
        let vp9_entry = make_track_entry(1, b"V_VP9");
        let mut seg_dup_definite = Vec::new();
        seg_dup_definite.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        seg_dup_definite.extend_from_slice(&encode_ebml_vint_size(opus_entry.len()));
        seg_dup_definite.extend_from_slice(&opus_entry);
        seg_dup_definite.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        seg_dup_definite.extend_from_slice(&encode_ebml_vint_size(vp9_entry.len()));
        seg_dup_definite.extend_from_slice(&vp9_entry);
        seg_dup_definite.extend_from_slice(&[
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        let dup_definite_webm = ebml_and_segment(&seg_dup_definite);
        assert_eq!(
            sniff_mime_type(&dup_definite_webm, "dup-tracks.webm").unwrap(),
            "video/webm"
        );
        assert!(matches!(
            sniff_mime_type(&dup_definite_webm, "dup-tracks.weba"),
            Err(MediaError::MimeMismatch { ref detected, .. }) if detected == "video/webm"
        ));

        // (f) Unknown-size `Tracks #1 (A_OPUS)` + sibling `Tracks #2 (V_VP9)` + `Cluster`
        //     MUST fail closed and sniff as `"video/webm"` (and reject `.weba`).
        let mut seg_dup_unknown = vec![
            0x16, 0x54, 0xAE, 0x6B, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ];
        seg_dup_unknown.extend_from_slice(&opus_entry);
        seg_dup_unknown.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        seg_dup_unknown.extend_from_slice(&encode_ebml_vint_size(vp9_entry.len()));
        seg_dup_unknown.extend_from_slice(&vp9_entry);
        seg_dup_unknown.extend_from_slice(&[
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        let dup_unknown_webm = ebml_and_segment(&seg_dup_unknown);
        assert_eq!(
            sniff_mime_type(&dup_unknown_webm, "dup-unknown.webm").unwrap(),
            "video/webm"
        );
        assert!(matches!(
            sniff_mime_type(&dup_unknown_webm, "dup-unknown.weba"),
            Err(MediaError::MimeMismatch { ref detected, .. }) if detected == "video/webm"
        ));

        // (g) Definite-size `Tracks #1 (A_OPUS)` + 64 `Void` siblings + `Tracks #2 (V_VP9)`
        //     exceeds `MAX_SEGMENT_CHILDREN` and MUST fail closed to `"video/webm"`.
        let mut seg_padded_after_tracks = Vec::new();
        seg_padded_after_tracks.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        seg_padded_after_tracks.extend_from_slice(&encode_ebml_vint_size(opus_entry.len()));
        seg_padded_after_tracks.extend_from_slice(&opus_entry);
        for _ in 0..64 {
            seg_padded_after_tracks.extend_from_slice(&[0xEC, 0x80]);
        }
        seg_padded_after_tracks.extend_from_slice(&[0x16, 0x54, 0xAE, 0x6B]);
        seg_padded_after_tracks.extend_from_slice(&encode_ebml_vint_size(vp9_entry.len()));
        seg_padded_after_tracks.extend_from_slice(&vp9_entry);
        seg_padded_after_tracks.extend_from_slice(&[
            0x1F, 0x43, 0xB6, 0x75, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ]);
        let padded_after_tracks_webm = ebml_and_segment(&seg_padded_after_tracks);
        assert_eq!(
            sniff_mime_type(&padded_after_tracks_webm, "padded-after.webm").unwrap(),
            "video/webm"
        );
    }

    #[tokio::test]
    async fn update_meta_with_etag_enforces_optimistic_concurrency_under_write_lock() {
        let dir = TempDir::new().unwrap();
        let svc = test_service(&dir);

        let uploaded = svc
            .upload("heroes/etag-test.png", make_png(120, 80), Some("image/png"))
            .await
            .unwrap();
        let initial_meta = uploaded.meta.expect("initial sidecar");
        let initial_etag = asset_meta_etag(&initial_meta).expect("initial etag");

        // 1. Wrong expected_etag fails with MediaError::EtagMismatch without touching disk.
        let mismatch = svc
            .update_meta_with_etag(
                "heroes/etag-test.png",
                AssetMetaUpdate::new().with_alt(Some("Should not apply")),
                Some("0000000000000000"),
            )
            .await
            .unwrap_err();
        match mismatch {
            MediaError::EtagMismatch {
                path,
                expected,
                actual,
            } => {
                assert_eq!(path, "heroes/etag-test.png");
                assert_eq!(expected, "0000000000000000");
                assert_eq!(actual, initial_etag);
            }
            other => panic!("expected EtagMismatch, got {other:?}"),
        }
        let still_initial = svc.get_meta("heroes/etag-test.png").await.unwrap().unwrap();
        assert_eq!(still_initial.alt, None);

        // 2. Matching expected_etag updates sidecar atomically and rotates ETag.
        let updated = svc
            .update_meta_with_etag(
                "heroes/etag-test.png",
                AssetMetaUpdate::new().with_alt(Some("Atomic alt update")),
                Some(&initial_etag),
            )
            .await
            .unwrap();
        assert_eq!(updated.alt_text(), Some("Atomic alt update"));
        let new_etag = asset_meta_etag(&updated).expect("new etag");
        assert_ne!(new_etag, initial_etag);

        // 3. Reusing the old ETag fails even on a no-op patch (check runs before no-op short-circuit).
        let stale_noop = svc
            .update_meta_with_etag(
                "heroes/etag-test.png",
                AssetMetaUpdate::new().with_alt(Some("Atomic alt update")),
                Some(&initial_etag),
            )
            .await
            .unwrap_err();
        assert!(matches!(stale_noop, MediaError::EtagMismatch { .. }));

        // 4. Matching new ETag with identical values preserves exact ETag (zero-byte diff).
        let unchanged = svc
            .update_meta_with_etag(
                "heroes/etag-test.png",
                AssetMetaUpdate::new().with_alt(Some("Atomic alt update")),
                Some(&new_etag),
            )
            .await
            .unwrap();
        assert_eq!(asset_meta_etag(&unchanged).as_deref(), Some(new_etag.as_str()));

        // 5. Missing sidecar fails with EtagMismatch (actual = "<none>") when expected_etag is Some.
        svc.disk()
            .put("heroes/no-sidecar.png", make_png(32, 32))
            .await
            .unwrap();
        let no_sidecar_err = svc
            .update_meta_with_etag(
                "heroes/no-sidecar.png",
                AssetMetaUpdate::new().with_alt(Some("Alt")),
                Some("some-etag"),
            )
            .await
            .unwrap_err();
        assert!(matches!(
            no_sidecar_err,
            MediaError::EtagMismatch { ref actual, .. } if actual == "<none>"
        ));
    }

    #[tokio::test]
    async fn find_all_asset_backlinks_matches_single_asset_finder_in_one_pass() {
        let (_project, graph) = build_graph_with_asset_refs("heroes/cover.png").await;
        let all = find_all_asset_backlinks(&graph, "public");
        assert_eq!(
            all.get("heroes/cover.png").cloned().unwrap_or_default(),
            find_asset_backlinks(&graph, "public", "heroes/cover.png")
        );
        assert_eq!(
            all.get("heroes/other.png").cloned().unwrap_or_default(),
            vec!["entry-other".to_owned()]
        );
    }
}
