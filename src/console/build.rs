//! `stoke build --static [--out <DIR>] [--clean] [--base-url <URL>] [--path <WORKSPACE>] [--json]`
//! console command (`T6.4`).
//!
//! Exports every published public route, built-in SEO endpoint (`/sitemap.xml`, `/robots.txt`,
//! `/rss/*.xml`), optional `404.html`, and all referenced `/img/*` derivatives (plus direct local
//! assets) into a self-contained static directory ready for Cloudflare Pages, Netlify, or S3.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use laravel::console::{Console, clap};
use laravel::time::ToSpan;
use serde::{Deserialize, Serialize};
use stoke_core::config::StokeConfig;
use stoke_core::validation::{DiagnosticSeverity, ValidationDiagnostic};
use stoke_media::{ImageTransformer, TransformParams, verify_transform};
use stoke_templates::{
    ProjectValidator, RenderedStaticImage, StaticExportOptions, StaticExportReport, StaticExporter,
    StaticHtmlStyle, StaticImageRenderer, StaticImageRequest,
};

use crate::console::workspace_db::resolve_workspace_asset_url;
use crate::state::{AppState, AppStateOptions, generate_ephemeral_signing_key};

/// Structured output emitted by `stoke build --static --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildCommandReport {
    /// `true` when static export succeeded with zero validation errors and zero broken links.
    pub ok: bool,
    /// Optional top-level error message when the command failed before or during export.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Detailed static export report when the exporter ran to completion.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub export: Option<StaticExportReport>,
    /// Project validation errors that blocked static export, if any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub validation_errors: Vec<ValidationDiagnostic>,
}

/// CLI argument selecting exported HTML file layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum HtmlStyleArg {
    /// Write directory indexes (`support/index.html`, `en/index.html`). Default.
    #[default]
    Directory,
    /// Write flat `.html` files (`support.html`, `en.html`, `en/support.html`) for Cloudflare Pages pretty URLs.
    File,
}

impl From<HtmlStyleArg> for StaticHtmlStyle {
    fn from(value: HtmlStyleArg) -> Self {
        match value {
            HtmlStyleArg::Directory => Self::Directory,
            HtmlStyleArg::File => Self::File,
        }
    }
}

/// CLI command exporting a Stoke CMS workspace into a static site directory.
#[derive(Debug, Clone, clap::Parser)]
#[command(
    name = "build",
    alias = "stoke:build",
    about = "Build static site export artifacts for deployment (Cloudflare Pages, Netlify, S3)"
)]
pub struct BuildCommand {
    /// Export all published routes, SEO feeds, and pre-rendered /img/* derivatives as static files.
    #[arg(long = "static")]
    pub static_export: bool,

    /// Output directory for exported static files (defaults to `dist`; must not contain `..`).
    #[arg(long, default_value = "dist")]
    pub out: PathBuf,

    /// Wipe existing contents of the output directory safely before exporting.
    #[arg(long)]
    pub clean: bool,

    /// Override the canonical base URL (e.g. `https://example.com`) for exported HTML, sitemap, robots, and RSS.
    #[arg(long)]
    pub base_url: Option<String>,

    /// Optional workspace root override (defaults to AppState::root() or current directory).
    #[arg(long, alias = "root")]
    pub path: Option<PathBuf>,

    /// HTML file layout (`directory` writes `support/index.html`; `file` writes `support.html` for Cloudflare Pages pretty URLs).
    #[arg(long = "html-style", value_enum, default_value_t = HtmlStyleArg::Directory)]
    pub html_style: HtmlStyleArg,

    /// Copy every non-hidden asset on the active local public disk into the output directory,
    /// even when referenced dynamically from JavaScript.
    #[arg(long)]
    pub include_all_assets: bool,

    /// Emit structured JSON summary only to stdout (zero non-JSON bytes on stdout).
    #[arg(long)]
    pub json: bool,
}

#[laravel::console::command]
impl BuildCommand {
    async fn handle(self, console: &mut Console) -> laravel::Result<u8> {
        let workspace = self
            .path
            .clone()
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
        let target = if self.out.is_absolute() {
            self.out.clone()
        } else {
            workspace.join(&self.out)
        };
        let lock_key = format!(
            "framework/command:5:build:{}",
            crate::console::normalized_lock_id(&target)
        );
        let as_json = self.json;
        let lock = laravel::cache::lock(&lock_key, 15.minutes())?;
        if let Some(code) = lock.get(|| execute_build(self, console)).await? {
            return Ok(code);
        }

        let msg = "The [build] command is already running.";
        if as_json {
            emit_result(
                console,
                true,
                BuildCommandReport {
                    ok: false,
                    error: Some(msg.to_owned()),
                    export: None,
                    validation_errors: Vec::new(),
                },
            )
        } else {
            console.line(msg);
            Ok(1)
        }
    }
}

async fn execute_build(cmd: BuildCommand, console: &mut Console) -> laravel::Result<u8> {
    if !cmd.static_export {
        let msg = "Missing required flag '--static'. Run `stoke build --static --out dist` to export a static site.";
        return emit_result(
            console,
            cmd.json,
            BuildCommandReport {
                ok: false,
                error: Some(msg.to_owned()),
                export: None,
                validation_errors: Vec::new(),
            },
        );
    }

    let workspace_root = match &cmd.path {
        Some(explicit) => explicit.clone(),
        None => {
            if let Ok(state) = laravel::resolve::<AppState>().await {
                state.root().to_path_buf()
            } else {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            }
        }
    };

    let report = run_static_build_with_options(
        &workspace_root,
        &cmd.out,
        StaticBuildParams {
            clean: cmd.clean,
            base_url: cmd.base_url.as_deref(),
            include_all_assets: cmd.include_all_assets,
            html_style: cmd.html_style.into(),
        },
    )
    .await;

    emit_result(console, cmd.json, report)
}

/// Optional parameters controlling [`run_static_build_with_options`].
#[derive(Debug, Default, Clone, Copy)]
pub struct StaticBuildParams<'a> {
    /// Wipe existing files inside the output directory safely before exporting.
    pub clean: bool,
    /// Optional canonical base URL override.
    pub base_url: Option<&'a str>,
    /// Copy every non-hidden asset from the active local public disk into `out_dir`.
    pub include_all_assets: bool,
    /// Exported HTML filename layout (`Directory` or `File`).
    pub html_style: StaticHtmlStyle,
}

/// Executes a standalone static build for `workspace_root` into `out_arg`.
pub async fn run_static_build(
    workspace_root: &Path,
    out_arg: &Path,
    clean: bool,
    base_url: Option<&str>,
) -> BuildCommandReport {
    run_static_build_with_options(
        workspace_root,
        out_arg,
        StaticBuildParams {
            clean,
            base_url,
            include_all_assets: false,
            html_style: StaticHtmlStyle::Directory,
        },
    )
    .await
}

/// Executes a standalone static build for `workspace_root` into `out_arg` with full options.
pub async fn run_static_build_with_options(
    workspace_root: &Path,
    out_arg: &Path,
    params: StaticBuildParams<'_>,
) -> BuildCommandReport {
    let clean = params.clean;
    let base_url = params.base_url;
    // Reject `..` traversal in `--out` before resolving relative paths against `workspace_root`.
    let target_out_dir = match resolve_target_out_dir(workspace_root, out_arg) {
        Ok(dir) => dir,
        Err(msg) => {
            return BuildCommandReport {
                ok: false,
                error: Some(msg),
                export: None,
                validation_errors: Vec::new(),
            };
        }
    };

    let dotenv = crate::console::workspace_db::parse_dotenv_file(&workspace_root.join(".env"));
    let config_path = workspace_root.join("config/stoke.yaml");
    let config = match StokeConfig::load_from_file_or_default_with_env(&config_path, |key| {
        std::env::var(key).ok().or_else(|| dotenv.get(key).cloned())
    }) {
        Ok(cfg) => cfg,
        Err(err) => {
            return BuildCommandReport {
                ok: false,
                error: Some(format!("Failed to load Stoke configuration: {err}")),
                export: None,
                validation_errors: Vec::new(),
            };
        }
    };

    // Use configured signing key when available, else a per-build ephemeral key shared exclusively
    // between this build's template resolver and image renderer (signatures are stripped when
    // custom URLs are rewritten to query-free static filenames).
    let asset_url = resolve_workspace_asset_url(&dotenv);
    let signing_key = resolve_build_signing_key();
    let state = match AppState::try_from_config_with_options(
        workspace_root.to_path_buf(),
        config,
        Arc::clone(&signing_key),
        AppStateOptions::default().with_asset_url(asset_url),
    ) {
        Ok(s) => s,
        Err(err) => {
            return BuildCommandReport {
                ok: false,
                error: Some(format!("Failed to initialize Stoke workspace: {err}")),
                export: None,
                validation_errors: Vec::new(),
            };
        }
    };

    // Fail loudly if schemas, content, or templates have static validation errors.
    let validation = ProjectValidator::validate_all_with_options(
        &state.content_store,
        &state.templates,
        None,
        false,
    );
    if validation.error_count > 0 {
        let errors: Vec<ValidationDiagnostic> = validation
            .diagnostics
            .into_iter()
            .filter(|d| d.severity == DiagnosticSeverity::Error)
            .collect();
        return BuildCommandReport {
            ok: false,
            error: Some(format!(
                "Workspace validation failed with {} error(s); fix them before exporting.",
                errors.len()
            )),
            export: None,
            validation_errors: errors,
        };
    }

    let graph = state.content_store.load();
    let renderer: Arc<dyn StaticImageRenderer> = Arc::new(MediaImageRenderer::new(
        Arc::clone(&state.image_transformer),
        signing_key,
    ));

    let mut options = StaticExportOptions::default()
        .with_clean(clean)
        .with_include_all_assets(params.include_all_assets)
        .with_html_style(params.html_style)
        .with_workspace_root(workspace_root);
    if let Some(forms_js) = crate::embedded_cp::embedded_forms_script() {
        options = options.with_forms_js_bytes(forms_js);
    }
    if let Some(url) = base_url {
        options = options.with_base_url(url);
    }

    let exporter = StaticExporter::new(
        Arc::clone(&graph),
        Arc::clone(&state.templates),
        Arc::clone(&state.site_router),
        Arc::clone(&state.config),
        target_out_dir,
    )
    .with_image_renderer(renderer)
    .with_options(options);

    match exporter.export().await {
        Ok(export_report) => {
            if export_report.broken_links.is_empty() {
                BuildCommandReport {
                    ok: true,
                    error: None,
                    export: Some(export_report),
                    validation_errors: Vec::new(),
                }
            } else {
                let count = export_report.broken_links.len();
                BuildCommandReport {
                    ok: false,
                    error: Some(format!(
                        "Static export finished with {count} broken internal link(s) or missing image(s)."
                    )),
                    export: Some(export_report),
                    validation_errors: Vec::new(),
                }
            }
        }
        Err(err) => BuildCommandReport {
            ok: false,
            error: Some(err.to_string()),
            export: None,
            validation_errors: Vec::new(),
        },
    }
}

fn resolve_target_out_dir(workspace_root: &Path, out_arg: &Path) -> Result<PathBuf, String> {
    if out_arg.as_os_str().is_empty() {
        return Err("Output directory '--out' must not be empty.".to_owned());
    }
    let display = out_arg.display().to_string();
    if display.contains('\0') {
        return Err("Output directory '--out' must not contain NUL bytes.".to_owned());
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if out_arg.as_os_str().as_bytes().contains(&0) {
            return Err("Output directory '--out' must not contain NUL bytes.".to_owned());
        }
    }

    for comp in out_arg.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(format!(
                "Unsafe '--out' path '{display}': parent-directory traversal ('..') is forbidden."
            ));
        }
    }

    if out_arg.is_absolute() {
        Ok(out_arg.to_path_buf())
    } else {
        Ok(workspace_root.join(out_arg))
    }
}

fn resolve_build_signing_key() -> Arc<[u8]> {
    for var in ["STOKE_MEDIA_SIGNING_KEY", "APP_KEY"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Arc::from(trimmed.as_bytes());
            }
        }
    }
    generate_ephemeral_signing_key()
}

fn emit_result(
    console: &mut Console,
    as_json: bool,
    report: BuildCommandReport,
) -> laravel::Result<u8> {
    if as_json {
        let payload = serde_json::to_string_pretty(&report).map_err(|err| {
            std::io::Error::other(format!("failed to serialize build report: {err}"))
        })?;
        console.line(payload);
    } else {
        if let Some(export) = &report.export {
            for warning in &export.warnings {
                console.error(format!("[WARN] {warning}"));
            }
            for broken in &export.broken_links {
                console.error(format!(
                    "[BROKEN {}] {} ({}): '{}' -> {}",
                    broken.kind,
                    broken.source_file,
                    broken.source_uri,
                    broken.raw_target,
                    broken.reason
                ));
            }
            if report.ok {
                console.info(format!(
                    "Static export complete at {}: {} page(s), {} SEO file(s), {} image(s), {} raw asset(s), {} bytes written.",
                    export.out_dir.display(),
                    export.pages_written,
                    export.seo_files_written,
                    export.images_written,
                    export.assets_written,
                    export.bytes_written
                ));
            }
        }

        for diag in &report.validation_errors {
            let location = match diag.field_path.as_deref() {
                Some(fp) => format!("{} ({fp})", diag.file),
                None => diag.file.clone(),
            };
            console.error(format!(
                "[ERROR] [{}] {location}: {}",
                diag.rule, diag.message
            ));
        }

        if let Some(err) = &report.error {
            console.error(err);
        }
    }

    Ok(if report.ok { 0 } else { 1 })
}

// =============================================================================
// MediaImageRenderer (bridges `stoke-media::ImageTransformer` -> `stoke-templates`)
// =============================================================================

/// Concrete [`StaticImageRenderer`] backed by `stoke-media`'s [`ImageTransformer`] and HMAC
/// signature verification.
#[derive(Debug, Clone)]
pub struct MediaImageRenderer {
    transformer: Arc<ImageTransformer>,
    signing_key: Arc<[u8]>,
}

impl MediaImageRenderer {
    /// Creates a new [`MediaImageRenderer`] wrapping `transformer` and `signing_key`.
    #[must_use]
    pub fn new(transformer: Arc<ImageTransformer>, signing_key: Arc<[u8]>) -> Self {
        Self {
            transformer,
            signing_key,
        }
    }
}

impl StaticImageRenderer for MediaImageRenderer {
    fn render_image<'a>(
        &'a self,
        request: &'a StaticImageRequest,
    ) -> stoke_templates::static_export::BoxFuture<'a, Result<RenderedStaticImage, String>> {
        Box::pin(async move {
            match request {
                StaticImageRequest::Preset { preset, asset_path } => {
                    let transformed = self
                        .transformer
                        .transform_preset(preset, asset_path)
                        .await
                        .map_err(|err| err.to_string())?;
                    let ext = extension_from_content_type(transformed.content_type);
                    Ok(RenderedStaticImage {
                        bytes: transformed.bytes,
                        extension: ext.to_owned(),
                        etag: transformed.etag,
                    })
                }
                StaticImageRequest::Custom {
                    asset_path,
                    raw_query,
                } => {
                    let decoded_pairs = decode_query_pairs(raw_query)?;
                    let pair_refs: Vec<(&str, &str)> = decoded_pairs
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    let cfg = self.transformer.config();
                    let (params, sig) =
                        TransformParams::from_query_pairs(pair_refs, cfg.max_width, cfg.max_height)
                            .map_err(|err| err.to_string())?;

                    let Some(sig) = sig.filter(|s| !s.is_empty()) else {
                        return Err(
                            "missing HMAC transform signature on /img/custom/ URL".to_owned()
                        );
                    };
                    if !verify_transform(&self.signing_key, asset_path, &params, &sig) {
                        return Err(
                            "invalid HMAC transform signature on /img/custom/ URL".to_owned()
                        );
                    }

                    let ext = params.fm.extension().to_owned();
                    let transformed = self
                        .transformer
                        .transform_custom(asset_path, params)
                        .await
                        .map_err(|err| err.to_string())?;
                    Ok(RenderedStaticImage {
                        bytes: transformed.bytes,
                        extension: ext,
                        etag: transformed.etag,
                    })
                }
            }
        })
    }

    fn read_raw_asset<'a>(
        &'a self,
        asset_path: &'a str,
    ) -> stoke_templates::static_export::BoxFuture<'a, Result<Option<Vec<u8>>, String>> {
        Box::pin(async move {
            if stoke_media::is_sidecar_path(asset_path)
                || stoke_media::is_reserved_private_path(asset_path)
                || asset_path.split('/').any(|seg| seg.starts_with('.'))
            {
                return Ok(None);
            }
            let max_bytes = self
                .transformer
                .config()
                .max_upload_bytes
                .max(64 * 1024 * 1024);
            self.transformer
                .media_service()
                .disk()
                .get_bytes(asset_path, max_bytes)
                .await
                .map_err(|err| err.to_string())
        })
    }

    fn list_raw_assets<'a>(
        &'a self,
    ) -> stoke_templates::static_export::BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async move {
            let files = self
                .transformer
                .media_service()
                .disk()
                .list_files("", true)
                .await
                .map_err(|err| err.to_string())?;
            Ok(files
                .into_iter()
                .filter(|path| {
                    !stoke_media::is_sidecar_path(path)
                        && !stoke_media::is_reserved_private_path(path)
                        && !path.split('/').any(|seg| seg.starts_with('.'))
                })
                .collect())
        })
    }
}

const fn extension_from_content_type(content_type: &str) -> &'static str {
    match content_type.as_bytes() {
        b"image/webp" => "webp",
        b"image/avif" => "avif",
        b"image/jpeg" => "jpg",
        b"image/png" => "png",
        _ => "bin",
    }
}

fn decode_query_pairs(raw_query: &str) -> Result<Vec<(String, String)>, String> {
    if raw_query.is_empty() {
        return Ok(Vec::new());
    }
    let mut pairs = Vec::new();
    for segment in raw_query.split('&') {
        if segment.is_empty() {
            continue;
        }
        let (raw_k, raw_v) = match segment.split_once('=') {
            Some((k, v)) => (k, v),
            None => (segment, ""),
        };
        let key = percent_decode_query(raw_k)?;
        let val = percent_decode_query(raw_v)?;
        pairs.push((key, val));
    }
    Ok(pairs)
}

fn percent_decode_query(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                if i + 2 >= bytes.len() {
                    return Err("malformed percent-encoding in query string".to_owned());
                }
                let hi = hex_nibble(bytes[i + 1])
                    .ok_or_else(|| "invalid hex escape in query string".to_owned())?;
                let lo = hex_nibble(bytes[i + 2])
                    .ok_or_else(|| "invalid hex escape in query string".to_owned())?;
                out.push((hi << 4) | lo);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| "query parameter is not valid UTF-8".to_owned())
}

const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
