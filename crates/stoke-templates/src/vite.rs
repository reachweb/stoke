//! Pure-Rust, context-free Vite / Vite+ asset resolver and `public/` asset helper for Stoke
//! public MiniJinja templates (`templates/**/*.html`).
//!
//! Provides two built-in MiniJinja global functions:
//! - `{{ vite("resources/css/site.css", "resources/js/site.js") }}` (also accepts a list)
//! - `{{ asset("favicon.svg") }}`
//!
//! Resolution order for `vite(...)`:
//! 1. **Local HMR dev mode** (ONLY when `allow_hmr == true` on the engine AND active `RenderScope`,
//!    never during `stoke build --static`, `stoke validate`, or production requests): reads
//!    `public/hot` (symlink-rejected, strictly validated `http://`/`https://` origin) and emits
//!    `/@vite/client` plus dev entry tags.
//! 2. **Production build manifest**: reads `public/build/.vite/manifest.json` (fallback
//!    `public/build/manifest.json`), mtime-cached so `npm run build` / `vp build` updates take
//!    effect without restarting `stoke serve`, and emits deduplicated `<link rel="stylesheet">`,
//!    `<link rel="modulepreload">`, and `<script type="module">` tags (with optional SRI
//!    `integrity` hashes).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::SystemTime;

use minijinja::value::{Rest, ValueKind};
use minijinja::{Environment, Error, ErrorKind, Value};
use serde::Deserialize;
use stoke_core::fs::SafePath;
use url::Url;

use crate::engine::with_optional_render_scope;

/// Maximum bytes read from `public/hot`.
const MAX_HOT_FILE_BYTES: u64 = 512;

/// Maximum bytes read from a Vite build `manifest.json` (4 MiB).
const MAX_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

/// Default Vite build subdirectory inside `public/`.
pub const DEFAULT_SITE_BUILD_DIR: &str = "build";

/// Canonical error prefix emitted when a site's Vite build manifest is missing on disk.
pub const VITE_MANIFEST_MISSING_PREFIX: &str = "Vite manifest not found at ";

/// Returns `true` when `err` is a MiniJinja render error caused by a missing site Vite manifest.
#[must_use]
pub fn is_vite_manifest_missing_error(err: &crate::TemplateError) -> bool {
    let crate::TemplateError::Render { source, .. } = err else {
        return false;
    };
    source.kind() == ErrorKind::InvalidOperation
        && source
            .detail()
            .is_some_and(|detail| detail.starts_with(VITE_MANIFEST_MISSING_PREFIX))
}

#[derive(Debug, Clone, Deserialize)]
struct SiteViteManifestEntry {
    file: String,
    #[serde(default)]
    css: Vec<String>,
    #[serde(default)]
    imports: Vec<String>,
    #[serde(default)]
    integrity: Option<String>,
}

#[derive(Debug)]
struct CachedManifest {
    path: PathBuf,
    is_legacy_root: bool,
    modified: Option<SystemTime>,
    len: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime_secs: i64,
    #[cfg(unix)]
    ctime_nanos: i64,
    entries: Arc<BTreeMap<String, SiteViteManifestEntry>>,
    rendered_tags: RwLock<HashMap<Vec<String>, String>>,
}

/// Pure-Rust Vite / Vite+ manifest and HMR resolver anchored to a workspace's `public/` folder.
#[derive(Debug)]
pub struct SiteViteResolver {
    public_dir: PathBuf,
    build_dir: String,
    asset_url: Option<String>,
    allow_hmr: bool,
    cache: RwLock<Option<Arc<CachedManifest>>>,
}

impl SiteViteResolver {
    /// Creates a new [`SiteViteResolver`] rooted at `public_dir` with HMR disabled by default.
    #[must_use]
    pub fn new(public_dir: impl Into<PathBuf>) -> Self {
        Self {
            public_dir: public_dir.into(),
            build_dir: DEFAULT_SITE_BUILD_DIR.to_owned(),
            asset_url: None,
            allow_hmr: false,
            cache: RwLock::new(None),
        }
    }

    /// Enables or disables reading `public/hot` for local Vite HMR dev mode.
    #[must_use]
    pub const fn with_allow_hmr(mut self, allow_hmr: bool) -> Self {
        self.allow_hmr = allow_hmr;
        self
    }

    /// Sets an optional CDN base URL (e.g. `ASSET_URL=https://cdn.example.com`) prepended to
    /// production manifest asset paths (matching `laravel-rust v0.7.0`). Invalid or non-`http(s)`
    /// URLs fail closed to root-relative paths, and local HMR dev mode ignores this setting.
    #[must_use]
    pub fn with_asset_url(mut self, asset_url: Option<&str>) -> Self {
        self.asset_url = asset_url.and_then(sanitize_asset_base_url);
        self
    }

    /// Overrides the Vite build subdirectory under `public/` (default `"build"`).
    #[must_use]
    pub fn with_build_dir(mut self, build_dir: impl Into<String>) -> Self {
        let trimmed = build_dir.into().trim().trim_matches('/').to_owned();
        if !trimmed.is_empty() && is_safe_relative_segment_path(&trimmed) {
            self.build_dir = trimmed;
        }
        self
    }

    /// Returns the configured `public/` directory path.
    #[must_use]
    pub fn public_dir(&self) -> &Path {
        &self.public_dir
    }

    /// Returns whether HMR (`public/hot`) is permitted on this resolver.
    #[must_use]
    pub const fn allow_hmr(&self) -> bool {
        self.allow_hmr
    }

    /// Reads and strictly validates `public/hot`, returning a clean `http(s)://host[:port]` origin.
    /// Fails closed (returns `None`) if missing, a symlink, oversized, or containing unsafe chars.
    #[must_use]
    pub fn read_hot_origin(&self) -> Option<String> {
        read_validated_hot_origin(&self.public_dir.join("hot"))
    }

    /// Resolves HTML `<link>` and `<script>` tags for `entries`.
    ///
    /// When `scope_allow_hmr` is `Some(false)` (e.g., during `stoke build --static` or
    /// `stoke validate`), `public/hot` is strictly ignored even if `self.allow_hmr == true`.
    pub fn render_tags(
        &self,
        entries: &[String],
        scope_allow_hmr: Option<bool>,
    ) -> Result<String, String> {
        if entries.is_empty() {
            return Err(
                "vite() requires at least one entry point (e.g. vite('resources/css/site.css'))"
                    .to_owned(),
            );
        }

        let mut normalized_entries = Vec::with_capacity(entries.len());
        for raw in entries {
            let clean = raw.trim().trim_start_matches('/');
            if !is_safe_entry_name(clean) {
                return Err(format!("invalid Vite entry point '{raw}'"));
            }
            normalized_entries.push(clean.to_owned());
        }

        let use_hmr = self.allow_hmr && scope_allow_hmr.unwrap_or(true);
        if use_hmr && let Some(origin) = self.read_hot_origin() {
            return Ok(render_hmr_tags(&origin, &normalized_entries));
        }

        let manifest = self.load_manifest()?;
        if let Ok(guard) = manifest.rendered_tags.read()
            && let Some(cached_html) = guard.get(&normalized_entries)
        {
            return Ok(cached_html.clone());
        }
        let html = render_manifest_tags(
            &manifest.entries,
            &self.build_dir,
            self.asset_url.as_deref(),
            &normalized_entries,
        )?;
        if let Ok(mut guard) = manifest.rendered_tags.write() {
            if guard.len() >= 256 {
                guard.clear();
            }
            guard.insert(normalized_entries, html.clone());
        }
        Ok(html)
    }

    fn load_manifest(&self) -> Result<Arc<CachedManifest>, String> {
        // Fast path: stat the previously discovered manifest path directly (1 syscall for `.vite/manifest.json`),
        // also checking whether a higher-priority `.vite/manifest.json` appeared if we cached legacy `manifest.json`.
        let cached_snapshot = self.cache.read().ok().and_then(|g| g.clone());
        if let Some(cached) = cached_snapshot {
            let shadowed_by_vite_dir = cached.is_legacy_root
                && is_regular_file(&self.public_dir.join(&self.build_dir).join(".vite/manifest.json"));
            if !shadowed_by_vite_dir
                && let Ok(meta) = fs::symlink_metadata(&cached.path)
                && meta.file_type().is_file()
                && meta.len() == cached.len
                && meta.modified().ok() == cached.modified
            {
                #[cfg(unix)]
                let unix_same = {
                    use std::os::unix::fs::MetadataExt;
                    meta.ino() == cached.ino
                        && meta.ctime() == cached.ctime_secs
                        && meta.ctime_nsec() == cached.ctime_nanos
                };
                #[cfg(not(unix))]
                let unix_same = true;
                if unix_same {
                    return Ok(cached);
                }
            }
        }

        let Some(manifest_path) = self.find_manifest_path() else {
            return Err(format!(
                "{VITE_MANIFEST_MISSING_PREFIX}'public/{}/manifest.json' (or 'public/{}/.vite/manifest.json'). Run 'npm run build' (or 'npm run dev' / 'stoke dev' for local HMR).",
                self.build_dir, self.build_dir
            ));
        };

        let meta = fs::symlink_metadata(&manifest_path).map_err(|err| {
            format!(
                "failed to inspect Vite manifest '{}': {err}",
                manifest_path.display()
            )
        })?;
        if !meta.file_type().is_file() {
            return Err(format!(
                "Vite manifest '{}' must be a regular file (symlinks are rejected)",
                manifest_path.display()
            ));
        }
        if meta.len() > MAX_MANIFEST_BYTES {
            return Err(format!(
                "Vite manifest '{}' exceeds maximum size ({MAX_MANIFEST_BYTES} bytes)",
                manifest_path.display()
            ));
        }

        let modified = meta.modified().ok();
        let len = meta.len();
        #[cfg(unix)]
        let (ino, ctime_secs, ctime_nanos) = {
            use std::os::unix::fs::MetadataExt;
            (meta.ino(), meta.ctime(), meta.ctime_nsec())
        };
        let is_legacy_root = !manifest_path
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == ".vite");

        let raw = fs::read_to_string(&manifest_path).map_err(|err| {
            format!(
                "failed to read Vite manifest '{}': {err}",
                manifest_path.display()
            )
        })?;
        let parsed: BTreeMap<String, SiteViteManifestEntry> =
            serde_json::from_str(&raw).map_err(|err| {
                format!(
                    "failed to parse Vite manifest '{}': {err}",
                    manifest_path.display()
                )
            })?;
        let cached = Arc::new(CachedManifest {
            path: manifest_path,
            is_legacy_root,
            modified,
            len,
            #[cfg(unix)]
            ino,
            #[cfg(unix)]
            ctime_secs,
            #[cfg(unix)]
            ctime_nanos,
            entries: Arc::new(parsed),
            rendered_tags: RwLock::new(HashMap::new()),
        });

        if let Ok(mut guard) = self.cache.write() {
            *guard = Some(Arc::clone(&cached));
        }

        Ok(cached)
    }

    fn find_manifest_path(&self) -> Option<PathBuf> {
        let build_root = self.public_dir.join(&self.build_dir);
        let vite_manifest = build_root.join(".vite/manifest.json");
        if is_regular_file(&vite_manifest) {
            return Some(vite_manifest);
        }
        let root_manifest = build_root.join("manifest.json");
        if is_regular_file(&root_manifest) {
            return Some(root_manifest);
        }
        None
    }
}

/// Registers Stoke's public frontend asset helpers (`vite(...)` and `asset(...)`) on `env`.
pub(crate) fn register_vite_functions(
    env: &mut Environment<'static>,
    resolver: Arc<SiteViteResolver>,
) {
    let vite_resolver = Arc::clone(&resolver);
    env.add_function("vite", move |args: Rest<Value>| -> Result<Value, Error> {
        let mut entries = Vec::new();
        for arg in args.0 {
            match arg.kind() {
                ValueKind::String => {
                    if let Some(s) = arg.as_str() {
                        entries.push(s.to_owned());
                    }
                }
                ValueKind::Seq => {
                    for item in arg.try_iter()? {
                        let Some(s) = item.as_str() else {
                            return Err(Error::new(
                                ErrorKind::InvalidOperation,
                                "vite() list elements must be strings",
                            ));
                        };
                        entries.push(s.to_owned());
                    }
                }
                _ => {
                    return Err(Error::new(
                        ErrorKind::InvalidOperation,
                        "vite() arguments must be entry path strings or a list of strings",
                    ));
                }
            }
        }

        let scope_allow_hmr = with_optional_render_scope(|scope| scope.allow_vite_hmr);
        let html = vite_resolver
            .render_tags(&entries, scope_allow_hmr)
            .map_err(|msg| Error::new(ErrorKind::InvalidOperation, msg))?;
        Ok(Value::from_safe_string(html))
    });

    env.add_function("asset", |path: &str| -> Result<Value, Error> {
        let url = resolve_public_asset_url(path)
            .map_err(|msg| Error::new(ErrorKind::InvalidOperation, msg))?;
        Ok(Value::from_safe_string(url))
    });
}

/// Validates and normalizes a static file path under `public/` into a root-relative URL
/// (e.g., `"favicon.svg"` -> `"/favicon.svg"`, `"/fonts/inter.woff2"` -> `"/fonts/inter.woff2"`).
pub fn resolve_public_asset_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("asset() path must not be empty".to_owned());
    }
    if trimmed.contains('\\') || trimmed.contains('\0') || trimmed.chars().any(char::is_control) {
        return Err(format!("unsafe public asset path '{raw}'"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("//")
        || lower.starts_with("javascript:")
        || lower.starts_with("data:")
    {
        return Err(format!(
            "asset() expects a local path under public/, got '{raw}'"
        ));
    }

    let without_leading = trimmed.trim_start_matches('/');
    if without_leading.is_empty() {
        return Err("asset() path must reference a file under public/".to_owned());
    }

    let mut clean_segments = Vec::new();
    for seg in without_leading.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(format!("unsafe public asset path '{raw}'"));
        }
        clean_segments.push(percent_encode_segment(seg));
    }

    Ok(format!("/{}", clean_segments.join("/")))
}

/// Checks whether a root-relative URI path (e.g., `"/build/assets/site.css"` or `"/favicon.svg"`)
/// resolves safely to a regular file inside `public_dir`, rejecting traversal, symlink escapes,
/// `public/hot`, `public/build/manifest.json`, dotfiles, and isolated Control Panel paths
/// (`public/vendor/stoke-cp/*`). Percent-encoded segments (such as spaces from `asset()`) are
/// decoded before containment checks.
#[must_use]
pub fn public_static_file_exists(public_dir: &Path, uri_path: &str) -> bool {
    if !public_dir.is_dir() {
        return false;
    }
    let trimmed = uri_path.trim();
    let without_frag = trimmed.split_once('#').map_or(trimmed, |(p, _)| p);
    let path_only = without_frag
        .split_once('?')
        .map_or(without_frag, |(p, _)| p);
    let Some(decoded) = percent_decode_utf8(path_only) else {
        return false;
    };
    if decoded.contains('\0') || decoded.contains('\\') || decoded.chars().any(char::is_control) {
        return false;
    }
    let rel = decoded.trim_start_matches('/');
    if rel.is_empty()
        || rel == "hot"
        || rel == "build/manifest.json"
        || rel == "vendor/stoke-cp"
        || rel.starts_with("vendor/stoke-cp/")
    {
        return false;
    }
    // Reject traversal segments and hidden dotfiles/directories (e.g., `.vite/manifest.json`, `.htaccess`).
    if rel
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.'))
    {
        return false;
    }
    let Ok(safe) = SafePath::resolve(public_dir, rel) else {
        return false;
    };
    is_regular_file(safe.as_path())
}

/// Reads and strictly validates a Vite `hot` file, returning a clean `http(s)://host[:port]` origin.
#[must_use]
pub fn read_validated_hot_origin(hot_file: &Path) -> Option<String> {
    let meta = fs::symlink_metadata(hot_file).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_HOT_FILE_BYTES {
        return None;
    }
    let raw = fs::read_to_string(hot_file).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, ';' | ',' | '\'' | '"' | '<' | '>')
        })
    {
        return None;
    }
    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || (parsed.path() != "/" && !parsed.path().is_empty())
    {
        return None;
    }
    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let default_port = if parsed.scheme() == "https" { 443 } else { 80 };
    let origin = match parsed.port() {
        Some(port) if port != default_port => format!("{}://{host}:{port}", parsed.scheme()),
        _ => format!("{}://{host}", parsed.scheme()),
    };
    Some(origin)
}

fn render_hmr_tags(origin: &str, entries: &[String]) -> String {
    let mut html = format!(r#"<script type="module" src="{origin}/@vite/client"></script>"#);
    html.push('\n');
    for entry in entries {
        if is_css_entry(entry) {
            html.push_str(&format!(
                r#"<link rel="stylesheet" href="{origin}/{entry}" />"#
            ));
        } else {
            html.push_str(&format!(
                r#"<script type="module" src="{origin}/{entry}"></script>"#
            ));
        }
        html.push('\n');
    }
    html
}

/// Validates and normalizes an optional CDN base URL (e.g. `ASSET_URL=https://cdn.example.com`).
///
/// Accepts clean `http://` or `https://` URLs with a non-empty host and optional clean path
/// prefix, rejecting credentials, query strings, fragments, HTML/attribute metacharacters (`&`,
/// quotes, `<`, `>`), backslashes, whitespace, control characters, empty `//` path segments, and
/// dot-segment traversal (`.` / `..`, including percent-encoded forms) *before* `Url::parse`
/// dot-segment normalization runs. Returns the normalized URL without a trailing slash, or `None`
/// if invalid.
#[must_use]
pub fn sanitize_asset_base_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '&')
        })
    {
        return None;
    }

    // Validate raw and percent-decoded path segments BEFORE `Url::parse` normalizes `.` / `..`.
    let (_, after_scheme) = trimmed.split_once("://")?;
    if let Some((_, raw_path)) = after_scheme.split_once('/') {
        for seg in raw_path.split('/') {
            if seg.is_empty() || seg == "." || seg == ".." {
                return None;
            }
            let decoded = percent_decode_utf8(seg)?;
            if decoded.is_empty()
                || decoded == "."
                || decoded == ".."
                || decoded.contains('/')
                || decoded.contains('\\')
                || decoded.contains('\0')
                || decoded.chars().any(|c| {
                    c.is_whitespace()
                        || c.is_control()
                        || matches!(c, '"' | '\'' | '<' | '>' | '&')
                })
            {
                return None;
            }
        }
    }

    let parsed = Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return None;
    }
    parsed.host_str().filter(|h| !h.is_empty())?;
    let normalized = parsed.as_str().trim_end_matches('/');
    if normalized.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '&')
    }) {
        return None;
    }
    Some(normalized.to_owned())
}

fn render_manifest_tags(
    manifest: &BTreeMap<String, SiteViteManifestEntry>,
    build_dir: &str,
    asset_url: Option<&str>,
    entries: &[String],
) -> Result<String, String> {
    let mut seen_css: HashSet<String> = HashSet::new();
    let mut seen_preload: HashSet<String> = HashSet::new();
    let mut seen_scripts: HashSet<String> = HashSet::new();
    let mut visited_imports: HashSet<String> = HashSet::new();

    let mut css_files: Vec<String> = Vec::new();
    let mut preload_files: Vec<String> = Vec::new();
    let mut script_files: Vec<(String, Option<String>)> = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn collect_imports(
        manifest: &BTreeMap<String, SiteViteManifestEntry>,
        import_key: &str,
        visited: &mut HashSet<String>,
        seen_css: &mut HashSet<String>,
        seen_preload: &mut HashSet<String>,
        css_files: &mut Vec<String>,
        preload_files: &mut Vec<String>,
    ) {
        if !visited.insert(import_key.to_owned()) {
            return;
        }
        let Some(chunk) = manifest.get(import_key) else {
            return;
        };
        if is_safe_manifest_asset_path(&chunk.file) && seen_preload.insert(chunk.file.clone()) {
            preload_files.push(chunk.file.clone());
        }
        for css in &chunk.css {
            if is_safe_manifest_asset_path(css) && seen_css.insert(css.clone()) {
                css_files.push(css.clone());
            }
        }
        for nested in &chunk.imports {
            collect_imports(
                manifest,
                nested,
                visited,
                seen_css,
                seen_preload,
                css_files,
                preload_files,
            );
        }
    }

    for entry in entries {
        let Some(chunk) = manifest.get(entry) else {
            let available: Vec<&str> = manifest.keys().map(String::as_str).collect();
            return Err(format!(
                "Vite entry '{entry}' not found in manifest (available: [{}]). Check vite.config.js input and run 'npm run build'.",
                available.join(", ")
            ));
        };
        if !is_safe_manifest_asset_path(&chunk.file) {
            return Err(format!(
                "unsafe Vite manifest file path '{}' for entry '{entry}'",
                chunk.file
            ));
        }

        if is_css_entry(&chunk.file) {
            if seen_css.insert(chunk.file.clone()) {
                css_files.push(chunk.file.clone());
            }
        } else {
            for css in &chunk.css {
                if !is_safe_manifest_asset_path(css) {
                    return Err(format!(
                        "unsafe Vite manifest CSS path '{css}' for entry '{entry}'"
                    ));
                }
                if seen_css.insert(css.clone()) {
                    css_files.push(css.clone());
                }
            }
            for imp in &chunk.imports {
                collect_imports(
                    manifest,
                    imp,
                    &mut visited_imports,
                    &mut seen_css,
                    &mut seen_preload,
                    &mut css_files,
                    &mut preload_files,
                );
            }
            if seen_scripts.insert(chunk.file.clone()) {
                let sri = chunk
                    .integrity
                    .as_deref()
                    .filter(|s| is_safe_sri_hash(s))
                    .map(str::to_owned);
                script_files.push((chunk.file.clone(), sri));
            }
        }
    }

    let prefix = match asset_url {
        Some(base) => format!("{base}/{build_dir}"),
        None => format!("/{build_dir}"),
    };
    let mut html = String::new();
    for css in css_files {
        html.push_str(&format!(
            r#"<link rel="stylesheet" href="{prefix}/{css}" />"#
        ));
        html.push('\n');
    }
    for preload in preload_files {
        html.push_str(&format!(
            r#"<link rel="modulepreload" href="{prefix}/{preload}" />"#
        ));
        html.push('\n');
    }
    for (script, sri) in script_files {
        match sri {
            Some(integrity) => html.push_str(&format!(
                r#"<script type="module" src="{prefix}/{script}" integrity="{integrity}"></script>"#
            )),
            None => html.push_str(&format!(
                r#"<script type="module" src="{prefix}/{script}"></script>"#
            )),
        }
        html.push('\n');
    }

    Ok(html)
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_file())
}

fn is_css_entry(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".css")
        || lower.ends_with(".scss")
        || lower.ends_with(".sass")
        || lower.ends_with(".less")
        || lower.ends_with(".pcss")
        || lower.ends_with(".styl")
}

fn is_safe_entry_name(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('\\') || raw.contains('\0') || raw.contains("..") {
        return false;
    }
    if !raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'@'))
    {
        return false;
    }
    Path::new(raw)
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
}

fn is_safe_relative_segment_path(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.contains('\\')
        && !raw.contains('\0')
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
        && Path::new(raw)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn is_safe_manifest_asset_path(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.starts_with('/')
        && !raw.contains('\\')
        && !raw.contains('\0')
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
        && raw
            .split('/')
            .all(|seg| !seg.is_empty() && !seg.starts_with('.'))
}

fn is_safe_sri_hash(raw: &str) -> bool {
    let valid_prefix =
        raw.starts_with("sha256-") || raw.starts_with("sha384-") || raw.starts_with("sha512-");
    valid_prefix
        && raw.len() <= 256
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'/' | b'='))
}

fn percent_encode_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for byte in seg.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode_utf8(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use minijinja::context;
    use tempfile::TempDir;

    #[test]
    fn renders_production_manifest_with_css_preloads_and_sri() {
        let dir = TempDir::new().unwrap();
        let build_dir = dir.path().join("build");
        fs::create_dir_all(&build_dir).unwrap();
        fs::write(
            build_dir.join("manifest.json"),
            r#"{
                "resources/css/site.css": {
                    "file": "assets/site-abc123.css",
                    "isEntry": true
                },
                "resources/js/site.js": {
                    "file": "assets/site-def456.js",
                    "isEntry": true,
                    "imports": ["_chunk.js"],
                    "integrity": "sha384-abcDEF012+/="
                },
                "_chunk.js": {
                    "file": "assets/chunk-789.js",
                    "css": ["assets/chunk-789.css"]
                }
            }"#,
        )
        .unwrap();

        let resolver = SiteViteResolver::new(dir.path());
        let html = resolver
            .render_tags(
                &[
                    "resources/css/site.css".to_owned(),
                    "resources/js/site.js".to_owned(),
                ],
                None,
            )
            .expect("render manifest tags");

        assert!(html.contains(r#"<link rel="stylesheet" href="/build/assets/site-abc123.css" />"#));
        assert!(html.contains(r#"<link rel="stylesheet" href="/build/assets/chunk-789.css" />"#));
        assert!(html.contains(r#"<link rel="modulepreload" href="/build/assets/chunk-789.js" />"#));
        assert!(html.contains(
            r#"<script type="module" src="/build/assets/site-def456.js" integrity="sha384-abcDEF012+/="></script>"#
        ));
    }

    #[test]
    fn supports_vite_dot_manifest_and_reloads_on_update() {
        let dir = TempDir::new().unwrap();
        let dot_vite = dir.path().join("build/.vite");
        fs::create_dir_all(&dot_vite).unwrap();
        let manifest_file = dot_vite.join("manifest.json");
        fs::write(
            &manifest_file,
            r#"{"resources/css/site.css":{"file":"assets/site-v1.css","isEntry":true}}"#,
        )
        .unwrap();

        let resolver = SiteViteResolver::new(dir.path());
        let first = resolver
            .render_tags(&["resources/css/site.css".to_owned()], None)
            .unwrap();
        assert!(first.contains("/build/assets/site-v1.css"));

        // Overwrite manifest with different length to guarantee immediate cache refresh.
        fs::write(
            &manifest_file,
            r#"{"resources/css/site.css":{"file":"assets/site-v2-updated.css","isEntry":true}}"#,
        )
        .unwrap();
        let second = resolver
            .render_tags(&["resources/css/site.css".to_owned()], None)
            .unwrap();
        assert!(second.contains("/build/assets/site-v2-updated.css"));
    }

    #[test]
    fn hmr_only_activates_when_allowed_and_scope_permits() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("build")).unwrap();
        fs::write(dir.path().join("hot"), "http://127.0.0.1:5173\n").unwrap();
        fs::write(
            dir.path().join("build/manifest.json"),
            r#"{"resources/css/site.css":{"file":"assets/site-prod.css","isEntry":true}}"#,
        )
        .unwrap();

        // Production resolver (allow_hmr = false) ignores public/hot.
        let prod = SiteViteResolver::new(dir.path());
        let prod_html = prod
            .render_tags(&["resources/css/site.css".to_owned()], Some(true))
            .unwrap();
        assert!(prod_html.contains("/build/assets/site-prod.css"));
        assert!(!prod_html.contains("5173"));

        // Dev resolver (allow_hmr = true) uses public/hot by default...
        let dev = SiteViteResolver::new(dir.path()).with_allow_hmr(true);
        let dev_html = dev
            .render_tags(
                &[
                    "resources/css/site.css".to_owned(),
                    "resources/js/site.js".to_owned(),
                ],
                Some(true),
            )
            .unwrap();
        assert!(dev_html.contains(
            r#"<script type="module" src="http://127.0.0.1:5173/@vite/client"></script>"#
        ));
        assert!(dev_html.contains(
            r#"<link rel="stylesheet" href="http://127.0.0.1:5173/resources/css/site.css" />"#
        ));
        assert!(dev_html.contains(
            r#"<script type="module" src="http://127.0.0.1:5173/resources/js/site.js"></script>"#
        ));

        // ...but static export / validation scope (`Some(false)`) forces manifest mode!
        let static_html = dev
            .render_tags(&["resources/css/site.css".to_owned()], Some(false))
            .unwrap();
        assert!(static_html.contains("/build/assets/site-prod.css"));
        assert!(!static_html.contains("5173"));

        // CDN `ASSET_URL` prefixes production manifest tags while HMR keeps dev-server URLs.
        let cdn_prod =
            SiteViteResolver::new(dir.path()).with_asset_url(Some("https://cdn.example.com/"));
        let cdn_html = cdn_prod
            .render_tags(&["resources/css/site.css".to_owned()], None)
            .unwrap();
        assert!(
            cdn_html.contains(r#"href="https://cdn.example.com/build/assets/site-prod.css""#),
            "expected CDN prefix, got: {cdn_html}"
        );

        let cdn_dev = SiteViteResolver::new(dir.path())
            .with_allow_hmr(true)
            .with_asset_url(Some("https://cdn.example.com"));
        let cdn_dev_html = cdn_dev
            .render_tags(&["resources/css/site.css".to_owned()], Some(true))
            .unwrap();
        assert!(cdn_dev_html.contains("http://127.0.0.1:5173/resources/css/site.css"));
        assert!(!cdn_dev_html.contains("cdn.example.com"));

        // Unsafe CDN URLs (non-http(s), credentials, query, traversal, percent-encoded traversal,
        // empty path segments, or raw HTML metacharacters like `&`) fail closed to root-relative paths.
        for bad in [
            "javascript:alert(1)",
            "https://cdn.example.com/static/..",
            "https://cdn.example.com/a/../b",
            "https://cdn.example.com/a/%2e%2e/b",
            "https://cdn.example.com/a%2f..",
            "https://cdn.example.com//assets",
            "https://cdn.example.com/a&b",
            "https://cdn.example.com/a%26b",
            "https://user:pass@cdn.example.com",
            "https://cdn.example.com?v=1",
            "https://cdn.example.com#frag",
            "cdn.example.com",
        ] {
            assert!(
                sanitize_asset_base_url(bad).is_none(),
                "expected invalid ASSET_URL '{bad}' to be rejected"
            );
            let bad_cdn = SiteViteResolver::new(dir.path()).with_asset_url(Some(bad));
            let bad_cdn_html = bad_cdn
                .render_tags(&["resources/css/site.css".to_owned()], None)
                .unwrap();
            assert!(
                bad_cdn_html.contains(r#"href="/build/assets/site-prod.css""#),
                "expected fallback for '{bad}', got: {bad_cdn_html}"
            );
        }

        // Valid CDN URL with clean path prefix and default port normalizes cleanly.
        assert_eq!(
            sanitize_asset_base_url("https://cdn.example.com:443/static/"),
            Some("https://cdn.example.com/static".to_owned())
        );
    }

    #[test]
    fn rejects_malicious_hot_files_and_unsafe_paths() {
        let dir = TempDir::new().unwrap();
        let hot = dir.path().join("hot");

        for bad in [
            "javascript:alert(1)",
            "http://127.0.0.1:5173/evil",
            "http://127.0.0.1:5173\" onclick=\"alert(1)",
            "http://user:pass@127.0.0.1:5173",
            "ftp://127.0.0.1:5173",
        ] {
            fs::write(&hot, bad).unwrap();
            assert!(
                read_validated_hot_origin(&hot).is_none(),
                "expected '{bad}' to be rejected"
            );
        }

        assert!(resolve_public_asset_url("../.env").is_err());
        assert!(resolve_public_asset_url("https://evil.example/x.js").is_err());
        assert!(resolve_public_asset_url("javascript:alert(1)").is_err());
        assert_eq!(
            resolve_public_asset_url("favicon.svg").unwrap(),
            "/favicon.svg"
        );
        assert_eq!(
            resolve_public_asset_url("/fonts/inter.woff2").unwrap(),
            "/fonts/inter.woff2"
        );
    }

    #[test]
    fn minijinja_vite_and_asset_functions_support_variadic_and_list_calls() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("build")).unwrap();
        fs::write(
            dir.path().join("build/manifest.json"),
            r#"{
                "resources/css/site.css": { "file": "assets/site-1.css", "isEntry": true },
                "resources/js/site.js": { "file": "assets/site-1.js", "isEntry": true }
            }"#,
        )
        .unwrap();

        let mut env = Environment::new();
        env.set_auto_escape_callback(|_| minijinja::AutoEscape::Html);
        register_vite_functions(&mut env, Arc::new(SiteViteResolver::new(dir.path())));

        let variadic = env
            .render_str(
                r#"{{ vite("resources/css/site.css", "resources/js/site.js") }}<link rel="icon" href="{{ asset("favicon.svg") }}">"#,
                context! {},
            )
            .unwrap();
        assert!(variadic.contains("/build/assets/site-1.css"));
        assert!(variadic.contains("/build/assets/site-1.js"));
        assert!(variadic.contains(r#"href="/favicon.svg""#));

        let list_call = env
            .render_str(r#"{{ vite(["resources/css/site.css"]) }}"#, context! {})
            .unwrap();
        assert!(list_call.contains("/build/assets/site-1.css"));
    }

    #[test]
    fn public_static_file_exists_blocks_hot_dotfiles_and_cp_vendor() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("build/assets")).unwrap();
        fs::create_dir_all(dir.path().join("build/.vite")).unwrap();
        fs::create_dir_all(dir.path().join("vendor/stoke-cp/assets")).unwrap();
        fs::write(dir.path().join("favicon.svg"), "<svg/>").unwrap();
        fs::write(dir.path().join("hot"), "http://127.0.0.1:5173").unwrap();
        fs::write(dir.path().join("build/assets/site.css"), "body{}").unwrap();
        fs::write(dir.path().join("build/manifest.json"), "{}").unwrap();
        fs::write(dir.path().join("build/.vite/manifest.json"), "{}").unwrap();
        fs::write(dir.path().join("vendor/stoke-cp/assets/cp.js"), "").unwrap();
        fs::create_dir_all(dir.path().join("images")).unwrap();
        fs::write(dir.path().join("images/hero banner.png"), "png").unwrap();
        fs::write(dir.path().join("images/café.png"), "png").unwrap();

        assert!(public_static_file_exists(dir.path(), "/favicon.svg"));
        assert!(public_static_file_exists(
            dir.path(),
            "/build/assets/site.css"
        ));
        assert!(public_static_file_exists(
            dir.path(),
            &resolve_public_asset_url("images/hero banner.png").unwrap()
        ));
        assert!(public_static_file_exists(
            dir.path(),
            &resolve_public_asset_url("images/café.png").unwrap()
        ));
        assert!(!public_static_file_exists(dir.path(), "/hot"));
        assert!(!public_static_file_exists(
            dir.path(),
            "/build/manifest.json"
        ));
        assert!(!public_static_file_exists(
            dir.path(),
            "/build/%6danifest.json"
        ));
        assert!(!public_static_file_exists(
            dir.path(),
            "/build/.vite/manifest.json"
        ));
        assert!(!public_static_file_exists(
            dir.path(),
            "/vendor/stoke-cp/assets/cp.js"
        ));
        assert!(!public_static_file_exists(
            dir.path(),
            "/vendor%2fstoke-cp/assets/cp.js"
        ));
        assert!(!public_static_file_exists(dir.path(), "/../.env"));
        assert!(!public_static_file_exists(dir.path(), "/%2e%2e/.env"));
    }
}
