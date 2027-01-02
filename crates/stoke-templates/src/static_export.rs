//! Static site exporter (`stoke build --static`) (`T6.4`).
//!
//! Pure-Rust, context-free static site generator with zero dependency on `laravel-rust` or SQLite:
//!
//! - Crawls and renders every published public route deterministically across all configured sites
//!   (published entries with `published_at <= now`, collection archives, taxonomy indexes & terms,
//!   static custom routes, and optional `404.html`), strictly excluding `draft`, `in_review`,
//!   `scheduled`, `archived`, and future-dated entries.
//! - Generates built-in SEO files: `sitemap.xml`, `robots.txt`, and per-collection RSS 2.0 feeds
//!   (`rss/{handle}.xml` plus multi-site prefixed `{prefix}/rss/{handle}.xml`).
//! - Parses every rendered HTML document via [`html5ever`] to discover all local `/img/{preset}/*`,
//!   `/img/custom/*?...` (across `src`, `srcset`, `<source>`, and Open Graph/Twitter meta tags),
//!   and direct disk assets (`/assets/*`), pre-rendering them through an injectable
//!   [`StaticImageRenderer`] and rewriting query-string custom URLs to clean static filenames
//!   deployable to Cloudflare Pages, Netlify, or S3.
//! - Enforces strict [`SafePath`] containment and atomic file writes on every output path,
//!   followed by a post-export on-disk link & asset integrity verification pass.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use minijinja::Value as MiniJinjaValue;
use serde::{Deserialize, Serialize};
use stoke_core::augment::Augmenter;
use stoke_core::config::{SiteConfig, StokeConfig};
use stoke_core::fs::{
    AtomicWriteError, SafePath, SafePathError, atomic_write_bytes_unsynced,
    atomic_write_string_unsynced,
};
use stoke_core::models::{CollectionConfig, TaxonomyConfig, Term};
use stoke_core::parallel::map_in_parallel;
use stoke_core::store::{ContentGraph, normalize_uri};
use thiserror::Error;
use url::Url;

use crate::cascade::{CascadeRequest, DataCascade};
use crate::engine::{RenderScope, TemplateEngine, TemplateError};
use crate::lazy_entry::{LazyCascadeContext, LazyEntry};
use crate::router::{RouteMatch, SiteRouter, is_entry_visible, normalize_host};
use crate::seo::{generate_robots_txt, generate_rss_xml, generate_sitemap_xml};

/// Boxed `Send` future alias for object-safe [`StaticImageRenderer`] methods.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Ordered candidate templates checked when generating optional static `404.html`.
const NOT_FOUND_TEMPLATES: &[&str] = &["errors/404.html", "404.html"];

/// Maximum nesting depth walked when safely cleaning an output directory (`--clean`).
const MAX_CLEAN_DEPTH: usize = 64;

// =============================================================================
// Public Image Renderer Trait & Types
// =============================================================================

/// Image derivative request extracted from exported HTML.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StaticImageRequest {
    /// Named preset URL (`/img/{preset}/{asset_path}`).
    Preset {
        /// Preset handle from `config/stoke.yaml` (e.g. `"thumb"`, `"card"`, `"hero"`, `"og"`).
        preset: String,
        /// Percent-decoded asset-relative path (e.g. `"heroes/cover.png"`).
        asset_path: String,
    },
    /// Signed custom transform URL (`/img/custom/{asset_path}?{raw_query}`).
    Custom {
        /// Percent-decoded asset-relative path (e.g. `"heroes/cover.png"`).
        asset_path: String,
        /// Raw query string (e.g. `"w=800&h=450&fit=cover&fm=webp&q=82&s=<hmac>"`).
        raw_query: String,
    },
}

/// Pre-rendered image derivative returned by [`StaticImageRenderer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedStaticImage {
    /// Encoded image payload bytes (WebP, AVIF, JPEG, PNG).
    pub bytes: Vec<u8>,
    /// Canonical lowercase file extension without leading dot (`"webp"`, `"avif"`, `"jpg"`, `"png"`).
    pub extension: String,
    /// Content-addressed digest / ETag (used to construct deterministic query-free custom filenames).
    pub etag: String,
}

/// Decoupled async image-derivative renderer bridging `stoke-media::ImageTransformer` into
/// `stoke-templates::StaticExporter` without coupling the two crates directly.
pub trait StaticImageRenderer: Send + Sync {
    /// Renders a discovered `/img/{preset}/{asset_path}` or `/img/custom/{asset_path}?...` derivative.
    fn render_image<'a>(
        &'a self,
        request: &'a StaticImageRequest,
    ) -> BoxFuture<'a, Result<RenderedStaticImage, String>>;

    /// Optionally reads raw bytes of a local asset referenced directly (e.g. `/assets/logo.svg`).
    fn read_raw_asset<'a>(
        &'a self,
        _asset_path: &'a str,
    ) -> BoxFuture<'a, Result<Option<Vec<u8>>, String>> {
        Box::pin(async { Ok(None) })
    }

    /// Optionally lists all non-hidden raw asset relative paths on the active media disk
    /// (used when `StaticExportOptions::include_all_assets` is enabled).
    fn list_raw_assets<'a>(&'a self) -> BoxFuture<'a, Result<Vec<String>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

// =============================================================================
// Options, Report & Error Types
// =============================================================================

/// Output layout for exported static HTML files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StaticHtmlStyle {
    /// Directory-index layout: `/support` -> `support/index.html`, `/en` -> `en/index.html`.
    #[default]
    Directory,
    /// Flat-file layout for Cloudflare Pages / Netlify pretty URLs:
    /// `/support` -> `support.html`, `/en` -> `en.html`, `/en/support` -> `en/support.html`, `/` -> `index.html`.
    File,
}

/// Configuration options controlling [`StaticExporter::export`].
#[derive(Debug, Clone)]
pub struct StaticExportOptions {
    /// Wipe existing files inside `out_dir` before exporting (default `false`).
    pub clean: bool,
    /// Optional canonical base URL override (e.g. `"https://example.com"`).
    pub base_url: Option<String>,
    /// Optional deterministic UTC clock override (`Utc::now()` when `None`).
    pub now: Option<DateTime<Utc>>,
    /// Optional workspace root used to prevent exporting/cleaning directly over the workspace itself.
    pub workspace_root: Option<PathBuf>,
    /// Export `404.html` when `errors/404.html` or `404.html` exists (default `true`).
    pub export_404: bool,
    /// Run post-export on-disk internal link & image integrity verification (default `true`).
    pub verify_links: bool,
    /// Optional bytes for the embedded standalone progressive forms script (`/vendor/stoke-forms/forms.js`).
    /// When provided and any exported HTML page references it, written automatically to
    /// `out_dir/vendor/stoke-forms/forms.js` so static link verification and progressive forms succeed.
    pub forms_js_bytes: Option<Vec<u8>>,
    /// Copy every non-hidden asset on the active local public disk into `out_dir`, even if not
    /// directly referenced in static HTML attributes (default `false`).
    pub include_all_assets: bool,
    /// HTML output filename layout (`directory` -> `about/index.html`, `file` -> `about.html`).
    pub html_style: StaticHtmlStyle,
}

impl Default for StaticExportOptions {
    fn default() -> Self {
        Self {
            clean: false,
            base_url: None,
            now: None,
            workspace_root: None,
            export_404: true,
            verify_links: true,
            forms_js_bytes: None,
            include_all_assets: false,
            html_style: StaticHtmlStyle::Directory,
        }
    }
}

impl StaticExportOptions {
    /// Enables or disables cleaning `out_dir` before export.
    #[must_use]
    pub const fn with_clean(mut self, clean: bool) -> Self {
        self.clean = clean;
        self
    }

    /// Copies every non-hidden asset from the active local public disk into `out_dir`.
    #[must_use]
    pub const fn with_include_all_assets(mut self, include_all_assets: bool) -> Self {
        self.include_all_assets = include_all_assets;
        self
    }

    /// Sets the exported HTML filename style (`Directory` -> `about/index.html`, `File` -> `about.html`).
    #[must_use]
    pub const fn with_html_style(mut self, html_style: StaticHtmlStyle) -> Self {
        self.html_style = html_style;
        self
    }

    /// Overrides the canonical base URL used for exported pages, sitemap, robots, and RSS feeds.
    #[must_use]
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Sets an explicit UTC reference clock for publication visibility checks (`published_at <= now`).
    #[must_use]
    pub const fn with_now(mut self, now: DateTime<Utc>) -> Self {
        self.now = Some(now);
        self
    }

    /// Registers the workspace root directory so `--clean` and export fail closed if `out_dir`
    /// points at or above the workspace root.
    #[must_use]
    pub fn with_workspace_root(mut self, workspace_root: impl Into<PathBuf>) -> Self {
        self.workspace_root = Some(workspace_root.into());
        self
    }

    /// Enables or disables exporting `404.html` when an error template exists.
    #[must_use]
    pub const fn with_export_404(mut self, export_404: bool) -> Self {
        self.export_404 = export_404;
        self
    }

    /// Enables or disables post-export internal link and asset integrity verification.
    #[must_use]
    pub const fn with_verify_links(mut self, verify_links: bool) -> Self {
        self.verify_links = verify_links;
        self
    }

    /// Supplies embedded `/vendor/stoke-forms/forms.js` bytes to emit into static exports whenever
    /// any rendered page references the standalone progressive forms script.
    #[must_use]
    pub fn with_forms_js_bytes(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.forms_js_bytes = Some(bytes.into());
        self
    }
}

/// Broken internal HTML link or missing local image discovered during post-export verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticBrokenLink {
    /// Exported POSIX relative HTML file path inside `out_dir` (e.g. `"articles/hello/index.html"`).
    pub source_file: String,
    /// Public URI of the exported HTML page (e.g. `"/articles/hello"`).
    pub source_uri: String,
    /// Reference category (`"link"`, `"image"`, or `"asset"`).
    pub kind: String,
    /// Raw attribute value as written in the exported HTML file.
    pub raw_target: String,
    /// Normalized site-relative target path that failed disk verification.
    pub resolved_target: String,
    /// Human-readable explanation of why verification failed.
    pub reason: String,
}

/// Structured summary returned by [`StaticExporter::export`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaticExportReport {
    /// Canonical output directory written to.
    pub out_dir: PathBuf,
    /// Number of HTML pages written (including optional `404.html`).
    pub pages_written: usize,
    /// Number of SEO/feed files written (`sitemap.xml`, `robots.txt`, `rss/*.xml`).
    pub seo_files_written: usize,
    /// Number of transformed `/img/*` derivative files written.
    pub images_written: usize,
    /// Number of direct raw local asset files copied (e.g. `/assets/*`).
    pub assets_written: usize,
    /// Total bytes written across all exported files.
    pub bytes_written: u64,
    /// Broken internal links or missing image/asset references detected inside `out_dir`.
    pub broken_links: Vec<StaticBrokenLink>,
    /// Non-fatal warnings emitted during export.
    pub warnings: Vec<String>,
    /// Deterministically sorted POSIX relative paths of every file written inside `out_dir`.
    pub written_files: Vec<String>,
}

/// Errors produced during static site export.
#[derive(Debug, Error)]
pub enum StaticExportError {
    /// Output directory path failed containment or safety checks (e.g. `..` traversal or symlink).
    #[error("unsafe static export output directory '{path}': {reason}")]
    UnsafeOutputDir {
        /// Offending output directory path.
        path: String,
        /// Explanation of why the directory was rejected.
        reason: String,
    },

    /// A route, asset, or derivative path attempted traversal or violated [`SafePath`] containment.
    #[error("unsafe static export path '{path}': {reason}")]
    UnsafePath {
        /// Offending path string.
        path: String,
        /// Explanation of why the path was rejected.
        reason: String,
    },

    /// `--base-url` override was malformed or used a disallowed scheme.
    #[error("invalid base URL '{url}': {reason}")]
    InvalidBaseUrl {
        /// Offending URL string.
        url: String,
        /// Explanation of the validation failure.
        reason: String,
    },

    /// A published route had no matching template in `templates/`.
    #[error("route '{uri}' could not be exported: none of candidate templates [{}] exist", candidates.join(", "))]
    MissingTemplate {
        /// Public route URI.
        uri: String,
        /// Candidate templates checked.
        candidates: Vec<String>,
    },

    /// MiniJinja template rendering failed on a route.
    #[error("failed to render route '{uri}': {source}")]
    TemplateRender {
        /// Public route URI.
        uri: String,
        /// Underlying MiniJinja error.
        #[source]
        source: TemplateError,
    },

    /// Atomic file write failed inside `out_dir`.
    #[error("failed to write exported file '{rel_path}': {source}")]
    AtomicWrite {
        /// Relative POSIX path inside `out_dir`.
        rel_path: String,
        /// Underlying atomic writer error.
        #[source]
        source: AtomicWriteError,
    },

    /// Underlying filesystem I/O failure.
    #[error("static export I/O error at '{path}': {source}")]
    Io {
        /// Offending filesystem path.
        path: PathBuf,
        /// Underlying OS error.
        #[source]
        source: io::Error,
    },
}

// =============================================================================
// StaticExporter
// =============================================================================

/// Context-free deterministic static site exporter for Stoke CMS.
pub struct StaticExporter {
    graph: Arc<ContentGraph>,
    templates: Arc<TemplateEngine>,
    router: Arc<SiteRouter>,
    config: Arc<StokeConfig>,
    out_dir: PathBuf,
    image_renderer: Option<Arc<dyn StaticImageRenderer>>,
    options: StaticExportOptions,
}

impl std::fmt::Debug for StaticExporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticExporter")
            .field("out_dir", &self.out_dir)
            .field("has_image_renderer", &self.image_renderer.is_some())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl StaticExporter {
    /// Creates a new [`StaticExporter`] targeting `out_dir`.
    #[must_use]
    pub fn new(
        graph: Arc<ContentGraph>,
        templates: Arc<TemplateEngine>,
        router: Arc<SiteRouter>,
        config: Arc<StokeConfig>,
        out_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            graph,
            templates,
            router,
            config,
            out_dir: out_dir.into(),
            image_renderer: None,
            options: StaticExportOptions::default(),
        }
    }

    /// Attaches an async [`StaticImageRenderer`] used to pre-render `/img/*` derivatives and copy
    /// directly referenced local `/assets/*` files.
    #[must_use]
    pub fn with_image_renderer(mut self, renderer: Arc<dyn StaticImageRenderer>) -> Self {
        self.image_renderer = Some(renderer);
        self
    }

    /// Configures export options (`clean`, `base_url`, `now`, `workspace_root`, `export_404`, `verify_links`).
    #[must_use]
    pub fn with_options(mut self, options: StaticExportOptions) -> Self {
        self.options = options;
        self
    }

    /// Executes the full static export pipeline into `out_dir` and returns a [`StaticExportReport`].
    pub async fn export(&self) -> Result<StaticExportReport, StaticExportError> {
        let now = self.options.now.unwrap_or_else(Utc::now);

        // 1. Validate & apply optional `--base-url` override onto an immutable export snapshot.
        let (export_config, export_graph) =
            prepare_export_snapshot(&self.config, &self.graph, self.options.base_url.as_deref())?;

        // 2. Validate & prepare output directory (strictly rejecting traversal, symlinks, workspace clobber).
        let canonical_out_dir = validate_and_prepare_out_dir(
            &self.out_dir,
            self.options.workspace_root.as_deref(),
            self.options.clean,
        )?;

        let mut warnings: Vec<String> = Vec::new();
        if export_config.trailing_slash == stoke_core::config::TrailingSlashMode::Always
            && self.options.html_style == StaticHtmlStyle::File
        {
            warnings.push(
                "Config sets `trailing_slash: always` while `--html-style file` emits flat `.html` files; use `--html-style directory` (default) so exported paths match trailing-slash canonicals.".to_owned(),
            );
        }
        let mut written_files: BTreeSet<String> = BTreeSet::new();
        let mut pages_written = 0usize;
        let mut seo_files_written = 0usize;
        let mut images_written = 0usize;
        let mut assets_written = 0usize;
        let mut bytes_written = 0u64;

        // 3. Discover and render every published public route deterministically (resolved in
        //    canonical order so duplicate-path warnings & missing-template errors remain exact,
        //    then rendered in parallel across CPU cores).
        let routes = collect_export_routes(&export_graph, &self.templates, &self.router, now);
        let mut claimed_html_paths: BTreeMap<String, String> = BTreeMap::new();
        struct PlannedRoute {
            uri: String,
            host: String,
            rel_path: String,
            template: String,
            route_match: RouteMatch,
        }
        let mut planned_routes: Vec<PlannedRoute> = Vec::with_capacity(routes.len());

        for route in routes {
            let route_match = self.router.resolve_request_with_engine_at(
                &export_graph,
                &route.host,
                &route.uri,
                false,
                now,
                &self.templates,
            );
            if route_match.is_not_found() {
                continue;
            }

            let rel_html_path =
                uri_to_static_html_path_with_style(&route.uri, self.options.html_style)?;
            if let Some(existing_uri) = claimed_html_paths.get(&rel_html_path) {
                warnings.push(format!(
                    "Route '{}' (site '{}') maps to '{}' already written by '{}'; skipping duplicate output path.",
                    route.uri, route.site, rel_html_path, existing_uri
                ));
                continue;
            }

            let Some(template) = route_match
                .template_candidates()
                .iter()
                .find(|candidate| self.templates.has_template(candidate))
            else {
                if matches!(route_match, RouteMatch::Entry { .. }) {
                    return Err(StaticExportError::MissingTemplate {
                        uri: route.uri,
                        candidates: route_match.template_candidates().to_vec(),
                    });
                }
                continue;
            };

            claimed_html_paths.insert(rel_html_path.clone(), route.uri.clone());
            planned_routes.push(PlannedRoute {
                uri: route.uri,
                host: route.host,
                rel_path: rel_html_path,
                template: template.clone(),
                route_match,
            });
        }

        let base_url_opt = self.options.base_url.as_deref();
        let render_results = map_in_parallel(&planned_routes, |planned| {
            let html = render_matched_route_html(
                &export_graph,
                &self.templates,
                &planned.route_match,
                &planned.host,
                &planned.uri,
                &planned.template,
                now,
                base_url_opt,
            )?;
            Ok::<RenderedPage, StaticExportError>(RenderedPage {
                uri: planned.uri.clone(),
                rel_path: planned.rel_path.clone(),
                site: planned.route_match.site().clone(),
                html,
            })
        });
        let mut rendered_pages: Vec<RenderedPage> = Vec::with_capacity(render_results.len() + 1);
        for res in render_results {
            rendered_pages.push(res?);
        }

        // 4. Optional localized `404.html` error pages (root `404.html` plus `{prefix}/404.html`
        //    for each path-prefixed site) when `errors/404.html` or `404.html` exists.
        if self.options.export_404
            && let Some(template) = NOT_FOUND_TEMPLATES
                .iter()
                .copied()
                .find(|cand| self.templates.has_template(cand))
        {
            for site in ordered_sites(&export_config) {
                let uri_404 = join_site_prefix(&site.url_prefix, "/404.html");
                let rel_404 = uri_to_static_html_path_with_style(&uri_404, self.options.html_style)?;
                if claimed_html_paths.contains_key(&rel_404) {
                    continue;
                }
                let host = normalize_host(&site.url);
                let html = render_404_html(
                    &export_graph,
                    &self.templates,
                    &site,
                    &host,
                    template,
                    &uri_404,
                    now,
                    self.options.base_url.as_deref(),
                )?;
                claimed_html_paths.insert(rel_404.clone(), uri_404.clone());
                rendered_pages.push(RenderedPage {
                    uri: uri_404,
                    rel_path: rel_404,
                    site,
                    html,
                });
            }
        }

        // 5. Discover all `/img/*` derivatives and local `/assets/*` references across rendered HTML
        //    in parallel, recording per-page custom URLs so Step 7 only rewrites URLs present on each page.
        let site_origins = collect_site_origin_urls(&export_config);
        let disk_url_prefixes = collect_local_disk_url_prefixes(&export_config);

        let extracted_per_page: Vec<ExtractedExportHtml> =
            map_in_parallel(&rendered_pages, |page| extract_export_html_refs(&page.html));

        let mut discovered_images: BTreeMap<DiscoveredImageKey, DiscoveredImageRef> = BTreeMap::new();
        let mut discovered_raw_assets: BTreeMap<String, String> = BTreeMap::new(); // (out_rel_path -> asset_rel_path)
        let mut page_custom_originals: Vec<Vec<String>> = Vec::with_capacity(rendered_pages.len());

        for (page, extracted) in rendered_pages.iter().zip(extracted_per_page) {
            let mut page_custom: BTreeSet<String> = BTreeSet::new();
            for raw_url in extracted.media_urls {
                if let Some(custom_orig) = classify_and_record_media_url(
                    &raw_url,
                    &page.uri,
                    &site_origins,
                    &disk_url_prefixes,
                    &mut discovered_images,
                    &mut discovered_raw_assets,
                    true,
                )? {
                    page_custom.insert(custom_orig);
                }
            }
            for raw_url in extracted.links.into_iter().chain(extracted.data_urls) {
                if let Some(custom_orig) = classify_and_record_media_url(
                    &raw_url,
                    &page.uri,
                    &site_origins,
                    &disk_url_prefixes,
                    &mut discovered_images,
                    &mut discovered_raw_assets,
                    false,
                )? {
                    page_custom.insert(custom_orig);
                }
            }
            page_custom_originals.push(page_custom.into_iter().collect());
        }

        if self.options.include_all_assets
            && let Some(renderer) = &self.image_renderer
            && let Some(primary_prefix) = disk_url_prefixes.first()
        {
            match renderer.list_raw_assets().await {
                Ok(all_assets) => {
                    let prefix_rel = primary_prefix.trim_start_matches('/');
                    for asset_rel in all_assets {
                        if let Ok(clean) = validate_safe_asset_rel_path(&asset_rel, &asset_rel) {
                            let out_rel = format!("{prefix_rel}/{clean}");
                            discovered_raw_assets.entry(out_rel).or_insert(clean);
                        }
                    }
                }
                Err(err) => {
                    warnings.push(format!(
                        "Failed to enumerate assets for --include-all-assets: {err}"
                    ));
                }
            }
        }

        // 6. Pre-render discovered `/img/*` derivatives with bounded concurrency, deduplicating
        //    identical output paths and streaming each write to disk immediately so peak RAM stays
        //    bounded by `io_concurrency` rather than the entire media library.
        let io_concurrency = std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(4)
            .clamp(1, 8);
        let mut rewrite_by_original: HashMap<String, String> = HashMap::new();
        if !discovered_images.is_empty() {
            if let Some(renderer) = &self.image_renderer {
                let image_items: Vec<&DiscoveredImageRef> = discovered_images.values().collect();
                let image_jobs: Vec<(usize, StaticImageRequest)> = image_items
                    .iter()
                    .enumerate()
                    .map(|(idx, discovered)| (idx, discovered.request.clone()))
                    .collect();
                let renderer_arc = Arc::clone(renderer);
                let out_dir_arc = Arc::new(canonical_out_dir.clone());
                let claimed_image_paths: Arc<std::sync::Mutex<HashSet<String>>> =
                    Arc::new(std::sync::Mutex::new(HashSet::new()));

                enum ImageExportOutcome {
                    Written {
                        static_rel_path: String,
                        written_len: Option<usize>,
                    },
                    RenderFailed(String),
                }

                let mut image_outcomes: Vec<(usize, Result<ImageExportOutcome, StaticExportError>)> =
                    stream::iter(image_jobs)
                        .map(move |(idx, req)| {
                            let renderer_arc = Arc::clone(&renderer_arc);
                            let out_dir_arc = Arc::clone(&out_dir_arc);
                            let claimed = Arc::clone(&claimed_image_paths);
                            async move {
                                let outcome = match renderer_arc.render_image(&req).await {
                                    Ok(rendered) => {
                                        let static_rel_path = match &req {
                                            StaticImageRequest::Preset { preset, asset_path } => {
                                                format!("img/{preset}/{asset_path}")
                                            }
                                            StaticImageRequest::Custom {
                                                asset_path,
                                                raw_query,
                                            } => match build_custom_static_rel_path(
                                                asset_path,
                                                raw_query,
                                                &rendered.etag,
                                                &rendered.extension,
                                            ) {
                                                Ok(path) => path,
                                                Err(err) => return (idx, Err(err)),
                                            },
                                        };

                                        let should_write = claimed
                                            .lock()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                                            .insert(static_rel_path.clone());
                                        let written_len = if should_write {
                                            let rel_for_write = static_rel_path.clone();
                                            let out_dir_for_write = Arc::clone(&out_dir_arc);
                                            let bytes = rendered.bytes;
                                            let write_res = tokio::task::spawn_blocking(move || {
                                                let safe_dest = resolve_export_safe_path(
                                                    &out_dir_for_write,
                                                    &rel_for_write,
                                                )?;
                                                let res = atomic_write_bytes_unsynced(
                                                    safe_dest.as_path(),
                                                    &bytes,
                                                )
                                                .map_err(|source| StaticExportError::AtomicWrite {
                                                    rel_path: rel_for_write,
                                                    source,
                                                })?;
                                                Ok::<usize, StaticExportError>(res.bytes_written)
                                            })
                                            .await
                                            .map_err(|err| {
                                                StaticExportError::Io {
                                                    path: out_dir_arc.as_ref().clone(),
                                                    source: std::io::Error::other(format!(
                                                        "image write worker failed: {err}"
                                                    )),
                                                }
                                            });
                                            match write_res {
                                                Ok(Ok(n)) => Some(n),
                                                Ok(Err(err)) | Err(err) => return (idx, Err(err)),
                                            }
                                        } else {
                                            None
                                        };
                                        Ok(ImageExportOutcome::Written {
                                            static_rel_path,
                                            written_len,
                                        })
                                    }
                                    Err(err) => Ok(ImageExportOutcome::RenderFailed(err)),
                                };
                                (idx, outcome)
                            }
                        })
                        .buffer_unordered(io_concurrency)
                        .collect()
                        .await;
                image_outcomes.sort_by_key(|(idx, _)| *idx);

                for (idx, outcome) in image_outcomes {
                    let discovered = image_items[idx];
                    match outcome? {
                        ImageExportOutcome::Written {
                            static_rel_path,
                            written_len,
                        } => {
                            if matches!(discovered.request, StaticImageRequest::Custom { .. }) {
                                let clean_url = format!(
                                    "/{}",
                                    percent_encode_path_segments(&static_rel_path)
                                );
                                for orig_path_and_query in &discovered.original_paths_and_queries {
                                    rewrite_by_original
                                        .insert(orig_path_and_query.clone(), clean_url.clone());
                                }
                            }
                            if let Some(len) = written_len
                                && written_files.insert(static_rel_path)
                            {
                                images_written += 1;
                                bytes_written += len as u64;
                            }
                        }
                        ImageExportOutcome::RenderFailed(err) => {
                            warnings.push(format!(
                                "Failed to pre-render image {:?}: {err}",
                                discovered.request
                            ));
                        }
                    }
                }
            } else {
                warnings.push(format!(
                    "No StaticImageRenderer configured; skipped pre-rendering {} discovered /img/* derivative(s).",
                    discovered_images.len()
                ));
            }
        }

        // Copy directly referenced raw local assets concurrently with bounded RAM (streaming each
        // asset directly to disk inside `buffer_unordered(io_concurrency)`).
        if !discovered_raw_assets.is_empty()
            && let Some(renderer) = &self.image_renderer
        {
            let asset_items: Vec<(&String, &String)> = discovered_raw_assets.iter().collect();
            let asset_jobs: Vec<(usize, String, String)> = asset_items
                .iter()
                .enumerate()
                .map(|(idx, (out_rel, asset_rel))| {
                    (idx, (*out_rel).clone(), (*asset_rel).clone())
                })
                .collect();
            let renderer_arc = Arc::clone(renderer);
            let out_dir_arc = Arc::new(canonical_out_dir.clone());

            enum RawAssetOutcome {
                Written {
                    out_rel_path: String,
                    written_len: usize,
                },
                Missing,
                ReadFailed(String),
            }

            let mut asset_outcomes: Vec<(usize, Result<RawAssetOutcome, StaticExportError>)> =
                stream::iter(asset_jobs)
                    .map(move |(idx, out_rel, asset_rel)| {
                        let renderer_arc = Arc::clone(&renderer_arc);
                        let out_dir_arc = Arc::clone(&out_dir_arc);
                        async move {
                            let outcome = match renderer_arc.read_raw_asset(&asset_rel).await {
                                Ok(Some(bytes)) => {
                                    let rel_for_write = out_rel.clone();
                                    let out_dir_for_write = Arc::clone(&out_dir_arc);
                                    let write_res = tokio::task::spawn_blocking(move || {
                                        let safe_dest = resolve_export_safe_path(
                                            &out_dir_for_write,
                                            &rel_for_write,
                                        )?;
                                        let res = atomic_write_bytes_unsynced(
                                            safe_dest.as_path(),
                                            &bytes,
                                        )
                                        .map_err(|source| StaticExportError::AtomicWrite {
                                            rel_path: rel_for_write,
                                            source,
                                        })?;
                                        Ok::<usize, StaticExportError>(res.bytes_written)
                                    })
                                    .await
                                    .map_err(|err| StaticExportError::Io {
                                        path: out_dir_arc.as_ref().clone(),
                                        source: std::io::Error::other(format!(
                                            "asset copy worker failed: {err}"
                                        )),
                                    });
                                    match write_res {
                                        Ok(Ok(written_len)) => Ok(RawAssetOutcome::Written {
                                            out_rel_path: out_rel,
                                            written_len,
                                        }),
                                        Ok(Err(err)) | Err(err) => Err(err),
                                    }
                                }
                                Ok(None) => Ok(RawAssetOutcome::Missing),
                                Err(err) => Ok(RawAssetOutcome::ReadFailed(err)),
                            };
                            (idx, outcome)
                        }
                    })
                    .buffer_unordered(io_concurrency)
                    .collect()
                    .await;
            asset_outcomes.sort_by_key(|(idx, _)| *idx);

            for (idx, outcome) in asset_outcomes {
                let (_, asset_rel_path) = asset_items[idx];
                match outcome? {
                    RawAssetOutcome::Written {
                        out_rel_path,
                        written_len,
                    } => {
                        if written_files.insert(out_rel_path) {
                            assets_written += 1;
                            bytes_written += written_len as u64;
                        }
                    }
                    RawAssetOutcome::Missing => {
                        warnings.push(format!(
                            "Referenced local asset '{asset_rel_path}' was not found on asset disk."
                        ));
                    }
                    RawAssetOutcome::ReadFailed(err) => {
                        warnings.push(format!(
                            "Failed to copy local asset '{asset_rel_path}': {err}"
                        ));
                    }
                }
            }
        }

        // 7. Precompute custom URL rewrite variants once, apply fast page-scoped rewrites first,
        //    and run the precomputed global fallback table if any inline CSS/SVG/script occurrence
        //    of `"custom"` remains, then write all HTML pages atomically inside `out_dir`.
        let variants_by_original: HashMap<String, Vec<(String, String)>> = rewrite_by_original
            .iter()
            .map(|(orig, clean)| {
                let variants = custom_url_rewrite_variants(orig)
                    .into_iter()
                    .map(|variant| (variant, clean.clone()))
                    .collect();
                (orig.clone(), variants)
            })
            .collect();
        let global_rewrite_table: Vec<(String, String)> = if rewrite_by_original.is_empty() {
            Vec::new()
        } else {
            let mut all_pairs: Vec<(String, String)> = rewrite_by_original
                .iter()
                .map(|(orig, clean)| (orig.clone(), clean.clone()))
                .collect();
            all_pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
            build_custom_url_rewrite_table(&all_pairs)
        };

        let page_indices: Vec<usize> = (0..rendered_pages.len()).collect();
        let page_write_outcomes = map_in_parallel(&page_indices, |&idx| {
            let page = &rendered_pages[idx];
            let page_customs = &page_custom_originals[idx];
            let mut rewritten_html: Option<String> = None;
            if !rewrite_by_original.is_empty() {
                if !page_customs.is_empty() {
                    let mut page_table: Vec<(String, String)> = Vec::new();
                    for orig in page_customs {
                        if let Some(variants) = variants_by_original.get(orig) {
                            page_table.extend(variants.iter().cloned());
                        }
                    }
                    if !page_table.is_empty() {
                        page_table
                            .sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
                        page_table.dedup_by(|a, b| a.0 == b.0);
                        rewritten_html =
                            Some(apply_precomputed_custom_url_rewrites(&page.html, &page_table));
                    }
                }
                let current_html = rewritten_html.as_deref().unwrap_or(page.html.as_str());
                if rewrite_by_original.len() > page_customs.len() && current_html.contains("custom")
                {
                    let fallback_out =
                        apply_precomputed_custom_url_rewrites(current_html, &global_rewrite_table);
                    if fallback_out != current_html {
                        rewritten_html = Some(fallback_out);
                    }
                }
            }
            let html_ref = rewritten_html.as_deref().unwrap_or(page.html.as_str());
            let safe_dest = resolve_export_safe_path(&canonical_out_dir, &page.rel_path)?;
            let write_res =
                atomic_write_string_unsynced(safe_dest.as_path(), html_ref).map_err(|source| {
                    StaticExportError::AtomicWrite {
                        rel_path: page.rel_path.clone(),
                        source,
                    }
                })?;
            Ok::<(String, usize, Option<String>), StaticExportError>((
                page.rel_path.clone(),
                write_res.bytes_written,
                rewritten_html,
            ))
        });

        for (idx, outcome) in page_write_outcomes.into_iter().enumerate() {
            let (rel_path, written_len, rewritten_html) = outcome?;
            if let Some(new_html) = rewritten_html {
                rendered_pages[idx].html = new_html;
            }
            if written_files.insert(rel_path) {
                pages_written += 1;
                bytes_written += written_len as u64;
            }
        }

        // 8. Export built-in SEO files (`/sitemap.xml`, `/robots.txt`, and dated `/rss/{handle}.xml`).
        let sitemap_xml = generate_sitemap_xml(&export_graph, now);
        write_seo_file(
            &canonical_out_dir,
            "sitemap.xml",
            &sitemap_xml,
            &mut written_files,
            &mut seo_files_written,
            &mut bytes_written,
        )?;

        let robots_txt = generate_robots_txt(&export_config);
        write_seo_file(
            &canonical_out_dir,
            "robots.txt",
            &robots_txt,
            &mut written_files,
            &mut seo_files_written,
            &mut bytes_written,
        )?;

        let mut dated_handles: Vec<&String> = export_graph
            .collections
            .iter()
            .filter(|(_, col)| col.dated)
            .map(|(handle, _)| handle)
            .collect();
        dated_handles.sort();

        let export_sites = ordered_sites(&export_config);
        for site in &export_sites {
            let prefix = normalize_uri(&site.url_prefix);
            for handle in &dated_handles {
                let Some(rss_xml) =
                    generate_rss_xml(&export_graph, handle, Some(&site.handle), now)
                else {
                    continue;
                };
                let rel_path = if prefix == "/" {
                    format!("rss/{handle}.xml")
                } else {
                    format!("{}/rss/{handle}.xml", prefix.trim_start_matches('/'))
                };
                write_seo_file(
                    &canonical_out_dir,
                    &rel_path,
                    &rss_xml,
                    &mut written_files,
                    &mut seo_files_written,
                    &mut bytes_written,
                )?;
            }
        }

        // 8b. Copy public site static files (`public/**`, including `public/build/assets/**` and
        // `public/favicon.svg`) into `out_dir`, strictly excluding `public/hot`, dotfiles,
        // `public/build/manifest.json`, symlinks, already-claimed CMS/SEO paths, and isolated CP
        // assets (`public/vendor/stoke-cp/`).
        let public_dir = self
            .options
            .workspace_root
            .as_deref()
            .map(|r| r.join("public"))
            .or_else(|| {
                self.templates
                    .templates_root()
                    .parent()
                    .map(|p| p.join("public"))
            });
        if let Some(public_dir) = public_dir.filter(|dir| dir.is_dir()) {
            copy_public_static_files(
                &public_dir,
                &canonical_out_dir,
                &mut written_files,
                &mut assets_written,
                &mut bytes_written,
                &mut warnings,
            )?;
        }

        // 8c. Emit embedded `/vendor/stoke-forms/forms.js` when referenced by any exported page
        // and not already copied from `public/`.
        let forms_js_rel = crate::forms::STOKE_FORMS_JS_URL.trim_start_matches('/');
        if !written_files.contains(forms_js_rel)
            && rendered_pages
                .iter()
                .any(|p| p.html.contains(crate::forms::STOKE_FORMS_JS_URL))
            && let Some(bytes) = self.options.forms_js_bytes.as_deref()
        {
            let safe_dest = resolve_export_safe_path(&canonical_out_dir, forms_js_rel)?;
            let write_res = atomic_write_bytes_unsynced(safe_dest.as_path(), bytes).map_err(
                |source| StaticExportError::AtomicWrite {
                    rel_path: forms_js_rel.to_owned(),
                    source,
                },
            )?;
            if written_files.insert(forms_js_rel.to_owned()) {
                assets_written += 1;
                bytes_written += write_res.bytes_written as u64;
            }
        }

        // 9. Post-export on-disk internal link & asset integrity verification pass.
        let broken_links = if self.options.verify_links {
            verify_exported_links(
                &canonical_out_dir,
                &rendered_pages,
                &site_origins,
                &disk_url_prefixes,
            )?
        } else {
            Vec::new()
        };

        Ok(StaticExportReport {
            out_dir: canonical_out_dir,
            pages_written,
            seo_files_written,
            images_written,
            assets_written,
            bytes_written,
            broken_links,
            warnings,
            written_files: written_files.into_iter().collect(),
        })
    }
}

// =============================================================================
// Internal Snapshot, Output Directory & File Writing Helpers
// =============================================================================

struct RenderedPage {
    uri: String,
    rel_path: String,
    site: SiteConfig,
    html: String,
}

fn prepare_export_snapshot(
    config: &Arc<StokeConfig>,
    graph: &Arc<ContentGraph>,
    base_url_override: Option<&str>,
) -> Result<(Arc<StokeConfig>, Arc<ContentGraph>), StaticExportError> {
    let Some(raw_base) = base_url_override else {
        return Ok((Arc::clone(config), Arc::clone(graph)));
    };

    let clean_base = validate_base_url(raw_base)?;
    let mut updated_config = (**config).clone();

    let default_host = updated_config
        .default_site()
        .or_else(|| updated_config.sites.first())
        .map(|s| normalize_host(&s.url))
        .unwrap_or_default();

    for site in &mut updated_config.sites {
        let site_host = normalize_host(&site.url);
        if site.default || site_host == default_host || default_host.is_empty() {
            site.url = clean_base.clone();
        }
    }

    let updated_config = Arc::new(updated_config);
    let mut updated_graph = (**graph).clone();
    updated_graph.config = Arc::clone(&updated_config);
    Ok((updated_config, Arc::new(updated_graph)))
}

fn validate_base_url(raw: &str) -> Result<String, StaticExportError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(StaticExportError::InvalidBaseUrl {
            url: raw.to_owned(),
            reason: "base URL must be non-empty without whitespace or control characters".to_owned(),
        });
    }
    let parsed = Url::parse(trimmed).map_err(|err| StaticExportError::InvalidBaseUrl {
        url: raw.to_owned(),
        reason: err.to_string(),
    })?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(StaticExportError::InvalidBaseUrl {
            url: raw.to_owned(),
            reason: "base URL scheme must be 'http' or 'https'".to_owned(),
        });
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(StaticExportError::InvalidBaseUrl {
            url: raw.to_owned(),
            reason: "base URL must not embed credentials".to_owned(),
        });
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(StaticExportError::InvalidBaseUrl {
            url: raw.to_owned(),
            reason: "base URL must not include a query string or fragment".to_owned(),
        });
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(StaticExportError::InvalidBaseUrl {
            url: raw.to_owned(),
            reason: "base URL must include a valid host".to_owned(),
        });
    }
    Ok(trimmed.to_owned())
}

/// Validates `out_dir` against path traversal, NUL bytes, symlinks, filesystem root, and workspace
/// clobbering, optionally cleaning existing contents safely before returning the canonical directory.
pub fn validate_and_prepare_out_dir(
    out_dir: &Path,
    workspace_root: Option<&Path>,
    clean: bool,
) -> Result<PathBuf, StaticExportError> {
    let raw_display = out_dir.display().to_string();
    if out_dir.as_os_str().is_empty() {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: "output directory path must not be empty".to_owned(),
        });
    }
    if raw_display.contains('\0') {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: "output directory path must not contain NUL bytes".to_owned(),
        });
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        if out_dir.as_os_str().as_bytes().contains(&0) {
            return Err(StaticExportError::UnsafeOutputDir {
                path: raw_display,
                reason: "output directory path must not contain NUL bytes".to_owned(),
            });
        }
    }

    // Reject ANY `..` parent traversal component in `--out` (both relative and absolute paths).
    let mut has_normal = false;
    for comp in out_dir.components() {
        match comp {
            Component::ParentDir => {
                return Err(StaticExportError::UnsafeOutputDir {
                    path: raw_display,
                    reason: "output directory path must not contain parent-directory traversal ('..')"
                        .to_owned(),
                });
            }
            Component::Normal(_) => {
                has_normal = true;
            }
            Component::RootDir | Component::CurDir | Component::Prefix(_) => {}
        }
    }
    if !has_normal {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: "refusing to export directly into filesystem root or current directory '.'"
                .to_owned(),
        });
    }

    // Reject symlinked ancestor components strictly beneath `workspace_root` BEFORE creating any
    // directories so `--out evil_link/dist --clean` cannot follow a symlink out of the workspace.
    if let Some(ws_root) = workspace_root {
        let rel_owned = out_dir
            .strip_prefix(ws_root)
            .ok()
            .map(Path::to_path_buf)
            .or_else(|| {
                let canon_ws = fs::canonicalize(ws_root).ok()?;
                out_dir.strip_prefix(&canon_ws).ok().map(Path::to_path_buf)
            });
        if let Some(rel) = rel_owned {
            let base = if out_dir.starts_with(ws_root) {
                ws_root.to_path_buf()
            } else {
                fs::canonicalize(ws_root).unwrap_or_else(|_| ws_root.to_path_buf())
            };
            let mut cursor = base;
            for comp in rel.components() {
                if let Component::Normal(seg) = comp {
                    cursor.push(seg);
                    if let Ok(meta) = fs::symlink_metadata(&cursor) {
                        if meta.file_type().is_symlink() {
                            return Err(StaticExportError::UnsafeOutputDir {
                                path: raw_display,
                                reason: format!(
                                    "output directory path traverses symbolic link '{}'",
                                    cursor.display()
                                ),
                            });
                        }
                        if !meta.is_dir() {
                            return Err(StaticExportError::UnsafeOutputDir {
                                path: raw_display,
                                reason: format!(
                                    "output directory ancestor '{}' exists and is not a directory",
                                    cursor.display()
                                ),
                            });
                        }
                    } else {
                        break;
                    }
                }
            }
        }
    }

    // Check `out_dir` itself — it must NOT be a symlink or a regular file.
    if let Ok(meta) = fs::symlink_metadata(out_dir) {
        if meta.file_type().is_symlink() {
            return Err(StaticExportError::UnsafeOutputDir {
                path: raw_display,
                reason: "output directory must not be a symbolic link".to_owned(),
            });
        }
        if !meta.is_dir() {
            return Err(StaticExportError::UnsafeOutputDir {
                path: raw_display,
                reason: "output path exists and is not a directory".to_owned(),
            });
        }
    }

    // Resolve nearest existing ancestor before creating any directories so we never create or
    // clobber directories inside/above `workspace_root`.
    if let Some(ws_root) = workspace_root
        && let Ok(canon_ws) = fs::canonicalize(ws_root)
        && let Some(candidate) = resolve_candidate_out_path(out_dir)
        && (candidate == canon_ws || canon_ws.starts_with(&candidate))
    {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: format!(
                "refusing to export into or above workspace root '{}'",
                canon_ws.display()
            ),
        });
    }

    if !out_dir.exists() {
        fs::create_dir_all(out_dir).map_err(|source| StaticExportError::Io {
            path: out_dir.to_path_buf(),
            source,
        })?;
    }

    let canonical_out = fs::canonicalize(out_dir).map_err(|source| StaticExportError::Io {
        path: out_dir.to_path_buf(),
        source,
    })?;

    if !canonical_out.is_dir() {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: "resolved output path is not a directory".to_owned(),
        });
    }
    if canonical_out.parent().is_none() {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: "refusing to export directly into filesystem root".to_owned(),
        });
    }
    if let Some(ws_root) = workspace_root
        && let Ok(canon_ws) = fs::canonicalize(ws_root)
        && (canonical_out == canon_ws || canon_ws.starts_with(&canonical_out))
    {
        return Err(StaticExportError::UnsafeOutputDir {
            path: raw_display,
            reason: format!(
                "refusing to export into or above workspace root '{}'",
                canon_ws.display()
            ),
        });
    }

    if clean {
        clean_directory_contents_safe(&canonical_out, 0)?;
    }

    Ok(canonical_out)
}

fn resolve_candidate_out_path(out_dir: &Path) -> Option<PathBuf> {
    if let Ok(canon) = fs::canonicalize(out_dir) {
        return Some(canon);
    }
    let abs = if out_dir.is_absolute() {
        out_dir.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(out_dir)
    };
    let mut missing_suffix = Vec::new();
    let mut probe = abs.as_path();
    while !probe.exists() {
        let name = probe.file_name()?;
        missing_suffix.push(name.to_os_string());
        probe = probe.parent()?;
    }
    let mut resolved = fs::canonicalize(probe).ok()?;
    for seg in missing_suffix.into_iter().rev() {
        resolved.push(seg);
    }
    Some(resolved)
}

fn clean_directory_contents_safe(dir: &Path, depth: usize) -> Result<(), StaticExportError> {
    if depth > MAX_CLEAN_DEPTH {
        return Err(StaticExportError::UnsafeOutputDir {
            path: dir.display().to_string(),
            reason: format!("directory depth exceeded maximum ({MAX_CLEAN_DEPTH}) during --clean"),
        });
    }

    let entries = fs::read_dir(dir).map_err(|source| StaticExportError::Io {
        path: dir.to_path_buf(),
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(|source| StaticExportError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|source| StaticExportError::Io {
            path: path.clone(),
            source,
        })?;

        if meta.file_type().is_symlink() || meta.is_file() {
            fs::remove_file(&path).map_err(|source| StaticExportError::Io {
                path: path.clone(),
                source,
            })?;
        } else if meta.is_dir() {
            clean_directory_contents_safe(&path, depth + 1)?;
            fs::remove_dir(&path).map_err(|source| StaticExportError::Io {
                path: path.clone(),
                source,
            })?;
        }
    }

    Ok(())
}

fn resolve_export_safe_path(
    canonical_out_dir: &Path,
    rel_path: &str,
) -> Result<SafePath, StaticExportError> {
    // Reject hidden dotfile segments, control chars, backslashes, or reserved `.tmp.` names.
    if rel_path.chars().any(char::is_control) {
        return Err(StaticExportError::UnsafePath {
            path: rel_path.to_owned(),
            reason: "output path contains forbidden control characters".to_owned(),
        });
    }
    for seg in rel_path.split('/') {
        if seg.starts_with('.') {
            return Err(StaticExportError::UnsafePath {
                path: rel_path.to_owned(),
                reason: format!("hidden or dot-prefixed output segment '{seg}' is forbidden"),
            });
        }
    }
    SafePath::resolve(canonical_out_dir, rel_path).map_err(|err| map_safe_path_err(rel_path, err))
}

fn map_safe_path_err(raw: &str, err: SafePathError) -> StaticExportError {
    StaticExportError::UnsafePath {
        path: raw.to_owned(),
        reason: err.to_string(),
    }
}

fn write_seo_file(
    canonical_out_dir: &Path,
    rel_path: &str,
    contents: &str,
    written_files: &mut BTreeSet<String>,
    seo_files_written: &mut usize,
    bytes_written: &mut u64,
) -> Result<(), StaticExportError> {
    let safe_dest = resolve_export_safe_path(canonical_out_dir, rel_path)?;
    let write_res =
        atomic_write_string_unsynced(safe_dest.as_path(), contents).map_err(|source| {
            StaticExportError::AtomicWrite {
                rel_path: rel_path.to_owned(),
                source,
            }
        })?;
    if written_files.insert(rel_path.to_owned()) {
        *seo_files_written += 1;
        *bytes_written += write_res.bytes_written as u64;
    }
    Ok(())
}

fn copy_public_static_files(
    public_dir: &Path,
    canonical_out_dir: &Path,
    written_files: &mut BTreeSet<String>,
    assets_written: &mut usize,
    bytes_written: &mut u64,
    warnings: &mut Vec<String>,
) -> Result<(), StaticExportError> {
    let Ok(canonical_public) = fs::canonicalize(public_dir) else {
        return Ok(());
    };
    if !canonical_public.is_dir() {
        return Ok(());
    }
    copy_public_dir_recursive(
        &canonical_public,
        &canonical_public,
        canonical_out_dir,
        0,
        written_files,
        assets_written,
        bytes_written,
        warnings,
    )
}

#[allow(clippy::too_many_arguments)]
fn copy_public_dir_recursive(
    canonical_public_root: &Path,
    current_dir: &Path,
    canonical_out_dir: &Path,
    depth: usize,
    written_files: &mut BTreeSet<String>,
    assets_written: &mut usize,
    bytes_written: &mut u64,
    warnings: &mut Vec<String>,
) -> Result<(), StaticExportError> {
    if depth > MAX_CLEAN_DEPTH {
        warnings.push(format!(
            "Skipped public/ directory '{}' exceeding maximum export nesting depth ({MAX_CLEAN_DEPTH}).",
            current_dir.display()
        ));
        return Ok(());
    }

    let entries = fs::read_dir(current_dir).map_err(|source| StaticExportError::Io {
        path: current_dir.to_path_buf(),
        source,
    })?;

    let mut children: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    children.sort();

    for path in children {
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        // Strictly ignore symlinks inside `public/` so static export cannot exfiltrate external files.
        if meta.file_type().is_symlink() {
            continue;
        }
        let Ok(rel_os) = path.strip_prefix(canonical_public_root) else {
            continue;
        };
        let rel_posix = rel_os.to_string_lossy().replace('\\', "/");
        if should_skip_public_export_path(&rel_posix) {
            continue;
        }
        if meta.file_type().is_dir() {
            if written_files.contains(&rel_posix) {
                warnings.push(format!(
                    "Skipped public/{rel_posix}/ directory because static export already wrote a file at that path."
                ));
                continue;
            }
            if let Ok(canon_child) = fs::canonicalize(&path)
                && (canon_child == canonical_out_dir || canon_child.starts_with(canonical_out_dir))
            {
                continue;
            }
            copy_public_dir_recursive(
                canonical_public_root,
                &path,
                canonical_out_dir,
                depth + 1,
                written_files,
                assets_written,
                bytes_written,
                warnings,
            )?;
        } else if meta.file_type().is_file() {
            // Never overwrite a CMS route, SEO feed, pre-rendered derivative, or clean-URL directory.
            if written_files.contains(&rel_posix) {
                continue;
            }
            let safe_dest = resolve_export_safe_path(canonical_out_dir, &rel_posix)?;
            let dir_prefix = format!("{rel_posix}/");
            if safe_dest.as_path().is_dir()
                || written_files.iter().any(|p| p.starts_with(&dir_prefix))
            {
                warnings.push(format!(
                    "Skipped public/{rel_posix} because static export already wrote a directory at that path."
                ));
                continue;
            }
            let bytes = fs::read(&path).map_err(|source| StaticExportError::Io {
                path: path.clone(),
                source,
            })?;
            let write_res = atomic_write_bytes_unsynced(safe_dest.as_path(), &bytes).map_err(
                |source| StaticExportError::AtomicWrite {
                    rel_path: rel_posix.clone(),
                    source,
                },
            )?;
            if written_files.insert(rel_posix) {
                *assets_written += 1;
                *bytes_written += write_res.bytes_written as u64;
            }
        }
    }

    Ok(())
}

fn should_skip_public_export_path(rel_posix: &str) -> bool {
    if rel_posix.is_empty()
        || rel_posix == "hot"
        || rel_posix == "vendor/stoke-cp"
        || rel_posix.starts_with("vendor/stoke-cp/")
        || rel_posix == "build/manifest.json"
    {
        return true;
    }
    rel_posix
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.'))
}

// =============================================================================
// Clean URL Mapping & Route Discovery
// =============================================================================

/// Maps a normalized public route URI to its clean static HTML relative path inside `out_dir`
/// using directory-index layout (`/` -> `index.html`, `/about` -> `about/index.html`).
pub fn uri_to_static_html_path(uri: &str) -> Result<String, StaticExportError> {
    uri_to_static_html_path_with_style(uri, StaticHtmlStyle::Directory)
}

/// Maps a normalized public route URI to its static HTML relative path inside `out_dir`
/// honoring [`StaticHtmlStyle`]:
/// - `Directory`: `/` -> `index.html`, `/support` -> `support/index.html`, `/en` -> `en/index.html`
/// - `File`: `/` -> `index.html`, `/support` -> `support.html`, `/en` -> `en.html`, `/en/support` -> `en/support.html`
/// - Explicit `.html` / `.htm` paths (e.g. `/404.html`, `/en/404.html`) always stay direct files.
pub fn uri_to_static_html_path_with_style(
    uri: &str,
    style: StaticHtmlStyle,
) -> Result<String, StaticExportError> {
    if uri.contains('\0') || uri.contains('\\') || uri.chars().any(char::is_control) {
        return Err(StaticExportError::UnsafePath {
            path: uri.to_owned(),
            reason: "route URI contains disallowed characters".to_owned(),
        });
    }
    let normalized = normalize_uri(uri);
    if normalized == "/" {
        return Ok("index.html".to_owned());
    }

    let trimmed = normalized.trim_start_matches('/').trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok("index.html".to_owned());
    }

    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') || seg.contains(':')
        {
            return Err(StaticExportError::UnsafePath {
                path: uri.to_owned(),
                reason: format!("route URI contains unsafe segment '{seg}'"),
            });
        }
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        Ok(trimmed.to_owned())
    } else {
        match style {
            StaticHtmlStyle::Directory => Ok(format!("{trimmed}/index.html")),
            StaticHtmlStyle::File => Ok(format!("{trimmed}.html")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct ExportRoute {
    /// Sort key placing the default site before secondary sites (`false < true`).
    is_secondary_site: bool,
    site: String,
    host: String,
    uri: String,
}

fn ordered_sites(config: &StokeConfig) -> Vec<SiteConfig> {
    let mut sites: Vec<SiteConfig> = if config.sites.is_empty() {
        vec![SiteConfig::default()]
    } else {
        config.sites.clone()
    };
    sites.sort_by(|a, b| {
        (!a.default)
            .cmp(&(!b.default))
            .then_with(|| a.url_prefix.cmp(&b.url_prefix))
            .then_with(|| a.handle.cmp(&b.handle))
    });
    sites
}

fn collect_export_routes(
    graph: &ContentGraph,
    templates: &TemplateEngine,
    router: &SiteRouter,
    now: DateTime<Utc>,
) -> Vec<ExportRoute> {
    let mut routes: BTreeSet<ExportRoute> = BTreeSet::new();
    let sites = ordered_sites(&graph.config);

    for site in &sites {
        let host = normalize_host(&site.url);
        let is_secondary = !site.default;

        // 1. Published entries in this site (`status == Published && published_at <= now`).
        for entry in graph.entries_by_id.values() {
            if entry.site != site.handle {
                continue;
            }
            if let Some(col) = graph.collections.get(&entry.collection)
                && !collection_allows_site(col, &site.handle)
            {
                continue;
            }
            if !is_entry_visible(entry, false, now) {
                continue;
            }
            if let Some(local_uri) = entry.uri.as_deref() {
                routes.insert(ExportRoute {
                    is_secondary_site: is_secondary,
                    site: site.handle.clone(),
                    host: host.clone(),
                    uri: join_site_prefix(&site.url_prefix, local_uri),
                });
            }
        }

        // 2. Collection archives whose archive template exists in `templates/`.
        for col in graph.collections.values() {
            if !collection_allows_site(col, &site.handle) {
                continue;
            }
            let Some(route_pattern) = col.route.as_deref() else {
                continue;
            };
            let Some(archive_local) = static_prefix_before_placeholder(route_pattern) else {
                continue;
            };
            let full_uri = join_site_prefix(&site.url_prefix, &archive_local);
            let matched = router.resolve_request_with_engine_at(
                graph,
                &host,
                &full_uri,
                false,
                now,
                templates,
            );
            if matches!(matched, RouteMatch::CollectionArchive { .. }) {
                routes.insert(ExportRoute {
                    is_secondary_site: is_secondary,
                    site: site.handle.clone(),
                    host: host.clone(),
                    uri: full_uri,
                });
            }
        }

        // 3. Taxonomy indexes & term pages whose templates exist in `templates/`.
        for tax in graph.taxonomies.values() {
            if !taxonomy_allows_site(tax, &site.handle) {
                continue;
            }
            let index_local = match tax.route.as_deref() {
                Some(pattern) => {
                    let expanded = pattern.replace("{taxonomy}", &tax.handle);
                    static_prefix_before_placeholder(&expanded)
                }
                None => Some(format!("/{}", tax.handle)),
            };
            if let Some(local_path) = index_local {
                let full_uri = join_site_prefix(&site.url_prefix, &local_path);
                let matched = router.resolve_request_with_engine_at(
                    graph,
                    &host,
                    &full_uri,
                    false,
                    now,
                    templates,
                );
                if matches!(matched, RouteMatch::TaxonomyIndex { .. }) {
                    routes.insert(ExportRoute {
                        is_secondary_site: is_secondary,
                        site: site.handle.clone(),
                        host: host.clone(),
                        uri: full_uri,
                    });
                }
            }

            for term in graph.terms_by_id.values() {
                if term.taxonomy != tax.handle || term.site != site.handle {
                    continue;
                }
                let local_path = term_resolved_uri(tax, term);
                let full_uri = join_site_prefix(&site.url_prefix, &local_path);
                let matched = router.resolve_request_with_engine_at(
                    graph,
                    &host,
                    &full_uri,
                    false,
                    now,
                    templates,
                );
                if matches!(matched, RouteMatch::TaxonomyTerm { .. }) {
                    routes.insert(ExportRoute {
                        is_secondary_site: is_secondary,
                        site: site.handle.clone(),
                        host: host.clone(),
                        uri: full_uri,
                    });
                }
            }
        }

        // 4. Static custom routes without `{param}` placeholders whose template exists.
        for custom in router.custom_routes() {
            if !custom.sites.is_empty() && !custom.sites.iter().any(|s| s == &site.handle) {
                continue;
            }
            if custom.pattern.contains('{') || custom.pattern.contains('}') {
                continue;
            }
            if !templates.has_template(&custom.template) {
                continue;
            }
            let full_uri = join_site_prefix(&site.url_prefix, &custom.pattern);
            routes.insert(ExportRoute {
                is_secondary_site: is_secondary,
                site: site.handle.clone(),
                host: host.clone(),
                uri: full_uri,
            });
        }
    }

    routes.into_iter().collect()
}

#[allow(clippy::too_many_arguments)]
fn render_matched_route_html(
    graph: &Arc<ContentGraph>,
    templates: &TemplateEngine,
    route_match: &RouteMatch,
    host: &str,
    uri: &str,
    template: &str,
    now: DateTime<Utc>,
    base_url: Option<&str>,
) -> Result<String, StaticExportError> {
    let cascade_req = CascadeRequest::from_uri(host, uri);
    let augmenter = Augmenter::new(graph);
    let lazy_entry = match route_match {
        RouteMatch::Entry { site, entry, .. } => Some(Arc::new(LazyEntry::with_site(
            Arc::clone(graph),
            Arc::clone(entry),
            &site.handle,
        ))),
        _ => None,
    };

    let mut base_vars = DataCascade::assemble_lazy_minijinja_base_with_options(
        &augmenter,
        route_match,
        &cascade_req,
        false,
        now,
    );
    base_vars.insert("is_preview".to_owned(), MiniJinjaValue::from(false));

    let ctx = LazyCascadeContext::new(base_vars, lazy_entry);
    let scope = RenderScope::new(
        Arc::clone(graph),
        route_match.site().handle.clone(),
        route_match.matched_path().to_owned(),
    )
    .with_include_drafts(false)
    .with_now(now)
    .with_allow_vite_hmr(false)
    .with_form_static_export(true)
    .with_form_action_base_url(base_url.map(str::to_owned));

    templates
        .render_with_graph(template, MiniJinjaValue::from_object(ctx), scope)
        .map_err(|source| StaticExportError::TemplateRender {
            uri: uri.to_owned(),
            source,
        })
}

#[allow(clippy::too_many_arguments)]
fn render_404_html(
    graph: &Arc<ContentGraph>,
    templates: &TemplateEngine,
    site: &SiteConfig,
    host: &str,
    template: &str,
    uri_404: &str,
    now: DateTime<Utc>,
    base_url: Option<&str>,
) -> Result<String, StaticExportError> {
    let route_match = RouteMatch::NotFound {
        site: site.clone(),
        matched_path: "/404.html".to_owned(),
        template: template.to_owned(),
        template_candidates: NOT_FOUND_TEMPLATES.iter().map(|s| (*s).to_owned()).collect(),
    };
    let cascade_req = CascadeRequest::from_uri(host, uri_404);
    let augmenter = Augmenter::new(graph);
    let mut base_vars = DataCascade::assemble_lazy_minijinja_base_with_options(
        &augmenter,
        &route_match,
        &cascade_req,
        false,
        now,
    );
    base_vars.insert("http_status".to_owned(), MiniJinjaValue::from(404u16));
    base_vars.insert("seo_noindex".to_owned(), MiniJinjaValue::from(true));
    base_vars.insert("is_preview".to_owned(), MiniJinjaValue::from(false));

    let ctx = LazyCascadeContext::new(base_vars, None);
    let scope = RenderScope::new(Arc::clone(graph), site.handle.clone(), "/404.html")
        .with_include_drafts(false)
        .with_now(now)
        .with_allow_vite_hmr(false)
        .with_form_static_export(true)
        .with_form_action_base_url(base_url.map(str::to_owned));

    templates
        .render_with_graph(template, MiniJinjaValue::from_object(ctx), scope)
        .map_err(|source| StaticExportError::TemplateRender {
            uri: uri_404.to_owned(),
            source,
        })
}

fn join_site_prefix(url_prefix: &str, local_uri: &str) -> String {
    let norm_prefix = normalize_uri(url_prefix);
    let norm_local = normalize_uri(local_uri);
    if norm_prefix == "/" {
        norm_local
    } else if norm_local == "/" {
        norm_prefix
    } else {
        normalize_uri(&format!("{norm_prefix}{norm_local}"))
    }
}

fn collection_allows_site(col: &CollectionConfig, site_handle: &str) -> bool {
    col.sites.is_empty() || col.sites.iter().any(|s| s == site_handle)
}

fn taxonomy_allows_site(tax: &TaxonomyConfig, site_handle: &str) -> bool {
    tax.sites.is_empty() || tax.sites.iter().any(|s| s == site_handle)
}

fn static_prefix_before_placeholder(pattern: &str) -> Option<String> {
    let normalized = normalize_uri(pattern);
    if normalized == "/" {
        return None;
    }
    let mut static_segments = Vec::new();
    for seg in normalized.trim_start_matches('/').split('/') {
        if seg.contains('{') || seg.contains('}') {
            break;
        }
        if !seg.is_empty() {
            static_segments.push(seg);
        }
    }
    if static_segments.is_empty() {
        None
    } else {
        Some(format!("/{}", static_segments.join("/")))
    }
}

fn term_resolved_uri(taxonomy: &TaxonomyConfig, term: &Term) -> String {
    if let Some(uri) = term.uri.as_deref() {
        return normalize_uri(uri);
    }
    let clean_slug = term.slug.trim_matches('/');
    match taxonomy.route.as_deref() {
        Some(pattern) => {
            let substituted = pattern
                .replace("{slug}", clean_slug)
                .replace("{taxonomy}", &term.taxonomy)
                .replace("{site}", &term.site)
                .replace("{id}", &term.id);
            normalize_uri(&substituted)
        }
        None => normalize_uri(&format!("/{}/{clean_slug}", taxonomy.handle)),
    }
}

// =============================================================================
// HTML5 Tokenization & Media Discovery (`html5ever`)
// =============================================================================

#[derive(Debug, Default)]
struct ExtractedExportHtml {
    links: Vec<String>,
    media_urls: Vec<String>,
    /// Candidate URLs discovered inside `data-*` attributes and `<script type="application/ld+json">`
    /// blocks. Only entries targeting `/img/*` or a configured local asset prefix (`/assets/*`)
    /// are exported and verified so arbitrary non-media `data-*` values never cause false positives.
    data_urls: Vec<String>,
}

struct ExportHtmlSink {
    extracted: RefCell<ExtractedExportHtml>,
    in_json_ld_script: Cell<bool>,
    json_ld_buf: RefCell<String>,
}

impl ExportHtmlSink {
    fn new() -> Self {
        Self {
            extracted: RefCell::new(ExtractedExportHtml::default()),
            in_json_ld_script: Cell::new(false),
            json_ld_buf: RefCell::new(String::new()),
        }
    }
}

fn is_json_ld_url_key(key: &str) -> bool {
    matches!(
        key,
        "url"
            | "contentUrl"
            | "thumbnailUrl"
            | "embedUrl"
            | "image"
            | "logo"
            | "screenshot"
            | "audio"
            | "video"
            | "associatedMedia"
            | "encoding"
            | "sameAs"
            | "item"
            | "target"
            | "mainEntityOfPage"
            | "downloadUrl"
            | "installUrl"
    )
}

fn is_candidate_opportunistic_url(trimmed: &str) -> bool {
    !trimmed.is_empty()
        && (trimmed.starts_with('/')
            || trimmed.starts_with("http://")
            || trimmed.starts_with("https://"))
        && !trimmed
            .chars()
            .any(|c| c.is_ascii_whitespace() || c.is_control() || matches!(c, '{' | '}'))
}

fn collect_json_string_urls(
    val: &serde_json::Value,
    in_url_key: bool,
    out: &mut Vec<String>,
) {
    match val {
        serde_json::Value::String(s) if in_url_key => {
            let trimmed = s.trim();
            if is_candidate_opportunistic_url(trimmed) {
                out.push(trimmed.to_owned());
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_string_urls(item, in_url_key, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let child_is_url = is_json_ld_url_key(k);
                // Recurse into nested objects/arrays unconditionally (e.g. `@graph`, `author`,
                // `publisher`, `itemListElement`), but only harvest string leaves under URL keys.
                if child_is_url || matches!(v, serde_json::Value::Object(_) | serde_json::Value::Array(_))
                {
                    collect_json_string_urls(v, child_is_url, out);
                }
            }
        }
        _ => {}
    }
}

impl TokenSink for ExportHtmlSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<Self::Handle> {
        if self.in_json_ld_script.get() {
            match &token {
                Token::CharacterTokens(text) => {
                    let mut buf = self.json_ld_buf.borrow_mut();
                    if buf.len() + text.len() <= 512 * 1024 {
                        buf.push_str(text);
                    }
                    return TokenSinkResult::Continue;
                }
                Token::TagToken(tag) if tag.kind == TagKind::EndTag && &*tag.name == "script" => {
                    self.in_json_ld_script.set(false);
                    let raw_json = std::mem::take(&mut *self.json_ld_buf.borrow_mut());
                    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw_json) {
                        collect_json_string_urls(
                            &parsed,
                            false,
                            &mut self.extracted.borrow_mut().data_urls,
                        );
                    }
                    return TokenSinkResult::Continue;
                }
                _ => {}
            }
        }

        if let Token::TagToken(tag) = token
            && tag.kind == TagKind::StartTag
        {
            // Scan `data-*` attributes on every element for `/assets/*` or `/img/*` references
            // (e.g. `data-wide="/assets/video/hero.mp4"` or `data-srcset="..."`).
            {
                let mut out = self.extracted.borrow_mut();
                for attr in &tag.attrs {
                    let name = &*attr.name.local;
                    if let Some(rest) = name.strip_prefix("data-") {
                        let val = attr.value.trim();
                        if val.is_empty() {
                            continue;
                        }
                        if rest.eq_ignore_ascii_case("srcset")
                            || rest.to_ascii_lowercase().ends_with("-srcset")
                        {
                            for candidate in parse_srcset_urls(val) {
                                out.data_urls.push(candidate);
                            }
                        } else if is_candidate_opportunistic_url(val) {
                            out.data_urls.push(val.to_owned());
                        }
                    }
                }
            }

            match &*tag.name {
                "a" => {
                    for attr in &tag.attrs {
                        if &*attr.name.local == "href" {
                            self.extracted
                                .borrow_mut()
                                .links
                                .push(attr.value.to_string());
                            break;
                        }
                    }
                }
                "img" | "source" => {
                    let mut out = self.extracted.borrow_mut();
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "src" => {
                                let val = attr.value.trim();
                                if !val.is_empty() {
                                    out.media_urls.push(val.to_owned());
                                }
                            }
                            "srcset" => {
                                for candidate in parse_srcset_urls(&attr.value) {
                                    out.media_urls.push(candidate);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "audio" | "track" | "embed" => {
                    let mut out = self.extracted.borrow_mut();
                    for attr in &tag.attrs {
                        if &*attr.name.local == "src" {
                            let val = attr.value.trim();
                            if !val.is_empty() {
                                out.media_urls.push(val.to_owned());
                            }
                        }
                    }
                }
                "video" => {
                    let mut out = self.extracted.borrow_mut();
                    for attr in &tag.attrs {
                        if matches!(&*attr.name.local, "src" | "poster") {
                            let val = attr.value.trim();
                            if !val.is_empty() {
                                out.media_urls.push(val.to_owned());
                            }
                        }
                    }
                }
                "object" => {
                    let mut out = self.extracted.borrow_mut();
                    for attr in &tag.attrs {
                        if &*attr.name.local == "data" {
                            let val = attr.value.trim();
                            if !val.is_empty() {
                                out.media_urls.push(val.to_owned());
                            }
                        }
                    }
                }
                "meta" => {
                    let mut is_image_meta = false;
                    let mut content: Option<String> = None;
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "property" | "name" => {
                                let key = attr.value.trim().to_ascii_lowercase();
                                if matches!(
                                    key.as_str(),
                                    "og:image"
                                        | "og:image:url"
                                        | "og:image:secure_url"
                                        | "twitter:image"
                                        | "twitter:image:src"
                                ) {
                                    is_image_meta = true;
                                }
                            }
                            "content" if content.is_none() => {
                                let val = attr.value.trim();
                                if !val.is_empty() {
                                    content = Some(val.to_owned());
                                }
                            }
                            _ => {}
                        }
                    }
                    if is_image_meta && let Some(url) = content {
                        self.extracted.borrow_mut().media_urls.push(url);
                    }
                }
                "link" => {
                    let mut is_asset_link = false;
                    let mut href: Option<String> = None;
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "rel" => {
                                let rel_lower = attr.value.to_ascii_lowercase();
                                if rel_lower.split_whitespace().any(|tok| {
                                    matches!(
                                        tok,
                                        "icon"
                                            | "apple-touch-icon"
                                            | "stylesheet"
                                            | "preload"
                                            | "modulepreload"
                                            | "image_src"
                                    )
                                }) {
                                    is_asset_link = true;
                                }
                            }
                            "href" if href.is_none() => {
                                let val = attr.value.trim();
                                if !val.is_empty() {
                                    href = Some(val.to_owned());
                                }
                            }
                            _ => {}
                        }
                    }
                    if is_asset_link && let Some(url) = href {
                        self.extracted.borrow_mut().media_urls.push(url);
                    }
                }
                "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                    return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::Rawtext);
                }
                "textarea" | "title" => {
                    return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::Rcdata);
                }
                "script" => {
                    let mut is_json_ld = false;
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "src" => {
                                let val = attr.value.trim();
                                if !val.is_empty() {
                                    self.extracted
                                        .borrow_mut()
                                        .media_urls
                                        .push(val.to_owned());
                                }
                            }
                            "type" => {
                                let ty = attr
                                    .value
                                    .split(';')
                                    .next()
                                    .unwrap_or("")
                                    .trim()
                                    .to_ascii_lowercase();
                                if ty == "application/ld+json" {
                                    is_json_ld = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    if is_json_ld {
                        self.json_ld_buf.borrow_mut().clear();
                        self.in_json_ld_script.set(true);
                    }
                    return TokenSinkResult::RawData(
                        html5ever::tokenizer::states::RawKind::ScriptData,
                    );
                }
                _ => {}
            }
        }
        TokenSinkResult::Continue
    }
}

fn extract_export_html_refs(html: &str) -> ExtractedExportHtml {
    let sink = ExportHtmlSink::new();
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let buffer = BufferQueue::default();
    buffer.push_back(StrTendril::from(html));
    let _ = tokenizer.feed(&buffer);
    tokenizer.end();
    tokenizer.sink.extracted.into_inner()
}

/// Parses an HTML `srcset` attribute per the WHATWG HTML Living Standard (4.8.4.3.7), preserving
/// commas inside query parameters (e.g. `fp=0.5000,0.5000`) while splitting candidate entries.
#[must_use]
pub fn parse_srcset_urls(raw: &str) -> Vec<String> {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut urls = Vec::new();

    while pos < len {
        // 1. Skip leading ASCII whitespace and commas.
        while pos < len && (bytes[pos].is_ascii_whitespace() || bytes[pos] == b',') {
            pos += 1;
        }
        if pos >= len {
            break;
        }

        // 2. Collect URL until ASCII whitespace.
        let url_start = pos;
        while pos < len && !bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let token = &raw[url_start..pos];

        // 3. Per WHATWG spec: if the token ends with `,`, strip trailing commas (no descriptor).
        if let Some(trimmed) = token.strip_suffix(',') {
            let clean = trimmed.trim_end_matches(',');
            if !clean.is_empty() {
                urls.push(clean.to_owned());
            }
            continue;
        }

        // Handle compact comma-separated URLs without descriptors or query strings (`a.jpg,b.jpg`).
        if !token.contains('?') && token.contains(',') {
            for part in token.split(',') {
                let p = part.trim();
                if !p.is_empty() {
                    urls.push(p.to_owned());
                }
            }
        } else if !token.is_empty() {
            urls.push(token.to_owned());
        }

        // 4. Advance past optional width/density descriptor (respecting parentheses) until `,`.
        let mut paren_depth = 0usize;
        while pos < len {
            match bytes[pos] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b',' if paren_depth == 0 => {
                    pos += 1;
                    break;
                }
                _ => {}
            }
            pos += 1;
        }
    }

    urls
}

// =============================================================================
// Media URL Classification, Custom Path Derivation & HTML Rewriting
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct DiscoveredImageKey {
    request: StaticImageRequest,
}

#[derive(Debug, Clone)]
struct DiscoveredImageRef {
    request: StaticImageRequest,
    original_paths_and_queries: BTreeSet<String>,
}

fn collect_site_origin_urls(config: &StokeConfig) -> Vec<Url> {
    let mut origins = Vec::new();
    for site in &config.sites {
        if let Ok(parsed) = Url::parse(site.url.trim()) {
            origins.push(parsed);
        }
    }
    origins
}

fn collect_local_disk_url_prefixes(config: &StokeConfig) -> Vec<String> {
    config
        .storage
        .active_local_public_url_prefix()
        .into_iter()
        .collect()
}

fn classify_and_record_media_url(
    raw_url: &str,
    current_uri: &str,
    site_origins: &[Url],
    disk_url_prefixes: &[String],
    discovered_images: &mut BTreeMap<DiscoveredImageKey, DiscoveredImageRef>,
    discovered_raw_assets: &mut BTreeMap<String, String>,
    strict: bool,
) -> Result<Option<String>, StaticExportError> {
    let Some(local_path_and_query) =
        extract_local_path_and_query(raw_url, current_uri, site_origins)
    else {
        return Ok(None);
    };

    let (raw_path, raw_query) = match local_path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (local_path_and_query.as_str(), None),
    };

    // Strip any `#fragment`.
    let raw_path = raw_path.split_once('#').map_or(raw_path, |(p, _)| p);
    let raw_query = raw_query.map(|q| q.split_once('#').map_or(q, |(before, _)| before));

    // Always fail closed on explicit path traversal or control/backslash injection, even in
    // opportunistic `<a href>` / `data-*` / JSON-LD candidates.
    let has_hard_traversal_or_ctrl = raw_path.contains('\0')
        || raw_path.contains('\\')
        || raw_path.chars().any(char::is_control)
        || raw_path.split('/').any(|seg| seg == "..");

    if let Some(rest) = raw_path.strip_prefix("/img/") {
        if has_hard_traversal_or_ctrl {
            return Err(StaticExportError::UnsafePath {
                path: raw_url.to_owned(),
                reason: "disallowed traversal or control character in /img/ URL".to_owned(),
            });
        }
        let Some((preset_raw, encoded_asset_path)) = rest.split_once('/') else {
            if !strict {
                return Ok(None);
            }
            return Err(StaticExportError::UnsafePath {
                path: raw_url.to_owned(),
                reason: "malformed /img/ URL (expected /img/{preset}/{path})".to_owned(),
            });
        };

        if !is_safe_preset_token(preset_raw) {
            if !strict {
                return Ok(None);
            }
            return Err(StaticExportError::UnsafePath {
                path: raw_url.to_owned(),
                reason: format!("invalid image preset token '{preset_raw}'"),
            });
        }

        let Some(decoded_asset) = percent_decode_utf8(encoded_asset_path) else {
            if !strict {
                return Ok(None);
            }
            return Err(StaticExportError::UnsafePath {
                path: raw_url.to_owned(),
                reason: "invalid percent-encoding in /img/ asset path".to_owned(),
            });
        };
        let clean_asset = match validate_safe_asset_rel_path(&decoded_asset, raw_url) {
            Ok(clean) => clean,
            Err(err) => {
                if strict
                    || decoded_asset.split('/').any(|seg| seg == "..")
                    || decoded_asset.contains('\0')
                    || decoded_asset.contains('\\')
                {
                    return Err(err);
                }
                return Ok(None);
            }
        };

        let is_custom = preset_raw == "custom";
        let request = if is_custom {
            let query_str = raw_query.unwrap_or("").to_owned();
            StaticImageRequest::Custom {
                asset_path: clean_asset,
                raw_query: query_str,
            }
        } else {
            StaticImageRequest::Preset {
                preset: preset_raw.to_owned(),
                asset_path: clean_asset,
            }
        };

        let key = DiscoveredImageKey {
            request: request.clone(),
        };
        let entry = discovered_images
            .entry(key)
            .or_insert_with(|| DiscoveredImageRef {
                request,
                original_paths_and_queries: BTreeSet::new(),
            });
        entry
            .original_paths_and_queries
            .insert(local_path_and_query.clone());
        return Ok(is_custom.then_some(local_path_and_query));
    }

    // Check configured local disk URL prefixes (e.g. `/assets/{path}`).
    for prefix in disk_url_prefixes {
        let with_slash = format!("{prefix}/");
        if let Some(encoded_asset_path) = raw_path.strip_prefix(&with_slash)
            && !encoded_asset_path.is_empty()
        {
            if has_hard_traversal_or_ctrl {
                return Err(StaticExportError::UnsafePath {
                    path: raw_url.to_owned(),
                    reason: "disallowed traversal or control character in asset path".to_owned(),
                });
            }
            // Directory-style links (e.g. `<a href="/assets/downloads/">`) are not raw asset files.
            if !strict && encoded_asset_path.ends_with('/') {
                return Ok(None);
            }
            let Some(decoded_asset) = percent_decode_utf8(encoded_asset_path) else {
                if !strict {
                    return Ok(None);
                }
                return Err(StaticExportError::UnsafePath {
                    path: raw_url.to_owned(),
                    reason: "invalid percent-encoding in asset path".to_owned(),
                });
            };
            let clean_asset = match validate_safe_asset_rel_path(&decoded_asset, raw_url) {
                Ok(clean) => clean,
                Err(err) => {
                    if strict
                        || decoded_asset.split('/').any(|seg| seg == "..")
                        || decoded_asset.contains('\0')
                        || decoded_asset.contains('\\')
                    {
                        return Err(err);
                    }
                    return Ok(None);
                }
            };
            let out_rel = format!("{}/{clean_asset}", prefix.trim_start_matches('/'));
            discovered_raw_assets.insert(out_rel, clean_asset);
            return Ok(None);
        }
    }

    Ok(None)
}

/// Extracts the local `/path[?query]` if `raw_url` is root-relative, page-relative, or same-origin
/// against `site_origins`. Returns `None` for external URLs and `data:`/`blob:`/`mailto:` schemes.
fn extract_local_path_and_query(
    raw_url: &str,
    current_uri: &str,
    site_origins: &[Url],
) -> Option<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    for skip in [
        "data:",
        "blob:",
        "mailto:",
        "tel:",
        "javascript:",
        "sms:",
        "about:",
    ] {
        if lower.starts_with(skip) {
            return None;
        }
    }

    if trimmed.starts_with("//") || lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed = if trimmed.starts_with("//") {
            let scheme = site_origins.first().map_or("https", Url::scheme);
            Url::parse(&format!("{scheme}:{trimmed}")).ok()?
        } else {
            Url::parse(trimmed).ok()?
        };
        if site_origins.iter().any(|origin| same_origin(&parsed, origin)) {
            return Some(match parsed.query() {
                Some(q) => format!("{}?{q}", parsed.path()),
                None => parsed.path().to_owned(),
            });
        }
        return None;
    }

    if has_uri_scheme(trimmed) {
        return None;
    }

    if trimmed.starts_with('/') {
        let without_frag = trimmed.split_once('#').map_or(trimmed, |(before, _)| before);
        return Some(without_frag.to_owned());
    }

    // Resolve page-relative media URL against `current_uri`.
    let base_uri = normalize_uri(current_uri);
    let base = Url::parse(&format!("http://stoke.internal{base_uri}")).ok()?;
    let joined = base.join(trimmed).ok()?;
    Some(match joined.query() {
        Some(q) => format!("{}?{q}", joined.path()),
        None => joined.path().to_owned(),
    })
}

fn validate_safe_asset_rel_path(decoded: &str, raw_url: &str) -> Result<String, StaticExportError> {
    if decoded.is_empty()
        || decoded.contains('\0')
        || decoded.contains('\\')
        || decoded.starts_with('/')
        || decoded.chars().any(char::is_control)
    {
        return Err(StaticExportError::UnsafePath {
            path: raw_url.to_owned(),
            reason: "asset path contains forbidden characters, leading slash, or backslashes"
                .to_owned(),
        });
    }

    let mut clean_segments = Vec::new();
    for seg in decoded.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg.contains(':')
            || seg.eq_ignore_ascii_case("_private")
        {
            return Err(StaticExportError::UnsafePath {
                path: raw_url.to_owned(),
                reason: format!("asset path contains forbidden segment '{seg}'"),
            });
        }
        clean_segments.push(seg);
    }

    if clean_segments.is_empty() {
        return Err(StaticExportError::UnsafePath {
            path: raw_url.to_owned(),
            reason: "asset path must not be empty".to_owned(),
        });
    }

    Ok(clean_segments.join("/"))
}

fn build_custom_static_rel_path(
    asset_path: &str,
    raw_query: &str,
    etag: &str,
    extension: &str,
) -> Result<String, StaticExportError> {
    let clean_ext = extension.trim().trim_start_matches('.').to_ascii_lowercase();
    if clean_ext.is_empty()
        || clean_ext.len() > 8
        || !clean_ext.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(StaticExportError::UnsafePath {
            path: asset_path.to_owned(),
            reason: format!("invalid output image extension '{extension}'"),
        });
    }

    let short_hash = if etag.len() >= 16 && etag.bytes().all(|b| b.is_ascii_hexdigit()) {
        etag[..16].to_ascii_lowercase()
    } else {
        let mut hasher = blake3::Hasher::new();
        hasher.update(asset_path.as_bytes());
        hasher.update(b"\n");
        hasher.update(raw_query.as_bytes());
        hasher.finalize().to_hex()[..16].to_owned()
    };

    let (dir_prefix, file_name) = match asset_path.rsplit_once('/') {
        Some((dir, name)) => (format!("{dir}/"), name),
        None => (String::new(), asset_path),
    };
    let stem = match file_name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => file_name,
    };

    Ok(format!("img/custom/{dir_prefix}{stem}-{short_hash}.{clean_ext}"))
}

fn build_custom_url_rewrite_table(rewrites: &[(String, String)]) -> Vec<(String, String)> {
    let mut table: Vec<(String, String)> = Vec::with_capacity(rewrites.len() * 4);
    for (original, replacement) in rewrites {
        for variant in custom_url_rewrite_variants(original) {
            table.push((variant, replacement.clone()));
        }
    }
    table.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    table.dedup_by(|a, b| a.0 == b.0);
    table
}

#[cfg(test)]
fn apply_custom_url_rewrites(html: &str, rewrites: &[(String, String)]) -> String {
    let table = build_custom_url_rewrite_table(rewrites);
    apply_precomputed_custom_url_rewrites(html, &table)
}

fn apply_precomputed_custom_url_rewrites(html: &str, table: &[(String, String)]) -> String {
    let mut out = html.to_owned();
    for (variant, replacement) in table {
        if out.contains(variant.as_str()) {
            out = replace_url_delimited(&out, variant, replacement);
        }
    }
    out
}

/// Replaces occurrences of `needle` with `replacement` only when followed by a URL delimiter
/// boundary (EOF, quote, whitespace, `,`, `<`, `>`, `#`, `)`, or JSON closing escape) so shorter
/// URL prefixes cannot corrupt longer unrewritten URLs (e.g. `?w=10` inside `?w=100`).
fn replace_url_delimited(input: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return input.to_owned();
    }
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0usize;
    while let Some(rel) = input[cursor..].find(needle) {
        let match_start = cursor + rel;
        let match_end = match_start + needle.len();
        let next_char = input[match_end..].chars().next();
        let is_boundary = match next_char {
            None => true,
            Some(c) => {
                c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '<' | '>' | '#' | ')' | '}')
            }
        };
        out.push_str(&input[cursor..match_start]);
        if is_boundary {
            out.push_str(replacement);
        } else {
            out.push_str(needle);
        }
        cursor = match_end;
    }
    out.push_str(&input[cursor..]);
    out
}

fn custom_url_rewrite_variants(original: &str) -> Vec<String> {
    let mut variants = Vec::with_capacity(13);
    let mut push_unique = |candidate: String| {
        if !variants.contains(&candidate) {
            variants.push(candidate);
        }
    };

    push_unique(original.to_owned());
    let amp = original.replace('&', "&amp;");
    push_unique(amp.clone());
    push_unique(original.replace('&', "\\u0026"));

    // Defense in depth: also rewrite HTML-entity-encoded slashes (`&#x2f;`, `&#x2F;`, `&#X2F;`,
    // `&#47;`) and JSON-escaped slashes (`\/`) if upstream markup produced entity-escaped URLs.
    for slash_entity in ["&#x2f;", "&#x2F;", "&#X2F;", "&#47;"] {
        let encoded_raw = original.replace('/', slash_entity);
        let encoded_amp = amp.replace('/', slash_entity);
        push_unique(encoded_amp);
        push_unique(encoded_raw);
    }
    let json_slash_raw = original.replace('/', "\\/");
    push_unique(json_slash_raw.replace('&', "\\u0026"));
    push_unique(json_slash_raw);

    variants
}

fn is_safe_preset_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn percent_encode_path_segments(relative_path: &str) -> String {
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

fn same_origin(a: &Url, b: &Url) -> bool {
    a.host_str()
        .map(str::to_ascii_lowercase)
        .is_some_and(|ha| {
            b.host_str()
                .map(str::to_ascii_lowercase)
                .is_some_and(|hb| ha == hb)
        })
        && a.port_or_known_default() == b.port_or_known_default()
}

fn has_uri_scheme(raw: &str) -> bool {
    let mut chars = raw.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for ch in chars {
        if ch == ':' {
            return true;
        }
        if !(ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')) {
            return false;
        }
    }
    false
}

// =============================================================================
// Post-Export On-Disk Integrity Verification
// =============================================================================

fn verify_exported_links(
    canonical_out_dir: &Path,
    pages: &[RenderedPage],
    site_origins: &[Url],
    disk_url_prefixes: &[String],
) -> Result<Vec<StaticBrokenLink>, StaticExportError> {
    let target_exists_cache: RwLock<HashMap<(String, bool), bool>> = RwLock::new(HashMap::new());
    let cached_target_exists = |resolved_uri: &str, allow_clean_url_index: bool| -> bool {
        let key = (resolved_uri.to_owned(), allow_clean_url_index);
        if let Ok(guard) = target_exists_cache.read()
            && let Some(&exists) = guard.get(&key)
        {
            return exists;
        }
        let exists =
            exported_target_exists_on_disk(canonical_out_dir, resolved_uri, allow_clean_url_index);
        if let Ok(mut guard) = target_exists_cache.write() {
            guard.insert(key, exists);
        }
        exists
    };

    let per_page_results = map_in_parallel(pages, |page| {
        let mut page_broken = Vec::new();
        let safe_page = resolve_export_safe_path(canonical_out_dir, &page.rel_path)?;
        let on_disk_html = fs::read_to_string(safe_page.as_path()).map_err(|source| {
            StaticExportError::Io {
                path: safe_page.as_path().to_path_buf(),
                source,
            }
        })?;
        let extracted = extract_export_html_refs(&on_disk_html);
        let page_origin = Url::parse(page.site.url.trim()).ok();

        // 1. Verify internal `<a href="...">` targets exist on disk inside `out_dir`.
        for raw_href in extracted.links {
            let Some(resolved_uri) =
                resolve_internal_href(&raw_href, &page.uri, page_origin.as_ref(), site_origins)
            else {
                continue;
            };
            if !cached_target_exists(&resolved_uri, true) {
                page_broken.push(StaticBrokenLink {
                    source_file: page.rel_path.clone(),
                    source_uri: page.uri.clone(),
                    kind: "link".to_owned(),
                    raw_target: raw_href,
                    resolved_target: resolved_uri.clone(),
                    reason: format!(
                        "Exported target '{resolved_uri}' does not exist on disk inside output directory."
                    ),
                });
            }
        }

        // 2. Verify every local/same-origin image/asset URL exists on disk inside `out_dir`,
        //    plus any `data-*` or JSON-LD URLs targeting `/img/*` or configured disk prefixes.
        let mut media_candidates = extracted.media_urls;
        for raw_data_url in extracted.data_urls {
            let Some(local_path_and_query) =
                extract_local_path_and_query(&raw_data_url, &page.uri, site_origins)
            else {
                continue;
            };
            let clean_path = local_path_and_query
                .split_once('?')
                .map_or(local_path_and_query.as_str(), |(p, _)| p);
            let clean_path = clean_path.split_once('#').map_or(clean_path, |(p, _)| p);
            let targets_media = if let Some(rest) = clean_path.strip_prefix("/img/") {
                rest.split_once('/')
                    .is_some_and(|(preset_raw, asset_raw)| {
                        is_safe_preset_token(preset_raw)
                            && percent_decode_utf8(asset_raw)
                                .is_some_and(|d| validate_safe_asset_rel_path(&d, clean_path).is_ok())
                    })
            } else {
                disk_url_prefixes.iter().any(|prefix| {
                    clean_path
                        .strip_prefix(&format!("{prefix}/"))
                        .is_some_and(|asset_raw| {
                            !asset_raw.is_empty()
                                && !asset_raw.ends_with('/')
                                && percent_decode_utf8(asset_raw).is_some_and(|d| {
                                    validate_safe_asset_rel_path(&d, clean_path).is_ok()
                                })
                        })
                })
            };
            if targets_media {
                media_candidates.push(raw_data_url);
            }
        }

        for raw_media in media_candidates {
            let Some(local_path_and_query) =
                extract_local_path_and_query(&raw_media, &page.uri, site_origins)
            else {
                continue;
            };

            let (raw_path, raw_query) = match local_path_and_query.split_once('?') {
                Some((p, q)) => (p, Some(q)),
                None => (local_path_and_query.as_str(), None),
            };
            let clean_path = raw_path.split_once('#').map_or(raw_path, |(p, _)| p);

            if clean_path.starts_with("/img/custom/") && raw_query.is_some() {
                page_broken.push(StaticBrokenLink {
                    source_file: page.rel_path.clone(),
                    source_uri: page.uri.clone(),
                    kind: "image".to_owned(),
                    raw_target: raw_media,
                    resolved_target: local_path_and_query,
                    reason: "Custom /img/custom/ URL was not pre-rendered and rewritten to a static file.".to_owned(),
                });
                continue;
            }

            let kind = if clean_path.starts_with("/img/") {
                "image"
            } else {
                "asset"
            };

            if !cached_target_exists(clean_path, false) {
                page_broken.push(StaticBrokenLink {
                    source_file: page.rel_path.clone(),
                    source_uri: page.uri.clone(),
                    kind: kind.to_owned(),
                    raw_target: raw_media,
                    resolved_target: clean_path.to_owned(),
                    reason: format!(
                        "Referenced static {kind} '{clean_path}' does not exist inside output directory."
                    ),
                });
            }
        }
        Ok::<Vec<StaticBrokenLink>, StaticExportError>(page_broken)
    });

    let mut broken = Vec::new();
    for res in per_page_results {
        broken.extend(res?);
    }

    broken.sort_by(|a, b| {
        a.source_file
            .cmp(&b.source_file)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.raw_target.cmp(&b.raw_target))
    });
    broken.dedup();

    Ok(broken)
}

fn resolve_internal_href(
    raw_href: &str,
    current_uri: &str,
    page_origin: Option<&Url>,
    all_origins: &[Url],
) -> Option<String> {
    let trimmed = raw_href.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    for skip in [
        "mailto:",
        "tel:",
        "javascript:",
        "data:",
        "sms:",
        "blob:",
        "about:",
    ] {
        if lower.starts_with(skip) {
            return None;
        }
    }

    if trimmed.starts_with("//") || lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed = if trimmed.starts_with("//") {
            let scheme = page_origin
                .or_else(|| all_origins.first())
                .map_or("https", Url::scheme);
            Url::parse(&format!("{scheme}:{trimmed}")).ok()?
        } else {
            Url::parse(trimmed).ok()?
        };
        let is_internal = page_origin.is_some_and(|o| same_origin(&parsed, o))
            || all_origins.iter().any(|o| same_origin(&parsed, o));
        return is_internal.then(|| normalize_uri(parsed.path()));
    }

    if has_uri_scheme(trimmed) {
        return None;
    }

    let base_uri = normalize_uri(current_uri);
    let base = Url::parse(&format!("http://stoke.internal{base_uri}")).ok()?;
    let joined = base.join(trimmed).ok()?;
    Some(normalize_uri(joined.path()))
}

fn exported_target_exists_on_disk(
    canonical_out_dir: &Path,
    resolved_uri: &str,
    allow_clean_url_index: bool,
) -> bool {
    let decoded = match percent_decode_utf8(resolved_uri) {
        Some(d) => d,
        None => return false,
    };
    let normalized = normalize_uri(&decoded);

    if normalized == "/" {
        return allow_clean_url_index
            && SafePath::resolve(canonical_out_dir, "index.html")
                .is_ok_and(|p| p.as_path().is_file());
    }

    let rel = normalized.trim_start_matches('/').trim_end_matches('/');
    if rel.is_empty() {
        return false;
    }

    // 1. Direct file match (e.g., `sitemap.xml`, `robots.txt`, `rss/articles.xml`, `img/thumb/...`, `404.html`).
    if let Ok(safe) = SafePath::resolve(canonical_out_dir, rel)
        && safe.as_path().is_file()
        && fs::metadata(safe.as_path()).is_ok_and(|m| m.len() > 0)
    {
        return true;
    }

    // 2. Clean URL directory index or flat-file match (`/about` -> `about/index.html` or `about.html`).
    if allow_clean_url_index {
        for candidate in [format!("{rel}/index.html"), format!("{rel}.html")] {
            if let Ok(safe) = SafePath::resolve(canonical_out_dir, &candidate)
                && safe.as_path().is_file()
                && fs::metadata(safe.as_path()).is_ok_and(|m| m.len() > 0)
            {
                return true;
            }
        }
    }

    false
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use stoke_core::store::ContentStore;
    use tempfile::TempDir;

    use super::*;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    struct MockImageRenderer {
        calls: Mutex<Vec<StaticImageRequest>>,
        raw_assets: HashMap<String, Vec<u8>>,
    }

    impl MockImageRenderer {
        fn new() -> Self {
            Self {
                calls: Mutex::new(Vec::new()),
                raw_assets: HashMap::new(),
            }
        }
    }

    impl StaticImageRenderer for MockImageRenderer {
        fn render_image<'a>(
            &'a self,
            request: &'a StaticImageRequest,
        ) -> BoxFuture<'a, Result<RenderedStaticImage, String>> {
            let req = request.clone();
            Box::pin(async move {
                self.calls.lock().unwrap().push(req.clone());
                let (ext, bytes) = match &req {
                    StaticImageRequest::Preset { preset, .. } if preset == "og" => {
                        ("jpg", vec![0xFF, 0xD8, 0xFF, 0xE0])
                    }
                    StaticImageRequest::Custom { raw_query, .. }
                        if raw_query.contains("fm=avif") =>
                    {
                        ("avif", b"fake-avif-bytes".to_vec())
                    }
                    _ => ("webp", b"RIFF\x10\x00\x00\x00WEBPVP8 ".to_vec()),
                };
                let etag = blake3::hash(format!("{req:?}").as_bytes())
                    .to_hex()
                    .to_string();
                Ok(RenderedStaticImage {
                    bytes,
                    extension: ext.to_owned(),
                    etag,
                })
            })
        }

        fn read_raw_asset<'a>(
            &'a self,
            asset_path: &'a str,
        ) -> BoxFuture<'a, Result<Option<Vec<u8>>, String>> {
            let bytes = self.raw_assets.get(asset_path).cloned();
            Box::pin(async move { Ok(bytes) })
        }
    }

    fn build_export_fixture() -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: Static Export Test
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://example.test
    default: true
"#,
        );

        write_file(
            root,
            "content/collections/home/collection.yaml",
            "title: Home\nroute: /\ntemplate: pages/home.html\n",
        );
        write_file(
            root,
            "content/collections/home/home.md",
            "---\nid: home_1\nblueprint: collections/pages/page\nslug: home\nstatus: published\ntitle: Welcome Home\n---\n\nHome body.\n",
        );

        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndated: true\n",
        );
        write_file(
            root,
            "content/collections/articles/2026-01-10.published-post.md",
            "---\nid: art_pub\nblueprint: collections/articles/article\nslug: published-post\nstatus: published\npublished_at: 2026-01-10T10:00:00Z\ntitle: Published Post\n---\n\nVisible article.\n",
        );
        write_file(
            root,
            "content/collections/articles/2026-01-11.draft-post.md",
            "---\nid: art_draft\nblueprint: collections/articles/article\nslug: draft-post\nstatus: draft\ntitle: Secret Draft\n---\n\nNever export me.\n",
        );
        write_file(
            root,
            "content/collections/articles/2099-01-01.future-post.md",
            "---\nid: art_future\nblueprint: collections/articles/article\nslug: future-post\nstatus: published\npublished_at: 2099-01-01T00:00:00Z\ntitle: Future Scheduled\n---\n\nNot yet published.\n",
        );

        write_file(
            root,
            "templates/pages/home.html",
            r#"<!doctype html><html lang="en"><head>{{ seo_head() }}</head><body>
<h1>{{ title }}</h1>
<a href="/articles">All Articles</a>
<a href="/articles/published-post">Read Post</a>
<img src="/img/thumb/heroes/cover.png" alt="Hero cover">
<picture>
  <source type="image/avif" srcset="/img/custom/heroes/cover.png?w=480&amp;fm=avif&amp;fp=0.5000,0.5000&amp;s=abc 480w, /img/custom/heroes/cover.png?w=960&amp;fm=avif&amp;fp=0.5000,0.5000&amp;s=def 960w">
  <img src="/img/card/heroes/cover.png" alt="Responsive hero">
</picture>
</body></html>"#,
        );
        write_file(
            root,
            "templates/articles/index.html",
            r#"<!doctype html><html lang="en"><head>{{ seo_head() }}</head><body><h1>Articles</h1><a href="/">Home</a></body></html>"#,
        );
        write_file(
            root,
            "templates/articles/show.html",
            r#"<!doctype html><html lang="en"><head>{{ seo_head() }}</head><body><h1>{{ title }}</h1><a href="/">Home</a><a href="/rss/articles.xml">RSS</a></body></html>"#,
        );
        write_file(
            root,
            "templates/errors/404.html",
            r#"<!doctype html><html lang="en"><head><title>Not Found</title></head><body><h1>404</h1><a href="/">Home</a></body></html>"#,
        );

        dir
    }

    #[test]
    fn srcset_parser_preserves_focal_point_commas_and_splits_candidates() {
        let srcset = "/img/custom/hero.png?w=480&fm=webp&fp=0.2500,0.7500&s=aaa 480w, /img/custom/hero.png?w=960&fm=webp&fp=0.2500,0.7500&s=bbb 960w";
        let urls = parse_srcset_urls(srcset);
        assert_eq!(
            urls,
            vec![
                "/img/custom/hero.png?w=480&fm=webp&fp=0.2500,0.7500&s=aaa",
                "/img/custom/hero.png?w=960&fm=webp&fp=0.2500,0.7500&s=bbb",
            ]
        );

        assert_eq!(
            parse_srcset_urls("a.webp, b.webp 2x"),
            vec!["a.webp", "b.webp"]
        );
        assert_eq!(parse_srcset_urls("one.png,two.png"), vec!["one.png", "two.png"]);
    }

    #[test]
    fn uri_to_static_path_maps_clean_urls_and_rejects_traversal() {
        assert_eq!(uri_to_static_html_path("/").unwrap(), "index.html");
        assert_eq!(uri_to_static_html_path("/about").unwrap(), "about/index.html");
        assert_eq!(
            uri_to_static_html_path("/articles/hello").unwrap(),
            "articles/hello/index.html"
        );
        assert_eq!(
            uri_to_static_html_path("/docs/v1.0").unwrap(),
            "docs/v1.0/index.html"
        );
        assert_eq!(uri_to_static_html_path("/404.html").unwrap(), "404.html");
        assert!(uri_to_static_html_path("/../etc/passwd").is_err());
        assert!(uri_to_static_html_path("/.env").is_err());
        assert!(uri_to_static_html_path("/bad\0path").is_err());
    }

    #[tokio::test]
    async fn exports_published_routes_seo_404_images_and_excludes_drafts_and_future() {
        let workspace = build_export_fixture();
        let out_dir = TempDir::new().expect("out dir");
        let dist = out_dir.path().join("dist");

        let store = ContentStore::open_from_disk(workspace.path())
            .await
            .expect("open store");
        let graph = store.load();
        let templates =
            Arc::new(TemplateEngine::new(workspace.path().join("templates")).expect("templates"));
        let router = Arc::new(SiteRouter::new());
        let renderer = Arc::new(MockImageRenderer::new());

        let fixed_now = DateTime::parse_from_rfc3339("2026-06-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let exporter = StaticExporter::new(
            Arc::clone(&graph),
            templates,
            router,
            Arc::clone(&graph.config),
            &dist,
        )
        .with_image_renderer(renderer)
        .with_options(
            StaticExportOptions::default()
                .with_now(fixed_now)
                .with_base_url("https://static.example.org")
                .with_workspace_root(workspace.path()),
        );

        let report = exporter.export().await.expect("export succeeds");

        assert!(
            report.broken_links.is_empty(),
            "unexpected broken links: {:#?}",
            report.broken_links
        );
        assert_eq!(report.pages_written, 4); // /, /articles, /articles/published-post, 404.html
        assert_eq!(report.seo_files_written, 3); // sitemap.xml, robots.txt, rss/articles.xml
        assert_eq!(report.images_written, 4); // thumb, card, 2 custom avif widths
        assert!(dist.join("index.html").is_file());
        assert!(dist.join("articles/index.html").is_file());
        assert!(dist.join("articles/published-post/index.html").is_file());
        assert!(dist.join("404.html").is_file());
        assert!(dist.join("sitemap.xml").is_file());
        assert!(dist.join("robots.txt").is_file());
        assert!(dist.join("rss/articles.xml").is_file());
        assert!(dist.join("img/thumb/heroes/cover.png").is_file());
        assert!(dist.join("img/card/heroes/cover.png").is_file());

        // Draft and future-scheduled entries must NEVER be exported.
        assert!(!dist.join("articles/draft-post").exists());
        assert!(!dist.join("articles/future-post").exists());

        // Base URL override applied across sitemap, robots, and HTML canonical.
        let sitemap = fs::read_to_string(dist.join("sitemap.xml")).unwrap();
        assert!(sitemap.contains("https://static.example.org/articles/published-post"));
        assert!(!sitemap.contains("draft-post"));
        assert!(!sitemap.contains("future-post"));

        let robots = fs::read_to_string(dist.join("robots.txt")).unwrap();
        assert!(robots.contains("Sitemap: https://static.example.org/sitemap.xml"));

        // Custom query-string URLs were rewritten to query-free static `.avif` files.
        let home_html = fs::read_to_string(dist.join("index.html")).unwrap();
        assert!(!home_html.contains("/img/custom/heroes/cover.png?"));
        assert!(home_html.contains("/img/custom/heroes/cover-"));
        assert!(home_html.contains(".avif 480w"));
        assert!(home_html.contains(".avif 960w"));
    }

    #[tokio::test]
    async fn rejects_traversal_in_out_dir_and_asset_paths() {
        let workspace = build_export_fixture();
        let store = ContentStore::open_from_disk(workspace.path())
            .await
            .expect("open store");
        let graph = store.load();
        let templates =
            Arc::new(TemplateEngine::new(workspace.path().join("templates")).expect("templates"));
        let router = Arc::new(SiteRouter::new());

        // 1. Traversal in out_dir fails closed.
        let bad_out = StaticExporter::new(
            Arc::clone(&graph),
            Arc::clone(&templates),
            Arc::clone(&router),
            Arc::clone(&graph.config),
            workspace.path().join("../escaped_dist"),
        );
        assert!(matches!(
            bad_out.export().await,
            Err(StaticExportError::UnsafeOutputDir { .. })
        ));

        // 2. Exporting directly into workspace root fails closed.
        let same_as_ws = StaticExporter::new(
            Arc::clone(&graph),
            Arc::clone(&templates),
            Arc::clone(&router),
            Arc::clone(&graph.config),
            workspace.path(),
        )
        .with_options(StaticExportOptions::default().with_workspace_root(workspace.path()));
        assert!(matches!(
            same_as_ws.export().await,
            Err(StaticExportError::UnsafeOutputDir { .. })
        ));

        // 3. Traversal inside `/img/thumb/../../.env` fails closed.
        write_file(
            workspace.path(),
            "templates/pages/home.html",
            r#"<!doctype html><html><body><img src="/img/thumb/%2e%2e/%2e%2e/.env" alt="bad"></body></html>"#,
        );
        templates.reload().unwrap();
        let safe_out = TempDir::new().unwrap();
        let bad_asset = StaticExporter::new(
            Arc::clone(&graph),
            templates,
            router,
            Arc::clone(&graph.config),
            safe_out.path().join("dist"),
        )
        .with_image_renderer(Arc::new(MockImageRenderer::new()));
        assert!(matches!(
            bad_asset.export().await,
            Err(StaticExportError::UnsafePath { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_ancestor_escape_before_creating_out_dir() {
        use std::os::unix::fs::symlink;

        let workspace = TempDir::new().expect("workspace");
        let outside = TempDir::new().expect("outside");
        let sentinel = outside.path().join("sentinel.txt");
        fs::write(&sentinel, "do not touch").expect("write sentinel");

        let link_path = workspace.path().join("evil_link");
        symlink(outside.path(), &link_path).expect("create symlink");

        let escaped_target = link_path.join("dist");
        let err = validate_and_prepare_out_dir(&escaped_target, Some(workspace.path()), true)
            .expect_err("symlink ancestor escape must fail closed");
        assert!(matches!(err, StaticExportError::UnsafeOutputDir { .. }));
        assert!(
            !outside.path().join("dist").exists(),
            "must not create directory through symlink escape"
        );
        assert!(
            sentinel.is_file(),
            "must not modify or clean files outside workspace"
        );
    }

    #[test]
    fn custom_url_rewrites_handle_html_entity_encoded_slashes_and_amps() {
        let original = "/img/custom/heroes/studio.png?w=180&fm=webp&q=80&s=abc123";
        let replacement = "/img/custom/heroes/studio-deadbeef01234567.webp";
        let html = r#"
            <img src="&#x2f;img&#x2f;custom&#x2f;heroes&#x2f;studio.png?w=180&amp;fm=webp&amp;q=80&amp;s=abc123">
            <img src="&#47;img&#47;custom&#47;heroes&#47;studio.png?w=180&amp;fm=webp&amp;q=80&amp;s=abc123">
            <img src="/img/custom/heroes/studio.png?w=180&amp;fm=webp&amp;q=80&amp;s=abc123">
            <script type="application/ld+json">{"image":"\/img\/custom\/heroes\/studio.png?w=180\u0026fm=webp\u0026q=80\u0026s=abc123"}</script>
        "#;
        let rewritten =
            apply_custom_url_rewrites(html, &[(original.to_owned(), replacement.to_owned())]);
        assert_eq!(rewritten.matches(replacement).count(), 4, "got: {rewritten}");
        assert!(!rewritten.contains("s=abc123"), "got: {rewritten}");

        // Boundary check: a shorter rewritten URL (`?w=10`) must NOT corrupt a longer unrewritten
        // URL sharing that prefix (`?w=100`), and mixed-case `&#x2F;` is also rewritten.
        let short_orig = "/img/custom/hero.png?w=10";
        let short_rep = "/img/custom/hero-short.webp";
        let mixed = r#"<img src="&#x2F;img&#x2F;custom&#x2F;hero.png?w=10"><img src="https://other.example/img/custom/hero.png?w=100">"#;
        let out = apply_custom_url_rewrites(mixed, &[(short_orig.to_owned(), short_rep.to_owned())]);
        assert!(out.contains(r#"src="/img/custom/hero-short.webp""#), "got: {out}");
        assert!(
            out.contains(r#"src="https://other.example/img/custom/hero.png?w=100""#),
            "longer unrewritten URL was corrupted: {out}"
        );
    }

    #[test]
    fn json_ld_prose_and_trailing_slash_asset_links_do_not_abort_export_discovery() {
        let mut discovered_images = BTreeMap::new();
        let mut discovered_raw_assets = BTreeMap::new();
        let origins = vec![Url::parse("https://example.com").unwrap()];
        let prefixes = vec!["/assets".to_owned()];

        let html = r#"
            <a href="/assets/downloads/">Downloads folder</a>
            <code data-example="/assets/.meta/hero.png.yaml">meta</code>
            <script type="application/ld+json">
            {
              "@context": "https://schema.org",
              "@graph": [{
                "@type": "WebPage",
                "description": "/img/{preset}/{path} resizes images and /assets/ stores files",
                "image": { "@type": "ImageObject", "url": "https://example.com/assets/hero.png" }
              }]
            }
            </script>
        "#;
        let extracted = extract_export_html_refs(html);
        for url in extracted.links.into_iter().chain(extracted.data_urls) {
            classify_and_record_media_url(
                &url,
                "/docs",
                &origins,
                &prefixes,
                &mut discovered_images,
                &mut discovered_raw_assets,
                false,
            )
            .expect("prose description and trailing-slash directory link must not abort export");
        }
        assert!(discovered_raw_assets.contains_key("assets/hero.png"));
        assert_eq!(discovered_raw_assets.len(), 1);
    }
}
