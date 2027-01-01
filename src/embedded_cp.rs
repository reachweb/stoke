//! Isolated Control Panel Vite asset loader, tag renderer, and single-binary fallback.
//!
//! Stoke isolates Control Panel assets under `public/vendor/stoke-cp/` (URL prefix
//! `/vendor/stoke-cp/`, HMR hot file `public/vendor/stoke-cp/hot`) so site developers
//! completely own standard `public/build/`, `public/hot`, and `vite.config.*` for their
//! public site frontend without ever colliding with `/cp`.
//!
//! Resolution order for Control Panel assets:
//! 1. Local CP Vite HMR dev server (`APP_ENV=local` and valid `public/vendor/stoke-cp/hot`)
//! 2. On-disk CP build manifest (`public/vendor/stoke-cp/.vite/manifest.json` or `manifest.json`)
//! 3. Embedded CP Vite assets baked into the `stoke` binary at build time by `build.rs`

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock, RwLock};
use std::time::SystemTime;

use laravel::axum::body::{Body, Bytes};
use laravel::http::header::{
    ACCEPT_ENCODING, CACHE_CONTROL, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderValue,
    VARY, X_CONTENT_TYPE_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use serde::Deserialize;

use crate::http::middleware::response_optimization::{
    accept_encoding_headers_allow_gzip, gzip_compress,
};
use crate::http::middleware::security_headers::read_vite_hmr_origins;

/// Public subdirectory housing isolated Control Panel Vite assets (`public/vendor/stoke-cp`).
pub const CP_BUILD_SUBDIR: &str = "vendor/stoke-cp";

/// Public-relative path to the Control Panel Vite HMR hot file (`public/vendor/stoke-cp/hot`).
pub const CP_HOT_REL_PATH: &str = "vendor/stoke-cp/hot";

/// URL prefix under which Control Panel Vite assets are served.
pub const CP_ASSET_URL_PREFIX: &str = "/vendor/stoke-cp";

/// Maximum bytes read from an on-disk CP Vite manifest (4 MiB).
const MAX_CP_MANIFEST_BYTES: u64 = 4 * 1024 * 1024;

mod generated {
    include!(concat!(env!("OUT_DIR"), "/embedded_cp_assets.rs"));
}

#[derive(Debug, Clone, Deserialize)]
struct ViteManifestEntry {
    file: String,
    #[serde(default)]
    css: Vec<String>,
    #[serde(default)]
    imports: Vec<String>,
}

#[derive(Debug, Clone)]
struct CachedOnDiskCpManifest {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    version_hash: String,
    entries: Arc<BTreeMap<String, ViteManifestEntry>>,
}

static PARSED_MANIFEST: OnceLock<Option<BTreeMap<String, ViteManifestEntry>>> = OnceLock::new();
static MANIFEST_HASH: OnceLock<Option<String>> = OnceLock::new();
static ON_DISK_MANIFEST_CACHE: RwLock<Option<CachedOnDiskCpManifest>> = RwLock::new(None);

fn parsed_embedded_manifest() -> Option<&'static BTreeMap<String, ViteManifestEntry>> {
    PARSED_MANIFEST
        .get_or_init(|| {
            let raw = generated::EMBEDDED_MANIFEST_JSON?;
            serde_json::from_str::<BTreeMap<String, ViteManifestEntry>>(raw).ok()
        })
        .as_ref()
}

/// Returns `true` when compiled Control Panel Vite assets were embedded at build time.
#[must_use]
pub fn has_embedded_manifest() -> bool {
    parsed_embedded_manifest().is_some()
}

/// Returns the embedded standalone opt-in progressive forms script (`/vendor/stoke-forms/forms.js`).
#[must_use]
pub fn embedded_forms_script() -> Option<&'static [u8]> {
    generated::EMBEDDED_FORMS_JS
}

/// Returns a stable content hash of the embedded CP Vite manifest for Inertia asset versioning.
#[must_use]
pub fn manifest_hash() -> Option<&'static str> {
    MANIFEST_HASH
        .get_or_init(|| {
            let raw = generated::EMBEDDED_MANIFEST_JSON?;
            Some(hash_manifest_str(raw))
        })
        .as_deref()
}

fn hash_manifest_str(raw: &str) -> String {
    let digest = blake3::hash(raw.as_bytes()).to_hex();
    digest[..16].to_owned()
}

fn resolve_on_disk_cp_manifest_path(base_path: &Path) -> Option<PathBuf> {
    let build_dir = base_path.join("public").join(CP_BUILD_SUBDIR);
    let vite_manifest = build_dir.join(".vite/manifest.json");
    if vite_manifest.is_file() {
        return Some(vite_manifest);
    }
    let root_manifest = build_dir.join("manifest.json");
    if root_manifest.is_file() {
        return Some(root_manifest);
    }
    None
}

fn load_on_disk_cp_manifest(base_path: &Path) -> Option<CachedOnDiskCpManifest> {
    let path = resolve_on_disk_cp_manifest_path(base_path)?;
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_CP_MANIFEST_BYTES {
        return None;
    }
    let modified = meta.modified().ok();
    let len = meta.len();

    if let Ok(guard) = ON_DISK_MANIFEST_CACHE.read()
        && let Some(cached) = guard.as_ref()
        && cached.path == path
        && cached.modified == modified
        && cached.len == len
    {
        return Some(cached.clone());
    }

    let raw = fs::read_to_string(&path).ok()?;
    let parsed: BTreeMap<String, ViteManifestEntry> = serde_json::from_str(&raw).ok()?;
    let entry = CachedOnDiskCpManifest {
        path,
        modified,
        len,
        version_hash: hash_manifest_str(&raw),
        entries: Arc::new(parsed),
    };
    if let Ok(mut guard) = ON_DISK_MANIFEST_CACHE.write() {
        *guard = Some(entry.clone());
    }
    Some(entry)
}

/// Resolves the Inertia asset version hash for the isolated Control Panel build.
///
/// Checks local CP HMR first (in `local` env), then on-disk `public/vendor/stoke-cp/*manifest.json`
/// (mtime/size cached), and finally falls back to the embedded CP manifest hash. Completely ignores
/// the user's site `public/hot` and `public/build/manifest.json`.
#[must_use]
pub fn cp_manifest_version(base_path: &Path, is_local_env: bool) -> Option<String> {
    if is_local_env {
        let hot_path = base_path.join("public").join(CP_HOT_REL_PATH);
        if read_vite_hmr_origins(&hot_path).is_some() {
            return Some("dev".to_owned());
        }
    }

    if let Some(cached) = load_on_disk_cp_manifest(base_path) {
        return Some(cached.version_hash);
    }

    manifest_hash().map(str::to_owned)
}

/// Renders CSP-nonce-aligned Vite tags for the Control Panel from:
/// 1. Local CP Vite HMR (`public/vendor/stoke-cp/hot` when `is_local_env == true`)
/// 2. On-disk CP manifest (`public/vendor/stoke-cp/.vite/manifest.json` or `manifest.json`, cached)
/// 3. Embedded CP manifest compiled into the `stoke` binary
///
/// Completely isolated from the public site's `public/hot` and `public/build/`.
#[must_use]
pub fn render_cp_vite_tags(
    base_path: &Path,
    is_local_env: bool,
    entries: &[&str],
    nonce: Option<&str>,
) -> Option<String> {
    if is_local_env {
        let hot_path = base_path.join("public").join(CP_HOT_REL_PATH);
        if let Some((http_origin, _)) = read_vite_hmr_origins(&hot_path) {
            return render_hmr_dev_tags(&http_origin, entries, nonce);
        }
    }

    if let Some(cached) = load_on_disk_cp_manifest(base_path)
        && let Some(html) = render_vite_tags_from_manifest(&cached.entries, entries, nonce)
    {
        return Some(html);
    }

    render_vite_tags(entries, nonce)
}

/// Renders CSP-nonce-aligned `<link>` and `<script type="module">` tags from the embedded
/// CP Vite build manifest for `entries` (e.g. `["resources/css/app.css", "resources/js/app.tsx"]`).
#[must_use]
pub fn render_vite_tags(entries: &[&str], nonce: Option<&str>) -> Option<String> {
    let manifest = parsed_embedded_manifest()?;
    render_vite_tags_from_manifest(manifest, entries, nonce)
}

fn render_hmr_dev_tags(
    http_origin: &str,
    entries: &[&str],
    nonce: Option<&str>,
) -> Option<String> {
    let safe_nonce = nonce.filter(|n| is_safe_nonce(n));
    let nonce_attr = safe_nonce
        .map(|n| format!(r#" nonce="{n}""#))
        .unwrap_or_default();

    let mut html = String::new();
    // React Fast Refresh preamble required before Vite entry scripts in local CP dev mode.
    html.push_str(&format!(
        r#"<script type="module"{nonce_attr}>
import RefreshRuntime from '{http_origin}/@react-refresh'
RefreshRuntime.injectIntoGlobalHook(window)
window.$RefreshReg$ = () => {{}}
window.$RefreshSig$ = () => (type) => type
window.__vite_plugin_react_preamble_installed__ = true
</script>
<script type="module" src="{http_origin}/@vite/client"{nonce_attr}></script>
"#
    ));

    for &entry in entries {
        let clean = entry.trim_start_matches('/');
        if clean.is_empty()
            || clean.contains("..")
            || !clean
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
        {
            return None;
        }
        if clean.ends_with(".css") {
            html.push_str(&format!(
                r#"<link rel="stylesheet" href="{http_origin}/{clean}"{nonce_attr} />"#
            ));
        } else {
            html.push_str(&format!(
                r#"<script type="module" src="{http_origin}/{clean}"{nonce_attr}></script>"#
            ));
        }
        html.push('\n');
    }

    Some(html)
}

fn render_vite_tags_from_manifest(
    manifest: &BTreeMap<String, ViteManifestEntry>,
    entries: &[&str],
    nonce: Option<&str>,
) -> Option<String> {
    let safe_nonce = nonce.filter(|n| is_safe_nonce(n));
    let nonce_attr = safe_nonce
        .map(|n| format!(r#" nonce="{n}""#))
        .unwrap_or_default();
    let mut seen_css: HashSet<String> = HashSet::new();
    let mut seen_preload: HashSet<String> = HashSet::new();
    let mut seen_scripts: HashSet<String> = HashSet::new();
    let mut visited_imports: HashSet<String> = HashSet::new();

    let mut css_files: Vec<String> = Vec::new();
    let mut preload_files: Vec<String> = Vec::new();
    let mut script_files: Vec<String> = Vec::new();

    fn collect_imports(
        manifest: &BTreeMap<String, ViteManifestEntry>,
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

    for &entry in entries {
        let chunk = manifest.get(entry)?;
        if !is_safe_manifest_asset_path(&chunk.file) {
            return None;
        }

        if chunk.file.ends_with(".css") {
            if seen_css.insert(chunk.file.clone()) {
                css_files.push(chunk.file.clone());
            }
        } else {
            for css in &chunk.css {
                if is_safe_manifest_asset_path(css) && seen_css.insert(css.clone()) {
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
                script_files.push(chunk.file.clone());
            }
        }
    }

    let mut html = String::new();
    for css in css_files {
        html.push_str(&format!(
            r#"<link rel="stylesheet" href="{CP_ASSET_URL_PREFIX}/{css}"{nonce_attr} />"#
        ));
        html.push('\n');
    }
    for preload in preload_files {
        html.push_str(&format!(
            r#"<link rel="modulepreload" href="{CP_ASSET_URL_PREFIX}/{preload}"{nonce_attr} />"#
        ));
        html.push('\n');
    }
    for script in script_files {
        html.push_str(&format!(
            r#"<script type="module" src="{CP_ASSET_URL_PREFIX}/{script}"{nonce_attr}></script>"#
        ));
        html.push('\n');
    }

    (!html.is_empty()).then_some(html)
}

static EMBEDDED_GZIP_CACHE: LazyLock<RwLock<HashMap<&'static str, Option<Bytes>>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn is_gzip_beneficial_asset(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    lower.ends_with(".js")
        || lower.ends_with(".mjs")
        || lower.ends_with(".css")
        || lower.ends_with(".svg")
        || lower.ends_with(".json")
        || lower.ends_with(".map")
}

fn cached_embedded_gzip(key: &'static str, raw: &'static [u8]) -> Option<Bytes> {
    if raw.len() < 256 || !is_gzip_beneficial_asset(key) {
        return None;
    }
    if let Ok(guard) = EMBEDDED_GZIP_CACHE.read()
        && let Some(hit) = guard.get(key)
    {
        return hit.clone();
    }
    let compressed = gzip_compress(raw)
        .ok()
        .filter(|gz| gz.len() < raw.len())
        .map(Bytes::from);
    if let Ok(mut guard) = EMBEDDED_GZIP_CACHE.write() {
        guard.insert(key, compressed.clone());
    }
    compressed
}

/// Stateless handler for `GET /vendor/stoke-cp/assets/{*path}` serving on-disk
/// `public/vendor/stoke-cp/assets/*` first and transparently falling back to the CP build assets
/// embedded in the `stoke` binary.
pub async fn serve_build_asset(Params(path): Params<String>, request: Request) -> Response {
    let Some(clean_rel) = sanitize_asset_subpath(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let accepts_gzip = accept_encoding_headers_allow_gzip(
        request
            .headers()
            .get_all(ACCEPT_ENCODING)
            .iter()
            .filter_map(|v| v.to_str().ok()),
    );

    // 1. Prefer on-disk `public/vendor/stoke-cp/assets/<rel>` when present (dev rebuilds / Docker).
    let disk_root = laravel::config()
        .app
        .public_path(format!("{CP_BUILD_SUBDIR}/assets"));
    if let Ok(canon_root) = fs::canonicalize(&disk_root) {
        let candidate = canon_root.join(&clean_rel);
        if let Ok(canon_file) = fs::canonicalize(&candidate)
            && canon_file.starts_with(&canon_root)
            && canon_file.is_file()
            && let Ok(bytes) = tokio::fs::read(&canon_file).await
        {
            return build_asset_response(Bytes::from(bytes), &clean_rel, false);
        }
    }

    // 2. Fallback to CP Vite assets embedded inside the compiled binary (zero-copy + pre-gzipped).
    if let Ok(idx) =
        generated::EMBEDDED_ASSET_FILES.binary_search_by_key(&clean_rel.as_str(), |(k, _)| *k)
    {
        let (key, bytes) = generated::EMBEDDED_ASSET_FILES[idx];
        if accepts_gzip
            && let Some(gz) = cached_embedded_gzip(key, bytes)
        {
            return build_asset_response(gz, &clean_rel, true);
        }
        return build_asset_response(Bytes::from_static(bytes), &clean_rel, false);
    }

    StatusCode::NOT_FOUND.into_response()
}

fn build_asset_response(bytes: Bytes, rel_path: &str, is_gzip: bool) -> Response {
    let len = bytes.len();
    let mut http_resp = laravel::axum::http::Response::new(Body::from(bytes));
    *http_resp.status_mut() = StatusCode::OK;
    let headers = http_resp.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(mime_for_asset(rel_path)));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    if let Ok(len_hdr) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(CONTENT_LENGTH, len_hdr);
    }
    if is_gzip {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    } else if is_gzip_beneficial_asset(rel_path) && len >= 256 {
        headers.insert(VARY, HeaderValue::from_static("Accept-Encoding"));
    }
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Response::from_http(http_resp)
}

fn sanitize_asset_subpath(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_safe_manifest_asset_path(raw: &str) -> bool {
    raw.starts_with("assets/")
        && !raw.contains("..")
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
}

fn is_safe_nonce(nonce: &str) -> bool {
    !nonce.is_empty()
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'+' | b'/' | b'='))
}

fn mime_for_asset(path: &str) -> &'static str {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("svg") => "image/svg+xml; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("map" | "json") => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn renders_nonce_aligned_cp_vite_tags_from_manifest() {
        let raw = r#"{
            "resources/css/app.css": {
                "file": "assets/app-123.css",
                "isEntry": true
            },
            "resources/js/app.tsx": {
                "file": "assets/app-456.js",
                "isEntry": true,
                "imports": ["_shared.js"]
            },
            "_shared.js": {
                "file": "assets/shared-789.js",
                "css": ["assets/shared-789.css"]
            }
        }"#;
        let manifest: BTreeMap<String, ViteManifestEntry> = serde_json::from_str(raw).unwrap();
        let html = render_vite_tags_from_manifest(
            &manifest,
            &["resources/css/app.css", "resources/js/app.tsx"],
            Some("nonceABC_-123"),
        )
        .expect("render tags");

        assert!(html.contains(
            r#"<link rel="stylesheet" href="/vendor/stoke-cp/assets/app-123.css" nonce="nonceABC_-123" />"#
        ));
        assert!(html.contains(
            r#"<link rel="stylesheet" href="/vendor/stoke-cp/assets/shared-789.css" nonce="nonceABC_-123" />"#
        ));
        assert!(html.contains(
            r#"<link rel="modulepreload" href="/vendor/stoke-cp/assets/shared-789.js" nonce="nonceABC_-123" />"#
        ));
        assert!(html.contains(
            r#"<script type="module" src="/vendor/stoke-cp/assets/app-456.js" nonce="nonceABC_-123"></script>"#
        ));
    }

    #[test]
    fn cp_tags_ignore_public_site_hot_and_build_manifest() {
        let dir = TempDir::new().unwrap();
        // Public site has its own Vite dev server and build manifest under public/.
        fs::create_dir_all(dir.path().join("public/build")).unwrap();
        fs::write(dir.path().join("public/hot"), "http://127.0.0.1:5173").unwrap();
        fs::write(
            dir.path().join("public/build/manifest.json"),
            r#"{"resources/css/site.css":{"file":"assets/site-999.css","isEntry":true}}"#,
        )
        .unwrap();

        // Isolated CP manifest lives strictly under public/vendor/stoke-cp/.
        fs::create_dir_all(dir.path().join("public/vendor/stoke-cp")).unwrap();
        fs::write(
            dir.path().join("public/vendor/stoke-cp/manifest.json"),
            r#"{
                "resources/css/app.css": { "file": "assets/cp-111.css", "isEntry": true },
                "resources/js/app.tsx": { "file": "assets/cp-222.js", "isEntry": true }
            }"#,
        )
        .unwrap();

        let html = render_cp_vite_tags(
            dir.path(),
            true,
            &["resources/css/app.css", "resources/js/app.tsx"],
            Some("cp-nonce"),
        )
        .expect("CP renders from isolated vendor/stoke-cp manifest");

        assert!(html.contains("/vendor/stoke-cp/assets/cp-111.css"));
        assert!(html.contains("/vendor/stoke-cp/assets/cp-222.js"));
        assert!(
            !html.contains("5173"),
            "public site hot file must never hijack Control Panel tags"
        );
        assert!(
            !html.contains("site-999"),
            "public site manifest must never hijack Control Panel tags"
        );
    }

    #[test]
    fn cp_hmr_tags_only_activate_in_local_env_with_vendor_hot_file() {
        let dir = TempDir::new().unwrap();
        fs::create_dir_all(dir.path().join("public/vendor/stoke-cp")).unwrap();
        fs::write(
            dir.path().join("public/vendor/stoke-cp/hot"),
            "http://127.0.0.1:5174\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("public/vendor/stoke-cp/manifest.json"),
            r#"{
                "resources/css/app.css": { "file": "assets/cp-111.css", "isEntry": true },
                "resources/js/app.tsx": { "file": "assets/cp-222.js", "isEntry": true }
            }"#,
        )
        .unwrap();

        let dev_html = render_cp_vite_tags(
            dir.path(),
            true,
            &["resources/css/app.css", "resources/js/app.tsx"],
            Some("devNonce"),
        )
        .expect("dev tags");
        assert!(dev_html.contains("http://127.0.0.1:5174/@react-refresh"));
        assert!(dev_html.contains("http://127.0.0.1:5174/@vite/client"));
        assert!(dev_html.contains(r#"nonce="devNonce""#));
        assert_eq!(cp_manifest_version(dir.path(), true).as_deref(), Some("dev"));

        // Non-local env MUST ignore public/vendor/stoke-cp/hot and serve manifest tags.
        let prod_html = render_cp_vite_tags(
            dir.path(),
            false,
            &["resources/css/app.css", "resources/js/app.tsx"],
            None,
        )
        .expect("prod tags");
        assert!(!prod_html.contains("5174"));
        assert!(prod_html.contains("/vendor/stoke-cp/assets/cp-111.css"));
        assert_ne!(cp_manifest_version(dir.path(), false).as_deref(), Some("dev"));
    }

    #[test]
    fn rejects_traversal_and_unsafe_nonces() {
        assert!(sanitize_asset_subpath("../manifest.json").is_none());
        assert!(sanitize_asset_subpath("foo/../../etc/passwd").is_none());
        assert!(sanitize_asset_subpath(r"foo\bar.js").is_none());
        assert_eq!(
            sanitize_asset_subpath("app-Brb3sdJu.js").as_deref(),
            Some("app-Brb3sdJu.js")
        );

        let raw = r#"{
            "resources/js/app.tsx": { "file": "assets/app-456.js" }
        }"#;
        let manifest: BTreeMap<String, ViteManifestEntry> = serde_json::from_str(raw).unwrap();
        let html = render_vite_tags_from_manifest(
            &manifest,
            &["resources/js/app.tsx"],
            Some(r#"bad" onclick="alert(1)"#),
        )
        .expect("render without unsafe nonce");
        assert!(!html.contains("onclick"));
        assert!(
            html.contains(r#"<script type="module" src="/vendor/stoke-cp/assets/app-456.js"></script>"#)
        );
    }

    #[test]
    fn on_disk_cp_manifest_cache_refreshes_on_rebuild() {
        let dir = TempDir::new().unwrap();
        let cp_dir = dir.path().join("public/vendor/stoke-cp");
        fs::create_dir_all(&cp_dir).unwrap();
        let manifest_path = cp_dir.join("manifest.json");
        fs::write(
            &manifest_path,
            r#"{
                "resources/css/app.css": { "file": "assets/cp-v1.css", "isEntry": true },
                "resources/js/app.tsx": { "file": "assets/cp-v1.js", "isEntry": true }
            }"#,
        )
        .unwrap();

        let v1 = cp_manifest_version(dir.path(), false).expect("v1 version");
        let html1 = render_cp_vite_tags(
            dir.path(),
            false,
            &["resources/css/app.css", "resources/js/app.tsx"],
            None,
        )
        .expect("v1 tags");
        assert!(html1.contains("/vendor/stoke-cp/assets/cp-v1.css"));

        // Overwrite with a different-length manifest to confirm cache refresh.
        fs::write(
            &manifest_path,
            r#"{
                "resources/css/app.css": { "file": "assets/cp-v2-rebuilt.css", "isEntry": true },
                "resources/js/app.tsx": { "file": "assets/cp-v2-rebuilt.js", "isEntry": true }
            }"#,
        )
        .unwrap();

        let v2 = cp_manifest_version(dir.path(), false).expect("v2 version");
        assert_ne!(v1, v2);
        let html2 = render_cp_vite_tags(
            dir.path(),
            false,
            &["resources/css/app.css", "resources/js/app.tsx"],
            None,
        )
        .expect("v2 tags");
        assert!(html2.contains("/vendor/stoke-cp/assets/cp-v2-rebuilt.css"));
    }
}
