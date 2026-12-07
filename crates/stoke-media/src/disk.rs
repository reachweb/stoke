//! Pure-Rust media disk abstraction, MIME/magic-byte/SVG upload security, backlink checking,
//! and high-level [`MediaService`] manager.
//!
//! This crate intentionally has zero dependency on `laravel-rust` so `stoke mcp` (`stdio`) and
//! unit tests run cleanly without a booted `laravel::context::Context`. Production adapters in
//! the host application bridge `StokeDisk` (`laravel::storage`) to [`MediaDisk`].

use std::collections::BTreeSet;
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
use serde_json::Value;
use stoke_core::config::MediaConfig;
use stoke_core::fs::{SafePath, SafePathError, atomic_write_bytes};
use stoke_core::schema::{
    BardNode, BlueprintFieldEntry, FieldDefinition, FieldType, FieldValue, MAX_NESTING_DEPTH,
    ResolvedField,
};
use stoke_core::store::ContentGraph;
use thiserror::Error;
use tracing::warn;

use crate::metadata::{
    AssetMeta, AssetMetaUpdate, DEFAULT_FOCAL_POINT, MAX_SIDECAR_BYTES, is_reserved_temp_name,
    is_sidecar_path, normalize_asset_rel_path, parse_sidecar_yaml, serialize_sidecar_yaml,
    sidecar_path_for, validate_focal_point,
};

/// Boxed `Send` future alias used by object-safe [`MediaDisk`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const MAX_DIR_DEPTH: usize = 64;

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

    /// List relative file paths under `dir` (pass `""` for the disk root).
    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, Result<Vec<String>, MediaError>>;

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
}

impl LocalMediaDisk {
    /// Create a local disk rooted at `root` with default public URL prefix `"/assets"`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            url_prefix: "/assets".to_owned(),
        }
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
        Box::pin(async move {
            run_blocking(move || {
                validate_storage_segments(&path)?;
                fs::create_dir_all(&root)?;
                let safe = SafePath::resolve(&root, &path).map_err(map_safe_path_error)?;
                ensure_no_reserved_temp_segments(safe.relative(), &path)?;
                atomic_write_bytes(safe.as_path(), &bytes)
                    .map_err(|err| MediaError::Storage(err.to_string()))?;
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
        let name = entry.file_name().into_string().map_err(|raw| {
            MediaError::Storage(format!(
                "non-UTF-8 file name in storage directory: `{}`",
                raw.to_string_lossy()
            ))
        })?;
        if is_reserved_temp_name(&name) {
            continue;
        }

        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };

        if file_type.is_dir() {
            if recursive {
                collect_files(&entry.path(), &relative, true, depth + 1, out)?;
            }
        } else if file_type.is_file() {
            out.push(relative);
        }
    }

    Ok(())
}

fn guess_content_type(path: &str) -> Option<&'static str> {
    let ext = Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())?
        .to_ascii_lowercase();

    match ext.as_str() {
        "avif" => Some("image/avif"),
        "css" => Some("text/css"),
        "gif" => Some("image/gif"),
        "html" | "htm" => Some("text/html"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "js" | "mjs" => Some("text/javascript"),
        "json" => Some("application/json"),
        "md" | "markdown" => Some("text/markdown"),
        "mp4" | "m4v" => Some("video/mp4"),
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "svg" => Some("image/svg+xml"),
        "txt" => Some("text/plain"),
        "webp" => Some("image/webp"),
        "xml" => Some("application/xml"),
        _ => None,
    }
}

/// Policy controlling how `image/svg+xml` uploads are handled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SvgUploadPolicy {
    /// Reject all SVG uploads even if `image/svg+xml` appears in `allowed_mime_types`.
    #[default]
    Reject,
    /// Permit allowlisted SVG uploads only after strict XSS/XXE/script/external-URL validation
    /// and comment stripping.
    Sanitize,
}

/// Sniffs the real MIME type from magic bytes and verifies consistency with `file_name`.
///
/// Explicitly rejects executables, shell scripts, PHP scripts, and HTML documents regardless
/// of the supplied filename extension.
pub fn sniff_mime_type(bytes: &[u8], file_name: &str) -> Result<String, MediaError> {
    if bytes.is_empty() {
        return Err(MediaError::EmptyUpload);
    }

    // 1. Explicitly reject disguised executables, scripts, and HTML regardless of filename.
    if let Some(dangerous_mime) = detect_executable_or_script(bytes) {
        return Err(MediaError::DisallowedMimeType {
            mime: dangerous_mime.to_owned(),
        });
    }

    // 2. Sniff genuine binary or SVG signatures.
    let detected = detect_supported_magic(bytes).ok_or_else(|| MediaError::DisallowedMimeType {
        mime: "application/octet-stream".to_owned(),
    })?;

    // 3. Verify filename extension consistency when an extension is present.
    if let Some(ext) = Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        && !extension_matches_mime(&ext, detected)
    {
        let declared = guess_content_type(file_name)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("extension:.{ext}"));
        return Err(MediaError::MimeMismatch {
            declared,
            detected: detected.to_owned(),
        });
    }

    Ok(detected.to_owned())
}

fn detect_executable_or_script(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x7fELF") {
        return Some("application/x-elf");
    }
    if bytes.len() >= 4 {
        match &bytes[0..4] {
            [0xFE, 0xED, 0xFA, 0xCE]
            | [0xFE, 0xED, 0xFA, 0xCF]
            | [0xCE, 0xFA, 0xED, 0xFE]
            | [0xCF, 0xFA, 0xED, 0xFE]
            | [0xCA, 0xFE, 0xBA, 0xBE]
            | [0xBE, 0xBA, 0xFE, 0xCA] => return Some("application/x-mach-binary"),
            _ => {}
        }
    }
    if bytes.starts_with(b"MZ") {
        return Some("application/vnd.microsoft.portable-executable");
    }
    if bytes.starts_with(b"#!") {
        return Some("text/x-shellscript");
    }

    // Inspect leading text (stripping optional UTF-8 BOM and ASCII whitespace) for HTML/scripts.
    let trimmed = strip_bom_and_ascii_ws(bytes);
    let prefix_len = trimmed.len().min(64);
    let prefix_lower: Vec<u8> = trimmed[..prefix_len]
        .iter()
        .map(u8::to_ascii_lowercase)
        .collect();

    if prefix_lower.starts_with(b"<!doctype html")
        || starts_with_tag(&prefix_lower, b"<html")
        || starts_with_tag(&prefix_lower, b"<script")
    {
        return Some("text/html");
    }
    if prefix_lower.starts_with(b"<?php") {
        return Some("application/x-httpd-php");
    }

    None
}

fn detect_supported_magic(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 3 && bytes[0..3] == [0xFF, 0xD8, 0xFF] {
        return Some("image/jpeg");
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if let Some(bmff_mime) = detect_iso_bmff(bytes) {
        return Some(bmff_mime);
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if looks_like_svg(bytes) {
        return Some("image/svg+xml");
    }
    None
}

fn detect_iso_bmff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }

    let declared_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let box_end = if declared_size >= 12 {
        declared_size.min(bytes.len()).min(128)
    } else {
        bytes.len().min(64)
    };

    let major = &bytes[8..12];
    let mut brands: Vec<&[u8]> = vec![major];
    let mut offset = 16;
    while offset + 4 <= box_end {
        brands.push(&bytes[offset..offset + 4]);
        offset += 4;
    }

    if brands.iter().any(|b| matches!(*b, b"avif" | b"avis")) {
        return Some("image/avif");
    }
    if brands
        .iter()
        .any(|b| matches!(*b, b"isom" | b"mp41" | b"mp42" | b"M4V " | b"qt  " | b"iso2" | b"avc1"))
    {
        return Some("video/mp4");
    }

    None
}

fn looks_like_svg(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut rest = text.strip_prefix('\u{FEFF}').unwrap_or(text).trim_start();

    // Skip leading XML processing instructions, XML comments, and DOCTYPE declarations.
    loop {
        if let Some(after_pi) = rest.strip_prefix("<?") {
            let Some(end) = after_pi.find("?>") else {
                return false;
            };
            rest = after_pi[end + 2..].trim_start();
            continue;
        }
        if let Some(after_comment) = rest.strip_prefix("<!--") {
            let Some(end) = after_comment.find("-->") else {
                return false;
            };
            rest = after_comment[end + 3..].trim_start();
            continue;
        }
        let lower_prefix: String = rest.chars().take(10).collect::<String>().to_ascii_lowercase();
        if lower_prefix.starts_with("<!doctype") {
            if let Some(next_rest) = skip_doctype_declaration(rest) {
                rest = next_rest.trim_start();
                continue;
            }
            return false;
        }
        break;
    }

    let lower_head: Vec<u8> = rest
        .as_bytes()
        .iter()
        .take(16)
        .map(u8::to_ascii_lowercase)
        .collect();
    starts_with_tag(&lower_head, b"<svg")
}

fn skip_doctype_declaration(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    let mut in_subset = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'[' => in_subset = true,
            b']' => in_subset = false,
            b'>' if !in_subset => return Some(&input[i + 1..]),
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_bom_and_ascii_ws(mut bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        bytes = &bytes[3..];
    }
    while let Some(&first) = bytes.first() {
        if first.is_ascii_whitespace() {
            bytes = &bytes[1..];
        } else {
            break;
        }
    }
    bytes
}

fn starts_with_tag(lower: &[u8], tag: &[u8]) -> bool {
    if !lower.starts_with(tag) {
        return false;
    }
    match lower.get(tag.len()) {
        None => true,
        Some(&b) => b.is_ascii_whitespace() || b == b'>' || b == b'/',
    }
}

fn extension_matches_mime(ext: &str, mime: &str) -> bool {
    match mime {
        "image/jpeg" => matches!(ext, "jpg" | "jpeg"),
        "image/png" => ext == "png",
        "image/gif" => ext == "gif",
        "image/webp" => ext == "webp",
        "image/avif" => ext == "avif",
        "application/pdf" => ext == "pdf",
        "video/mp4" => matches!(ext, "mp4" | "m4v"),
        "image/svg+xml" => ext == "svg",
        _ => false,
    }
}

fn is_raster_image_mime(mime: &str) -> bool {
    matches!(
        mime,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp" | "image/avif"
    )
}

/// Checks whether `detected_mime` matches any entry in `allowlist` (supporting `"image/*"` wildcards).
#[must_use]
pub fn mime_matches_allowlist(detected_mime: &str, allowlist: &[String]) -> bool {
    let detected = detected_mime.trim().to_ascii_lowercase();
    let Some((det_type, _)) = detected.split_once('/') else {
        return false;
    };

    allowlist.iter().any(|entry| {
        let candidate = entry.trim().to_ascii_lowercase();
        if candidate == "*/*" || candidate == detected {
            return true;
        }
        if let Some(prefix) = candidate.strip_suffix("/*") {
            return prefix == det_type;
        }
        false
    })
}

/// Strictly validates and sanitizes SVG bytes, failing loud on XXE, scripts, event handlers,
/// foreignObject/embedded frames, dangerous URI schemes, or external URLs.
pub fn sanitize_svg_bytes(bytes: &[u8]) -> Result<Vec<u8>, MediaError> {
    if bytes.contains(&0) {
        return Err(MediaError::UnsafeSvg("SVG contains NUL bytes".to_owned()));
    }
    let raw = std::str::from_utf8(bytes)
        .map_err(|err| MediaError::UnsafeSvg(format!("SVG is not valid UTF-8: {err}")))?;
    let trimmed = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);

    // Strip XML comments first so hidden tokens inside or across comments cannot bypass checks.
    let without_comments = strip_xml_comments(trimmed)?;
    let lower_raw = without_comments.to_ascii_lowercase();
    let decoded_lower = decode_xml_entities(&without_comments).to_ascii_lowercase();

    for candidate in [&lower_raw, &decoded_lower] {
        if candidate.contains("<!doctype") {
            return Err(MediaError::UnsafeSvg(
                "<!DOCTYPE> declarations are forbidden in SVG uploads".to_owned(),
            ));
        }
        if candidate.contains("<!entity") {
            return Err(MediaError::UnsafeSvg(
                "<!ENTITY> declarations are forbidden in SVG uploads".to_owned(),
            ));
        }
        if candidate.contains("<?xml-stylesheet") || candidate.contains("<?import") {
            return Err(MediaError::UnsafeSvg(
                "external XML processing instructions are forbidden in SVG uploads".to_owned(),
            ));
        }
    }

    // Inspect every XML tag for forbidden element names, event handlers, and unsafe URIs.
    let mut saw_svg_root = false;
    let mut cursor = 0usize;
    let src = without_comments.as_str();
    while let Some(rel_start) = src[cursor..].find('<') {
        let start = cursor + rel_start;
        let Some(rel_end) = src[start..].find('>') else {
            return Err(MediaError::UnsafeSvg("malformed unclosed XML tag".to_owned()));
        };
        let end = start + rel_end;
        let tag_body = &src[start + 1..end];
        let tag_trimmed = tag_body.trim();

        if tag_trimmed.starts_with('?') {
            let pi_lower = tag_trimmed.to_ascii_lowercase();
            if !pi_lower.starts_with("?xml") {
                return Err(MediaError::UnsafeSvg(format!(
                    "disallowed processing instruction `<{tag_trimmed}>`"
                )));
            }
            cursor = end + 1;
            continue;
        }

        if tag_trimmed.starts_with('!') {
            return Err(MediaError::UnsafeSvg(
                "XML declarations/CDATA blocks are forbidden in SVG uploads".to_owned(),
            ));
        }

        let is_closing = tag_trimmed.starts_with('/');
        let name_and_attrs = tag_trimmed.trim_start_matches('/').trim_end_matches('/').trim();
        let raw_tag_name = name_and_attrs
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .unwrap_or("");
        let local_name = raw_tag_name
            .rsplit_once(':')
            .map_or(raw_tag_name, |(_, local)| local)
            .to_ascii_lowercase();

        if is_forbidden_svg_element(&local_name) {
            return Err(MediaError::UnsafeSvg(format!(
                "forbidden SVG element `<{local_name}>`"
            )));
        }
        if !is_closing && local_name == "svg" {
            saw_svg_root = true;
        }

        if !is_closing {
            let attrs_slice = name_and_attrs
                .get(raw_tag_name.len()..)
                .unwrap_or("")
                .trim();
            validate_svg_tag_attributes(attrs_slice)?;
        }

        cursor = end + 1;
    }

    if !saw_svg_root {
        return Err(MediaError::UnsafeSvg(
            "SVG payload does not contain a root `<svg>` element".to_owned(),
        ));
    }

    // Also inspect decoded text content (e.g. inside `<style>`) for dangerous URI/CSS directives.
    let collapsed = collapse_ascii_ws_and_controls(&decoded_lower);
    for forbidden in [
        "javascript:",
        "vbscript:",
        "data:text/html",
        "data:image/svg+xml",
        "data:application/xhtml",
        "expression(",
        "@import",
    ] {
        if collapsed.contains(forbidden) {
            return Err(MediaError::UnsafeSvg(format!(
                "forbidden directive `{forbidden}` in SVG content"
            )));
        }
    }

    if has_external_css_url(&decoded_lower) {
        return Err(MediaError::UnsafeSvg(
            "external CSS `url(...)` references are forbidden in SVG uploads".to_owned(),
        ));
    }

    let cleaned = without_comments.trim().to_owned();
    if cleaned.is_empty() {
        return Err(MediaError::UnsafeSvg("SVG content is empty after sanitization".to_owned()));
    }

    Ok(cleaned.into_bytes())
}

fn strip_xml_comments(input: &str) -> Result<String, MediaError> {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("<!--") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + 4..];
        let Some(end) = after.find("-->") else {
            return Err(MediaError::UnsafeSvg("unclosed XML comment in SVG".to_owned()));
        };
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    Ok(out)
}

fn is_forbidden_svg_element(local_name: &str) -> bool {
    matches!(
        local_name,
        "script"
            | "foreignobject"
            | "iframe"
            | "object"
            | "embed"
            | "applet"
            | "meta"
            | "link"
            | "base"
            | "form"
            | "input"
            | "handler"
            | "set"
            | "animate"
            | "animatetransform"
            | "animatemotion"
    )
}

fn validate_svg_tag_attributes(attrs: &str) -> Result<(), MediaError> {
    let bytes = attrs.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let attr_name = attrs[name_start..i].to_ascii_lowercase();
        let attr_local = attr_name
            .rsplit_once(':')
            .map_or(attr_name.as_str(), |(_, local)| local);

        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let mut attr_value = String::new();
        if i < bytes.len() && bytes[i] == b'=' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i >= bytes.len() {
                    return Err(MediaError::UnsafeSvg(format!(
                        "unterminated attribute value for `{attr_name}`"
                    )));
                }
                attr_value = attrs[val_start..i].to_owned();
                i += 1;
            } else {
                let val_start = i;
                while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                attr_value = attrs[val_start..i].to_owned();
            }
        }

        // Reject all `on*` inline event handler attributes (e.g. `onload`, `onclick`, `onerror`).
        if attr_local.len() >= 3
            && attr_local.starts_with("on")
            && attr_local[2..].bytes().all(|b| b.is_ascii_alphabetic())
        {
            return Err(MediaError::UnsafeSvg(format!(
                "inline event handler attribute `{attr_name}` is forbidden"
            )));
        }

        let decoded_val = decode_xml_entities(&attr_value);
        let decoded_trimmed = decoded_val.trim();
        let collapsed = collapse_ascii_ws_and_controls(&decoded_trimmed.to_ascii_lowercase());

        for forbidden in [
            "javascript:",
            "vbscript:",
            "data:text/html",
            "data:image/svg+xml",
            "data:application/xhtml",
        ] {
            if collapsed.contains(forbidden) {
                return Err(MediaError::UnsafeSvg(format!(
                    "attribute `{attr_name}` contains forbidden URI scheme `{forbidden}`"
                )));
            }
        }

        // Restrict `href` / `xlink:href` to internal `#fragment` references only.
        if attr_local == "href" && !decoded_trimmed.is_empty() && !decoded_trimmed.starts_with('#')
        {
            return Err(MediaError::UnsafeSvg(format!(
                "external `{attr_name}` URLs are forbidden in SVG uploads"
            )));
        }
    }

    Ok(())
}

fn has_external_css_url(lower_decoded: &str) -> bool {
    let mut rest = lower_decoded;
    while let Some(idx) = rest.find("url(") {
        let after = rest[idx + 4..].trim_start();
        let target = after
            .trim_start_matches(['"', '\''])
            .trim_start();
        if !target.starts_with('#') {
            return true;
        }
        rest = &rest[idx + 4..];
    }
    false
}

fn collapse_ascii_ws_and_controls(input: &str) -> String {
    input
        .chars()
        .filter(|c| !c.is_ascii_whitespace() && !c.is_control())
        .collect()
}

fn decode_xml_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        if let Some(semi) = after_amp.find(';') {
            let entity = &after_amp[..semi];
            if let Some(decoded_char) = decode_single_entity(entity) {
                out.push(decoded_char);
                rest = &after_amp[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

fn decode_single_entity(entity: &str) -> Option<char> {
    if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        let code = u32::from_str_radix(hex, 16).ok()?;
        return char::from_u32(code);
    }
    if let Some(dec) = entity.strip_prefix('#') {
        let code = dec.parse::<u32>().ok()?;
        return char::from_u32(code);
    }
    match entity.to_ascii_lowercase().as_str() {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "colon" => Some(':'),
        "tab" => Some('\t'),
        "newline" => Some('\n'),
        _ => None,
    }
}

/// Scans `graph` for all entries, terms, and global sets referencing `asset_path` on `disk_name`.
///
/// Walks Blueprint-resolved `FieldType::Asset`, `FieldType::Group`, `FieldType::Replicator`
/// blocks, and `FieldType::Bard` inline sets across entries, taxonomy terms, and global sets,
/// returning deterministically sorted referencing IDs.
#[must_use]
pub fn find_asset_backlinks(
    graph: &ContentGraph,
    disk_name: &str,
    asset_path: &str,
) -> Vec<String> {
    let Some(target_path) = normalize_ref_path(asset_path) else {
        return Vec::new();
    };

    let mut refs = BTreeSet::new();

    // 1. Entries
    for (entry_id, entry) in &graph.entries_by_id {
        let Some(bp) = graph.blueprint_for_entry(entry) else {
            continue;
        };
        let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
            continue;
        };
        if resolved_fields_reference_asset(
            graph,
            &resolved,
            &entry.data,
            disk_name,
            &target_path,
            0,
        ) {
            refs.insert(entry_id.clone());
        }
    }

    // 2. Taxonomy terms
    for (term_id, term) in &graph.terms_by_id {
        let Some(bp) = graph.blueprint_for_term(term) else {
            continue;
        };
        let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
            continue;
        };
        if resolved_fields_reference_asset(graph, &resolved, &term.data, disk_name, &target_path, 0)
        {
            refs.insert(term_id.clone());
        }
    }

    // 3. Global sets
    for ((site, handle), global) in &graph.globals {
        let Some(bp) = graph.blueprint_for_global(global) else {
            continue;
        };
        let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
            continue;
        };
        if resolved_fields_reference_asset(
            graph,
            &resolved,
            &global.data,
            disk_name,
            &target_path,
            0,
        ) {
            refs.insert(format!("global:{site}:{handle}"));
        }
    }

    refs.into_iter().collect()
}

fn resolved_fields_reference_asset(
    graph: &ContentGraph,
    fields: &[ResolvedField],
    data: &IndexMap<String, FieldValue>,
    target_disk: &str,
    target_path: &str,
    depth: usize,
) -> bool {
    if depth > MAX_NESTING_DEPTH {
        return false;
    }
    fields.iter().any(|rf| {
        field_def_references_asset(graph, &rf.field, data, target_disk, target_path, depth)
    })
}

fn field_defs_reference_asset(
    graph: &ContentGraph,
    fields: &[FieldDefinition],
    data: &IndexMap<String, FieldValue>,
    target_disk: &str,
    target_path: &str,
    depth: usize,
) -> bool {
    if depth > MAX_NESTING_DEPTH {
        return false;
    }
    fields.iter().any(|field| {
        field_def_references_asset(graph, field, data, target_disk, target_path, depth)
    })
}

fn field_def_references_asset(
    graph: &ContentGraph,
    field: &FieldDefinition,
    data: &IndexMap<String, FieldValue>,
    target_disk: &str,
    target_path: &str,
    depth: usize,
) -> bool {
    let Some(val) = data.get(&field.handle) else {
        return false;
    };

    match field.field_type {
        FieldType::Asset => {
            let field_disk = field
                .config
                .get("disk")
                .and_then(Value::as_str)
                .unwrap_or(&graph.config.storage.default_disk);
            if field_disk != target_disk {
                return false;
            }
            value_matches_asset_path(val, target_path)
        }
        FieldType::Group => {
            if let FieldValue::Map(child_map) = val
                && let Some(child_defs) = extract_group_field_defs(field)
            {
                return field_defs_reference_asset(
                    graph,
                    &child_defs,
                    child_map,
                    target_disk,
                    target_path,
                    depth + 1,
                );
            }
            false
        }
        FieldType::Replicator => {
            if let FieldValue::Replicator(blocks) = val {
                for block in blocks {
                    if let Some(block_bp) = graph.blocks.get(&block.block_type)
                        && let Ok(resolved) =
                            block_bp.resolve_fields(&graph.fieldsets, &graph.blocks)
                        && resolved_fields_reference_asset(
                            graph,
                            &resolved,
                            &block.values,
                            target_disk,
                            target_path,
                            depth + 1,
                        )
                    {
                        return true;
                    }
                }
            }
            false
        }
        FieldType::Bard => {
            if let FieldValue::Bard(nodes) = val {
                for node in nodes {
                    if let BardNode::Set {
                        block_type, values, ..
                    } = node
                        && let Some(block_bp) = graph.blocks.get(block_type)
                        && let Ok(resolved) =
                            block_bp.resolve_fields(&graph.fieldsets, &graph.blocks)
                        && resolved_fields_reference_asset(
                            graph,
                            &resolved,
                            values,
                            target_disk,
                            target_path,
                            depth + 1,
                        )
                    {
                        return true;
                    }
                }
            }
            false
        }
        _ => false,
    }
}

fn value_matches_asset_path(val: &FieldValue, target_path: &str) -> bool {
    match val {
        FieldValue::String(raw) => {
            normalize_ref_path(raw).is_some_and(|norm| norm == target_path)
        }
        FieldValue::List(items) => items.iter().any(|item| match item {
            FieldValue::String(raw) => {
                normalize_ref_path(raw).is_some_and(|norm| norm == target_path)
            }
            _ => false,
        }),
        _ => false,
    }
}

fn extract_group_field_defs(field: &FieldDefinition) -> Option<Vec<FieldDefinition>> {
    let raw = field.config.get("fields")?;
    if let Ok(defs) = serde_json::from_value::<Vec<FieldDefinition>>(raw.clone()) {
        return Some(defs);
    }
    if let Ok(entries) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()) {
        let defs = entries
            .into_iter()
            .filter_map(|entry| match entry {
                BlueprintFieldEntry::Inline(f) => Some(f),
                BlueprintFieldEntry::Import { .. } => None,
            })
            .collect();
        return Some(defs);
    }
    None
}

fn normalize_ref_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(seg) => parts.push(seg.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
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

/// High-level media manager wrapping a [`MediaDisk`] with upload validation, intrinsic
/// dimension extraction, strict YAML 1.2 sidecar persistence, and backlink-safe mutations.
#[derive(Clone)]
pub struct MediaService {
    disk_name: String,
    disk: Arc<dyn MediaDisk>,
    config: MediaConfig,
    svg_policy: SvgUploadPolicy,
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
    pub async fn upload(
        &self,
        rel_path: &str,
        bytes: Vec<u8>,
        declared_mime: Option<&str>,
    ) -> Result<AssetItem, MediaError> {
        let normalized_path = normalize_asset_rel_path(rel_path)?;
        let sidecar_path = sidecar_path_for(&normalized_path)?;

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
            let normalized_declared = raw_declared
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            if normalized_declared != detected_mime {
                return Err(MediaError::MimeMismatch {
                    declared: raw_declared.to_owned(),
                    detected: detected_mime,
                });
            }
        }

        // Enforce SVG policy even when `image/svg+xml` appears in `allowed_mime_types`.
        if detected_mime == "image/svg+xml" && self.svg_policy == SvgUploadPolicy::Reject {
            warn!(path = %normalized_path, "rejected SVG upload under SvgUploadPolicy::Reject");
            return Err(MediaError::UnsafeSvg(
                "SVG uploads are disabled by policy".to_owned(),
            ));
        }

        if !mime_matches_allowlist(&detected_mime, &self.config.allowed_mime_types) {
            return Err(MediaError::DisallowedMimeType {
                mime: detected_mime,
            });
        }

        let final_bytes = if detected_mime == "image/svg+xml" {
            match sanitize_svg_bytes(&bytes) {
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
            let dims = imagesize::blob_size(&final_bytes)
                .map_err(|err| MediaError::UnsupportedImageDimensions(err.to_string()))?;
            let width = u32::try_from(dims.width).map_err(|_| {
                MediaError::UnsupportedImageDimensions("image width exceeds u32".to_owned())
            })?;
            let height = u32::try_from(dims.height).map_err(|_| {
                MediaError::UnsupportedImageDimensions("image height exceeds u32".to_owned())
            })?;
            if width == 0 || height == 0 {
                return Err(MediaError::UnsupportedImageDimensions(
                    "image dimensions must be greater than zero".to_owned(),
                ));
            }
            if width > self.config.max_width || height > self.config.max_height {
                return Err(MediaError::DimensionsExceeded {
                    width,
                    height,
                    max_width: self.config.max_width,
                    max_height: self.config.max_height,
                });
            }
            (Some(width), Some(height))
        } else {
            (None, None)
        };

        let content_hash = blake3::hash(&final_bytes).to_hex().to_string();
        let meta = AssetMeta {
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
        };

        let sidecar_yaml = serialize_sidecar_yaml(&meta)?;
        let existed_before = self.disk.exists(&normalized_path).await?;

        self.disk.put(&normalized_path, final_bytes).await?;
        if let Err(err) = self
            .disk
            .put(&sidecar_path, sidecar_yaml.into_bytes())
            .await
        {
            if !existed_before {
                let _ = self.disk.delete(&normalized_path).await;
            }
            return Err(err);
        }

        let url = self.disk.public_url(&normalized_path).await?;
        Ok(AssetItem {
            path: normalized_path,
            disk: self.disk_name.clone(),
            url,
            meta: Some(meta),
        })
    }

    /// Lists all non-sidecar assets inside `dir` (`""` for root), hydrating optional `.meta/*.yaml`
    /// sidecars and public URLs.
    pub async fn list_folder(
        &self,
        dir: &str,
        recursive: bool,
    ) -> Result<Vec<AssetItem>, MediaError> {
        let normalized_dir = normalize_dir_rel_path(dir)?;
        let mut files = self.disk.list_files(&normalized_dir, recursive).await?;
        files.retain(|path| !is_sidecar_path(path));
        files.sort();

        let mut items = Vec::with_capacity(files.len());
        for path in files {
            let meta = match self.get_meta(&path).await {
                Ok(meta) => meta,
                Err(err) => {
                    warn!(path = %path, error = %err, "ignoring unreadable asset sidecar during list_folder");
                    None
                }
            };
            let url = self.disk.public_url(&path).await?;
            items.push(AssetItem {
                path,
                disk: self.disk_name.clone(),
                url,
                meta,
            });
        }
        Ok(items)
    }

    /// Reads and parses the `.meta/<filename>.yaml` sidecar for `path`, returning `Ok(None)` when
    /// no sidecar file exists.
    pub async fn get_meta(&self, path: &str) -> Result<Option<AssetMeta>, MediaError> {
        let normalized = normalize_asset_rel_path(path)?;
        let sidecar_path = sidecar_path_for(&normalized)?;
        let Some(raw_bytes) = self
            .disk
            .get_bytes(&sidecar_path, MAX_SIDECAR_BYTES as u64)
            .await?
        else {
            return Ok(None);
        };
        let raw_text = String::from_utf8(raw_bytes)
            .map_err(|err| MediaError::SidecarParse(format!("sidecar is not valid UTF-8: {err}")))?;
        parse_sidecar_yaml(&raw_text).map(Some)
    }

    /// Updates editable metadata fields on an existing asset without clobbering intrinsic
    /// `width`, `height`, `mime`, `bytes`, or `content_hash`.
    pub async fn update_meta(
        &self,
        path: &str,
        update: AssetMetaUpdate,
    ) -> Result<AssetMeta, MediaError> {
        let normalized = normalize_asset_rel_path(path)?;
        if let Some(focal) = update.focal_point {
            validate_focal_point(focal)?;
        }

        if !self.disk.exists(&normalized).await? {
            return Err(MediaError::AssetNotFound(normalized));
        }

        let mut meta = match self.get_meta(&normalized).await? {
            Some(existing) => existing,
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

        if !force
            && let Some(content_graph) = graph
        {
            let referencing_entries =
                find_asset_backlinks(content_graph, &self.disk_name, &normalized);
            if !referencing_entries.is_empty() {
                return Err(MediaError::AssetReferenced {
                    path: normalized,
                    referencing_entries,
                });
            }
        }

        if !self.disk.exists(&normalized).await? {
            return Err(MediaError::AssetNotFound(normalized));
        }

        self.disk.delete(&normalized).await?;
        self.disk.delete(&sidecar_path).await?;
        Ok(())
    }

    /// Renames or moves an asset and its sidecar metadata from `old_path` to `new_path`.
    ///
    /// Validates both paths, blocks with [`MediaError::AssetReferenced`] when referenced in
    /// `graph` unless `force` is `true`, verifies source exists and destination does not exist,
    /// writes bytes & sidecar to `new_path` with rollback on failure, and removes the old files.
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
        if self.disk.exists(&new_norm).await? {
            return Err(MediaError::AssetAlreadyExists(new_norm));
        }

        if !force
            && let Some(content_graph) = graph
        {
            let referencing_entries =
                find_asset_backlinks(content_graph, &self.disk_name, &old_norm);
            if !referencing_entries.is_empty() {
                return Err(MediaError::AssetReferenced {
                    path: old_norm,
                    referencing_entries,
                });
            }
        }

        let Some(bytes) = self
            .disk
            .get_bytes(&old_norm, self.config.max_upload_bytes)
            .await?
        else {
            return Err(MediaError::AssetNotFound(old_norm));
        };

        let mut meta = self.get_meta(&old_norm).await?;
        let sidecar_bytes = if let Some(ref mut m) = meta {
            m.updated_at = Some(Utc::now());
            Some(serialize_sidecar_yaml(m)?.into_bytes())
        } else {
            None
        };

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
        let _ = self.disk.delete(&old_sidecar).await;

        let url = self.disk.public_url(&new_norm).await?;
        Ok(AssetItem {
            path: new_norm,
            disk: self.disk_name.clone(),
            url,
            meta,
        })
    }

    async fn reconstruct_intrinsic_meta(&self, normalized: &str) -> Result<AssetMeta, MediaError> {
        let Some(bytes) = self
            .disk
            .get_bytes(normalized, self.config.max_upload_bytes)
            .await?
        else {
            return Err(MediaError::AssetNotFound(normalized.to_owned()));
        };

        let file_name = normalized.rsplit('/').next().unwrap_or(normalized);
        let mime = sniff_mime_type(&bytes, file_name)
            .ok()
            .or_else(|| guess_content_type(normalized).map(str::to_owned))
            .unwrap_or_else(|| "application/octet-stream".to_owned());

        let (width, height) = if is_raster_image_mime(&mime) {
            imagesize::blob_size(&bytes)
                .ok()
                .and_then(|dims| {
                    let w = u32::try_from(dims.width).ok()?;
                    let h = u32::try_from(dims.height).ok()?;
                    (w > 0 && h > 0).then_some((Some(w), Some(h)))
                })
                .unwrap_or((None, None))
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
        assert!(png_meta.content_hash.as_deref().is_some_and(|h| h.len() == 64));

        // Verify sidecar file exists on disk at `heroes/.meta/banner.png.yaml` with `mime_type`.
        let sidecar_raw = fs::read_to_string(dir.path().join("heroes/.meta/banner.png.yaml")).unwrap();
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
            ("evil-html.jpg", b"<!DOCTYPE html><html><script>alert(1)</script></html>"),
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
            svc.upload(".meta/cover.png.yaml", make_png(10, 10), None).await,
            Err(MediaError::InvalidPath(_))
        ));
        assert!(matches!(
            svc.upload("heroes/.meta/cover.png", make_png(10, 10), None).await,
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
            reject_svc.upload("logo.svg", clean_svg.to_vec(), None).await,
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

        svc.upload("root.png", make_png(100, 100), None).await.unwrap();
        svc.upload("heroes/cover.jpg", make_jpeg(1920, 1080), None)
            .await
            .unwrap();
        svc.upload("heroes/sub/nested.webp", make_webp(320, 240), None)
            .await
            .unwrap();

        let mut custom = IndexMap::new();
        custom.insert("photographer".to_owned(), FieldValue::String("Grace Hopper".to_owned()));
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
        assert_eq!(updated.alt.as_deref(), Some("Hero cover image"));
        assert_eq!(updated.focal_point, [0.2, 0.8]);
        assert_eq!(updated.width, Some(1920));
        assert_eq!(updated.height, Some(1080));
        assert_eq!(updated.custom, custom);

        // Reload via `get_meta`.
        let reloaded = svc.get_meta("heroes/cover.jpg").await.unwrap().unwrap();
        assert_eq!(reloaded.focal_point, [0.2, 0.8]);
        assert_eq!(reloaded.alt.as_deref(), Some("Hero cover image"));

        // Non-recursive root listing only returns `root.png` (no `.meta/*.yaml`).
        let root_items = svc.list_folder("", false).await.unwrap();
        assert_eq!(root_items.len(), 1);
        assert_eq!(root_items[0].path, "root.png");

        // Recursive root listing returns all 3 assets, zero `.meta/*.yaml` sidecars.
        let all_items = svc.list_folder("", true).await.unwrap();
        let paths: Vec<&str> = all_items.iter().map(|i| i.path.as_str()).collect();
        assert_eq!(paths, vec!["heroes/cover.jpg", "heroes/sub/nested.webp", "root.png"]);
        assert_eq!(
            all_items[0].meta.as_ref().unwrap().focal_point,
            [0.2, 0.8]
        );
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
      - handle: body_bard
        display: Body
        type: bard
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

        // Entry 4 references the asset inside a `bard` inline set.
        fs::write(
            root.join("content/collections/articles/bard-ref.md"),
            format!(
                "---\nid: entry-bard\ntitle: Bard Ref\nblueprint: article\nbody_bard:\n  - kind: set\n    id: set1\n    type: hero_banner\n    enabled: true\n    values:\n      bg_image: {asset_path}\n---\nHello.\n"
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
            "entry-bard",
            "entry-block",
            "entry-direct",
            "entry-group",
            "global:default:brand",
            "term-featured",
        ];

        // Backlink finder locates direct, group, replicator, bard set, global, and term references.
        let backlinks = find_asset_backlinks(&graph, "public", "heroes/cover.png");
        assert_eq!(backlinks, expected_refs);

        // Rename blocked when referenced and `force: false`.
        let rename_err = svc
            .rename("heroes/cover.png", "heroes/cover-v2.png", Some(&graph), false)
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
            .rename("heroes/cover.png", "archive/cover-v2.png", Some(&graph), true)
            .await
            .unwrap();
        assert_eq!(moved.path, "archive/cover-v2.png");
        assert_eq!(moved.url, "/assets/archive/cover-v2.png");
        assert_eq!(moved.meta.as_ref().unwrap().alt.as_deref(), Some("Keep this alt"));
        assert_eq!(moved.meta.as_ref().unwrap().focal_point, [0.3, 0.7]);
        assert!(!svc.disk().exists("heroes/cover.png").await.unwrap());
        assert!(!svc.disk().exists("heroes/.meta/cover.png.yaml").await.unwrap());
        assert!(svc.disk().exists("archive/cover-v2.png").await.unwrap());
        assert!(svc.disk().exists("archive/.meta/cover-v2.png.yaml").await.unwrap());

        // Rename of unreferenced asset succeeds with `force: false`.
        let moved_unused = svc
            .rename("heroes/unused.png", "heroes/renamed-unused.png", Some(&graph), false)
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
        assert!(!svc.disk().exists("heroes/renamed-unused.png").await.unwrap());
        assert!(!svc.disk().exists("heroes/.meta/renamed-unused.png.yaml").await.unwrap());
    }

    #[tokio::test]
    async fn update_meta_reconstructs_missing_sidecar_and_rejects_missing_asset() {
        let dir = TempDir::new().unwrap();
        let disk = Arc::new(LocalMediaDisk::new(dir.path()));
        // Place a raw PNG directly on the disk without a sidecar.
        disk.put("legacy/photo.png", make_png(640, 360)).await.unwrap();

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
        assert_eq!(updated.alt.as_deref(), Some("Legacy photo"));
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
        disk.put("folder/my file.png", make_png(16, 16)).await.unwrap();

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
        assert_eq!(sniff_mime_type(avif_ftyp, "hero.avif").unwrap(), "image/avif");
        let mp4_ftyp = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isommp41";
        assert_eq!(sniff_mime_type(mp4_ftyp, "clip.mp4").unwrap(), "video/mp4");
    }
}
