//! Object-safe storage compatibility adapter for Stoke media and asset delivery.
//!
//! Why this adapter exists:
//! 1. `laravel::storage::Disk::get()` enforces an 8 MiB read limit (`TooLarge`), whereas CMS
//!    media assets (high-res images, PDFs, audio/video) regularly exceed 8 MiB.
//!    [`LaravelStorageDisk`] uses `Disk::get_with_limit(path, max_bytes)` and maps `NotFound` to
//!    `Ok(None)`.
//! 2. `laravel::storage::disk(name)` panics outside a booted `laravel::context::Context`.
//!    [`LocalFsDisk`] implements the same [`StokeDisk`] trait against a local root directory with
//!    strict path-traversal checks and zero framework context dependency so `stoke-media`,
//!    `stoke mcp`, and unit tests work identically outside HTTP requests.

use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use laravel::storage::{self, Bytes, Disk, NotFound, TooLarge};
use laravel::stream::TryStreamExt;
use stoke_core::fs::{SafePath, SafePathError, atomic_write_bytes};
use stoke_media::{
    BoxFuture as MediaBoxFuture, MediaDisk, MediaError,
    StoredObjectMeta as MediaStoredObjectMeta,
};

/// Boxed `Send` future alias used by object-safe [`StokeDisk`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const LARAVEL_TEMP_PREFIX: &str = ".laravel-storage-";
const STOKE_TEMP_PREFIX: &str = ".stoke-tmp-";
const ATOMIC_TEMP_PREFIX: &str = ".tmp.";
const MAX_DIR_DEPTH: usize = 64;

/// Stored object metadata returned by [`StokeDisk::metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObjectMeta {
    /// Object size in bytes.
    pub size: u64,
    /// Best-effort MIME type if known by the backend.
    pub content_type: Option<String>,
}

/// Object-safe async storage trait insulating Stoke media services from `laravel::storage` 0.1.x
/// churn and `Context`-scoped panics.
pub trait StokeDisk: Send + Sync {
    /// Store `bytes` at relative `path`, creating parent directories as needed.
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, laravel::Result<()>>;

    /// Read up to `max_bytes` from `path`. Returns `Ok(None)` if the object does not exist, and
    /// returns an error if the object exceeds `max_bytes` or `path` is invalid.
    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, laravel::Result<Option<Bytes>>>;

    /// Return `true` if a file exists at `path`.
    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<bool>>;

    /// Delete the file at `path`. Succeeds if the file is already missing.
    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>>;

    /// List relative file paths under `dir` (pass `""` for the disk root).
    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>>;

    /// Inspect object metadata at `path`, returning `Ok(None)` if the object does not exist.
    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, laravel::Result<Option<StoredObjectMeta>>>;

    /// Compute the public URL for `path`.
    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<String>>;
}

/// Production [`StokeDisk`] adapter backed by a named `laravel::storage::Disk` (e.g. `"public"`
/// or `"s3"`).
///
/// Requires an active `laravel::context::Context` (HTTP request, queue job, console command, or
/// `Application::scope`).
#[derive(Debug, Clone)]
pub struct LaravelStorageDisk {
    disk_name: String,
}

impl LaravelStorageDisk {
    /// Create an adapter targeting the named disk configured in `config::filesystems`.
    #[must_use]
    pub fn new(disk_name: impl Into<String>) -> Self {
        Self {
            disk_name: disk_name.into(),
        }
    }

    /// The configured `laravel::storage` disk name.
    #[must_use]
    pub fn disk_name(&self) -> &str {
        &self.disk_name
    }

    fn resolve(&self) -> laravel::Result<Disk> {
        storage::disk(&self.disk_name)
    }
}

impl StokeDisk for LaravelStorageDisk {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move { self.resolve()?.put(path, bytes).await })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, laravel::Result<Option<Bytes>>> {
        Box::pin(async move {
            match self.resolve()?.get_with_limit(path, max_bytes).await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(err) if err.is::<NotFound>() => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<bool>> {
        Box::pin(async move { self.resolve()?.exists(path).await })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move { self.resolve()?.delete(path).await })
    }

    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            let disk = self.resolve()?;
            let stream = if recursive {
                disk.all_files(dir)
            } else {
                disk.files(dir)
            };
            let mut files: Vec<String> = stream.try_collect().await?;
            files.sort();
            Ok(files)
        })
    }

    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, laravel::Result<Option<StoredObjectMeta>>> {
        Box::pin(async move {
            match self.resolve()?.metadata(path).await {
                Ok(meta) => Ok(Some(StoredObjectMeta {
                    size: meta.size,
                    content_type: meta.content_type,
                })),
                Err(err) if err.is::<NotFound>() => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move { self.resolve()?.url(path).await })
    }
}

/// Standalone local-filesystem [`StokeDisk`] rooted at a [`PathBuf`].
///
/// Works without a booted `laravel::context::Context`, making it safe to use inside `stoke-media`,
/// standalone `stoke mcp` (`stdio`), and unit tests. Rejects absolute paths, `..` traversal,
/// backslashes, control characters, reserved temp prefixes, and symlink escapes.
#[derive(Debug, Clone)]
pub struct LocalFsDisk {
    root: PathBuf,
    url_prefix: String,
}

impl LocalFsDisk {
    /// Create a standalone disk rooted at `root` with default public URL prefix `"/storage"`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            url_prefix: "/storage".to_owned(),
        }
    }

    /// Override the URL prefix returned by [`StokeDisk::public_url`] (e.g. `"/media"`).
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
}

async fn run_blocking<T, F>(op: F) -> laravel::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> laravel::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(op)
        .await
        .map_err(|err| laravel::Error::msg(format!("storage blocking task failed: {err}")))?
}

impl StokeDisk for LocalFsDisk {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, laravel::Result<()>> {
        let root = self.root.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                validate_storage_segments(&path)?;
                fs::create_dir_all(&root)?;
                let safe = SafePath::resolve(&root, &path).map_err(laravel::Error::from)?;
                ensure_no_reserved_temp_segments(safe.relative(), &path)?;
                atomic_write_bytes(safe.as_path(), &bytes).map_err(laravel::Error::from)?;
                Ok(())
            })
            .await
        })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, laravel::Result<Option<Bytes>>> {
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
                    return Err(laravel::Error::msg(format!(
                        "stored file `{}` ({} bytes) exceeds read limit of {max_bytes} bytes",
                        path.escape_debug(),
                        meta.len()
                    )));
                }

                let initial_cap = usize::try_from(meta.len()).unwrap_or(0).min(1024 * 1024);
                let mut data = Vec::with_capacity(initial_cap);
                file.take(max_bytes.saturating_add(1))
                    .read_to_end(&mut data)?;

                if data.len() as u64 > max_bytes {
                    return Err(laravel::Error::msg(format!(
                        "stored file `{}` exceeds read limit of {max_bytes} bytes",
                        path.escape_debug(),
                    )));
                }

                Ok(Some(Bytes::from(data)))
            })
            .await
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<bool>> {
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

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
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
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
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
                        return Err(laravel::Error::msg(format!(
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
    ) -> BoxFuture<'a, laravel::Result<Option<StoredObjectMeta>>> {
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

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<String>> {
        let root = self.root.clone();
        let url_prefix = self.url_prefix.clone();
        let path = path.to_owned();
        Box::pin(async move {
            run_blocking(move || {
                let normalized = match resolve_if_root_exists(&root, &path)? {
                    Some(safe) => relative_slash_path(safe.relative())?,
                    // `SafePath::resolve` already validated the path syntax before checking `root`.
                    None => relative_slash_path(Path::new(&path))?,
                };
                let encoded = encode_url_path(&normalized);
                Ok(format!("{url_prefix}/{encoded}"))
            })
            .await
        })
    }
}

fn is_reserved_temp_name(name: &str) -> bool {
    name.starts_with(LARAVEL_TEMP_PREFIX)
        || name.starts_with(STOKE_TEMP_PREFIX)
        || name.starts_with(ATOMIC_TEMP_PREFIX)
}

fn validate_storage_segments(raw: &str) -> laravel::Result<()> {
    if raw.chars().any(char::is_control) {
        return Err(laravel::Error::msg(format!(
            "invalid storage path `{}`: control characters are forbidden",
            raw.escape_debug()
        )));
    }

    ensure_no_reserved_temp_segments(Path::new(raw), raw)
}

fn ensure_no_reserved_temp_segments(path: &Path, raw: &str) -> laravel::Result<()> {
    for component in path.components() {
        if let Component::Normal(segment) = component {
            let seg = segment.to_str().ok_or_else(|| {
                laravel::Error::msg(format!(
                    "invalid storage path `{}`: path must be valid UTF-8",
                    raw.escape_debug()
                ))
            })?;
            if is_reserved_temp_name(seg) {
                return Err(laravel::Error::msg(format!(
                    "invalid storage path `{}`: reserved temporary file prefix",
                    raw.escape_debug()
                )));
            }
        }
    }
    Ok(())
}

/// Resolve `raw` inside `root` using [`SafePath::resolve`].
///
/// Returns `Ok(None)` when `raw` passes syntax validation but `root` does not exist yet on disk.
/// All non-`NotFound` root errors and all path/symlink violations propagate as `Err`.
fn resolve_if_root_exists(root: &Path, raw: &str) -> laravel::Result<Option<SafePath>> {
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
        Err(err) => Err(err.into()),
    }
}

fn relative_slash_path(rel: &Path) -> laravel::Result<String> {
    let mut parts = Vec::new();
    for component in rel.components() {
        if let Component::Normal(segment) = component {
            let seg = segment.to_str().ok_or_else(|| {
                laravel::Error::msg(format!(
                    "non-UTF-8 path segment in storage path: `{}`",
                    rel.display()
                ))
            })?;
            parts.push(seg);
        }
    }
    Ok(parts.join("/"))
}

/// Percent-encode each `/`-separated path segment per RFC 3986 unreserved characters
/// (`A-Za-z0-9-._~`).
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
) -> laravel::Result<()> {
    if depth > MAX_DIR_DEPTH {
        return Err(laravel::Error::msg(format!(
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
            laravel::Error::msg(format!(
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

/// Thin bridge adapting any [`StokeDisk`] (including [`LaravelStorageDisk`] / S3 inside booted
/// Laravel Rust HTTP contexts) into a pure-Rust [`stoke_media::MediaDisk`].
#[derive(Clone)]
pub struct StokeDiskMediaAdapter {
    inner: Arc<dyn StokeDisk>,
}

impl std::fmt::Debug for StokeDiskMediaAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StokeDiskMediaAdapter").finish_non_exhaustive()
    }
}

impl StokeDiskMediaAdapter {
    /// Wraps an `Arc<dyn StokeDisk>` as a [`StokeDiskMediaAdapter`].
    #[must_use]
    pub fn new(inner: Arc<dyn StokeDisk>) -> Self {
        Self { inner }
    }

    /// Returns a shared reference to the underlying [`StokeDisk`].
    #[must_use]
    pub fn inner(&self) -> &Arc<dyn StokeDisk> {
        &self.inner
    }
}

/// Convenience helper converting an `Arc<dyn StokeDisk>` into an `Arc<dyn MediaDisk>` for
/// [`stoke_media::MediaService`].
#[must_use]
pub fn into_media_disk(disk: Arc<dyn StokeDisk>) -> Arc<dyn MediaDisk> {
    Arc::new(StokeDiskMediaAdapter::new(disk))
}

fn map_storage_err(err: laravel::Error) -> MediaError {
    MediaError::Storage(err.to_string())
}

fn map_read_err(err: laravel::Error, max_bytes: u64) -> MediaError {
    if err.is::<TooLarge>() {
        return MediaError::FileTooLarge {
            size: max_bytes.saturating_add(1),
            max_bytes,
        };
    }
    map_storage_err(err)
}

impl MediaDisk for StokeDiskMediaAdapter {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> MediaBoxFuture<'a, Result<(), MediaError>> {
        Box::pin(async move { self.inner.put(path, bytes).await.map_err(map_storage_err) })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> MediaBoxFuture<'a, Result<Option<Vec<u8>>, MediaError>> {
        Box::pin(async move {
            self.inner
                .get_bytes(path, max_bytes)
                .await
                .map(|opt| opt.map(|bytes| bytes.to_vec()))
                .map_err(|err| map_read_err(err, max_bytes))
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> MediaBoxFuture<'a, Result<bool, MediaError>> {
        Box::pin(async move { self.inner.exists(path).await.map_err(map_storage_err) })
    }

    fn delete<'a>(&'a self, path: &'a str) -> MediaBoxFuture<'a, Result<(), MediaError>> {
        Box::pin(async move { self.inner.delete(path).await.map_err(map_storage_err) })
    }

    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> MediaBoxFuture<'a, Result<Vec<String>, MediaError>> {
        Box::pin(async move {
            self.inner
                .list_files(dir, recursive)
                .await
                .map_err(map_storage_err)
        })
    }

    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> MediaBoxFuture<'a, Result<Option<MediaStoredObjectMeta>, MediaError>> {
        Box::pin(async move {
            self.inner
                .metadata(path)
                .await
                .map(|opt| {
                    opt.map(|meta| MediaStoredObjectMeta {
                        size: meta.size,
                        content_type: meta.content_type,
                    })
                })
                .map_err(map_storage_err)
        })
    }

    fn public_url<'a>(&'a self, path: &'a str) -> MediaBoxFuture<'a, Result<String, MediaError>> {
        Box::pin(async move { self.inner.public_url(path).await.map_err(map_storage_err) })
    }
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
        "mp4" => Some("video/mp4"),
        "pdf" => Some("application/pdf"),
        "png" => Some("image/png"),
        "svg" => Some("image/svg+xml"),
        "txt" => Some("text/plain"),
        "webp" => Some("image/webp"),
        "xml" => Some("application/xml"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stoke_core::config::MediaConfig;
    use stoke_media::{AssetMetaUpdate, MediaService};
    use tempfile::TempDir;

    /// Minimal valid 1x1 RGBA PNG header + payload readable by `imagesize`.
    const TINY_PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, // PNG signature
        0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D', b'R', // IHDR chunk
        0x00, 0x00, 0x00, 0x01, // width = 1
        0x00, 0x00, 0x00, 0x01, // height = 1
        0x08, 0x06, 0x00, 0x00, 0x00, // 8-bit RGBA
        0x1F, 0x15, 0xC4, 0x89, // IHDR CRC
        0x00, 0x00, 0x00, 0x00, b'I', b'E', b'N', b'D', // IEND chunk
        0xAE, 0x42, 0x60, 0x82, // IEND CRC
    ];

    #[tokio::test]
    async fn stoke_disk_media_adapter_round_trips_media_service_operations() {
        let dir = TempDir::new().expect("temp dir");
        let stoke_disk: Arc<dyn StokeDisk> = Arc::new(
            LocalFsDisk::new(dir.path()).with_url_prefix("/assets"),
        );
        let media_disk = into_media_disk(stoke_disk);
        let service = MediaService::new("public", media_disk, MediaConfig::default());

        let uploaded = service
            .upload("heroes/pixel.png", TINY_PNG.to_vec(), Some("image/png"))
            .await
            .expect("upload via StokeDiskMediaAdapter");
        assert_eq!(uploaded.path, "heroes/pixel.png");
        assert_eq!(uploaded.url, "/assets/heroes/pixel.png");
        let meta = uploaded.meta.expect("sidecar meta");
        assert_eq!(meta.width, Some(1));
        assert_eq!(meta.height, Some(1));
        assert_eq!(meta.mime, "image/png");

        let updated = service
            .update_meta(
                "heroes/pixel.png",
                AssetMetaUpdate::default()
                    .with_alt(Some("Hero pixel"))
                    .with_focal_point([0.25, 0.75]),
            )
            .await
            .expect("update meta");
        assert_eq!(updated.alt.as_deref(), Some("Hero pixel"));
        assert_eq!(updated.focal_point, [0.25, 0.75]);

        let listed = service
            .list_folder("heroes", false)
            .await
            .expect("list folder");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, "heroes/pixel.png");

        service
            .delete("heroes/pixel.png", None, false)
            .await
            .expect("delete asset");
        assert!(
            service
                .get_meta("heroes/pixel.png")
                .await
                .expect("get_meta after delete")
                .is_none()
        );
    }
}
