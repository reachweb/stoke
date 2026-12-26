//! Read-only MCP verification tools (`T3.4`, scope `mcp:read`).
//!
//! - `validate_project` — wired to `ProjectValidator` + `LinkChecker`
//! - `render_route_preview` — in-memory Data Cascade + MiniJinja preview with `html5ever` meta extraction
//! - `check_broken_links` — wired to `LinkChecker::check_all_with_options`

use std::cell::RefCell;
use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use indexmap::IndexMap;
use minijinja::Value as MiniJinjaValue;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::service::RequestContext;
use rmcp::{RoleServer, tool, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::augment::Augmenter;
use stoke_core::store::ContentStore;
use stoke_core::validation::{DiagnosticCategory, ValidationDiagnostic};
use stoke_templates::{
    CascadeRequest, DataCascade, LazyCascadeContext, LazyEntry, LinkCheckOptions, LinkChecker,
    ProjectValidator, RenderScope, RouteMatch, SiteRouter, TemplateEngine, ValidationReport,
};
use url::Url;

use crate::auth::McpScope;
use crate::error::{McpErrorDetail, McpToolError};
use crate::server::StokeMcpServer;
use crate::tools::{ToolOutcome, resolve_site_handle};

/// Default maximum HTML bytes returned by `render_route_preview`.
const DEFAULT_MAX_HTML_BYTES: usize = 16_384;
/// Hard ceiling for `max_html_bytes` to prevent giant MCP tool responses.
const HARD_MAX_HTML_BYTES: usize = 1_048_576;

// =============================================================================
// Tool Parameter Types
// =============================================================================

/// Validation scope accepted by `validate_project`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ValidateProjectScope {
    #[default]
    All,
    Blueprints,
    Content,
    Templates,
    Links,
}

/// Input parameters for `validate_project`.
#[derive(Debug, Default, Clone, Deserialize, JsonSchema)]
pub struct ValidateProjectParams {
    /// Scope of validation checks to execute (default: `"all"`).
    #[serde(default)]
    pub scope: ValidateProjectScope,
}

/// Input parameters for `render_route_preview`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct RenderRoutePreviewParams {
    /// Public site path to render (e.g. `"/articles/hello-stoke"` or `"/"`).
    pub uri: String,
    /// Optional site handle (defaults to configured default site).
    #[serde(default)]
    pub site: Option<String>,
    /// Whether draft and future-dated entries are visible during preview (default: `true`).
    #[serde(default = "default_true")]
    pub include_drafts: bool,
    /// Maximum HTML byte length returned before truncation (default: `16384`).
    #[serde(default)]
    pub max_html_bytes: Option<usize>,
}

/// Input parameters for `check_broken_links`.
#[derive(Debug, Clone, Deserialize, JsonSchema)]
pub struct CheckBrokenLinksParams {
    /// Whether to include draft and future-dated routes in link checking (default: `false`).
    #[serde(default)]
    pub include_drafts: bool,
    /// Whether to validate local `<img src>` existence and missing `alt` attributes (default: `true`).
    #[serde(default = "default_true")]
    pub check_images: bool,
}

impl Default for CheckBrokenLinksParams {
    fn default() -> Self {
        Self {
            include_drafts: false,
            check_images: true,
        }
    }
}

const fn default_true() -> bool {
    true
}

// =============================================================================
// Shared Validation Report Builder (reused by T3.5 `stoke://validation/report`)
// =============================================================================

/// Runs Stoke's project validation suite for `scope` and returns the canonical JSON payload.
#[must_use]
pub(crate) fn build_validation_report_json(
    store: &ContentStore,
    templates: &TemplateEngine,
    scope: ValidateProjectScope,
) -> Value {
    let diagnostics: Vec<ValidationDiagnostic> = match scope {
        ValidateProjectScope::All => {
            let mut all = ProjectValidator::validate_all(store, templates, None).diagnostics;
            let links = LinkChecker::check_all(store, templates);
            all.extend(links.diagnostics);
            all
        }
        ValidateProjectScope::Blueprints => {
            let report = ProjectValidator::validate_all(store, templates, None);
            report
                .diagnostics
                .into_iter()
                .filter(|d| {
                    d.category == DiagnosticCategory::Schema
                        || d.file.starts_with("blueprints/")
                        || d.file.starts_with("fieldsets/")
                        || d.file.starts_with("blocks/")
                        || d.file == "config/stoke.yaml"
                })
                .collect()
        }
        ValidateProjectScope::Content => {
            let report = ProjectValidator::validate_all(store, templates, None);
            report
                .diagnostics
                .into_iter()
                .filter(|d| {
                    matches!(
                        d.category,
                        DiagnosticCategory::Validation | DiagnosticCategory::Reference
                    ) || d.file.starts_with("content/")
                })
                .collect()
        }
        ValidateProjectScope::Templates => {
            let report = ProjectValidator::validate_all(store, templates, None);
            report
                .diagnostics
                .into_iter()
                .filter(|d| d.category == DiagnosticCategory::Template)
                .collect()
        }
        ValidateProjectScope::Links => LinkChecker::check_all(store, templates).diagnostics,
    };

    let unified = ValidationReport::from_diagnostics(diagnostics, false);
    let diag_json: Vec<Value> = unified
        .diagnostics
        .into_iter()
        .map(|d| {
            json!({
                "severity": d.severity,
                "category": d.category,
                "file": d.file,
                "field_path": d.field_path,
                "rule": d.rule,
                "message": d.message,
                "fix_hint": d.fix_hint,
            })
        })
        .collect();

    json!({
        "valid": unified.valid,
        "error_count": unified.error_count,
        "warning_count": unified.warning_count,
        "diagnostics": diag_json,
    })
}

// =============================================================================
// Tool Router Implementation
// =============================================================================

#[tool_router(router = verification_router, vis = "pub(crate)")]
impl StokeMcpServer {
    #[tool(
        name = "validate_project",
        description = "Run Stoke static and runtime integrity validation across YAML syntax, Blueprints, content entries, references, templates, and links.",
        annotations(
            title = "Validate Project",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn validate_project(
        &self,
        Parameters(params): Parameters<ValidateProjectParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "validate_project",
            McpScope::Read,
            move |_| async move {
                let store = Arc::clone(self.content_store());
                let templates = Arc::clone(self.templates());
                let scope = params.scope;
                let graph_gen = store.load().generation;
                let tpl_epoch = self.template_epoch();

                let payload = tokio::task::spawn_blocking(move || {
                    build_validation_report_json(&store, &templates, scope)
                })
                .await
                .map_err(|err| {
                    McpToolError::internal_error(format!("Validation task panicked: {err}"))
                })?;

                if scope == ValidateProjectScope::All {
                    self.store_validation_report_cache(graph_gen, tpl_epoch, payload.clone());
                }

                Ok(ToolOutcome {
                    payload,
                    target_path: Some("stoke://validation/report".to_owned()),
                    ..ToolOutcome::default()
                })
            },
        )
        .await
    }

    #[tool(
        name = "render_route_preview",
        description = "Render any public route in memory through the exact Data Cascade, Augmenter, and MiniJinja pipeline and return status, SEO metadata, render timing, and HTML preview.",
        annotations(
            title = "Render Route Preview",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn render_route_preview(
        &self,
        Parameters(params): Parameters<RenderRoutePreviewParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "render_route_preview",
            McpScope::Read,
            move |_| async move {
                let raw_uri = params.uri.trim();
                if raw_uri.is_empty() {
                    return Err(McpToolError::not_found(
                        "Preview 'uri' must not be empty (e.g. '/' or '/articles/hello-stoke').",
                    ));
                }

                let graph = self.content_store().load();
                let site_handle = resolve_site_handle(&graph, params.site.as_deref())?;
                let site_cfg = graph
                    .config
                    .site(&site_handle)
                    .ok_or_else(|| McpToolError::not_found(format!("Site '{site_handle}' not found.")))?;
                let host = extract_host_from_url(&site_cfg.url);

                let normalized_uri = apply_site_url_prefix(
                    raw_uri,
                    params.site.is_some(),
                    &site_cfg.url_prefix,
                );

                let max_html_bytes = params
                    .max_html_bytes
                    .unwrap_or(DEFAULT_MAX_HTML_BYTES)
                    .clamp(256, HARD_MAX_HTML_BYTES);

                let templates = Arc::clone(self.templates());
                let include_drafts = params.include_drafts;
                let uri_for_task = normalized_uri.clone();

                let rendered_result = tokio::task::spawn_blocking(move || {
                    render_preview_sync(
                        graph,
                        &templates,
                        &host,
                        &uri_for_task,
                        include_drafts,
                        max_html_bytes,
                    )
                })
                .await
                .map_err(|err| {
                    McpToolError::internal_error(format!("Preview render task panicked: {err}"))
                })??;

                Ok(ToolOutcome {
                    payload: rendered_result,
                    target_path: Some(normalized_uri),
                    ..ToolOutcome::default()
                })
            },
        )
        .await
    }

    #[tool(
        name = "check_broken_links",
        description = "Crawl rendered routes in memory using html5ever to detect broken internal links, missing local images, and images missing alt attributes.",
        annotations(
            title = "Check Broken Links",
            read_only_hint = true,
            destructive_hint = false,
            idempotent_hint = true,
            open_world_hint = false
        )
    )]
    pub async fn check_broken_links(
        &self,
        Parameters(params): Parameters<CheckBrokenLinksParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, McpToolError> {
        self.execute_tool(
            &context,
            "check_broken_links",
            McpScope::Read,
            move |_| async move {
                let store = Arc::clone(self.content_store());
                let templates = Arc::clone(self.templates());
                let options = LinkCheckOptions::default()
                    .with_include_drafts(params.include_drafts)
                    .with_check_images(params.check_images);

                let report = tokio::task::spawn_blocking(move || {
                    LinkChecker::check_all_with_options(&store, &templates, None, None, &options)
                })
                .await
                .map_err(|err| {
                    McpToolError::internal_error(format!("Link check task panicked: {err}"))
                })?;

                let broken_links: Vec<Value> = report
                    .broken_links
                    .into_iter()
                    .map(|bl| {
                        json!({
                            "source_uri": bl.source_uri,
                            "source_file": bl.source_file,
                            "target": bl.href,
                            "resolved_uri": bl.resolved_uri,
                            "reason": bl.reason,
                        })
                    })
                    .collect();

                let broken_images: Vec<Value> = report
                    .broken_images
                    .into_iter()
                    .map(|bi| {
                        json!({
                            "source_uri": bi.source_uri,
                            "source_file": bi.source_file,
                            "src": bi.src,
                            "resolved_asset": bi.resolved_asset,
                            "reason": bi.reason,
                        })
                    })
                    .collect();

                let missing_alt_images: Vec<Value> = report
                    .missing_alt_images
                    .into_iter()
                    .map(|ma| {
                        json!({
                            "source_uri": ma.source_uri,
                            "source_file": ma.source_file,
                            "src": ma.src,
                        })
                    })
                    .collect();

                ToolOutcome::json(&json!({
                    "routes_checked": report.checked_routes,
                    "links_checked": report.links_checked,
                    "broken_links": broken_links,
                    "broken_images": broken_images,
                    "missing_alt_images": missing_alt_images,
                }))
            },
        )
        .await
    }
}

// =============================================================================
// Preview Render & HTML5 Metadata Extraction
// =============================================================================

fn render_preview_sync(
    graph: Arc<stoke_core::store::ContentGraph>,
    templates: &TemplateEngine,
    host: &str,
    uri: &str,
    include_drafts: bool,
    max_html_bytes: usize,
) -> Result<Value, McpToolError> {
    let start = Instant::now();
    let router = SiteRouter::new();
    let route_match =
        router.resolve_request_with_templates(&graph, host, uri, include_drafts, templates);
    let mut warnings: Vec<String> = Vec::new();

    let (status, entry_id) = match &route_match {
        RouteMatch::Entry { entry, .. } => (200u16, Some(entry.id.clone())),
        RouteMatch::CollectionArchive { .. }
        | RouteMatch::TaxonomyIndex { .. }
        | RouteMatch::TaxonomyTerm { .. }
        | RouteMatch::Custom { .. } => (200u16, None),
        RouteMatch::NotFound { .. } => {
            warnings.push(format!(
                "Route '{uri}' did not match any visible entry or archive (include_drafts={include_drafts})."
            ));
            (404u16, None)
        }
    };

    let now = Utc::now();
    let selected_template = route_match
        .template_candidates()
        .iter()
        .find(|candidate| templates.has_template(candidate));

    let (resolved_template, raw_html) = match selected_template {
        Some(tpl_name) => {
            let cascade_req = CascadeRequest::from_uri(host, uri);
            let augmenter = Augmenter::new(&graph);
            let lazy_entry = match &route_match {
                RouteMatch::Entry { entry, .. } => {
                    Some(Arc::new(LazyEntry::new(Arc::clone(&graph), Arc::clone(entry))))
                }
                _ => None,
            };

            let cascade = if lazy_entry.is_some() {
                DataCascade::assemble_lazy_base_with_options(
                    &augmenter,
                    &route_match,
                    &cascade_req,
                    include_drafts,
                    now,
                )
            } else {
                DataCascade::assemble_with_options(
                    &augmenter,
                    &route_match,
                    &cascade_req,
                    include_drafts,
                    now,
                )
            };

            let base_vars: IndexMap<String, MiniJinjaValue> = cascade
                .variables()
                .iter()
                .map(|(k, v)| (k.clone(), MiniJinjaValue::from_serialize(v)))
                .collect();
            let ctx = LazyCascadeContext::new(base_vars, lazy_entry);
            let scope = RenderScope::new(
                Arc::clone(&graph),
                route_match.site().handle.clone(),
                route_match.matched_path().to_owned(),
            )
            .with_include_drafts(include_drafts)
            .with_now(now);

            let html = templates
                .render_with_graph(tpl_name, MiniJinjaValue::from_object(ctx), scope)
                .map_err(|err| {
                    let diag = err.to_validation_diagnostic();
                    McpToolError::template_compile_error(format!(
                        "Failed to render template '{tpl_name}' for route '{uri}': {}",
                        diag.message
                    ))
                    .with_details(vec![McpErrorDetail::from(&diag)])
                })?;
            (tpl_name.clone(), html)
        }
        None if status == 404 => (
            "builtin:404".to_owned(),
            "<!doctype html><html><head><title>404 Not Found</title></head><body><h1>404 Not Found</h1></body></html>".to_owned(),
        ),
        None => {
            return Err(McpToolError::not_found(format!(
                "Route '{uri}' matched, but none of its candidate templates [{}] exist under templates/.",
                route_match.template_candidates().join(", ")
            )));
        }
    };

    let render_time_us = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX);
    let meta = extract_html_head_meta(&raw_html);
    let (html, truncated) = truncate_utf8_bytes(&raw_html, max_html_bytes);

    Ok(json!({
        "status": status,
        "resolved_template": resolved_template,
        "entry_id": entry_id,
        "title": meta.title,
        "meta_description": meta.meta_description,
        "render_time_us": render_time_us,
        "html": html,
        "truncated": truncated,
        "warnings": warnings,
    }))
}

fn apply_site_url_prefix(raw_uri: &str, explicit_site: bool, site_url_prefix: &str) -> String {
    let normalized = if raw_uri.starts_with('/') {
        raw_uri.to_owned()
    } else {
        format!("/{raw_uri}")
    };
    if !explicit_site {
        return normalized;
    }

    let prefix = format!("/{}", site_url_prefix.trim().trim_matches('/'));
    if prefix == "/" {
        return normalized;
    }

    let (path_only, query_suffix) = match normalized.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (normalized.as_str(), None),
    };
    if path_only == prefix || path_only.starts_with(&format!("{prefix}/")) {
        return normalized;
    }

    let prefixed_path = if path_only == "/" {
        prefix
    } else {
        format!("{prefix}{path_only}")
    };
    match query_suffix {
        Some(q) => format!("{prefixed_path}?{q}"),
        None => prefixed_path,
    }
}

fn extract_host_from_url(raw_url: &str) -> String {
    Url::parse(raw_url.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "localhost".to_owned())
}

fn truncate_utf8_bytes(input: &str, max_bytes: usize) -> (String, bool) {
    if input.len() <= max_bytes {
        return (input.to_owned(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    (input[..end].to_owned(), true)
}

#[derive(Default)]
struct ExtractedHeadMeta {
    title: Option<String>,
    meta_description: Option<String>,
}

struct HeadMetaSink {
    in_title: RefCell<bool>,
    title_buf: RefCell<String>,
    meta_description: RefCell<Option<String>>,
}

impl TokenSink for HeadMetaSink {
    type Handle = ();

    fn process_token(&self, token: Token, _line_number: u64) -> TokenSinkResult<()> {
        match token {
            Token::TagToken(tag) => {
                let name: &str = tag.name.as_ref();
                if name.eq_ignore_ascii_case("title") {
                    match tag.kind {
                        TagKind::StartTag if self.title_buf.borrow().is_empty() => {
                            *self.in_title.borrow_mut() = true;
                        }
                        TagKind::EndTag => {
                            *self.in_title.borrow_mut() = false;
                        }
                        _ => {}
                    }
                } else if tag.kind == TagKind::StartTag
                    && name.eq_ignore_ascii_case("meta")
                    && self.meta_description.borrow().is_none()
                {
                    let mut is_description = false;
                    let mut content: Option<String> = None;
                    for attr in &tag.attrs {
                        let attr_name: &str = attr.name.local.as_ref();
                        let attr_val: &str = attr.value.as_ref();
                        if attr_name.eq_ignore_ascii_case("name")
                            && attr_val.trim().eq_ignore_ascii_case("description")
                        {
                            is_description = true;
                        } else if attr_name.eq_ignore_ascii_case("content") {
                            content = Some(attr_val.trim().to_owned());
                        }
                    }
                    if is_description && let Some(desc) = content.filter(|s| !s.is_empty()) {
                        *self.meta_description.borrow_mut() = Some(desc);
                    }
                }
            }
            Token::CharacterTokens(text) if *self.in_title.borrow() => {
                self.title_buf.borrow_mut().push_str(text.as_ref());
            }
            _ => {}
        }
        TokenSinkResult::Continue
    }
}

fn extract_html_head_meta(html: &str) -> ExtractedHeadMeta {
    let sink = HeadMetaSink {
        in_title: RefCell::new(false),
        title_buf: RefCell::new(String::new()),
        meta_description: RefCell::new(None),
    };
    let tokenizer = Tokenizer::new(sink, TokenizerOpts::default());
    let buffer = BufferQueue::default();
    buffer.push_back(StrTendril::from(html));
    let _ = tokenizer.feed(&buffer);
    tokenizer.end();

    let title_raw = tokenizer.sink.title_buf.into_inner();
    let title = {
        let trimmed = title_raw.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    };
    let meta_description = tokenizer.sink.meta_description.into_inner();

    ExtractedHeadMeta {
        title,
        meta_description,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::auth::McpPolicy;
    use crate::tools::test_support::{
        build_rich_fixture, call_tool_via_mcp, write_fixture_file,
    };

    #[tokio::test]
    async fn validate_project_passes_on_clean_fixture_and_flags_errors_by_scope() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, clean) = call_tool_via_mcp(
            fx.server.clone(),
            "validate_project",
            json!({ "scope": "all" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {clean}");
        assert_eq!(clean["valid"], true, "diagnostics: {}", clean["diagnostics"]);
        assert_eq!(clean["error_count"], 0);

        // Introduce a broken template file and verify scope="templates" catches it.
        write_fixture_file(fx.dir.path(), "templates/broken.html", "{% if missing_endif %}hi");
        let (is_err, tpl_report) = call_tool_via_mcp(
            fx.server.clone(),
            "validate_project",
            json!({ "scope": "templates" }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(tpl_report["valid"], false);
        assert!(tpl_report["error_count"].as_u64().unwrap() >= 1);
    }

    #[tokio::test]
    async fn render_route_preview_renders_html_seo_meta_drafts_and_truncation() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        let (is_err, resp) = call_tool_via_mcp(
            fx.server.clone(),
            "render_route_preview",
            json!({ "uri": "/about" }),
        )
        .await;
        assert!(!is_err, "unexpected error: {resp}");
        assert_eq!(resp["status"], 200);
        assert_eq!(resp["resolved_template"], "pages/show.html");
        assert_eq!(resp["entry_id"], "page_about");
        assert!(resp["title"].as_str().unwrap().contains("About Stoke Studio"));
        assert_eq!(resp["meta_description"], "Learn about Stoke CMS.");
        assert!(resp["render_time_us"].is_u64());
        assert_eq!(resp["truncated"], false);
        assert!(resp["html"].as_str().unwrap().contains("About Stoke"));

        // Draft route renders 200 when include_drafts=true, and 404 when include_drafts=false.
        let (is_err, draft_ok) = call_tool_via_mcp(
            fx.server.clone(),
            "render_route_preview",
            json!({ "uri": "/articles/draft-roadmap", "include_drafts": true }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(draft_ok["status"], 200);
        assert_eq!(draft_ok["entry_id"], "art_draft");

        let (is_err, draft_hidden) = call_tool_via_mcp(
            fx.server.clone(),
            "render_route_preview",
            json!({ "uri": "/articles/draft-roadmap", "include_drafts": false }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(draft_hidden["status"], 404);

        // Truncation works safely on small max_html_bytes.
        let (is_err, trunc) = call_tool_via_mcp(
            fx.server.clone(),
            "render_route_preview",
            json!({ "uri": "/about", "max_html_bytes": 256 }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(trunc["truncated"], true);
        assert!(trunc["html"].as_str().unwrap().len() <= 256);
    }

    #[test]
    fn apply_site_url_prefix_handles_multisite_prefixes_and_queries() {
        use super::apply_site_url_prefix;
        assert_eq!(apply_site_url_prefix("/about", true, "/fr"), "/fr/about");
        assert_eq!(apply_site_url_prefix("/", true, "/fr"), "/fr");
        assert_eq!(
            apply_site_url_prefix("/about?ref=nav", true, "/fr"),
            "/fr/about?ref=nav"
        );
        assert_eq!(apply_site_url_prefix("/fr/about", true, "/fr"), "/fr/about");
        assert_eq!(apply_site_url_prefix("/about", false, "/fr"), "/about");
        assert_eq!(apply_site_url_prefix("/about", true, "/"), "/about");
    }

    #[tokio::test]
    async fn check_broken_links_detects_broken_hrefs_missing_images_and_missing_alt() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Clean fixture has zero broken links and zero missing alt images.
        let (is_err, clean) = call_tool_via_mcp(
            fx.server.clone(),
            "check_broken_links",
            json!({}),
        )
        .await;
        assert!(!is_err, "unexpected error: {clean}");
        assert!(clean["routes_checked"].as_u64().unwrap() >= 2);
        assert!(clean["links_checked"].as_u64().unwrap() >= 2);
        assert_eq!(clean["broken_links"], json!([]));
        assert_eq!(clean["missing_alt_images"], json!([]));

        // Inject a broken link and an image missing alt + missing file into pages/show.html.
        write_fixture_file(
            fx.dir.path(),
            "templates/pages/show.html",
            r#"{% extends "layouts/base.html" %}
{% block content %}
<h1>{{ title }}</h1>
<a href="/does-not-exist">Broken</a>
<img src="/assets/heroes/missing.png">
{% endblock %}
"#,
        );
        fx.server.templates().reload().expect("reload templates");

        let (is_err, broken) = call_tool_via_mcp(
            fx.server.clone(),
            "check_broken_links",
            json!({ "check_images": true }),
        )
        .await;
        assert!(!is_err, "unexpected error: {broken}");
        assert_eq!(broken["broken_links"].as_array().unwrap().len(), 1);
        assert_eq!(broken["broken_links"][0]["target"], "/does-not-exist");
        assert_eq!(broken["broken_images"].as_array().unwrap().len(), 1);
        assert_eq!(broken["missing_alt_images"].as_array().unwrap().len(), 1);

        // With check_images=false, image errors are skipped while broken hrefs are still reported.
        let (is_err, no_img) = call_tool_via_mcp(
            fx.server.clone(),
            "check_broken_links",
            json!({ "check_images": false }),
        )
        .await;
        assert!(!is_err);
        assert_eq!(no_img["broken_links"].as_array().unwrap().len(), 1);
        assert_eq!(no_img["broken_images"].as_array().unwrap().len(), 0);
        assert_eq!(no_img["missing_alt_images"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn render_route_preview_returns_404_for_templateless_archives_and_error_for_missing_entry_template()
    {
        let fx = build_rich_fixture(McpPolicy::default()).await;
        let root = fx.dir.path();

        // Add a `docs` collection without `docs/index.html` (and remove `default.html` if any),
        // a `notes` entry with no template at all, a `topics` taxonomy without templates, and
        // a custom `errors/404.html`.
        let default_tpl = root.join("templates/default.html");
        if default_tpl.exists() {
            std::fs::remove_file(default_tpl).expect("remove default.html");
        }
        write_fixture_file(
            root,
            "content/collections/docs/collection.yaml",
            "title: Docs\nroute: /docs/{slug}\ntemplate: docs/show.html\n",
        );
        write_fixture_file(
            root,
            "content/collections/docs/intro.md",
            "---\nid: doc_intro\nslug: intro\nstatus: published\ntitle: Intro\n---\nDocs intro.\n",
        );
        write_fixture_file(
            root,
            "content/collections/notes/collection.yaml",
            "title: Notes\nroute: /notes/{slug}\n",
        );
        write_fixture_file(
            root,
            "content/collections/notes/missing.md",
            "---\nid: note_missing\nslug: missing\nstatus: published\ntitle: Missing Tpl\n---\nBody.\n",
        );
        write_fixture_file(
            root,
            "content/taxonomies/topics/taxonomy.yaml",
            "title: Topics\nroute: /topics/{slug}\n",
        );
        write_fixture_file(
            root,
            "content/taxonomies/topics/rust.yaml",
            "id: term_topics_rust\nslug: rust\ntitle: Rust\n",
        );
        write_fixture_file(
            root,
            "templates/docs/show.html",
            "<!doctype html><html><head><title>{{ title }}</title></head><body><h1>{{ title }}</h1></body></html>",
        );
        write_fixture_file(
            root,
            "templates/errors/404.html",
            "<!doctype html><html><head><title>Not Found</title></head><body><h1>Custom 404</h1></body></html>",
        );

        fx.server
            .content_store()
            .reload_full()
            .await
            .expect("reload content store");
        fx.server.templates().reload().expect("reload templates");

        // Collection archive, taxonomy index, and taxonomy term without templates -> 404 via errors/404.html.
        for uri in ["/docs/", "/docs", "/topics", "/topics/rust"] {
            let (is_err, resp) = call_tool_via_mcp(
                fx.server.clone(),
                "render_route_preview",
                json!({ "uri": uri }),
            )
            .await;
            assert!(
                !is_err,
                "expected 404 preview payload (not error) for {uri}, got error: {resp}"
            );
            assert_eq!(resp["status"], 404, "expected status 404 for {uri}: {resp}");
            assert_eq!(resp["resolved_template"], "errors/404.html");
            assert!(resp["html"].as_str().unwrap().contains("Custom 404"));
        }

        // Entry with missing template MUST stay an error.
        let (is_err, err_resp) = call_tool_via_mcp(
            fx.server.clone(),
            "render_route_preview",
            json!({ "uri": "/notes/missing" }),
        )
        .await;
        assert!(
            is_err,
            "entry with missing template must fail render_route_preview, got: {err_resp}"
        );
    }
}
