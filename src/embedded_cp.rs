//! Embedded Control Panel Vite asset fallback for single-binary deployments.
//!
//! When Stoke is built after `npm run build`, `build.rs` embeds `public/build/manifest.json`
//! and `public/build/assets/*` directly into the `stoke` binary. This allows `stoke init`
//! workspaces outside the Stoke repository to serve the complete Control Panel with zero
//! manual asset copying while still letting on-disk `public/hot` or `public/build/` take
//! precedence in local development and Docker images.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use laravel::http::header::{CACHE_CONTROL, CONTENT_TYPE, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Response, StatusCode};
use laravel::routing::Params;
use serde::Deserialize;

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

static PARSED_MANIFEST: OnceLock<Option<BTreeMap<String, ViteManifestEntry>>> = OnceLock::new();
static MANIFEST_HASH: OnceLock<Option<String>> = OnceLock::new();

fn parsed_manifest() -> Option<&'static BTreeMap<String, ViteManifestEntry>> {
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
    parsed_manifest().is_some()
}

/// Returns a stable content hash of the embedded Vite manifest for Inertia asset versioning.
#[must_use]
pub fn manifest_hash() -> Option<&'static str> {
    MANIFEST_HASH
        .get_or_init(|| {
            let raw = generated::EMBEDDED_MANIFEST_JSON?;
            let digest = blake3::hash(raw.as_bytes()).to_hex();
            Some(digest[..16].to_owned())
        })
        .as_deref()
}

/// Renders CSP-nonce-aligned `<link>` and `<script type="module">` tags from the embedded
/// Vite build manifest for `entries` (e.g. `["resources/css/app.css", "resources/js/app.tsx"]`).
#[must_use]
pub fn render_vite_tags(entries: &[&str], nonce: Option<&str>) -> Option<String> {
    let manifest = parsed_manifest()?;
    render_vite_tags_from_manifest(manifest, entries, nonce)
}

fn render_vite_tags_from_manifest(
    manifest: &BTreeMap<String, ViteManifestEntry>,
    entries: &[&str],
    nonce: Option<&str>,
) -> Option<String> {
    let safe_nonce = nonce.filter(|n| is_safe_nonce(n));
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
            r#"<link rel="stylesheet" href="/build/{css}" />"#
        ));
        html.push('\n');
    }
    for preload in preload_files {
        html.push_str(&format!(
            r#"<link rel="modulepreload" href="/build/{preload}" />"#
        ));
        html.push('\n');
    }
    for script in script_files {
        match safe_nonce {
            Some(n) => html.push_str(&format!(
                r#"<script type="module" src="/build/{script}" nonce="{n}"></script>"#
            )),
            None => html.push_str(&format!(
                r#"<script type="module" src="/build/{script}"></script>"#
            )),
        }
        html.push('\n');
    }

    (!html.is_empty()).then_some(html)
}

/// Stateless handler for `GET /build/assets/{*path}` serving on-disk `public/build/assets/*`
/// first and transparently falling back to the build assets embedded in the `stoke` binary.
pub async fn serve_build_asset(Params(path): Params<String>) -> Response {
    let Some(clean_rel) = sanitize_asset_subpath(&path) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    // 1. Prefer on-disk `public/build/assets/<rel>` when present (dev rebuilds / Docker).
    let disk_root = laravel::config().app.public_path("build/assets");
    if let Ok(canon_root) = std::fs::canonicalize(&disk_root) {
        let candidate = canon_root.join(&clean_rel);
        if let Ok(canon_file) = std::fs::canonicalize(&candidate)
            && canon_file.starts_with(&canon_root)
            && canon_file.is_file()
            && let Ok(bytes) = tokio::fs::read(&canon_file).await
        {
            return build_asset_response(bytes, &clean_rel);
        }
    }

    // 2. Fallback to Vite assets embedded inside the compiled binary.
    if let Ok(idx) =
        generated::EMBEDDED_ASSET_FILES.binary_search_by_key(&clean_rel.as_str(), |(k, _)| *k)
    {
        let (_, bytes) = generated::EMBEDDED_ASSET_FILES[idx];
        return build_asset_response(bytes.to_vec(), &clean_rel);
    }

    StatusCode::NOT_FOUND.into_response()
}

fn build_asset_response(bytes: Vec<u8>, rel_path: &str) -> Response {
    let mut response = (StatusCode::OK, bytes).into_response();
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(mime_for_asset(rel_path)));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn sanitize_asset_subpath(raw: &str) -> Option<String> {
    let trimmed = raw.trim_start_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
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

    #[test]
    fn renders_nonce_aligned_vite_tags_from_manifest() {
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

        assert!(html.contains(r#"<link rel="stylesheet" href="/build/assets/app-123.css" />"#));
        assert!(html.contains(r#"<link rel="stylesheet" href="/build/assets/shared-789.css" />"#));
        assert!(html.contains(r#"<link rel="modulepreload" href="/build/assets/shared-789.js" />"#));
        assert!(html.contains(
            r#"<script type="module" src="/build/assets/app-456.js" nonce="nonceABC_-123"></script>"#
        ));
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
        assert!(html.contains(r#"<script type="module" src="/build/assets/app-456.js"></script>"#));
    }
}
