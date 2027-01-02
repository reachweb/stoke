//! Object-safe storage compatibility adapter for Stoke media and asset delivery.
//!
//! Why this adapter exists:
//! 1. `laravel::storage::Disk::get()` enforces an 8 MiB read limit (`TooLarge`), whereas CMS
//!    media assets (high-res images, PDFs, audio/video) regularly exceed 8 MiB.
//!    [`LaravelStorageDisk`] uses `Disk::get_with_limit(path, max_bytes)` and maps `NotFound` to
//!    `Ok(None)`.
//! 2. `laravel::storage::disk(name)` panics outside a booted `laravel::context::Context`.
//!    [`LocalFsDisk`] wraps [`stoke_media::LocalMediaDisk`] to implement [`StokeDisk`] against a
//!    local root directory with strict path-traversal checks and zero framework context dependency
//!    so `stoke-media`, `stoke mcp`, and unit tests work identically outside HTTP requests.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};

use laravel::context::Context;
use laravel::storage::{self, Bytes, Disk, InvalidPath, NotFound, TooLarge};
use laravel::stream::TryStreamExt;
use stoke_media::{
    BoxFuture as MediaBoxFuture, LocalMediaDisk, MediaDisk, MediaError,
    StoredObjectMeta as MediaStoredObjectMeta,
};

/// Boxed `Send` future alias used by object-safe [`StokeDisk`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Stored object metadata returned by [`StokeDisk::metadata`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObjectMeta {
    /// Object size in bytes.
    pub size: u64,
    /// Best-effort MIME type if known by the backend.
    pub content_type: Option<String>,
}

/// Object-safe async storage trait insulating Stoke media services from `laravel::storage` 0.x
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

    /// Delete several files in a single batch where supported (e.g. S3 `DeleteObjects`).
    /// Missing files succeed silently. Defaults to best-effort sequential [`Self::delete`] calls
    /// that attempt every path before returning the first error so a single failure never orphans
    /// remaining objects in the batch.
    fn delete_many<'a>(&'a self, paths: &'a [String]) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let mut first_err = None;
            for path in paths {
                if let Err(err) = self.delete(path).await {
                    tracing::warn!(
                        target: "stoke::storage",
                        path = %path,
                        error = %err,
                        "failed deleting object during batch delete_many; continuing remaining paths"
                    );
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
            match first_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        })
    }

    /// List relative file paths under `dir` (pass `""` for the disk root).
    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>>;

    /// List relative subdirectory paths under `dir` (pass `""` for the disk root).
    fn list_directories<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>>;

    /// Create a directory (or S3 prefix marker) at relative `path`.
    fn create_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>>;

    /// Optional local host filesystem path for `path` (`""` for disk root), returning `Ok(None)`
    /// for remote object stores (e.g. S3) or outside an active application context.
    fn local_path(&self, path: &str) -> laravel::Result<Option<PathBuf>>;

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
/// Prefers the active task-local [`laravel::context::Context::current()`] (so per-request contexts
/// and `storage::fake(...)` test scopes always win) and falls back to an optional application
/// [`Context`] attached during boot/MCP initialization so spawned background tasks (such as
/// `rmcp::LocalSessionManager` Streamable HTTP sessions) can access S3 cleanly.
#[derive(Debug, Clone)]
pub struct LaravelStorageDisk {
    disk_name: String,
    fallback_context: Arc<OnceLock<Context>>,
    pinned_context: Arc<OnceLock<Context>>,
}

impl LaravelStorageDisk {
    /// Create an adapter targeting the named disk configured in `config::filesystems`.
    #[must_use]
    pub fn new(disk_name: impl Into<String>) -> Self {
        Self {
            disk_name: disk_name.into(),
            fallback_context: Arc::new(OnceLock::new()),
            pinned_context: Arc::new(OnceLock::new()),
        }
    }

    /// Create an adapter sharing an external fallback [`Context`] cell populated once the
    /// application boots.
    #[must_use]
    pub fn with_fallback_context(
        disk_name: impl Into<String>,
        fallback_context: Arc<OnceLock<Context>>,
    ) -> Self {
        Self {
            disk_name: disk_name.into(),
            fallback_context,
            pinned_context: Arc::new(OnceLock::new()),
        }
    }

    /// Create an adapter sharing both fallback and pinned [`Context`] cells.
    ///
    /// When `pinned_context` is populated (e.g., an external CLI `--path <DIR>` workspace),
    /// storage operations ALWAYS execute inside `pinned_context` instead of host CWD's active
    /// `Context::current()`, preventing cross-workspace bucket targeting.
    #[must_use]
    pub fn with_contexts(
        disk_name: impl Into<String>,
        fallback_context: Arc<OnceLock<Context>>,
        pinned_context: Arc<OnceLock<Context>>,
    ) -> Self {
        Self {
            disk_name: disk_name.into(),
            fallback_context,
            pinned_context,
        }
    }

    /// Attaches a fallback [`Context`] for spawned tasks lacking task-local context propagation.
    pub fn attach_fallback_context(&self, ctx: Context) {
        let _ = self.fallback_context.set(ctx);
    }

    /// Pins an isolated [`Context`] that takes precedence over task-local `Context::current()`.
    pub fn pin_context(&self, ctx: Context) {
        let _ = self.pinned_context.set(ctx);
    }

    /// The configured `laravel::storage` disk name.
    #[must_use]
    pub fn disk_name(&self) -> &str {
        &self.disk_name
    }

    fn resolve_in_current_context(&self) -> laravel::Result<Disk> {
        storage::disk(&self.disk_name)
    }

    async fn run_in_context<T, F, Fut>(&self, op: F) -> laravel::Result<T>
    where
        F: FnOnce(Disk) -> Fut,
        Fut: Future<Output = laravel::Result<T>>,
    {
        if let Some(pinned) = self.pinned_context.get().cloned() {
            let disk_name = self.disk_name.clone();
            return pinned
                .scope(async move {
                    let disk = storage::disk(&disk_name)?;
                    op(disk).await
                })
                .await;
        }
        if Context::current().is_some() {
            let disk = self.resolve_in_current_context()?;
            return op(disk).await;
        }
        if let Some(fallback) = self.fallback_context.get().cloned() {
            let disk_name = self.disk_name.clone();
            return fallback
                .scope(async move {
                    let disk = storage::disk(&disk_name)?;
                    op(disk).await
                })
                .await;
        }
        Err(std::io::Error::other(format!(
            "Laravel storage disk '{}' requires an active application Context",
            self.disk_name
        ))
        .into())
    }
}

impl StokeDisk for LaravelStorageDisk {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move { disk.put(path, bytes).await })
                .await
        })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, laravel::Result<Option<Bytes>>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move {
                match disk.get_with_limit(path, max_bytes).await {
                    Ok(bytes) => Ok(Some(bytes)),
                    Err(err) if err.is::<NotFound>() => Ok(None),
                    Err(err) => Err(err),
                }
            })
            .await
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<bool>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move { disk.exists(path).await })
                .await
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move { disk.delete(path).await })
                .await
        })
    }

    fn delete_many<'a>(&'a self, paths: &'a [String]) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            if paths.is_empty() {
                return Ok(());
            }
            self.run_in_context(|disk| async move { disk.delete_many(paths).await })
                .await
        })
    }

    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move {
                let stream = if recursive {
                    disk.all_files(dir)
                } else {
                    disk.files(dir)
                };
                let mut files: Vec<String> = stream.try_collect().await?;
                // Exclude S3 directory-marker objects (trailing `/`) so folder creation markers
                // never surface as zero-byte assets.
                files.retain(|path| !path.is_empty() && !path.ends_with('/'));
                files.sort();
                Ok(files)
            })
            .await
        })
    }

    fn list_directories<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move {
                let stream = if recursive {
                    disk.all_directories(dir)
                } else {
                    disk.directories(dir)
                };
                let mut dirs: Vec<String> = stream.try_collect().await?;
                dirs.sort();
                Ok(dirs)
            })
            .await
        })
    }

    fn create_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move { disk.make_directory(path).await })
                .await
        })
    }

    fn local_path(&self, path: &str) -> laravel::Result<Option<PathBuf>> {
        if self.pinned_context.get().is_some() {
            return Ok(None);
        }
        if Context::current().is_some() {
            return self.resolve_in_current_context()?.path(path);
        }
        Ok(None)
    }

    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, laravel::Result<Option<StoredObjectMeta>>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move {
                match disk.metadata(path).await {
                    Ok(meta) => Ok(Some(StoredObjectMeta {
                        size: meta.size,
                        content_type: meta.content_type,
                    })),
                    Err(err) if err.is::<NotFound>() => Ok(None),
                    Err(err) => Err(err),
                }
            })
            .await
        })
    }

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            self.run_in_context(|disk| async move { disk.url(path).await })
                .await
        })
    }
}

/// Standalone local-filesystem [`StokeDisk`] backed by [`stoke_media::LocalMediaDisk`].
///
/// Works without a booted `laravel::context::Context`, making it safe to use inside `stoke-media`,
/// standalone `stoke mcp` (`stdio`), and unit tests. Rejects absolute paths, `..` traversal,
/// backslashes, control characters, reserved temp prefixes, and symlink escapes.
#[derive(Debug, Clone)]
pub struct LocalFsDisk {
    inner: LocalMediaDisk,
}

impl LocalFsDisk {
    /// Create a standalone disk rooted at `root` with default public URL prefix `"/storage"`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            inner: LocalMediaDisk::new(root).with_url_prefix("/storage"),
        }
    }

    /// Override the URL prefix returned by [`StokeDisk::public_url`] (e.g. `"/media"`).
    #[must_use]
    pub fn with_url_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.inner = self.inner.with_url_prefix(prefix);
        self
    }

    /// Write files with owner-only `0o600` permissions on Unix via `atomic_write_bytes_private`
    /// (preserves `R11.1 §5.3` private form-upload security parity).
    #[must_use]
    pub fn with_private_permissions(mut self, private: bool) -> Self {
        self.inner = self.inner.with_private_permissions(private);
        self
    }

    /// The root directory on the host filesystem.
    #[must_use]
    pub fn root(&self) -> &Path {
        self.inner.root()
    }
}

fn map_media_err(err: MediaError) -> laravel::Error {
    laravel::Error::from(err)
}

impl StokeDisk for LocalFsDisk {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move { self.inner.put(path, bytes).await.map_err(map_media_err) })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, laravel::Result<Option<Bytes>>> {
        Box::pin(async move {
            self.inner
                .get_bytes(path, max_bytes)
                .await
                .map(|opt| opt.map(Bytes::from))
                .map_err(map_media_err)
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<bool>> {
        Box::pin(async move { self.inner.exists(path).await.map_err(map_media_err) })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move { self.inner.delete(path).await.map_err(map_media_err) })
    }

    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            self.inner
                .list_files(dir, recursive)
                .await
                .map_err(map_media_err)
        })
    }

    fn list_directories<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            self.inner
                .list_directories(dir, recursive)
                .await
                .map_err(map_media_err)
        })
    }

    fn create_directory<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            self.inner
                .create_directory(path)
                .await
                .map_err(map_media_err)
        })
    }

    fn local_path(&self, path: &str) -> laravel::Result<Option<PathBuf>> {
        Ok(self.inner.local_path(path))
    }

    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, laravel::Result<Option<StoredObjectMeta>>> {
        Box::pin(async move {
            self.inner
                .metadata(path)
                .await
                .map(|opt| {
                    opt.map(|meta| StoredObjectMeta {
                        size: meta.size,
                        content_type: meta.content_type,
                    })
                })
                .map_err(map_media_err)
        })
    }

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move { self.inner.public_url(path).await.map_err(map_media_err) })
    }
}

/// Thin bridge adapting any [`StokeDisk`] (including [`LaravelStorageDisk`] / S3 inside booted
/// Laravel Rust HTTP contexts) into a pure-Rust [`stoke_media::MediaDisk`].
#[derive(Clone)]
pub struct StokeDiskMediaAdapter {
    inner: Arc<dyn StokeDisk>,
}

impl std::fmt::Debug for StokeDiskMediaAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StokeDiskMediaAdapter")
            .finish_non_exhaustive()
    }
}

impl StokeDiskMediaAdapter {
    /// Wraps an `Arc<dyn StokeDisk>` as a [`StokeDiskMediaAdapter`].
    #[must_use]
    pub fn new(inner: Arc<dyn StokeDisk>) -> Self {
        Self { inner }
    }
}

/// Convenience helper converting an `Arc<dyn StokeDisk>` into an `Arc<dyn MediaDisk>` for
/// [`stoke_media::MediaService`].
#[must_use]
pub fn into_media_disk(disk: Arc<dyn StokeDisk>) -> Arc<dyn MediaDisk> {
    Arc::new(StokeDiskMediaAdapter::new(disk))
}

fn map_storage_err(err: laravel::Error) -> MediaError {
    if err.is::<InvalidPath>() {
        return MediaError::InvalidPath(err.to_string());
    }
    if let Some(media_err) = err.downcast_ref::<MediaError>() {
        match media_err {
            MediaError::InvalidPath(msg) => return MediaError::InvalidPath(msg.clone()),
            MediaError::FileTooLarge { size, max_bytes } => {
                return MediaError::FileTooLarge {
                    size: *size,
                    max_bytes: *max_bytes,
                };
            }
            _ => {}
        }
    }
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
    fn put<'a>(
        &'a self,
        path: &'a str,
        bytes: Vec<u8>,
    ) -> MediaBoxFuture<'a, Result<(), MediaError>> {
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

    fn delete_many<'a>(
        &'a self,
        paths: &'a [String],
    ) -> MediaBoxFuture<'a, Result<(), MediaError>> {
        Box::pin(async move { self.inner.delete_many(paths).await.map_err(map_storage_err) })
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

    fn list_directories<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> MediaBoxFuture<'a, Result<Vec<String>, MediaError>> {
        Box::pin(async move {
            self.inner
                .list_directories(dir, recursive)
                .await
                .map_err(map_storage_err)
        })
    }

    fn create_directory<'a>(&'a self, path: &'a str) -> MediaBoxFuture<'a, Result<(), MediaError>> {
        Box::pin(async move {
            self.inner
                .create_directory(path)
                .await
                .map_err(map_storage_err)
        })
    }

    fn local_path(&self, path: &str) -> Option<PathBuf> {
        self.inner.local_path(path).ok().flatten()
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
    async fn stoke_disk_media_adapter_round_trips_media_service_operations_and_preserves_errors() {
        let dir = TempDir::new().expect("temp dir");
        let stoke_disk: Arc<dyn StokeDisk> =
            Arc::new(LocalFsDisk::new(dir.path()).with_url_prefix("/assets"));
        let media_disk = into_media_disk(stoke_disk);

        // Verify typed error preservation (`FileTooLarge` & `InvalidPath`) across the bridge.
        media_disk
            .put("heroes/pixel.png", TINY_PNG.to_vec())
            .await
            .expect("put");
        assert!(matches!(
            media_disk.get_bytes("heroes/pixel.png", 8).await,
            Err(MediaError::FileTooLarge { max_bytes: 8, .. })
        ));
        assert!(matches!(
            media_disk.get_bytes("../escape.png", 1024).await,
            Err(MediaError::InvalidPath(_))
        ));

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
        assert_eq!(updated.alt_text(), Some("Hero pixel"));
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

    #[tokio::test]
    async fn laravel_storage_disk_returns_error_instead_of_panicking_outside_context() {
        let disk = LaravelStorageDisk::new("s3");
        assert!(
            disk.local_path("heroes/a.jpg")
                .expect("local_path")
                .is_none()
        );

        let exists_err = disk
            .exists("heroes/a.jpg")
            .await
            .expect_err("exists outside Context must return Err, not panic");
        assert!(
            exists_err.to_string().contains("Context"),
            "unexpected error: {exists_err}"
        );

        let get_err = disk
            .get_bytes("heroes/a.jpg", 1024)
            .await
            .expect_err("get_bytes outside Context must return Err, not panic");
        assert!(get_err.to_string().contains("Context"));

        let list_err = disk
            .list_files("", true)
            .await
            .expect_err("list_files outside Context must return Err, not panic");
        assert!(list_err.to_string().contains("Context"));
    }

    #[tokio::test]
    async fn laravel_storage_disk_uses_fallback_context_inside_spawned_tasks() {
        let app = laravel::Application::configure()
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .create();

        app.scope(async || {
            let fake = laravel::storage::fake("s3").expect("fake s3");
            fake.put("heroes/pixel.png", TINY_PNG.to_vec())
                .await
                .expect("seed fake s3");

            let ctx = laravel::context::Context::current().expect("active context");
            let disk = LaravelStorageDisk::new("s3");
            disk.attach_fallback_context(ctx);

            // `tokio::spawn` drops the task-local Context (just like `rmcp::LocalSessionManager`);
            // the attached fallback Context keeps S3 operations working cleanly.
            let disk_for_task = disk.clone();
            let listed = tokio::spawn(async move {
                assert!(laravel::context::Context::current().is_none());
                disk_for_task.list_files("", true).await
            })
            .await
            .expect("spawned task joined")
            .expect("list_files via fallback context");
            assert_eq!(listed, vec!["heroes/pixel.png".to_owned()]);

            let disk_for_read = disk.clone();
            let read_bytes =
                tokio::spawn(
                    async move { disk_for_read.get_bytes("heroes/pixel.png", 4096).await },
                )
                .await
                .expect("spawned read joined")
                .expect("get_bytes via fallback context");
            assert_eq!(read_bytes.as_deref(), Some(TINY_PNG));

            // Batch deletion via `laravel-rust v0.6.0`'s `Disk::delete_many` removes existing
            // files and tolerates missing paths cleanly.
            fake.put("heroes/second.png", TINY_PNG.to_vec())
                .await
                .expect("seed second");
            disk.delete_many(&[
                "heroes/pixel.png".to_owned(),
                "heroes/second.png".to_owned(),
                "heroes/does-not-exist.yaml".to_owned(),
            ])
            .await
            .expect("delete_many succeeds");
            assert!(!disk.exists("heroes/pixel.png").await.expect("exists"));
            assert!(!disk.exists("heroes/second.png").await.expect("exists"));
        })
        .await;
    }
}
