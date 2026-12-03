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

use std::fs;
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};

use laravel::storage::{self, Bytes, Disk, NotFound};
use laravel::stream::TryStreamExt;

/// Boxed `Send` future alias used by object-safe [`StokeDisk`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

const LARAVEL_TEMP_PREFIX: &str = ".laravel-storage-";
const STOKE_TEMP_PREFIX: &str = ".stoke-tmp-";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
            stream.try_collect().await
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

    /// Validate and normalize a relative storage path, returning a `/`-joined clean string and
    /// resolved host [`PathBuf`] inside `self.root`.
    fn resolve_path(&self, raw: &str, allow_empty: bool) -> laravel::Result<(String, PathBuf)> {
        let normalized = normalize_relative_path(raw, allow_empty)?;
        let full_path = if normalized.is_empty() {
            self.root.clone()
        } else {
            self.root.join(&normalized)
        };

        self.ensure_within_root(&full_path, raw)?;
        Ok((normalized, full_path))
    }

    /// Reject symlink escapes if `self.root` and any existing prefix of `target` can be
    /// canonicalized.
    fn ensure_within_root(&self, target: &Path, raw: &str) -> laravel::Result<()> {
        let Ok(canonical_root) = fs::canonicalize(&self.root) else {
            return Ok(());
        };

        let mut probe = target.to_path_buf();
        while !probe.exists() {
            if !probe.pop() {
                break;
            }
        }

        if probe.exists() {
            let canonical_probe = fs::canonicalize(&probe)?;
            if !canonical_probe.starts_with(&canonical_root) {
                return Err(laravel::Error::msg(format!(
                    "storage path `{}` escapes disk root",
                    raw.escape_debug()
                )));
            }
        }

        Ok(())
    }
}

impl StokeDisk for LocalFsDisk {
    fn put<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let (_, target) = self.resolve_path(path, false)?;
            let parent = target
                .parent()
                .ok_or_else(|| laravel::Error::msg("invalid target path without parent"))?;
            fs::create_dir_all(parent)?;
            self.ensure_within_root(parent, path)?;

            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp_name = format!("{STOKE_TEMP_PREFIX}{}-{seq}", std::process::id());
            let tmp_path = parent.join(tmp_name);

            if let Err(err) = fs::write(&tmp_path, &bytes) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err.into());
            }

            if let Err(err) = fs::rename(&tmp_path, &target) {
                let _ = fs::remove_file(&tmp_path);
                return Err(err.into());
            }

            Ok(())
        })
    }

    fn get_bytes<'a>(
        &'a self,
        path: &'a str,
        max_bytes: u64,
    ) -> BoxFuture<'a, laravel::Result<Option<Bytes>>> {
        Box::pin(async move {
            let (_, target) = self.resolve_path(path, false)?;
            let meta = match fs::metadata(&target) {
                Ok(meta) if meta.is_file() => meta,
                Ok(_) => return Ok(None),
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err.into()),
            };

            if meta.len() > max_bytes {
                return Err(laravel::Error::msg(format!(
                    "stored file `{}` ({} bytes) exceeds read limit of {max_bytes} bytes",
                    path.escape_debug(),
                    meta.len()
                )));
            }

            let data = match fs::read(&target) {
                Ok(data) => data,
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err.into()),
            };

            if data.len() as u64 > max_bytes {
                return Err(laravel::Error::msg(format!(
                    "stored file `{}` ({} bytes) exceeds read limit of {max_bytes} bytes",
                    path.escape_debug(),
                    data.len()
                )));
            }

            Ok(Some(Bytes::from(data)))
        })
    }

    fn exists<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<bool>> {
        Box::pin(async move {
            let (_, target) = self.resolve_path(path, false)?;
            match fs::metadata(&target) {
                Ok(meta) => Ok(meta.is_file()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
                Err(err) => Err(err.into()),
            }
        })
    }

    fn delete<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<()>> {
        Box::pin(async move {
            let (_, target) = self.resolve_path(path, false)?;
            match fs::remove_file(&target) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(err.into()),
            }
        })
    }

    fn list_files<'a>(
        &'a self,
        dir: &'a str,
        recursive: bool,
    ) -> BoxFuture<'a, laravel::Result<Vec<String>>> {
        Box::pin(async move {
            let (prefix, start_dir) = self.resolve_path(dir, true)?;
            let mut results = Vec::new();
            collect_files(&start_dir, &prefix, recursive, &mut results)?;
            results.sort();
            Ok(results)
        })
    }

    fn metadata<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, laravel::Result<Option<StoredObjectMeta>>> {
        Box::pin(async move {
            let (normalized, target) = self.resolve_path(path, false)?;
            let meta = match fs::metadata(&target) {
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
    }

    fn public_url<'a>(&'a self, path: &'a str) -> BoxFuture<'a, laravel::Result<String>> {
        Box::pin(async move {
            let (normalized, _) = self.resolve_path(path, false)?;
            Ok(format!("{}/{normalized}", self.url_prefix))
        })
    }
}

fn normalize_relative_path(raw: &str, allow_empty: bool) -> laravel::Result<String> {
    if raw.starts_with('/')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
        || Path::new(raw).is_absolute()
    {
        return Err(laravel::Error::msg(format!(
            "invalid storage path `{}`: must be a relative forward-slash path without control characters",
            raw.escape_debug()
        )));
    }

    let mut parts = Vec::new();
    for component in Path::new(raw).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(laravel::Error::msg(format!(
                    "invalid storage path `{}`: parent traversal or root prefix is forbidden",
                    raw.escape_debug()
                )));
            }
            Component::Normal(segment) => {
                let seg = segment.to_str().ok_or_else(|| {
                    laravel::Error::msg(format!(
                        "invalid storage path `{}`: path must be valid UTF-8",
                        raw.escape_debug()
                    ))
                })?;
                if seg.starts_with(LARAVEL_TEMP_PREFIX) || seg.starts_with(STOKE_TEMP_PREFIX) {
                    return Err(laravel::Error::msg(format!(
                        "invalid storage path `{}`: reserved temporary file prefix",
                        raw.escape_debug()
                    )));
                }
                parts.push(seg);
            }
        }
    }

    if parts.is_empty() && !allow_empty {
        return Err(laravel::Error::msg(format!(
            "invalid storage path `{}`: an object path is required",
            raw.escape_debug()
        )));
    }

    Ok(parts.join("/"))
}

fn collect_files(
    dir: &Path,
    prefix: &str,
    recursive: bool,
    out: &mut Vec<String>,
) -> laravel::Result<()> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };

    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let name = entry.file_name().into_string().map_err(|raw| {
            laravel::Error::msg(format!(
                "non-UTF-8 file name in storage directory: `{}`",
                raw.to_string_lossy()
            ))
        })?;
        if name.starts_with(LARAVEL_TEMP_PREFIX) || name.starts_with(STOKE_TEMP_PREFIX) {
            continue;
        }

        let relative = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };

        if file_type.is_dir() {
            if recursive {
                collect_files(&entry.path(), &relative, true, out)?;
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
