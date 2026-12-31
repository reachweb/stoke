//! Filesystem-backed [`ContentLoader`] supporting Markdown frontmatter and pure YAML entries.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, Utc};
use indexmap::IndexMap;
use serde_json::Value;

use crate::codec::{MAX_FRONTMATTER_BYTES, frontmatter_parse_options, parse_frontmatter};
use crate::config::StokeConfig;
use crate::fs::{SafePath, SafePathError};
use crate::loader::{BoxFuture, ContentLoader, LoaderError};
use crate::models::{
    CollectionConfig, Entry, is_effectively_empty_yaml, parse_flexible_datetime,
    parse_strict_naive_date, validate_site_handle, validate_snake_handle,
};
use crate::parallel::map_in_parallel;
use crate::schema::{EntryStatus, FieldValue};

/// Hard raw-file read cap before parsing a content entry (4 MiB).
pub const MAX_ENTRY_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Pure metadata envelope keys stripped from [`Entry::data`].
///
/// Both `title` and `slug` are intentionally preserved in `Entry::data` when present in
/// frontmatter/YAML so Blueprint validators find `data.title` and `data.slug`.
const ENTRY_STRIPPED_META_KEYS: &[&str] = &[
    "id",
    "blueprint",
    "status",
    "published_at",
    "origin_id",
    "updated_at",
    "updated_by",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryFormat {
    Markdown,
    Yaml,
}

/// Async filesystem [`ContentLoader`] reading `.md` and `.yaml` entries from `content/collections/`.
#[derive(Debug, Clone)]
pub struct FilesystemLoader {
    root: PathBuf,
    sites: Vec<String>,
    default_site: String,
}

impl FilesystemLoader {
    /// Creates a single-site [`FilesystemLoader`] rooted at `root` with site `"default"`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            sites: vec!["default".to_owned()],
            default_site: "default".to_owned(),
        }
    }

    /// Creates a [`FilesystemLoader`] configured with explicit site handles and default fallback site.
    #[must_use]
    pub fn with_sites(
        root: impl Into<PathBuf>,
        sites: Vec<String>,
        default_site: impl Into<String>,
    ) -> Self {
        let default_site = default_site.into();
        let sites = if sites.is_empty() {
            vec![default_site.clone()]
        } else {
            sites
        };
        Self {
            root: root.into(),
            sites,
            default_site,
        }
    }

    /// Creates a [`FilesystemLoader`] wired from a loaded [`StokeConfig`].
    #[must_use]
    pub fn from_config(root: impl Into<PathBuf>, config: &StokeConfig) -> Self {
        let sites: Vec<String> = config.sites.iter().map(|s| s.handle.clone()).collect();
        let default_site = config
            .default_site()
            .map(|s| s.handle.clone())
            .or_else(|| sites.first().cloned())
            .unwrap_or_else(|| "default".to_owned());
        Self::with_sites(root, sites, default_site)
    }

    /// Returns the workspace root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the configured site handles.
    #[must_use]
    pub fn sites(&self) -> &[String] {
        &self.sites
    }

    /// Returns the configured default site handle.
    #[must_use]
    pub fn default_site(&self) -> &str {
        &self.default_site
    }

    /// Loads a single entry file at workspace-relative `rel_path` using `config` and `site`.
    pub async fn load_entry_with_config(
        &self,
        rel_path: &str,
        config: &CollectionConfig,
        site: &str,
    ) -> Result<Entry, LoaderError> {
        let loader = self.clone();
        let rel_owned = rel_path.to_owned();
        let collection = config.handle.clone();
        let default_blueprint = config.default_blueprint.clone();
        let site_owned = site.to_owned();

        run_blocking(move || {
            validate_snake_handle("collection", &collection).map_err(|err| {
                LoaderError::InvalidEntryPath {
                    path: PathBuf::from(&rel_owned),
                    message: err.to_string(),
                }
            })?;
            validate_site_handle(&site_owned).map_err(|err| LoaderError::InvalidEntryPath {
                path: PathBuf::from(&rel_owned),
                message: err.to_string(),
            })?;
            let safe_path = SafePath::resolve(&loader.root, &rel_owned)?;
            load_entry_from_safe_path(
                &safe_path,
                &collection,
                &site_owned,
                default_blueprint.as_deref(),
            )
        })
        .await
    }

    fn load_collection_sync(&self, config: &CollectionConfig) -> Result<Vec<Entry>, LoaderError> {
        validate_snake_handle("collection", &config.handle).map_err(|err| {
            LoaderError::InvalidEntryPath {
                path: PathBuf::from(&config.handle),
                message: err.to_string(),
            }
        })?;
        let collection_rel = format!("content/collections/{}", config.handle);
        let dir_safe = SafePath::resolve(&self.root, &collection_rel)?;

        match std::fs::metadata(dir_safe.as_path()) {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(LoaderError::InvalidEntryPath {
                        path: dir_safe.into_path_buf(),
                        message: "collection path is not a directory".to_owned(),
                    });
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(source) => {
                return Err(LoaderError::Io {
                    path: dir_safe.into_path_buf(),
                    source,
                });
            }
        }

        let active_sites: &[String] = if config.sites.is_empty() {
            &self.sites
        } else {
            &config.sites
        };
        for site in active_sites {
            validate_site_handle(site).map_err(|err| LoaderError::InvalidEntryPath {
                path: PathBuf::from(format!("{collection_rel}/{site}")),
                message: err.to_string(),
            })?;
        }

        let mut entries = Vec::new();
        let default_bp = config.default_blueprint.as_deref();

        if active_sites.len() > 1 {
            // Multi-site: scan each configured `{site}/` subfolder plus root fallback entries.
            for site in active_sites {
                let site_rel = format!("{collection_rel}/{site}");
                let site_entries = self.scan_entry_dir(
                    &site_rel,
                    &config.handle,
                    site,
                    default_bp,
                    true,
                )?;
                entries.extend(site_entries);
            }

            let root_fallback_site = if active_sites.iter().any(|s| s == &self.default_site) {
                self.default_site.as_str()
            } else {
                active_sites[0].as_str()
            };
            let root_fallback_entries = self.scan_entry_dir(
                &collection_rel,
                &config.handle,
                root_fallback_site,
                default_bp,
                false,
            )?;
            entries.extend(root_fallback_entries);
        } else {
            // Single-site: load root-level entries and optional `{target_site}/` subfolder.
            let target_site = active_sites
                .first()
                .map(String::as_str)
                .unwrap_or(&self.default_site);

            let root_entries = self.scan_entry_dir(
                &collection_rel,
                &config.handle,
                target_site,
                default_bp,
                false,
            )?;
            entries.extend(root_entries);

            let site_rel = format!("{collection_rel}/{target_site}");
            let site_entries = self.scan_entry_dir(
                &site_rel,
                &config.handle,
                target_site,
                default_bp,
                true,
            )?;
            entries.extend(site_entries);
        }

        entries.sort_by(|a, b| a.source_path.cmp(&b.source_path));
        Ok(entries)
    }

    fn scan_entry_dir(
        &self,
        dir_rel: &str,
        collection: &str,
        site: &str,
        default_blueprint: Option<&str>,
        allow_missing_dir: bool,
    ) -> Result<Vec<Entry>, LoaderError> {
        let dir_safe = SafePath::resolve(&self.root, dir_rel)?;
        match std::fs::metadata(dir_safe.as_path()) {
            Ok(meta) => {
                if !meta.is_dir() {
                    return Err(LoaderError::InvalidEntryPath {
                        path: dir_safe.into_path_buf(),
                        message: "expected a directory".to_owned(),
                    });
                }
            }
            Err(err) if allow_missing_dir && err.kind() == ErrorKind::NotFound => {
                return Ok(Vec::new());
            }
            Err(source) => {
                return Err(LoaderError::Io {
                    path: dir_safe.into_path_buf(),
                    source,
                });
            }
        }

        let mut names = Vec::new();
        let read_dir = std::fs::read_dir(dir_safe.as_path()).map_err(|source| LoaderError::Io {
            path: dir_safe.as_path().to_path_buf(),
            source,
        })?;
        for item in read_dir {
            let item = item.map_err(|source| LoaderError::Io {
                path: dir_safe.as_path().to_path_buf(),
                source,
            })?;
            let os_name = item.file_name();
            let Some(name) = os_name.to_str() else {
                return Err(LoaderError::InvalidEntryPath {
                    path: item.path(),
                    message: "entry filename must be valid UTF-8".to_owned(),
                });
            };
            names.push(name.to_owned());
        }
        names.retain(|name| {
            name != "collection.yaml" && (name.ends_with(".md") || name.ends_with(".yaml"))
        });
        names.sort();

        let load_one = |name: &String| -> Result<Option<Entry>, LoaderError> {
            let safe_entry = SafePath::resolve_listed(&self.root, &dir_safe, dir_rel, name)?;
            let meta = std::fs::metadata(safe_entry.as_path()).map_err(|source| LoaderError::Io {
                path: safe_entry.as_path().to_path_buf(),
                source,
            })?;
            if meta.is_dir() {
                return Ok(None);
            }
            load_entry_from_safe_path(&safe_entry, collection, site, default_blueprint).map(Some)
        };

        let mut entries = Vec::with_capacity(names.len());
        for loaded in map_in_parallel(&names, load_one) {
            entries.extend(loaded?);
        }
        Ok(entries)
    }

    fn load_single_file_sync(&self, path: &Path) -> Result<Entry, LoaderError> {
        let safe_path = self.resolve_single_file_path(path)?;
        let (collection, site) = self.infer_collection_and_site(safe_path.relative())?;
        load_entry_from_safe_path(&safe_path, &collection, &site, None)
    }

    fn resolve_single_file_path(&self, path: &Path) -> Result<SafePath, LoaderError> {
        if !path.is_absolute() {
            let rel = path.to_str().ok_or_else(|| LoaderError::InvalidEntryPath {
                path: path.to_path_buf(),
                message: "entry path must be valid UTF-8".to_owned(),
            })?;
            return Ok(SafePath::resolve(&self.root, rel)?);
        }

        // 1. Direct strip against self.root.
        if let Ok(rel_path) = path.strip_prefix(&self.root) {
            let rel = path_to_posix_rel(rel_path, path)?;
            return Ok(SafePath::resolve(&self.root, &rel)?);
        }

        // 2. Canonicalize self.root (handles macOS /var -> /private/var TempDir symlinks).
        let canonical_root =
            std::fs::canonicalize(&self.root).map_err(|source| SafePathError::InvalidRoot {
                root: self.root.clone(),
                source,
            })?;
        if let Ok(rel_path) = path.strip_prefix(&canonical_root) {
            let rel = path_to_posix_rel(rel_path, path)?;
            return Ok(SafePath::resolve(&self.root, &rel)?);
        }

        // 3. Canonicalize parent only (leaving leaf un-dereferenced so leaf symlink escapes
        //    are still rejected by SafePath::resolve).
        if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
            && let Ok(canonical_parent) = std::fs::canonicalize(parent)
        {
            let candidate = canonical_parent.join(file_name);
            if let Ok(rel_path) = candidate.strip_prefix(&canonical_root) {
                let rel = path_to_posix_rel(rel_path, path)?;
                return Ok(SafePath::resolve(&self.root, &rel)?);
            }
        }

        Err(LoaderError::SafePath(SafePathError::AbsolutePath {
            path: path.display().to_string(),
        }))
    }

    fn infer_collection_and_site(&self, rel: &Path) -> Result<(String, String), LoaderError> {
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(seg) => {
                    let s = seg.to_str().ok_or_else(|| LoaderError::InvalidEntryPath {
                        path: rel.to_path_buf(),
                        message: "entry path must be valid UTF-8".to_owned(),
                    })?;
                    parts.push(s);
                }
                _ => {
                    return Err(LoaderError::InvalidEntryPath {
                        path: rel.to_path_buf(),
                        message: "unexpected path component".to_owned(),
                    });
                }
            }
        }

        if parts.len() < 4 || parts[0] != "content" || parts[1] != "collections" {
            return Err(LoaderError::InvalidEntryPath {
                path: rel.to_path_buf(),
                message: "expected path under 'content/collections/{collection}/[{site}/]<file>'"
                    .to_owned(),
            });
        }

        let collection = parts[2];
        if collection.is_empty() {
            return Err(LoaderError::InvalidEntryPath {
                path: rel.to_path_buf(),
                message: "collection handle segment must not be empty".to_owned(),
            });
        }

        match parts.len() {
            4 => {
                let filename = parts[3];
                if filename == "collection.yaml" {
                    return Err(LoaderError::InvalidEntryPath {
                        path: rel.to_path_buf(),
                        message: "'collection.yaml' is a collection config, not an entry"
                            .to_owned(),
                    });
                }
                Ok((collection.to_owned(), self.default_site.clone()))
            }
            5 => {
                let site = parts[3];
                let filename = parts[4];
                if filename == "collection.yaml" {
                    return Err(LoaderError::InvalidEntryPath {
                        path: rel.to_path_buf(),
                        message: "'collection.yaml' is a collection config, not an entry"
                            .to_owned(),
                    });
                }
                if !self.sites.iter().any(|s| s == site) {
                    return Err(LoaderError::InvalidEntryPath {
                        path: rel.to_path_buf(),
                        message: format!(
                            "unrecognized site folder '{site}' (configured sites: [{}])",
                            self.sites.join(", ")
                        ),
                    });
                }
                Ok((collection.to_owned(), site.to_owned()))
            }
            _ => Err(LoaderError::InvalidEntryPath {
                path: rel.to_path_buf(),
                message: "expected 'content/collections/{collection}/[{site}/]<file>'".to_owned(),
            }),
        }
    }
}

impl ContentLoader for FilesystemLoader {
    fn load_collection<'a>(
        &'a self,
        config: &'a CollectionConfig,
    ) -> BoxFuture<'a, Result<Vec<Entry>, LoaderError>> {
        Box::pin(async move {
            let loader = self.clone();
            let config_owned = config.clone();
            run_blocking(move || loader.load_collection_sync(&config_owned)).await
        })
    }

    fn load_single_file<'a>(
        &'a self,
        path: &'a Path,
    ) -> BoxFuture<'a, Result<Entry, LoaderError>> {
        Box::pin(async move {
            let loader = self.clone();
            let path_owned = path.to_path_buf();
            run_blocking(move || loader.load_single_file_sync(&path_owned)).await
        })
    }
}

async fn run_blocking<F, T>(f: F) -> Result<T, LoaderError>
where
    F: FnOnce() -> Result<T, LoaderError> + Send + 'static,
    T: Send + 'static,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::spawn_blocking(f)
            .await
            .map_err(|err| LoaderError::Io {
                path: PathBuf::new(),
                source: std::io::Error::other(format!("blocking loader task failed: {err}")),
            })?
    } else {
        f()
    }
}

fn path_to_posix_rel(rel: &Path, original: &Path) -> Result<String, LoaderError> {
    let mut segments = Vec::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_str().ok_or_else(|| LoaderError::InvalidEntryPath {
                    path: original.to_path_buf(),
                    message: "path must be valid UTF-8".to_owned(),
                })?;
                if s.contains('\\') {
                    return Err(LoaderError::SafePath(
                        SafePathError::InvalidSeparatorOrPrefix {
                            path: original.display().to_string(),
                        },
                    ));
                }
                segments.push(s);
            }
            Component::CurDir => {}
            _ => {
                return Err(LoaderError::InvalidEntryPath {
                    path: original.to_path_buf(),
                    message: "invalid relative path component".to_owned(),
                });
            }
        }
    }
    if segments.is_empty() {
        return Err(LoaderError::SafePath(SafePathError::EmptyPath));
    }
    Ok(segments.join("/"))
}

fn load_entry_from_safe_path(
    safe_path: &SafePath,
    collection: &str,
    site: &str,
    default_blueprint: Option<&str>,
) -> Result<Entry, LoaderError> {
    let rel = safe_path.relative();
    let file = File::open(safe_path.as_path()).map_err(|source| LoaderError::Io {
        path: rel.to_path_buf(),
        source,
    })?;
    let file_modified = file
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .map(DateTime::<Utc>::from);

    let read_limit = (MAX_ENTRY_FILE_BYTES as u64).saturating_add(1);
    let mut raw_bytes = Vec::new();
    file.take(read_limit)
        .read_to_end(&mut raw_bytes)
        .map_err(|source| LoaderError::Io {
            path: rel.to_path_buf(),
            source,
        })?;

    parse_entry_bytes(
        rel,
        raw_bytes,
        file_modified,
        collection,
        site,
        default_blueprint,
    )
}

/// Parses the bytes of an entry file under the limits every load applies.
pub(crate) fn parse_entry_bytes(
    rel: &Path,
    raw_bytes: Vec<u8>,
    file_modified: Option<DateTime<Utc>>,
    collection: &str,
    site: &str,
    default_blueprint: Option<&str>,
) -> Result<Entry, LoaderError> {
    let file_name = rel
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| LoaderError::InvalidEntryPath {
            path: rel.to_path_buf(),
            message: "entry filename must be valid UTF-8".to_owned(),
        })?;

    if file_name == "collection.yaml" {
        return Err(LoaderError::InvalidEntryPath {
            path: rel.to_path_buf(),
            message: "'collection.yaml' is not a content entry".to_owned(),
        });
    }

    let (format, stem) = if let Some(stem) = file_name.strip_suffix(".md") {
        (EntryFormat::Markdown, stem)
    } else if let Some(stem) = file_name.strip_suffix(".yaml") {
        (EntryFormat::Yaml, stem)
    } else {
        return Err(LoaderError::InvalidEntryPath {
            path: rel.to_path_buf(),
            message: format!("unsupported entry extension on '{file_name}' (expected .md or .yaml)"),
        });
    };

    if stem.is_empty() {
        return Err(LoaderError::InvalidEntryPath {
            path: rel.to_path_buf(),
            message: "entry filename stem must not be empty".to_owned(),
        });
    }

    let (filename_date, filename_slug) = parse_filename_date_and_slug(stem);

    if raw_bytes.len() > MAX_ENTRY_FILE_BYTES {
        return Err(LoaderError::FileTooLarge {
            path: rel.to_path_buf(),
            size: raw_bytes.len(),
            limit: MAX_ENTRY_FILE_BYTES,
        });
    }

    if format == EntryFormat::Yaml && raw_bytes.len() > MAX_FRONTMATTER_BYTES {
        return Err(LoaderError::FileTooLarge {
            path: rel.to_path_buf(),
            size: raw_bytes.len(),
            limit: MAX_FRONTMATTER_BYTES,
        });
    }

    let content_hash = blake3::hash(&raw_bytes).to_hex().to_string();
    let text = String::from_utf8(raw_bytes).map_err(|err| LoaderError::InvalidEntryPath {
        path: rel.to_path_buf(),
        message: format!("entry file is not valid UTF-8: {err}"),
    })?;

    let (raw_map, body_markdown) = match format {
        EntryFormat::Markdown => {
            let doc = parse_frontmatter(&text).map_err(|source| LoaderError::Frontmatter {
                path: rel.to_path_buf(),
                source: Box::new(source),
            })?;
            let body = (!doc.body.is_empty()).then_some(doc.body);
            (doc.data, body)
        }
        EntryFormat::Yaml => {
            let cleaned = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
            let map = if is_effectively_empty_yaml(cleaned) {
                IndexMap::new()
            } else {
                let parsed: Value =
                    serde_saphyr::from_str_with_options(cleaned, frontmatter_parse_options())
                        .map_err(|source| LoaderError::YamlParse {
                            path: rel.to_path_buf(),
                            source: Box::new(source),
                        })?;
                match parsed {
                    Value::Null => IndexMap::new(),
                    Value::Object(obj) => obj.into_iter().collect(),
                    _ => {
                        return Err(LoaderError::NonMappingRoot {
                            path: rel.to_path_buf(),
                        });
                    }
                }
            };
            (map, None)
        }
    };

    let slug = match raw_map.get("slug") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "slug",
                message: "entry 'slug' must be a non-empty string".to_owned(),
            });
        }
        None => filename_slug,
    };

    let id = match raw_map.get("id") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "id",
                message: "entry 'id' must be a non-empty string".to_owned(),
            });
        }
        None => format!("{collection}:{site}:{slug}"),
    };

    let blueprint = match raw_map.get("blueprint") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "blueprint",
                message: "entry 'blueprint' must be a non-empty string".to_owned(),
            });
        }
        None => default_blueprint
            .map(str::to_owned)
            .unwrap_or_else(|| format!("collections/{collection}/{collection}")),
    };

    let origin_id = match raw_map.get("origin_id") {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "origin_id",
                message: "entry 'origin_id' must be a non-empty string or null".to_owned(),
            });
        }
    };

    let status = match raw_map.get("status") {
        Some(Value::String(s)) => {
            EntryStatus::from_str(s).map_err(|err| LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "status",
                message: err.to_string(),
            })?
        }
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "status",
                message: "entry 'status' must be a string".to_owned(),
            });
        }
        None => EntryStatus::default(),
    };

    let published_at = match raw_map.get("published_at") {
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(parse_entry_datetime(s, rel, "published_at")?),
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "published_at",
                message: "entry 'published_at' must be an RFC 3339 or YYYY-MM-DD string or null"
                    .to_owned(),
            });
        }
        None => filename_date.map(|d| {
            d.and_hms_opt(0, 0, 0)
                .expect("valid UTC midnight")
                .and_utc()
        }),
    };

    let updated_at = match raw_map.get("updated_at") {
        Some(Value::String(s)) => parse_entry_datetime(s, rel, "updated_at")?,
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "updated_at",
                message: "entry 'updated_at' must be an RFC 3339 or YYYY-MM-DD string".to_owned(),
            });
        }
        None => file_modified.unwrap_or_else(Utc::now),
    };

    let updated_by = match raw_map.get("updated_by") {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(_) => {
            return Err(LoaderError::InvalidEntryField {
                path: rel.to_path_buf(),
                field: "updated_by",
                message: "entry 'updated_by' must be a non-empty string or null".to_owned(),
            });
        }
    };

    let mut data = IndexMap::with_capacity(raw_map.len());
    for (key, val) in &raw_map {
        if ENTRY_STRIPPED_META_KEYS.contains(&key.as_str()) {
            continue;
        }
        let fv = FieldValue::from_json_value(val).map_err(|err| LoaderError::InvalidEntryField {
            path: rel.to_path_buf(),
            field: "data",
            message: format!("invalid field value for '{key}': {err}"),
        })?;
        data.insert(key.clone(), fv);
    }

    Ok(Entry {
        id,
        collection: collection.to_owned(),
        blueprint,
        site: site.to_owned(),
        origin_id,
        slug,
        uri: None,
        status,
        published_at,
        updated_at,
        updated_by,
        data,
        body_markdown,
        source_path: rel.to_path_buf(),
        content_hash,
    })
}

fn parse_entry_datetime(
    raw: &str,
    rel: &Path,
    field: &'static str,
) -> Result<DateTime<Utc>, LoaderError> {
    parse_flexible_datetime(raw, field).map_err(|err| LoaderError::InvalidEntryField {
        path: rel.to_path_buf(),
        field,
        message: err.to_string(),
    })
}

fn parse_filename_date_and_slug(stem: &str) -> (Option<NaiveDate>, String) {
    if let Some((date_part, rest)) = stem.split_once('.')
        && !rest.is_empty()
        && let Some(date) = parse_strict_naive_date(date_part)
    {
        return (Some(date), rest.to_owned());
    }
    (None, stem.to_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use tempfile::TempDir;

    use super::*;

    fn articles_config(dated: bool, sites: Vec<&str>) -> CollectionConfig {
        CollectionConfig {
            handle: "articles".to_owned(),
            title: "Articles".to_owned(),
            route: Some("/articles/{slug}".to_owned()),
            template: None,
            layout: None,
            dated,
            structured: false,
            sort_field: None,
            sort_dir: Default::default(),
            default_blueprint: Some("collections/articles/article".to_owned()),
            taxonomies: vec![],
            sites: sites.into_iter().map(str::to_owned).collect(),
            revisions: false,
        }
    }

    #[tokio::test]
    async fn loads_dated_undated_and_pure_yaml_entries_deterministically() {
        let dir = TempDir::new().unwrap();
        let articles_dir = dir.path().join("content/collections/articles");
        fs::create_dir_all(&articles_dir).unwrap();
        fs::write(articles_dir.join("collection.yaml"), "title: Articles\n").unwrap();

        let dated_md = "\
---
id: 01JENTRYDATED0000000000001
title: Hello Stoke
status: published
tags:
  - rust
  - cms
---

# Welcome to Stoke
";
        fs::write(articles_dir.join("2026-12-01.hello-stoke.md"), dated_md).unwrap();

        let undated_md = "\
---
title: Plain Guide
slug: custom-plain-slug
---

Body text.
";
        fs::write(articles_dir.join("plain-guide.md"), undated_md).unwrap();

        let pure_yaml = "\
id: 01JENTRYYAML00000000000002
title: Pure YAML Post
status: scheduled
published_at: 2026-12-15T09:30:00Z
summary: No markdown body.
";
        fs::write(articles_dir.join("2026-12-15.pure-yaml.yaml"), pure_yaml).unwrap();

        let loader = FilesystemLoader::new(dir.path());
        let cfg = articles_config(true, vec![]);

        let entries = loader.load_collection(&cfg).await.unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(
            entries[0].source_path,
            PathBuf::from("content/collections/articles/2026-12-01.hello-stoke.md")
        );
        assert_eq!(
            entries[1].source_path,
            PathBuf::from("content/collections/articles/2026-12-15.pure-yaml.yaml")
        );
        assert_eq!(
            entries[2].source_path,
            PathBuf::from("content/collections/articles/plain-guide.md")
        );

        let e0 = &entries[0];
        assert_eq!(e0.id, "01JENTRYDATED0000000000001");
        assert_eq!(e0.slug, "hello-stoke");
        assert_eq!(e0.blueprint, "collections/articles/article");
        assert_eq!(e0.status, EntryStatus::Published);
        assert_eq!(
            e0.published_at,
            Some(
                NaiveDate::from_ymd_opt(2026, 12, 1)
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .and_utc()
            )
        );
        assert_eq!(e0.body_markdown.as_deref(), Some("# Welcome to Stoke\n"));
        assert_eq!(
            e0.content_hash,
            blake3::hash(dated_md.as_bytes()).to_hex().to_string()
        );
        // `title` is preserved in `data`, while pure envelope metadata keys are stripped.
        assert_eq!(
            e0.data.get("title"),
            Some(&FieldValue::String("Hello Stoke".to_owned()))
        );
        assert!(!e0.data.contains_key("id"));
        assert!(!e0.data.contains_key("status"));
        assert!(!e0.data.contains_key("published_at"));

        let e1 = &entries[1];
        assert_eq!(e1.slug, "pure-yaml");
        assert_eq!(e1.status, EntryStatus::Scheduled);
        assert_eq!(e1.body_markdown, None);
        assert_eq!(
            e1.data.get("summary"),
            Some(&FieldValue::String("No markdown body.".to_owned()))
        );

        let e2 = &entries[2];
        assert_eq!(e2.slug, "custom-plain-slug");
        assert_eq!(e2.id, "articles:default:custom-plain-slug");
        assert_eq!(e2.status, EntryStatus::Draft);
        assert_eq!(e2.published_at, None);
        // `slug` AND `title` are preserved in `data` when present in frontmatter.
        assert_eq!(
            e2.data.get("slug"),
            Some(&FieldValue::String("custom-plain-slug".to_owned()))
        );
        assert_eq!(
            e2.data.get("title"),
            Some(&FieldValue::String("Plain Guide".to_owned()))
        );
    }

    #[tokio::test]
    async fn single_file_parses_dated_unconditionally_and_handles_absolute_tempdir_paths() {
        let dir = TempDir::new().unwrap();
        let articles_dir = dir.path().join("content/collections/articles");
        fs::create_dir_all(&articles_dir).unwrap();
        let file_path = articles_dir.join("2026-12-05.release.md");
        fs::write(&file_path, "---\ntitle: Release\n---\n\nNotes.\n").unwrap();

        let loader = FilesystemLoader::new(dir.path());
        let from_rel = loader
            .load_single_file(Path::new("content/collections/articles/2026-12-05.release.md"))
            .await
            .unwrap();
        let from_abs = loader.load_single_file(&file_path).await.unwrap();
        let canonical_abs = fs::canonicalize(&file_path).unwrap();
        let from_canonical = loader.load_single_file(&canonical_abs).await.unwrap();

        assert_eq!(from_rel.slug, "release");
        assert_eq!(from_rel.published_at, from_abs.published_at);
        assert_eq!(from_rel.slug, from_canonical.slug);
        assert_eq!(from_rel.content_hash, from_canonical.content_hash);
        assert_eq!(from_rel.blueprint, "collections/articles/articles");

        // `collection.yaml` and outside paths are rejected.
        fs::write(articles_dir.join("collection.yaml"), "title: Articles\n").unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/collection.yaml"))
                .await,
            Err(LoaderError::InvalidEntryPath { .. })
        ));
        assert!(matches!(
            loader.load_single_file(Path::new("/etc/passwd")).await,
            Err(LoaderError::SafePath(_))
        ));
    }

    #[tokio::test]
    async fn supports_multi_site_subfolders_and_root_fallback() {
        let dir = TempDir::new().unwrap();
        let col_dir = dir.path().join("content/collections/pages");
        fs::create_dir_all(col_dir.join("en")).unwrap();
        fs::create_dir_all(col_dir.join("fr")).unwrap();

        fs::write(
            col_dir.join("en/home.md"),
            "---\nid: home_en\ntitle: Home\n---\n",
        )
        .unwrap();
        fs::write(
            col_dir.join("fr/home.md"),
            "---\nid: home_fr\norigin_id: home_en\ntitle: Accueil\n---\n",
        )
        .unwrap();
        fs::write(
            col_dir.join("shared.md"),
            "---\nid: shared_en\ntitle: Shared Fallback\n---\n",
        )
        .unwrap();

        let stoke_cfg = StokeConfig::load_from_str(
            r#"
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    default: false
    fallback_site: en
"#,
        )
        .unwrap();

        let loader = FilesystemLoader::from_config(dir.path(), &stoke_cfg);
        let col_cfg = CollectionConfig {
            handle: "pages".to_owned(),
            title: "Pages".to_owned(),
            route: Some("/{slug}".to_owned()),
            template: None,
            layout: None,
            dated: false,
            structured: false,
            sort_field: None,
            sort_dir: Default::default(),
            default_blueprint: None,
            taxonomies: vec![],
            sites: vec!["en".to_owned(), "fr".to_owned()],
            revisions: false,
        };

        let entries = loader.load_collection(&col_cfg).await.unwrap();
        assert_eq!(entries.len(), 3);

        let en_home = entries.iter().find(|e| e.id == "home_en").unwrap();
        assert_eq!(en_home.site, "en");
        let fr_home = entries.iter().find(|e| e.id == "home_fr").unwrap();
        assert_eq!(fr_home.site, "fr");
        assert_eq!(fr_home.origin_id.as_deref(), Some("home_en"));
        let shared = entries.iter().find(|e| e.id == "shared_en").unwrap();
        assert_eq!(shared.site, "en");

        // Unconfigured site folder in load_single_file fails cleanly.
        fs::create_dir_all(col_dir.join("de")).unwrap();
        fs::write(col_dir.join("de/home.md"), "---\ntitle: Start\n---\n").unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/pages/de/home.md"))
                .await,
            Err(LoaderError::InvalidEntryPath { .. })
        ));
    }

    #[tokio::test]
    async fn rejects_traversal_anchors_duplicate_keys_and_invalid_system_fields() {
        let dir = TempDir::new().unwrap();
        let articles_dir = dir.path().join("content/collections/articles");
        fs::create_dir_all(&articles_dir).unwrap();

        let loader = FilesystemLoader::new(dir.path());

        // Traversal rejected.
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/../../secret.md"))
                .await,
            Err(LoaderError::SafePath(_))
        ));

        // Anchors rejected in pure YAML and frontmatter.
        fs::write(
            articles_dir.join("anchor.yaml"),
            "a: &x hello\nb: *x\n",
        )
        .unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/anchor.yaml"))
                .await,
            Err(LoaderError::YamlParse { .. })
        ));

        // Duplicate keys rejected.
        fs::write(
            articles_dir.join("dup.yaml"),
            "title: One\ntitle: Two\n",
        )
        .unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/dup.yaml"))
                .await,
            Err(LoaderError::YamlParse { .. })
        ));

        // Non-mapping YAML root rejected.
        fs::write(articles_dir.join("list.yaml"), "- a\n- b\n").unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/list.yaml"))
                .await,
            Err(LoaderError::NonMappingRoot { .. })
        ));

        // Strict system metadata field errors.
        fs::write(articles_dir.join("bad_status.md"), "---\nstatus: bogus\n---\n").unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/bad_status.md"))
                .await,
            Err(LoaderError::InvalidEntryField {
                field: "status",
                ..
            })
        ));

        fs::write(
            articles_dir.join("bad_pub.md"),
            "---\npublished_at: not-a-date\n---\n",
        )
        .unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/bad_pub.md"))
                .await,
            Err(LoaderError::InvalidEntryField {
                field: "published_at",
                ..
            })
        ));

        fs::write(articles_dir.join("bad_id.md"), "---\nid: 123\n---\n").unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/bad_id.md"))
                .await,
            Err(LoaderError::InvalidEntryField { field: "id", .. })
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn rejects_escaping_symlinks_in_load_collection_and_single_file() {
        use std::os::unix::fs::symlink;

        let sandbox = TempDir::new().unwrap();
        let outside = TempDir::new().unwrap();
        let secret = outside.path().join("secret.md");
        fs::write(&secret, "---\ntitle: Secret\n---\n").unwrap();

        let articles_dir = sandbox.path().join("content/collections/articles");
        fs::create_dir_all(&articles_dir).unwrap();
        let link = articles_dir.join("escape.md");
        symlink(&secret, &link).unwrap();

        let loader = FilesystemLoader::new(sandbox.path());
        let cfg = articles_config(false, vec![]);

        // Relative and absolute single-file loads fail with SafePath.
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/escape.md"))
                .await,
            Err(LoaderError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));
        assert!(matches!(
            loader.load_single_file(&link).await,
            Err(LoaderError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));

        // Collection scan also fails loudly on escaping symlinks.
        assert!(matches!(
            loader.load_collection(&cfg).await,
            Err(LoaderError::SafePath(SafePathError::SymlinkEscape { .. }))
        ));
    }

    #[tokio::test]
    async fn large_collection_loads_every_entry_in_order_and_reports_the_first_bad_file() {
        let dir = TempDir::new().unwrap();
        let articles_dir = dir.path().join("content/collections/articles");
        fs::create_dir_all(articles_dir.join("folder.md")).unwrap();
        for i in 0..600 {
            fs::write(
                articles_dir.join(format!("note-{i:04}.md")),
                format!("---\ntitle: Note {i}\n---\n"),
            )
            .unwrap();
        }

        let loader = FilesystemLoader::new(dir.path());
        let cfg = articles_config(false, vec![]);
        let slugs: Vec<String> = loader
            .load_collection(&cfg)
            .await
            .unwrap()
            .into_iter()
            .map(|entry| entry.slug)
            .collect();
        let expected: Vec<String> = (0..600).map(|i| format!("note-{i:04}")).collect();
        assert_eq!(slugs, expected);

        // Two bad files in different batches: the first by name wins, as in a sequential scan.
        for i in [90, 580] {
            fs::write(
                articles_dir.join(format!("note-{i:04}.md")),
                format!("---\nid: [bad, {i}]\ntitle: Bad\n---\n"),
            )
            .unwrap();
        }
        let err = loader.load_collection(&cfg).await.unwrap_err();
        assert!(err.to_string().contains("note-0090.md"), "{err}");
    }

    #[tokio::test]
    async fn content_loader_trait_is_dyn_compatible() {
        let dir = TempDir::new().unwrap();
        let articles_dir = dir.path().join("content/collections/articles");
        fs::create_dir_all(&articles_dir).unwrap();
        fs::write(articles_dir.join("hello.md"), "---\ntitle: Hello\n---\n").unwrap();

        let loader: Box<dyn ContentLoader> = Box::new(FilesystemLoader::new(dir.path()));
        let cfg = articles_config(false, vec![]);
        let list = loader.load_collection(&cfg).await.unwrap();
        assert_eq!(list.len(), 1);
        let single = loader
            .load_single_file(Path::new("content/collections/articles/hello.md"))
            .await
            .unwrap();
        assert_eq!(single.slug, "hello");
    }

    #[tokio::test]
    async fn loads_entry_with_config_respects_explicit_null_published_at_and_file_caps() {
        let dir = TempDir::new().unwrap();
        let articles_dir = dir.path().join("content/collections/articles");
        fs::create_dir_all(&articles_dir).unwrap();

        fs::write(
            articles_dir.join("2026-12-01.draft-override.md"),
            "---\npublished_at: null\nupdated_by: agent_01\norigin_id: orig_01\n---\n",
        )
        .unwrap();

        let loader = FilesystemLoader::new(dir.path());
        let cfg = CollectionConfig {
            handle: "articles".to_owned(),
            title: "Articles".to_owned(),
            route: None,
            template: None,
            layout: None,
            dated: true,
            structured: false,
            sort_field: None,
            sort_dir: Default::default(),
            default_blueprint: Some("collections/articles/custom".to_owned()),
            taxonomies: vec![],
            sites: vec![],
            revisions: false,
        };

        let entry = loader
            .load_entry_with_config(
                "content/collections/articles/2026-12-01.draft-override.md",
                &cfg,
                "en",
            )
            .await
            .unwrap();
        assert_eq!(entry.site, "en");
        assert_eq!(entry.slug, "draft-override");
        assert_eq!(entry.published_at, None);
        assert_eq!(entry.updated_by.as_deref(), Some("agent_01"));
        assert_eq!(entry.origin_id.as_deref(), Some("orig_01"));
        assert_eq!(entry.blueprint, "collections/articles/custom");

        // Oversized pure-YAML entry (> MAX_FRONTMATTER_BYTES) fails before YAML parsing.
        let oversized_yaml = format!("title: {}\n", "a".repeat(MAX_FRONTMATTER_BYTES + 16));
        fs::write(articles_dir.join("huge.yaml"), oversized_yaml).unwrap();
        assert!(matches!(
            loader
                .load_single_file(Path::new("content/collections/articles/huge.yaml"))
                .await,
            Err(LoaderError::FileTooLarge {
                limit: MAX_FRONTMATTER_BYTES,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn multi_site_root_fallback_uses_active_site_and_rejects_unsafe_handles() {
        let dir = TempDir::new().unwrap();
        let col_dir = dir.path().join("content/collections/eu_docs");
        fs::create_dir_all(col_dir.join("fr")).unwrap();
        fs::create_dir_all(col_dir.join("de")).unwrap();
        fs::write(col_dir.join("shared.md"), "---\nid: shared_eu\ntitle: Shared\n---\n").unwrap();
        fs::write(col_dir.join("fr/intro.md"), "---\nid: intro_fr\ntitle: Intro\n---\n").unwrap();

        let loader = FilesystemLoader::with_sites(
            dir.path(),
            vec!["en".to_owned(), "fr".to_owned(), "de".to_owned()],
            "en",
        );

        // Collection enabled only for ["fr", "de"] (excluding global default "en"):
        // root fallback must assign "fr", not disabled site "en".
        let mut cfg = articles_config(false, vec!["fr", "de"]);
        cfg.handle = "eu_docs".to_owned();
        let entries = loader.load_collection(&cfg).await.unwrap();
        let shared = entries.iter().find(|e| e.id == "shared_eu").unwrap();
        assert_eq!(shared.site, "fr");

        // Slash-injected collection handle or site handle is rejected.
        let mut bad_handle = cfg.clone();
        bad_handle.handle = "eu_docs/fr".to_owned();
        assert!(matches!(
            loader.load_collection(&bad_handle).await,
            Err(LoaderError::InvalidEntryPath { .. })
        ));

        let mut bad_site = cfg;
        bad_site.sites = vec!["fr/nested".to_owned(), "de".to_owned()];
        assert!(matches!(
            loader.load_collection(&bad_site).await,
            Err(LoaderError::InvalidEntryPath { .. })
        ));
    }
}
