//! In-memory HTML rendering and `html5ever`-based internal link, image, and alt-text checker
//! (`T2.8`).
//!
//! Renders every published route (entries, collection archives, taxonomy archives, and static
//! custom routes) across all configured sites in memory via [`TemplateEngine::render_with_graph`],
//! tokenizes the resulting HTML5 with [`html5ever`], and reports:
//!
//! - Broken internal `<a href="...">` links (`rule: "broken_internal_link"`, `Error`)
//! - Missing or empty local `<img src="...">` assets (`rule: "missing_local_image"`, `Error`)
//! - Missing `alt` attributes on `<img>` tags (`rule: "missing_image_alt"`, `Warning`; `alt=""`
//!   is accepted for decorative images)

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, Utc};
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use minijinja::Value as MiniJinjaValue;
use serde::{Deserialize, Serialize};
use stoke_core::augment::Augmenter;
use stoke_core::config::SiteConfig;
use stoke_core::models::{CollectionConfig, TaxonomyConfig, Term};
use stoke_core::parallel::map_in_parallel;
use stoke_core::store::{ContentGraph, ContentStore, normalize_uri};
use stoke_core::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic, truncate_actual,
};
use url::Url;

use crate::cascade::{CascadeRequest, DataCascade};
use crate::engine::{RenderScope, TemplateEngine};
use crate::lazy_entry::{LazyCascadeContext, LazyEntry};
use crate::lint::{AssetChecker, FilesystemAssetChecker, MemoizedAssetChecker, path_to_posix};
use crate::router::{RouteMatch, SiteRouter, is_entry_visible, normalize_host};
use crate::vite::public_static_file_exists;

// =============================================================================
// Public Report & Option Types
// =============================================================================

/// Unresolved internal `<a href="...">` link discovered during in-memory HTML checking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenLink {
    /// Public route URI where the broken link appeared (e.g. `"/articles/hello"`).
    pub source_uri: String,
    /// Workspace-relative POSIX source file or route identifier.
    pub source_file: String,
    /// Site handle where the link was rendered.
    pub site: String,
    /// Raw `href` attribute value as emitted in HTML.
    pub href: String,
    /// Normalized site-relative URI resolved from `href` against `source_uri`.
    pub resolved_uri: String,
    /// Human-readable reason why the link target failed resolution.
    pub reason: String,
}

/// Broken or missing local `<img src="...">` discovered during in-memory HTML checking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrokenImage {
    /// Public route URI where the broken image appeared.
    pub source_uri: String,
    /// Workspace-relative POSIX source file or route identifier.
    pub source_file: String,
    /// Site handle where the image was rendered.
    pub site: String,
    /// Raw `src` attribute value as emitted in HTML.
    pub src: String,
    /// Extracted asset-relative path checked against [`AssetChecker`], if derivable.
    pub resolved_asset: Option<String>,
    /// Human-readable failure reason.
    pub reason: String,
}

/// `<img>` element completely lacking an `alt` attribute (`alt=""` is considered valid).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MissingAltImage {
    /// Public route URI where the image appeared.
    pub source_uri: String,
    /// Workspace-relative POSIX source file or route identifier.
    pub source_file: String,
    /// Site handle where the image was rendered.
    pub site: String,
    /// Raw `src` attribute value as emitted in HTML (empty string if omitted).
    pub src: String,
}

/// Configuration options controlling [`LinkChecker::check_all_with_options`].
#[derive(Debug, Clone)]
pub struct LinkCheckOptions {
    /// When `true`, renders and resolves draft and future-dated entries (default `false`).
    pub include_drafts: bool,
    /// When `true`, checks local `<img src>` existence and missing `alt` attributes (default `true`).
    pub check_images: bool,
    /// Optional deterministic UTC clock override (`Utc::now()` when `None`).
    pub now: Option<DateTime<Utc>>,
}

impl Default for LinkCheckOptions {
    fn default() -> Self {
        Self {
            include_drafts: false,
            check_images: true,
            now: None,
        }
    }
}

impl LinkCheckOptions {
    /// Sets whether draft and future-dated entries are included in link checks.
    #[must_use]
    pub const fn with_include_drafts(mut self, include_drafts: bool) -> Self {
        self.include_drafts = include_drafts;
        self
    }

    /// Sets whether `<img src>` existence and missing `alt` attributes are checked.
    #[must_use]
    pub const fn with_check_images(mut self, check_images: bool) -> Self {
        self.check_images = check_images;
        self
    }

    /// Overrides the reference UTC clock used for publication visibility checks.
    #[must_use]
    pub const fn with_now(mut self, now: DateTime<Utc>) -> Self {
        self.now = Some(now);
        self
    }

    /// Returns the effective reference timestamp.
    #[must_use]
    pub fn effective_now(&self) -> DateTime<Utc> {
        self.now.unwrap_or_else(Utc::now)
    }
}

/// Structured output returned by [`LinkChecker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkCheckReport {
    /// Number of routes rendered and inspected in memory.
    pub checked_routes: usize,
    /// Number of internal links (and local images when `check_images` is `true`) checked.
    #[serde(default)]
    pub links_checked: usize,
    /// Deterministically sorted list of broken internal links.
    pub broken_links: Vec<BrokenLink>,
    /// Deterministically sorted list of missing or invalid local images.
    pub broken_images: Vec<BrokenImage>,
    /// Deterministically sorted list of `<img>` tags missing an `alt` attribute.
    pub missing_alt_images: Vec<MissingAltImage>,
    /// Structured [`ValidationDiagnostic`] records for every link/image/template finding.
    pub diagnostics: Vec<ValidationDiagnostic>,
}

// =============================================================================
// LinkChecker
// =============================================================================

/// In-memory HTML5 link, local image, and accessibility alt-attribute checker.
pub struct LinkChecker;

impl LinkChecker {
    /// Renders all published routes in `store` via `templates` and verifies internal links,
    /// local images, and `<img>` `alt` attributes using default options (`include_drafts = false`).
    #[must_use]
    pub fn check_all(store: &ContentStore, templates: &TemplateEngine) -> LinkCheckReport {
        Self::check_all_with_options(store, templates, None, None, &LinkCheckOptions::default())
    }

    /// Renders routes in `store` via `templates` using an optional custom [`SiteRouter`],
    /// [`AssetChecker`], and [`LinkCheckOptions`].
    #[must_use]
    pub fn check_all_with_options(
        store: &ContentStore,
        templates: &TemplateEngine,
        router: Option<&SiteRouter>,
        media: Option<&dyn AssetChecker>,
        options: &LinkCheckOptions,
    ) -> LinkCheckReport {
        let graph = store.load();
        Self::check_graph_with_options(store.root(), graph, templates, router, media, options)
    }

    /// Renders routes in an explicit `(root, graph)` snapshot using `templates`.
    #[must_use]
    pub fn check_graph_with_options(
        root: &Path,
        graph: Arc<ContentGraph>,
        templates: &TemplateEngine,
        router: Option<&SiteRouter>,
        media: Option<&dyn AssetChecker>,
        options: &LinkCheckOptions,
    ) -> LinkCheckReport {
        let default_router = SiteRouter::new();
        let active_router = router.unwrap_or(&default_router);
        let local_asset_root = graph
            .config
            .storage
            .active_local_asset_root()
            .unwrap_or(&graph.config.storage.asset_root);
        let default_checker = FilesystemAssetChecker::new(root.join(local_asset_root));
        let raw_checker: &dyn AssetChecker = media.unwrap_or(&default_checker);
        let memoized_checker = MemoizedAssetChecker::new(raw_checker);
        let asset_checker: &dyn AssetChecker = &memoized_checker;
        let public_dir = root.join("public");
        let now = options.effective_now();

        let disk_url_prefixes = collect_local_disk_url_prefixes(&graph);
        let routes = collect_target_routes(&graph, templates, active_router, options, now);

        let public_file_cache: RwLock<HashMap<String, bool>> = RwLock::new(HashMap::new());
        let valid_target_cache: RwLock<HashMap<(String, String, String), bool>> =
            RwLock::new(HashMap::new());

        let cached_public_exists = |uri: &str| -> bool {
            if let Ok(guard) = public_file_cache.read()
                && let Some(&exists) = guard.get(uri)
            {
                return exists;
            }
            let exists = public_static_file_exists(&public_dir, uri);
            if let Ok(mut guard) = public_file_cache.write() {
                guard.insert(uri.to_owned(), exists);
            }
            exists
        };

        struct RouteCheckOutcome {
            checked: usize,
            links_checked: usize,
            broken_links: Vec<BrokenLink>,
            broken_images: Vec<BrokenImage>,
            missing_alt_images: Vec<MissingAltImage>,
            diagnostics: Vec<ValidationDiagnostic>,
        }

        let per_route = map_in_parallel(&routes, |route| {
            let mut outcome = RouteCheckOutcome {
                checked: 0,
                links_checked: 0,
                broken_links: Vec::new(),
                broken_images: Vec::new(),
                missing_alt_images: Vec::new(),
                diagnostics: Vec::new(),
            };

            let route_match = active_router.resolve_request_with_engine_at(
                &graph,
                &route.host,
                &route.uri,
                options.include_drafts,
                now,
                templates,
            );

            if route_match.is_not_found() {
                return outcome;
            }

            let source_file = source_file_for_route_match(&route_match, &route.uri);
            let Some(template) = route_match
                .template_candidates()
                .iter()
                .find(|candidate| templates.has_template(candidate))
            else {
                if matches!(route_match, RouteMatch::Entry { .. }) {
                    outcome.diagnostics.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Template,
                        file: source_file,
                        field_path: None,
                        rule: "missing_template".to_owned(),
                        expected: format!(
                            "One of candidate templates [{}]",
                            route_match.template_candidates().join(", ")
                        ),
                        actual: "no matching template found in templates/".to_owned(),
                        message: format!(
                            "Route '{}' could not be rendered because none of its candidate templates [{}] exist.",
                            route.uri,
                            route_match.template_candidates().join(", ")
                        ),
                        fix_hint: format!(
                            "Create '{}' (or 'templates/default.html') so route '{}' can render.",
                            route_match.template(),
                            route.uri
                        ),
                    });
                }
                return outcome;
            };

            let cascade_req = CascadeRequest::from_uri(&route.host, &route.uri);
            let augmenter = Augmenter::new(&graph);
            let lazy_entry = match &route_match {
                RouteMatch::Entry { site, entry, .. } => Some(Arc::new(LazyEntry::with_site(
                    Arc::clone(&graph),
                    Arc::clone(entry),
                    &site.handle,
                ))),
                _ => None,
            };

            let base_vars = DataCascade::assemble_lazy_minijinja_base_with_options(
                &augmenter,
                &route_match,
                &cascade_req,
                options.include_drafts,
                now,
            );
            let ctx = LazyCascadeContext::new(base_vars, lazy_entry);
            let scope = RenderScope::new(
                Arc::clone(&graph),
                route_match.site().handle.clone(),
                route_match.matched_path().to_owned(),
            )
            .with_include_drafts(options.include_drafts)
            .with_now(now)
            .with_allow_vite_hmr(false);

            outcome.checked = 1;

            let html = match templates.render_with_graph(
                template,
                MiniJinjaValue::from_object(ctx),
                scope,
            ) {
                Ok(rendered) => rendered,
                Err(err) => {
                    let mut diag = err.to_validation_diagnostic();
                    if !source_file.is_empty() && diag.file != source_file {
                        let template_file = diag.file.clone();
                        if !template_file.is_empty() && !diag.message.contains(&template_file) {
                            diag.message = format!(
                                "Error rendering route '{}' with '{}': {}",
                                route.uri, template_file, diag.message
                            );
                        }
                        diag.file = source_file.clone();
                    }
                    outcome.diagnostics.push(diag);
                    return outcome;
                }
            };

            let extracted = extract_html_links_and_images(&html);
            let site_cfg = route_match.site();
            let site_origin_url = Url::parse(site_cfg.url.trim()).ok();

            // Check every `<a href="...">`.
            for raw_href in extracted.links {
                let Some(resolved_uri) =
                    resolve_internal_href(&raw_href, &route.uri, site_origin_url.as_ref())
                else {
                    continue;
                };
                outcome.links_checked += 1;

                let cache_key = (
                    site_cfg.handle.clone(),
                    route.host.clone(),
                    resolved_uri.clone(),
                );
                let target_valid = if let Ok(guard) = valid_target_cache.read()
                    && let Some(&cached) = guard.get(&cache_key)
                {
                    cached
                } else {
                    let valid = is_valid_internal_target(
                        &graph,
                        templates,
                        active_router,
                        asset_checker,
                        &public_dir,
                        site_cfg,
                        &route.host,
                        &resolved_uri,
                        &disk_url_prefixes,
                        options.include_drafts,
                        now,
                    );
                    if let Ok(mut guard) = valid_target_cache.write() {
                        guard.insert(cache_key, valid);
                    }
                    valid
                };

                if !target_valid {
                    let reason = format!(
                        "Resolved path '{resolved_uri}' does not match any published route, built-in feed, or local asset."
                    );
                    outcome.diagnostics.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Link,
                        file: source_file.clone(),
                        field_path: Some(format!(
                            "html.a[href=\"{}\"]",
                            truncate_actual(&raw_href)
                        )),
                        rule: "broken_internal_link".to_owned(),
                        expected: "Existing published route, feed, or local asset".to_owned(),
                        actual: truncate_actual(&resolved_uri),
                        message: format!(
                            "Broken internal link '{raw_href}' (resolved to '{resolved_uri}') on route '{}'.",
                            route.uri
                        ),
                        fix_hint: format!(
                            "Update the link target '{raw_href}' in '{source_file}' (or its template) to a valid published URI."
                        ),
                    });
                    outcome.broken_links.push(BrokenLink {
                        source_uri: route.uri.clone(),
                        source_file: source_file.clone(),
                        site: site_cfg.handle.clone(),
                        href: raw_href,
                        resolved_uri,
                        reason,
                    });
                }
            }

            // Check every `<img ...>` for `alt` presence and local `src` existence.
            if options.check_images {
                for img in extracted.images {
                    outcome.links_checked += 1;
                    let raw_src = img.src.as_deref().unwrap_or("").trim().to_owned();

                    if !img.has_alt {
                        let src_label = if raw_src.is_empty() {
                            "<missing src>".to_owned()
                        } else {
                            raw_src.clone()
                        };
                        outcome.diagnostics.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Warning,
                            category: DiagnosticCategory::Link,
                            file: source_file.clone(),
                            field_path: Some(format!(
                                "html.img[src=\"{}\"].alt",
                                truncate_actual(&src_label)
                            )),
                            rule: "missing_image_alt".to_owned(),
                            expected:
                                "alt attribute on <img> element (use alt=\"\" for decorative images)"
                                    .to_owned(),
                            actual: truncate_actual(&format!("<img src=\"{src_label}\">")),
                            message: format!(
                                "Image '{}' on route '{}' is missing an 'alt' attribute.",
                                truncate_actual(&src_label),
                                route.uri
                            ),
                            fix_hint:
                                "Add a descriptive alt=\"...\" attribute (or alt=\"\" if purely decorative) for accessibility."
                                    .to_owned(),
                        });
                        outcome.missing_alt_images.push(MissingAltImage {
                            source_uri: route.uri.clone(),
                            source_file: source_file.clone(),
                            site: site_cfg.handle.clone(),
                            src: raw_src.clone(),
                        });
                    }

                    if raw_src.is_empty() {
                        let reason =
                            "Image element has an empty or missing 'src' attribute.".to_owned();
                        outcome.diagnostics.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            category: DiagnosticCategory::Link,
                            file: source_file.clone(),
                            field_path: Some("html.img.src".to_owned()),
                            rule: "missing_local_image".to_owned(),
                            expected:
                                "Non-empty image src pointing to an existing asset or external URL"
                                    .to_owned(),
                            actual: "<empty>".to_owned(),
                            message: format!(
                                "Image element on route '{}' has an empty or missing 'src' attribute.",
                                route.uri
                            ),
                            fix_hint: format!(
                                "Set a valid 'src' attribute on the <img> element rendered for '{source_file}'."
                            ),
                        });
                        outcome.broken_images.push(BrokenImage {
                            source_uri: route.uri.clone(),
                            source_file: source_file.clone(),
                            site: site_cfg.handle.clone(),
                            src: raw_src,
                            resolved_asset: None,
                            reason,
                        });
                        continue;
                    }

                    let local_img_src =
                        resolve_internal_img_src(&raw_src, site_origin_url.as_ref());
                    let Some(local_src) = local_img_src else {
                        continue;
                    };

                    let resolved_asset = extract_local_asset_path_from_src(
                        &local_src,
                        &route.uri,
                        &disk_url_prefixes,
                    );

                    let resolved_public_uri =
                        resolve_internal_href(&local_src, &route.uri, site_origin_url.as_ref());
                    let exists = resolved_asset
                        .as_deref()
                        .is_some_and(|rel| asset_checker.asset_exists(rel))
                        || resolved_public_uri
                            .as_deref()
                            .is_some_and(&cached_public_exists);

                    if !exists {
                        let reason = match resolved_asset.as_deref() {
                            Some(rel) => format!("Local image asset '{rel}' does not exist."),
                            None => {
                                format!("Local image src '{raw_src}' is not a valid asset path.")
                            }
                        };
                        outcome.diagnostics.push(ValidationDiagnostic {
                            severity: DiagnosticSeverity::Error,
                            category: DiagnosticCategory::Link,
                            file: source_file.clone(),
                            field_path: Some(format!(
                                "html.img[src=\"{}\"]",
                                truncate_actual(&raw_src)
                            )),
                            rule: "missing_local_image".to_owned(),
                            expected: "Existing local asset file".to_owned(),
                            actual: truncate_actual(
                                resolved_asset.as_deref().unwrap_or(&raw_src),
                            ),
                            message: format!(
                                "Missing local image '{}' on route '{}': {reason}",
                                truncate_actual(&raw_src),
                                route.uri
                            ),
                            fix_hint: format!(
                                "Upload or place the missing image asset for '{}' in the configured asset root, or fix the <img> src.",
                                truncate_actual(&raw_src)
                            ),
                        });
                        outcome.broken_images.push(BrokenImage {
                            source_uri: route.uri.clone(),
                            source_file: source_file.clone(),
                            site: site_cfg.handle.clone(),
                            src: raw_src,
                            resolved_asset,
                            reason,
                        });
                    } else if let Some(avif_diag) = check_avif_transform_url_limit(
                        &local_src,
                        &graph,
                        &source_file,
                        &route.uri,
                        "img",
                    ) {
                        outcome.diagnostics.push(avif_diag);
                    }
                }
            }

            // Check local `<link ...>`, `<script src>`, `<audio src>`, `<video src|poster>`,
            // `<source src|srcset>`, `<track src>`, and `data-*` attributes targeting local assets.
            let mut public_assets = extracted.public_assets;
            for raw_data_url in extracted.data_assets {
                let Some(resolved_uri) =
                    resolve_internal_href(&raw_data_url, &route.uri, site_origin_url.as_ref())
                else {
                    continue;
                };
                let targets_media = resolved_uri.starts_with("/img/")
                    || disk_url_prefixes
                        .iter()
                        .any(|prefix| resolved_uri.starts_with(&format!("{prefix}/")));
                if targets_media {
                    public_assets.push(HtmlPublicAssetTag {
                        tag: "data-*",
                        url: raw_data_url,
                    });
                }
            }

            for asset_ref in public_assets {
                let Some(resolved_uri) =
                    resolve_internal_href(&asset_ref.url, &route.uri, site_origin_url.as_ref())
                else {
                    continue;
                };
                outcome.links_checked += 1;

                let exists = cached_public_exists(&resolved_uri)
                    || extract_asset_path_from_uri(&resolved_uri, &disk_url_prefixes)
                        .is_some_and(|rel| asset_checker.asset_exists(&rel));

                if !exists {
                    let reason = format!(
                        "Static asset '{resolved_uri}' referenced by <{}> does not exist in public/ or configured asset storage.",
                        asset_ref.tag
                    );
                    outcome.diagnostics.push(ValidationDiagnostic {
                        severity: DiagnosticSeverity::Error,
                        category: DiagnosticCategory::Link,
                        file: source_file.clone(),
                        field_path: Some(format!(
                            "html.{}[{}]",
                            asset_ref.tag,
                            truncate_actual(&asset_ref.url)
                        )),
                        rule: "missing_public_asset".to_owned(),
                        expected: "Existing compiled bundle or static file under public/"
                            .to_owned(),
                        actual: truncate_actual(&resolved_uri),
                        message: format!(
                            "Missing static asset '{}' (resolved to '{resolved_uri}') on route '{}'.",
                            truncate_actual(&asset_ref.url),
                            route.uri
                        ),
                        fix_hint: format!(
                            "Run 'npm run build' to compile public/build/ assets or place the file under public/ for '{source_file}'."
                        ),
                    });
                    outcome.broken_links.push(BrokenLink {
                        source_uri: route.uri.clone(),
                        source_file: source_file.clone(),
                        site: site_cfg.handle.clone(),
                        href: asset_ref.url,
                        resolved_uri,
                        reason,
                    });
                } else if let Some(avif_diag) = check_avif_transform_url_limit(
                    &asset_ref.url,
                    &graph,
                    &source_file,
                    &route.uri,
                    asset_ref.tag,
                ) {
                    outcome.diagnostics.push(avif_diag);
                }
            }

            outcome
        });

        let mut checked_routes = 0usize;
        let mut links_checked = 0usize;
        let mut broken_links = Vec::new();
        let mut broken_images = Vec::new();
        let mut missing_alt_images = Vec::new();
        let mut diagnostics = Vec::new();

        for outcome in per_route {
            checked_routes += outcome.checked;
            links_checked += outcome.links_checked;
            broken_links.extend(outcome.broken_links);
            broken_images.extend(outcome.broken_images);
            missing_alt_images.extend(outcome.missing_alt_images);
            diagnostics.extend(outcome.diagnostics);
        }

        broken_links.sort_by(|a, b| {
            a.source_uri
                .cmp(&b.source_uri)
                .then_with(|| a.href.cmp(&b.href))
                .then_with(|| a.resolved_uri.cmp(&b.resolved_uri))
        });
        broken_images.sort_by(|a, b| {
            a.source_uri
                .cmp(&b.source_uri)
                .then_with(|| a.src.cmp(&b.src))
        });
        missing_alt_images.sort_by(|a, b| {
            a.source_uri
                .cmp(&b.source_uri)
                .then_with(|| a.src.cmp(&b.src))
        });
        diagnostics.sort_by(|a, b| {
            a.file
                .cmp(&b.file)
                .then_with(|| a.field_path.cmp(&b.field_path))
                .then_with(|| a.rule.cmp(&b.rule))
                .then_with(|| a.message.cmp(&b.message))
        });

        LinkCheckReport {
            checked_routes,
            links_checked,
            broken_links,
            broken_images,
            missing_alt_images,
            diagnostics,
        }
    }
}

// =============================================================================
// Route Discovery
// =============================================================================

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct TargetRoute {
    site: String,
    host: String,
    uri: String,
}

fn collect_target_routes(
    graph: &ContentGraph,
    templates: &TemplateEngine,
    router: &SiteRouter,
    options: &LinkCheckOptions,
    now: DateTime<Utc>,
) -> Vec<TargetRoute> {
    let mut routes: BTreeSet<TargetRoute> = BTreeSet::new();

    let sites: Vec<SiteConfig> = if graph.config.sites.is_empty() {
        vec![SiteConfig::default()]
    } else {
        graph.config.sites.clone()
    };

    for site in &sites {
        let host = normalize_host(&site.url);

        // 1. Published entries in this site (or visible when `include_drafts == true`).
        for entry in graph.entries_by_id.values() {
            if entry.site != site.handle {
                continue;
            }
            if let Some(col) = graph.collections.get(&entry.collection)
                && !collection_allows_site(col, &site.handle)
            {
                continue;
            }
            if !is_entry_visible(entry, options.include_drafts, now) {
                continue;
            }
            if let Some(local_uri) = entry.uri.as_deref() {
                routes.insert(TargetRoute {
                    site: site.handle.clone(),
                    host: host.clone(),
                    uri: join_site_prefix(&site.url_prefix, local_uri),
                });
            }
        }

        // 2. Collection archives that have a matching template in `templates/`.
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
                options.include_drafts,
                now,
                templates,
            );
            if matches!(matched, RouteMatch::CollectionArchive { .. }) {
                routes.insert(TargetRoute {
                    site: site.handle.clone(),
                    host: host.clone(),
                    uri: full_uri,
                });
            }
        }

        // 3. Taxonomy index & term archives that have a matching template in `templates/`.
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
                    options.include_drafts,
                    now,
                    templates,
                );
                if matches!(matched, RouteMatch::TaxonomyIndex { .. }) {
                    routes.insert(TargetRoute {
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
                    options.include_drafts,
                    now,
                    templates,
                );
                if matches!(matched, RouteMatch::TaxonomyTerm { .. }) {
                    routes.insert(TargetRoute {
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
            routes.insert(TargetRoute {
                site: site.handle.clone(),
                host: host.clone(),
                uri: full_uri,
            });
        }
    }

    routes.into_iter().collect()
}

fn source_file_for_route_match(route_match: &RouteMatch, fallback_uri: &str) -> String {
    match route_match {
        RouteMatch::Entry { entry, .. } => path_to_posix(&entry.source_path),
        RouteMatch::CollectionArchive { collection, .. } => {
            format!("content/collections/{}/collection.yaml", collection.handle)
        }
        RouteMatch::TaxonomyIndex { taxonomy, .. } => {
            format!("content/taxonomies/{}/taxonomy.yaml", taxonomy.handle)
        }
        RouteMatch::TaxonomyTerm { term, .. } => path_to_posix(&term.source_path),
        RouteMatch::Custom { route, .. } => format!("templates/{}", route.template),
        RouteMatch::NotFound { .. } => fallback_uri.to_owned(),
    }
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
// HTML5 Tokenization via `html5ever`
// =============================================================================

#[derive(Debug, Default)]
struct HtmlImageTag {
    src: Option<String>,
    has_alt: bool,
}

#[derive(Debug)]
struct HtmlPublicAssetTag {
    tag: &'static str,
    url: String,
}

#[derive(Debug, Default)]
struct ExtractedHtml {
    links: Vec<String>,
    images: Vec<HtmlImageTag>,
    public_assets: Vec<HtmlPublicAssetTag>,
    data_assets: Vec<String>,
}

struct HtmlLinkSink {
    extracted: RefCell<ExtractedHtml>,
}

impl HtmlLinkSink {
    fn new() -> Self {
        Self {
            extracted: RefCell::new(ExtractedHtml::default()),
        }
    }
}

impl TokenSink for HtmlLinkSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<Self::Handle> {
        // Check `data-*` attributes on every element for `/assets/*` or `/img/*` references.
        if let Token::TagToken(ref tag) = token
            && tag.kind == TagKind::StartTag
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
                        for candidate in crate::static_export::parse_srcset_urls(val) {
                            out.data_assets.push(candidate);
                        }
                    } else if val.starts_with('/')
                        || val.starts_with("http://")
                        || val.starts_with("https://")
                    {
                        out.data_assets.push(val.to_owned());
                    }
                }
            }
        }

        if let Token::TagToken(tag) = token
            && tag.kind == TagKind::StartTag
        {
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
                "img" => {
                    let mut src: Option<String> = None;
                    let mut has_alt = false;
                    let mut srcset_urls: Vec<String> = Vec::new();
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "src" if src.is_none() => {
                                src = Some(attr.value.to_string());
                            }
                            "srcset" => {
                                srcset_urls.extend(crate::static_export::parse_srcset_urls(
                                    &attr.value,
                                ));
                            }
                            "alt" => {
                                has_alt = true;
                            }
                            _ => {}
                        }
                    }
                    let mut out = self.extracted.borrow_mut();
                    out.images.push(HtmlImageTag { src, has_alt });
                    for candidate in srcset_urls {
                        out.public_assets.push(HtmlPublicAssetTag {
                            tag: "img",
                            url: candidate,
                        });
                    }
                }
                "source" => {
                    let mut out = self.extracted.borrow_mut();
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "src" => {
                                let val = attr.value.trim();
                                if !val.is_empty() {
                                    out.public_assets.push(HtmlPublicAssetTag {
                                        tag: "source",
                                        url: val.to_owned(),
                                    });
                                }
                            }
                            "srcset" => {
                                for candidate in crate::static_export::parse_srcset_urls(&attr.value)
                                {
                                    out.public_assets.push(HtmlPublicAssetTag {
                                        tag: "source",
                                        url: candidate,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "audio" | "track" | "embed" => {
                    let tag_name: &'static str = match &*tag.name {
                        "audio" => "audio",
                        "track" => "track",
                        _ => "embed",
                    };
                    let mut out = self.extracted.borrow_mut();
                    for attr in &tag.attrs {
                        if &*attr.name.local == "src" {
                            let val = attr.value.trim();
                            if !val.is_empty() {
                                out.public_assets.push(HtmlPublicAssetTag {
                                    tag: tag_name,
                                    url: val.to_owned(),
                                });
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
                                out.public_assets.push(HtmlPublicAssetTag {
                                    tag: "video",
                                    url: val.to_owned(),
                                });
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
                                out.public_assets.push(HtmlPublicAssetTag {
                                    tag: "object",
                                    url: val.to_owned(),
                                });
                            }
                        }
                    }
                }
                "link" => {
                    let mut is_static_asset = false;
                    let mut href: Option<String> = None;
                    for attr in &tag.attrs {
                        match &*attr.name.local {
                            "rel" => {
                                let lower = attr.value.to_ascii_lowercase();
                                if lower.split_whitespace().any(|tok| {
                                    matches!(
                                        tok,
                                        "stylesheet" | "icon" | "apple-touch-icon" | "modulepreload"
                                    )
                                }) {
                                    is_static_asset = true;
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
                    if is_static_asset && let Some(url) = href {
                        self.extracted
                            .borrow_mut()
                            .public_assets
                            .push(HtmlPublicAssetTag { tag: "link", url });
                    }
                }
                "style" | "xmp" | "iframe" | "noembed" | "noframes" => {
                    return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::Rawtext);
                }
                "textarea" | "title" => {
                    return TokenSinkResult::RawData(html5ever::tokenizer::states::RawKind::Rcdata);
                }
                "script" => {
                    for attr in &tag.attrs {
                        if &*attr.name.local == "src" {
                            let val = attr.value.trim();
                            if !val.is_empty() {
                                self.extracted.borrow_mut().public_assets.push(
                                    HtmlPublicAssetTag {
                                        tag: "script",
                                        url: val.to_owned(),
                                    },
                                );
                            }
                            break;
                        }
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

fn check_avif_transform_url_limit(
    raw_url: &str,
    graph: &ContentGraph,
    source_file: &str,
    route_uri: &str,
    tag: &str,
) -> Option<ValidationDiagnostic> {
    let media = &graph.config.media;
    let trimmed = raw_url.trim();
    // Anchor `/img/` at the parsed path start (never matching mid-path `/assets/img/...`).
    let path_and_query: String = if trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("//")
    {
        let parsed = if trimmed.starts_with("//") {
            Url::parse(&format!("https:{trimmed}")).ok()?
        } else {
            Url::parse(trimmed).ok()?
        };
        match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_owned(),
        }
    } else {
        trimmed.to_owned()
    };
    if !path_and_query.starts_with("/img/") {
        return None;
    }
    let (raw_path, raw_query) = match path_and_query.split_once('?') {
        Some((p, q)) => (p, Some(q.split_once('#').map_or(q, |(before, _)| before))),
        None => (
            path_and_query
                .split_once('#')
                .map_or(path_and_query.as_str(), |(p, _)| p),
            None,
        ),
    };
    let rest = raw_path.strip_prefix("/img/")?;
    let (preset_or_custom, raw_asset_rel) = rest.split_once('/')?;
    let asset_rel = percent_decode_utf8(raw_asset_rel)?;
    let max_pixels = media
        .max_avif_pixels
        .clamp(1, stoke_core::config::HARD_MAX_AVIF_PIXELS);

    let (w_opt, h_opt, fit_opt) = if preset_or_custom == "custom" {
        let query = raw_query?;
        let mut fm: Option<&str> = None;
        let mut w: Option<u32> = None;
        let mut h: Option<u32> = None;
        let mut fit: Option<&str> = None;
        for pair in query.split('&') {
            if let Some((k, v)) = pair.split_once('=') {
                match k {
                    "fm" => fm = Some(v),
                    "w" => w = v.parse::<u32>().ok().filter(|&v| v > 0),
                    "h" => h = v.parse::<u32>().ok().filter(|&v| v > 0),
                    "fit" => fit = Some(v),
                    _ => {}
                }
            }
        }
        if !fm.is_some_and(|f| f.eq_ignore_ascii_case("avif")) {
            return None;
        }
        (w, h, fit)
    } else {
        let preset = media.presets.get(preset_or_custom)?;
        if !preset
            .format
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case("avif"))
        {
            return None;
        }
        let fit_str = match preset.fit {
            stoke_core::config::MediaFit::Cover => "cover",
            stoke_core::config::MediaFit::Contain => "contain",
            stoke_core::config::MediaFit::Crop => "crop",
            stoke_core::config::MediaFit::Inside => "inside",
        };
        (
            preset.width.filter(|&v| v > 0),
            preset.height.filter(|&v| v > 0),
            Some(fit_str),
        )
    };

    let sidecar_dims = {
        let asset_ref = Augmenter::new(graph)
            .resolve_asset(&graph.config.storage.default_disk, &asset_rel);
        match (asset_ref.width, asset_ref.height) {
            (Some(sw), Some(sh)) if sw > 0 && sh > 0 => Some((sw, sh)),
            _ => None,
        }
    };

    let (w, h) =
        crate::filters::estimate_avif_output_dims(w_opt, h_opt, fit_opt, sidecar_dims, None)?;

    let area = u64::from(w).saturating_mul(u64::from(h));
    if area <= max_pixels {
        return None;
    }

    Some(ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Link,
        file: source_file.to_owned(),
        field_path: Some(format!("html.{tag}[{}]", truncate_actual(raw_url))),
        rule: "avif_dimensions_exceeded".to_owned(),
        expected: format!("AVIF output area <= {max_pixels} pixels (media.max_avif_pixels)"),
        actual: format!("{w}x{h} ({area} pixels)"),
        message: format!(
            "AVIF image transform '{}' on route '{route_uri}' requests {w}x{h} ({area} pixels), exceeding media.max_avif_pixels ({max_pixels}).",
            truncate_actual(raw_url),
        ),
        fix_hint: format!(
            "Use WebP for dimensions above {max_pixels} pixels, omit oversized widths from AVIF, or raise `media.max_avif_pixels` in config/stoke.yaml."
        ),
    })
}

fn extract_html_links_and_images(html: &str) -> ExtractedHtml {
    let sink = HtmlLinkSink::new();
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let buffer = BufferQueue::default();
    buffer.push_back(StrTendril::from(html));
    let _ = tokenizer.feed(&buffer);
    tokenizer.end();
    tokenizer.sink.extracted.into_inner()
}

// =============================================================================
// URL & Asset Target Resolution
// =============================================================================

/// Resolves an HTML `<a href="...">` value into a normalized internal URI, or returns `None`
/// when `href` is empty, fragment-only, non-HTTP scheme, or external to `site_origin`.
fn resolve_internal_href(
    raw_href: &str,
    current_uri: &str,
    site_origin: Option<&Url>,
) -> Option<String> {
    let trimmed = raw_href.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    for skip_scheme in [
        "mailto:",
        "tel:",
        "javascript:",
        "data:",
        "sms:",
        "blob:",
        "about:",
    ] {
        if lower.starts_with(skip_scheme) {
            return None;
        }
    }

    // Protocol-relative `//host/path` or absolute `http://` / `https://`.
    if trimmed.starts_with("//") || lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed = if trimmed.starts_with("//") {
            let scheme = site_origin.map_or("https", Url::scheme);
            Url::parse(&format!("{scheme}:{trimmed}")).ok()?
        } else {
            Url::parse(trimmed).ok()?
        };

        let site_url = site_origin?;
        if same_origin(&parsed, site_url) {
            return Some(normalize_uri(parsed.path()));
        }
        return None;
    }

    // Skip any other URI scheme (e.g. `ftp:`, `vscode:`, `urn:`) appearing before `/`, `?`, `#`.
    if has_uri_scheme(trimmed) {
        return None;
    }

    // Resolve site-relative or page-relative hrefs cleanly via RFC 3986 URL joining.
    let base_uri = normalize_uri(current_uri);
    let base = Url::parse(&format!("http://stoke.internal{base_uri}")).ok()?;
    let joined = base.join(trimmed).ok()?;
    Some(normalize_uri(joined.path()))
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

#[allow(clippy::too_many_arguments)]
fn is_valid_internal_target(
    graph: &ContentGraph,
    templates: &TemplateEngine,
    router: &SiteRouter,
    asset_checker: &dyn AssetChecker,
    public_dir: &Path,
    site: &SiteConfig,
    host: &str,
    resolved_uri: &str,
    disk_url_prefixes: &[String],
    include_drafts: bool,
    now: DateTime<Utc>,
) -> bool {
    // 1. Dynamic CMS route match (entries, collection archives with templates, taxonomy archives
    //    with templates, and custom routes).
    if !router
        .resolve_request_with_engine_at(
            graph,
            host,
            resolved_uri,
            include_drafts,
            now,
            templates,
        )
        .is_not_found()
    {
        return true;
    }

    // 2. Built-in public SEO/feed routes (`/sitemap.xml`, `/robots.txt`, `/rss/{col}.xml`, `/{prefix}/rss/{col}.xml`).
    if is_builtin_public_route(graph, site, resolved_uri) {
        return true;
    }

    // 3. Local image transform or asset URL (`/img/{preset}/{*path}`, `/assets/{*path}`, etc.).
    if let Some(asset_rel) = extract_asset_path_from_uri(resolved_uri, disk_url_prefixes)
        && asset_checker.asset_exists(&asset_rel)
    {
        return true;
    }

    // 4. Static files under `public/` (e.g., `/favicon.svg`, `/build/assets/*`, `/fonts/*`).
    public_static_file_exists(public_dir, resolved_uri)
}

fn is_builtin_public_route(graph: &ContentGraph, site: &SiteConfig, resolved_uri: &str) -> bool {
    if resolved_uri == "/sitemap.xml" || resolved_uri == "/robots.txt" {
        return true;
    }

    // `/rss/{collection}.xml`
    if let Some(rest) = resolved_uri.strip_prefix("/rss/") {
        return is_valid_rss_collection_file(graph, &site.handle, rest);
    }

    // `/{site_prefix}/rss/{collection}.xml` across any configured site prefix.
    for configured_site in &graph.config.sites {
        let prefix = normalize_uri(&configured_site.url_prefix);
        if prefix == "/" {
            continue;
        }
        let rss_prefix = format!("{prefix}/rss/");
        if let Some(rest) = resolved_uri.strip_prefix(&rss_prefix) {
            return is_valid_rss_collection_file(graph, &configured_site.handle, rest);
        }
    }

    false
}

fn is_valid_rss_collection_file(
    graph: &ContentGraph,
    site_handle: &str,
    collection_xml: &str,
) -> bool {
    let Some(handle) = collection_xml.strip_suffix(".xml") else {
        return false;
    };
    if handle.is_empty() || handle.contains('/') {
        return false;
    }
    graph
        .collections
        .get(handle)
        .is_some_and(|col| col.dated && collection_allows_site(col, site_handle))
}

fn resolve_internal_img_src(src: &str, site_origin: Option<&Url>) -> Option<String> {
    let trimmed = src.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("data:") || lower.starts_with("blob:") {
        return None;
    }

    if trimmed.starts_with("//") || lower.starts_with("http://") || lower.starts_with("https://") {
        let parsed = if trimmed.starts_with("//") {
            let scheme = site_origin.map_or("https", Url::scheme);
            Url::parse(&format!("{scheme}:{trimmed}")).ok()?
        } else {
            Url::parse(trimmed).ok()?
        };
        let site_url = site_origin?;
        if same_origin(&parsed, site_url) {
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

    Some(trimmed.to_owned())
}

fn collect_local_disk_url_prefixes(graph: &ContentGraph) -> Vec<String> {
    graph
        .config
        .storage
        .active_local_public_url_prefix()
        .into_iter()
        .collect()
}

/// Extracts an asset-relative path from an `/img/...` or configured disk URL prefix URI.
fn extract_asset_path_from_uri(uri_path: &str, disk_url_prefixes: &[String]) -> Option<String> {
    let without_query = strip_query_and_fragment(uri_path);
    let normalized = normalize_uri(without_query);

    // `/img/{preset}/{*path}` or `/img/custom/{*path}`
    if let Some(rest) = normalized.strip_prefix("/img/") {
        let (preset, asset_part) = rest.split_once('/')?;
        if preset.is_empty() || asset_part.is_empty() {
            return None;
        }
        return percent_decode_utf8(asset_part);
    }

    // Configured asset disk URL prefixes (e.g. `/assets/{*path}`, `/media/{*path}`).
    for prefix in disk_url_prefixes {
        let with_slash = format!("{prefix}/");
        if let Some(asset_part) = normalized.strip_prefix(&with_slash)
            && !asset_part.is_empty()
        {
            return percent_decode_utf8(asset_part);
        }
    }

    None
}

/// Extracts an asset-relative path from a local `<img src="...">` attribute value.
fn extract_local_asset_path_from_src(
    raw_src: &str,
    current_uri: &str,
    disk_url_prefixes: &[String],
) -> Option<String> {
    let without_query = strip_query_and_fragment(raw_src).trim();
    if without_query.is_empty() {
        return None;
    }

    if without_query.starts_with('/') {
        if let Some(mapped) = extract_asset_path_from_uri(without_query, disk_url_prefixes) {
            return Some(mapped);
        }
        let trimmed = without_query.trim_start_matches('/');
        if trimmed.is_empty() {
            return None;
        }
        return percent_decode_utf8(trimmed);
    }

    // Relative local image path (e.g. `hero.jpg` or `images/hero.jpg`).
    // First try treating it directly as an asset-relative path, or resolve against current URI.
    if !without_query.contains("..") {
        return percent_decode_utf8(without_query);
    }

    let base_uri = normalize_uri(current_uri);
    let base = Url::parse(&format!("http://stoke.internal{base_uri}")).ok()?;
    let joined = base.join(without_query).ok()?;
    let joined_path = joined.path();
    if let Some(mapped) = extract_asset_path_from_uri(joined_path, disk_url_prefixes) {
        return Some(mapped);
    }
    let trimmed = joined_path.trim_start_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    percent_decode_utf8(trimmed)
}

fn strip_query_and_fragment(raw: &str) -> &str {
    let without_frag = raw.split_once('#').map_or(raw, |(before, _)| before);
    without_frag
        .split_once('?')
        .map_or(without_frag, |(before, _)| before)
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
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8(out).ok()
}

const fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// =============================================================================
// Unit Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    fn build_links_fixture(article_template: &str) -> TempDir {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: Stoke Links Test
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
"#,
        );

        write_file(
            root,
            "content/collections/pages/collection.yaml",
            r#"
title: Pages
route: /{slug}
template: pages/show.html
"#,
        );

        write_file(
            root,
            "content/collections/articles/collection.yaml",
            r#"
title: Articles
route: /articles/{slug}
template: articles/show.html
dated: true
"#,
        );

        write_file(
            root,
            "content/collections/pages/about.md",
            r#"---
id: page_about
slug: about
status: published
title: About
---

About page.
"#,
        );

        write_file(
            root,
            "content/collections/articles/2026-12-01.hello.md",
            r#"---
id: art_hello
slug: hello
status: published
title: Hello World
---

Hello article body.
"#,
        );

        write_file(
            root,
            "content/collections/articles/2026-12-02.draft-post.md",
            r#"---
id: art_draft
slug: draft-post
status: draft
title: Secret Draft
---

Not yet published.
"#,
        );

        write_file(
            root,
            "storage/app/public/assets/hero.jpg",
            "fake-jpeg-bytes",
        );
        write_file(
            root,
            "storage/app/public/assets/team photo.png",
            "fake-png-bytes",
        );

        write_file(
            root,
            "templates/pages/show.html",
            "<!doctype html><html><body><h1>{{ title }}</h1><a href=\"/articles/hello\">Articles</a></body></html>",
        );
        write_file(root, "templates/articles/show.html", article_template);

        dir
    }

    #[tokio::test]
    async fn clean_links_images_and_builtin_routes_pass() {
        let dir = build_links_fixture(
            r##"<!doctype html>
<html>
<body>
  <a href="/about">About</a>
  <a href="/about?ref=nav#top">About with query</a>
  <a href="https://example.com/about">Same-origin absolute</a>
  <a href="https://external.org/anything">External link</a>
  <a href="#section-1">Fragment</a>
  <a href="mailto:hello@example.com">Email</a>
  <a href="tel:+1234567890">Phone</a>
  <a href="javascript:void(0)">JS</a>
  <a href="/sitemap.xml">Sitemap</a>
  <a href="/robots.txt">Robots</a>
  <a href="/rss/articles.xml">RSS</a>
  <a href="/assets/hero.jpg">Direct Asset</a>
  <img src="/img/hero/hero.jpg" alt="Hero photo">
  <img src="/img/custom/team%20photo.png?w=600&sig=abc" alt="">
  <img src="/assets/hero.jpg" alt="Asset direct">
  <img src="https://cdn.external.org/banner.webp" alt="External CDN">
  <img src="data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///ywAAAAAAQABAAACAUwAOw==" alt="">
</body>
</html>"##,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = LinkChecker::check_all(&store, &templates);
        assert_eq!(report.checked_routes, 2); // `/about` and `/articles/hello` (draft skipped)
        assert!(
            report.broken_links.is_empty(),
            "unexpected broken links: {:#?}",
            report.broken_links
        );
        assert!(
            report.broken_images.is_empty(),
            "unexpected broken images: {:#?}",
            report.broken_images
        );
        assert!(
            report.missing_alt_images.is_empty(),
            "unexpected missing alt images: {:#?}",
            report.missing_alt_images
        );
        assert!(
            report.diagnostics.is_empty(),
            "unexpected diagnostics: {:#?}",
            report.diagnostics
        );
    }

    #[tokio::test]
    async fn detects_broken_internal_links_same_origin_and_draft_targets() {
        let dir = build_links_fixture(
            r#"<!doctype html>
<html>
<body>
  <a href="/does-not-exist">Missing path</a>
  <a href="https://example.com/missing-same-origin">Same-origin broken</a>
  <a href="/articles/draft-post">Link to unpublished draft</a>
  <a href="../missing-relative">Relative broken</a>
  <a href="/rss/pages.xml">Undated collection RSS</a>
</body>
</html>"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = LinkChecker::check_all(&store, &templates);
        assert_eq!(report.broken_links.len(), 5, "got: {:#?}", report.broken_links);

        let broken_targets: Vec<&str> = report
            .broken_links
            .iter()
            .map(|b| b.resolved_uri.as_str())
            .collect();
        assert!(broken_targets.contains(&"/does-not-exist"));
        assert!(broken_targets.contains(&"/missing-same-origin"));
        assert!(broken_targets.contains(&"/articles/draft-post"));
        assert!(broken_targets.contains(&"/missing-relative"));
        assert!(broken_targets.contains(&"/rss/pages.xml"));

        assert!(
            report
                .diagnostics
                .iter()
                .all(|d| d.severity == DiagnosticSeverity::Error
                    && d.category == DiagnosticCategory::Link
                    && d.rule == "broken_internal_link")
        );
    }

    #[tokio::test]
    async fn detects_broken_local_images_and_missing_alt_attributes() {
        let dir = build_links_fixture(
            r#"<!doctype html>
<html>
<body>
  <img src="/img/hero/missing.jpg" alt="Missing preset image">
  <img src="/img/custom/nope.png?w=400" alt="Missing custom image">
  <img src="/assets/not-there.webp" alt="Missing direct asset">
  <img src="" alt="Empty src">
  <img src="/img/hero/hero.jpg">
  <img src="/img/hero/hero.jpg" alt="">
</body>
</html>"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = LinkChecker::check_all(&store, &templates);
        assert_eq!(report.broken_images.len(), 4, "got: {:#?}", report.broken_images);
        assert_eq!(
            report.missing_alt_images.len(),
            1,
            "only the <img> without an alt attribute should warn (alt=\"\" is valid): {:#?}",
            report.missing_alt_images
        );
        assert_eq!(report.missing_alt_images[0].src, "/img/hero/hero.jpg");

        let missing_img_diags = report
            .diagnostics
            .iter()
            .filter(|d| d.rule == "missing_local_image" && d.severity == DiagnosticSeverity::Error)
            .count();
        let missing_alt_diags = report
            .diagnostics
            .iter()
            .filter(|d| d.rule == "missing_image_alt" && d.severity == DiagnosticSeverity::Warning)
            .count();
        assert_eq!(missing_img_diags, 4);
        assert_eq!(missing_alt_diags, 1);
    }

    #[tokio::test]
    async fn checks_collection_archives_when_template_exists() {
        let dir = build_links_fixture(
            r#"<!doctype html><html><body><a href="/articles">Archive</a></body></html>"#,
        );
        write_file(
            dir.path(),
            "templates/articles/index.html",
            r#"<!doctype html><html><body><a href="/articles/broken-on-archive">Bad</a></body></html>"#,
        );

        let store = ContentStore::open_from_disk(dir.path())
            .await
            .expect("open store");
        let templates = TemplateEngine::new(dir.path().join("templates")).expect("templates");

        let report = LinkChecker::check_all(&store, &templates);
        assert_eq!(report.checked_routes, 3); // `/about`, `/articles`, `/articles/hello`
        assert_eq!(report.broken_links.len(), 1);
        assert_eq!(report.broken_links[0].source_uri, "/articles");
        assert_eq!(
            report.broken_links[0].resolved_uri,
            "/articles/broken-on-archive"
        );
    }

    #[tokio::test]
    async fn checks_taxonomy_archives_multisite_prefixes_and_render_errors() {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: MultiSite Links
sites:
  - handle: en
    name: English
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
  - handle: fr
    name: French
    locale: fr
    url_prefix: /fr
    url: https://example.com
    default: false
"#,
        );
        write_file(
            root,
            "content/collections/articles/collection.yaml",
            "title: Articles\nroute: /articles/{slug}\ntemplate: articles/show.html\ndated: true\n",
        );
        write_file(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            root,
            "content/taxonomies/tags/rust.yaml",
            "title: Rust\n",
        );
        write_file(
            root,
            "content/collections/articles/en/2026-12-01.hello.md",
            "---\nid: art_en\nslug: hello\nstatus: published\ntitle: Hello\n---\n\nHi.\n",
        );
        write_file(
            root,
            "content/collections/articles/fr/2026-12-01.bonjour.md",
            "---\nid: art_fr\nslug: bonjour\nstatus: published\ntitle: Bonjour\n---\n\nSalut.\n",
        );
        write_file(
            root,
            "templates/articles/show.html",
            r#"<!doctype html><html><body><a href="/fr/rss/articles.xml">FR RSS</a><a href="/tags/rust">Rust Tag</a></body></html>"#,
        );
        write_file(
            root,
            "templates/tags/show.html",
            r#"<!doctype html><html><body><a href="/articles/hello">OK</a><a href="/tags/missing">Broken</a></body></html>"#,
        );

        let store = ContentStore::open_from_disk(root).await.expect("open store");
        let templates = TemplateEngine::new(root.join("templates")).expect("templates");

        let report = LinkChecker::check_all(&store, &templates);
        // `/articles/hello`, `/fr/articles/bonjour`, `/tags/rust`
        assert_eq!(report.checked_routes, 3);
        assert_eq!(report.broken_links.len(), 1);
        assert_eq!(report.broken_links[0].source_uri, "/tags/rust");
        assert_eq!(report.broken_links[0].resolved_uri, "/tags/missing");

        // Now break template rendering at runtime and ensure a Template diagnostic is emitted.
        write_file(
            root,
            "templates/articles/show.html",
            "{{ title | nonexistent_filter }}",
        );
        templates.reload().expect("reload templates");
        let err_report = LinkChecker::check_all(&store, &templates);
        let template_diags: Vec<_> = err_report
            .diagnostics
            .iter()
            .filter(|d| {
                d.category == DiagnosticCategory::Template && d.severity == DiagnosticSeverity::Error
            })
            .collect();
        assert!(
            !template_diags.is_empty(),
            "expected template render error diagnostic: {:#?}",
            err_report.diagnostics
        );
        assert!(
            template_diags.iter().all(|d| {
                d.file.starts_with("content/collections/articles/")
                    && d.message.contains("templates/articles/show.html")
            }),
            "expected route render diagnostics to attribute source_file while keeping template path in message: {template_diags:#?}"
        );
    }

    #[test]
    fn html5_tokenizer_ignores_fake_tags_inside_rawtext_and_checks_same_origin_images() {
        let html = r#"<!doctype html>
<html>
<head>
  <title><a href="/not-a-link">Title</a></title>
  <style>.x::after { content: "<a href='/fake-css'><img src='/fake.png'>"; }</style>
  <script>const s = '<a href="/fake-js"><img src="/fake-js.png">';</script>
</head>
<body>
  <textarea><a href="/fake-ta"><img src="/fake-ta.png"></textarea>
  <a href="/real">Real</a>
  <img src="https://example.com/img/hero/missing.jpg" alt="Hero">
  <img src="https://cdn.other.com/external.jpg" alt="External">
</body>
</html>"#;
        let extracted = extract_html_links_and_images(html);
        assert_eq!(extracted.links, vec!["/real".to_owned()]);
        assert_eq!(extracted.images.len(), 2);

        let origin = Url::parse("https://example.com").unwrap();
        assert_eq!(
            resolve_internal_img_src("https://example.com/img/hero/missing.jpg", Some(&origin)),
            Some("/img/hero/missing.jpg".to_owned())
        );
        assert_eq!(
            resolve_internal_img_src("https://cdn.other.com/external.jpg", Some(&origin)),
            None
        );
    }

    #[test]
    fn img_with_style_or_title_attributes_does_not_swallow_following_links_or_images() {
        let html = r#"<!doctype html>
<html>
<head>
  <link rel="stylesheet" href="/build/assets/site.css">
  <script type="module" src="/build/assets/site.js"></script>
</head>
<body>
  <img src="/img/hero/cover.jpg" alt="Cover" style="aspect-ratio: 16/9" title="Hero Cover">
  <a href="/broken-after-styled-img">Broken Link</a>
  <img src="/favicon.svg" title="No Alt Icon">
</body>
</html>"#;

        let extracted = extract_html_links_and_images(html);
        assert_eq!(extracted.links, vec!["/broken-after-styled-img".to_owned()]);
        assert_eq!(extracted.images.len(), 2);
        assert_eq!(
            extracted.images[0].src.as_deref(),
            Some("/img/hero/cover.jpg")
        );
        assert!(extracted.images[0].has_alt);
        assert_eq!(extracted.images[1].src.as_deref(), Some("/favicon.svg"));
        assert!(!extracted.images[1].has_alt);
        assert_eq!(extracted.public_assets.len(), 2);
    }

    #[tokio::test]
    async fn reports_links_to_templateless_collection_and_taxonomy_archives_as_broken() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path();

        write_file(
            root,
            "config/stoke.yaml",
            "sites:\n  - handle: default\n    name: Docs\n    locale: en\n    url_prefix: /\n    url: https://example.com\n    default: true\n",
        );
        write_file(
            root,
            "content/collections/pages/collection.yaml",
            "title: Pages\nroute: /\ntemplate: pages/home.html\n",
        );
        write_file(
            root,
            "content/collections/pages/home.md",
            "---\nid: page_home\nslug: home\nstatus: published\ntitle: Home\n---\n",
        );
        // `docs` has `route: /docs/{slug}` and `docs/show.html`, but NO `docs/index.html` and NO `default.html`.
        write_file(
            root,
            "content/collections/docs/collection.yaml",
            "title: Docs\nroute: /docs/{slug}\ntemplate: docs/show.html\n",
        );
        write_file(
            root,
            "content/collections/docs/intro.md",
            "---\nid: doc_intro\nslug: intro\nstatus: published\ntitle: Intro\n---\n",
        );
        // `tags` taxonomy has a term `rust`, but NO taxonomy templates and NO `default.html`.
        write_file(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            "title: Tags\nroute: /tags/{slug}\n",
        );
        write_file(
            root,
            "content/taxonomies/tags/rust.yaml",
            "id: term_rust\nslug: rust\ntitle: Rust\n",
        );

        write_file(
            root,
            "templates/pages/home.html",
            r#"<!doctype html><html><body>
<a href="/docs/intro">Valid Doc Entry</a>
<a href="/docs/">Templateless Docs Archive</a>
<a href="/tags">Templateless Taxonomy Index</a>
<a href="/tags/rust">Templateless Taxonomy Term</a>
</body></html>"#,
        );
        write_file(
            root,
            "templates/docs/show.html",
            "<!doctype html><html><body><h1>{{ title }}</h1></body></html>",
        );

        let store = ContentStore::open_from_disk(root).await.expect("open store");
        let templates = TemplateEngine::new(root.join("templates")).expect("templates");
        let report = LinkChecker::check_all(&store, &templates);

        let broken_targets: Vec<&str> = report
            .broken_links
            .iter()
            .map(|b| b.resolved_uri.as_str())
            .collect();
        assert_eq!(
            broken_targets,
            vec!["/docs", "/tags", "/tags/rust"],
            "links to templateless collection/taxonomy routes must be reported as broken: {:#?}",
            report.broken_links
        );
    }
}
