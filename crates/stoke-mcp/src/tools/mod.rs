//! All 33 canonical Stoke CMS MCP tools split by domain:
//!
//! - [`introspection`][]: `get_site_map`, `list_blueprints`, `get_blueprint_json_schema`,
//!   `query_entries`, `search_content`, `semantic_search`, `get_entry`, `list_assets` (`mcp:read`)
//! - [`authoring`][]: `create_collection`, `create_blueprint`, `upsert_entry`, `delete_entry`,
//!   `upsert_global`, `upsert_navigation`, `update_asset_meta` (`mcp:schema` / `mcp:write` / `mcp:publish`)
//! - [`taxonomies`][]: `query_terms`, `get_term`, `create_taxonomy`, `delete_taxonomy`,
//!   `upsert_term`, `delete_term` (`mcp:read` / `mcp:schema` / `mcp:write` / `mcp:publish`)
//! - [`forms`][]: `list_forms`, `get_form`, `upsert_form`, `delete_form`, `query_submissions`,
//!   `get_submission`, `triage_submission`, `summarize_form_submissions`
//!   (`mcp:read` / `mcp:schema` / opt-in `mcp:submissions`)
//! - [`scaffold`][]: `scaffold_template` (`mcp:schema`)
//! - [`verification`][]: `validate_project`, `render_route_preview`, `check_broken_links` (`mcp:read`)

pub mod authoring;
pub mod forms;
pub mod introspection;
pub mod scaffold;
pub mod taxonomies;
pub mod verification;

use std::future::Future;
use std::path::Path;
use std::time::Instant;

use indexmap::IndexMap;
use rmcp::RoleServer;
use rmcp::model::{CallToolResult, ContentBlock};
use rmcp::service::RequestContext;
use serde::Serialize;
use serde_json::Value;
use stoke_core::schema::{
    Blueprint, BlueprintError, BlueprintFieldEntry, BlueprintSection, Fieldset, GraphSchemaHints,
    SectionPlacement,
};
use stoke_core::store::{ContentGraph, StoreError};

use crate::auth::{McpAuditRecord, McpCallerContext, McpScope};
use crate::error::{
    DRAFT_POLICY_ENFORCED, McpErrorDetail, McpToolError, UNAUTHORIZED_SCOPE,
};
use crate::server::StokeMcpServer;

/// Structured outcome returned internally by each MCP tool implementation so the central
/// execution wrapper can emit deterministic JSON responses and uniform audit records.
#[derive(Debug, Clone, Default)]
pub(crate) struct ToolOutcome {
    pub payload: Value,
    pub target_path: Option<String>,
    pub diff_summary: Option<String>,
    pub before_hash: Option<String>,
    pub after_hash: Option<String>,
    /// Optional audit outcome override (defaults to `"ok"`, e.g. `"awaiting_approval"` for staged mutations).
    pub outcome: Option<&'static str>,
    /// Every file the tool wrote or removed; empty when nothing changed.
    pub changed_files: Vec<String>,
    /// Entries changed on the side, each audited under its own path.
    pub changed_entries: Vec<ChangedEntry>,
}

/// An entry that a tool changed besides its own target.
#[derive(Debug, Clone)]
pub(crate) struct ChangedEntry {
    pub path: String,
    pub summary: String,
    pub before_hash: Option<String>,
    pub after_hash: String,
}

impl ToolOutcome {
    /// Creates a [`ToolOutcome`] from any `Serialize` payload.
    pub(crate) fn json<T: Serialize>(value: &T) -> Result<Self, McpToolError> {
        let payload = serde_json::to_value(value).map_err(|err| {
            McpToolError::internal_error(format!("failed to serialize tool response: {err}"))
        })?;
        Ok(Self {
            payload,
            ..Self::default()
        })
    }

    pub(crate) fn with_target_path(mut self, path: impl Into<String>) -> Self {
        self.target_path = Some(path.into());
        self
    }

    pub(crate) fn with_diff_summary(mut self, summary: impl Into<String>) -> Self {
        self.diff_summary = Some(summary.into());
        self
    }

    pub(crate) fn with_changed_files(mut self, files: Vec<String>) -> Self {
        self.changed_files = files;
        self
    }

    pub(crate) fn with_changed_entries(mut self, entries: Vec<ChangedEntry>) -> Self {
        self.changed_entries = entries;
        self
    }

    pub(crate) fn with_before_hash(mut self, hash: Option<String>) -> Self {
        self.before_hash = hash;
        self
    }

    pub(crate) fn with_after_hash(mut self, hash: Option<String>) -> Self {
        self.after_hash = hash;
        self
    }

    pub(crate) fn with_outcome(mut self, outcome: &'static str) -> Self {
        self.outcome = Some(outcome);
        self
    }
}

impl StokeMcpServer {
    /// Central tool execution wrapper enforcing caller scope resolution, latency measurement,
    /// deterministic JSON serialization, and uniform audit recording via [`crate::McpAuditSink`].
    pub(crate) async fn execute_tool<F, Fut>(
        &self,
        context: &RequestContext<RoleServer>,
        tool_name: &'static str,
        required_scope: McpScope,
        f: F,
    ) -> Result<CallToolResult, McpToolError>
    where
        F: FnOnce(McpCallerContext) -> Fut,
        Fut: Future<Output = Result<ToolOutcome, McpToolError>>,
    {
        let start = Instant::now();
        let caller = self.resolve_caller(context).clone();
        let action = format!("mcp.tool.{tool_name}");

        if let Err(err) = caller.require_scope(&self.policy(), required_scope) {
            let mut record = McpAuditRecord::for_caller(&caller, action, "denied");
            record.diff_summary = Some(err.body().message.clone());
            self.emit_audit_record(record, start).await;
            return Err(err);
        }

        match f(caller.clone()).await {
            Ok(outcome) => {
                for entry in outcome.changed_entries {
                    let mut record = McpAuditRecord::for_caller(&caller, action.as_str(), "ok");
                    record.target_path = Some(entry.path);
                    record.diff_summary = Some(entry.summary);
                    record.before_hash = entry.before_hash;
                    record.after_hash = Some(entry.after_hash);
                    self.emit_audit_record(record, start).await;
                }
                let audit_outcome = outcome.outcome.unwrap_or("ok");
                let mut record = McpAuditRecord::for_caller(&caller, action, audit_outcome);
                record.target_path = outcome.target_path;
                record.changed_files = outcome.changed_files;
                record.diff_summary = outcome.diff_summary;
                record.before_hash = outcome.before_hash;
                record.after_hash = outcome.after_hash;
                self.emit_audit_record(record, start).await;
                let text = serde_json::to_string(&outcome.payload).map_err(|err| {
                    McpToolError::internal_error(format!(
                        "failed to encode JSON response for '{tool_name}': {err}"
                    ))
                })?;
                Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
            }
            Err(err) => {
                let status = if matches!(err.code(), UNAUTHORIZED_SCOPE | DRAFT_POLICY_ENFORCED) {
                    "denied"
                } else {
                    "error"
                };
                let mut record = McpAuditRecord::for_caller(&caller, action, status);
                record.diff_summary = Some(format!("[{}] {}", err.code(), err.body().message));
                self.emit_audit_record(record, start).await;
                Err(err)
            }
        }
    }

    async fn emit_audit_record(&self, mut record: McpAuditRecord, start: Instant) {
        record.duration_ms = i64::try_from(start.elapsed().as_millis()).ok();
        let action = record.action.clone();
        if let Err(err) = self.audit_sink.record(record).await {
            tracing::warn!(
                target: "stoke::mcp::audit",
                action,
                error = %err,
                "failed to persist MCP audit record"
            );
        }
    }
}

/// Appends the changed files to an audit summary, so the log says what a multi-file write did.
pub(crate) fn summary_with_files(summary: &str, files: &[String]) -> String {
    if files.is_empty() {
        format!("{summary}; no files changed")
    } else {
        format!("{summary}; files: {}", files.join(", "))
    }
}

/// Lists the files a single-file write touched: none when its content stayed the same, and the old
/// path too when the file moved.
pub(crate) fn written_files(
    before: Option<(String, &str)>,
    path: &str,
    hash: Option<&str>,
) -> Vec<String> {
    match before {
        Some((old_path, old_hash)) if old_path == path && Some(old_hash) == hash => Vec::new(),
        Some((old_path, _)) if old_path != path => vec![old_path, path.to_owned()],
        _ => vec![path.to_owned()],
    }
}

/// Converts a filesystem path into canonical forward-slash POSIX notation.
pub(crate) fn posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// Returns the default configured site handle from `graph`.
pub(crate) fn default_site_handle(graph: &ContentGraph) -> String {
    graph
        .config
        .default_site()
        .or_else(|| graph.config.sites.first())
        .map(|s| s.handle.clone())
        .unwrap_or_else(|| "default".to_owned())
}

/// Resolves an optional site handle against `graph.config`, returning `NOT_FOUND` if an
/// explicit unknown site handle was requested.
pub(crate) fn resolve_site_handle(
    graph: &ContentGraph,
    requested: Option<&str>,
) -> Result<String, McpToolError> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(handle) => {
            if graph.config.site(handle).is_some() {
                Ok(handle.to_owned())
            } else {
                let known: Vec<&str> = graph
                    .config
                    .sites
                    .iter()
                    .map(|s| s.handle.as_str())
                    .collect();
                Err(McpToolError::not_found(format!(
                    "Site '{handle}' is not configured (available sites: [{}]).",
                    known.join(", ")
                )))
            }
        }
        None => Ok(default_site_handle(graph)),
    }
}

/// Builds deterministic [`GraphSchemaHints`] from a [`ContentGraph`] for JSON Schema compilation.
pub(crate) fn build_graph_schema_hints(graph: &ContentGraph) -> GraphSchemaHints {
    let mut collections: Vec<String> = graph.collections.keys().cloned().collect();
    collections.sort();
    let mut taxonomies: Vec<String> = graph.taxonomies.keys().cloned().collect();
    taxonomies.sort();
    let mut disks: Vec<String> = graph.config.storage.disks.keys().cloned().collect();
    disks.sort();

    GraphSchemaHints {
        collections,
        taxonomies,
        disks,
    }
}

/// Resolves a schema key across `graph.blueprints`, `graph.blocks`, and `graph.fieldsets`.
///
/// Fieldsets are wrapped into a synthetic single-section [`Blueprint`] so they compile cleanly
/// through `compile_blueprint_to_json_schema` and `generate_example_frontmatter_yaml`.
pub(crate) fn resolve_blueprint_for_schema(
    graph: &ContentGraph,
    raw_key: &str,
) -> Result<(String, Blueprint), McpToolError> {
    let normalized = raw_key.trim().trim_matches('/');
    if normalized.is_empty() {
        return Err(McpToolError::not_found(
            "Blueprint key must not be empty (e.g., 'collections/articles/article', 'globals/site', 'blocks/hero').",
        ));
    }

    if let Some(bp) = graph.blueprints.get(normalized) {
        return Ok((bp.key(), (**bp).clone()));
    }

    if let Some(block_handle) = normalized.strip_prefix("blocks/")
        && let Some(blk) = graph.blocks.get(block_handle)
    {
        return Ok((format!("blocks/{}", blk.handle), (**blk).clone()));
    }

    if let Some(fieldset_handle) = normalized.strip_prefix("fieldsets/")
        && let Some(fs) = graph.fieldsets.get(fieldset_handle)
    {
        return Ok((
            format!("fieldsets/{}", fs.handle),
            fieldset_as_blueprint(fs),
        ));
    }

    // Convenience fallback: allow bare block handle if unambiguous and not conflicting.
    if !normalized.contains('/')
        && let Some(blk) = graph.blocks.get(normalized)
    {
        return Ok((format!("blocks/{}", blk.handle), (**blk).clone()));
    }

    let mut available: Vec<String> = graph.blueprints.keys().cloned().collect();
    available.extend(graph.blocks.keys().map(|h| format!("blocks/{h}")));
    available.extend(graph.fieldsets.keys().map(|h| format!("fieldsets/{h}")));
    available.sort();

    Err(McpToolError::not_found(format!(
        "Blueprint '{normalized}' was not found. Available schemas: [{}].",
        available.join(", ")
    )))
}

/// Wraps a [`Fieldset`] in a synthetic [`Blueprint`] for uniform JSON Schema compilation.
pub(crate) fn fieldset_as_blueprint(fieldset: &Fieldset) -> Blueprint {
    let mut sections = IndexMap::new();
    sections.insert(
        "main".to_owned(),
        BlueprintSection {
            display: fieldset.title.clone(),
            placement: SectionPlacement::Main,
            fields: vec![BlueprintFieldEntry::Import {
                import: fieldset.handle.clone(),
                prefix: None,
            }],
        },
    );

    Blueprint {
        handle: fieldset.handle.clone(),
        namespace: "fieldsets".to_owned(),
        title: fieldset.title.clone(),
        description: fieldset.description.clone(),
        icon: fieldset.icon.clone(),
        color: None,
        sections,
    }
}

/// Rejects a handle or slug that could escape its folder, before it reaches a path or a lookup.
pub(crate) fn reject_unsafe_path_segment(kind: &str, value: &str) -> Result<(), McpToolError> {
    if value.contains(['/', '\\', ':', '\0']) || value.contains("..") {
        return Err(McpToolError::path_traversal_blocked(format!(
            "Unsafe {kind} '{value}': path separators and traversal segments are forbidden."
        )));
    }
    Ok(())
}

/// Validates a snake_case identifier (`^[a-z0-9_]+$`), returning `PATH_TRAVERSAL_BLOCKED` when
/// path-escape characters appear and `BLUEPRINT_VALIDATION_FAILED` for other malformed handles.
pub(crate) fn validate_safe_snake_handle(
    kind: &str,
    field_path: &str,
    value: &str,
) -> Result<(), McpToolError> {
    reject_unsafe_path_segment(&format!("{kind} handle"), value)?;

    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        return Err(McpToolError::blueprint_validation_failed(
            format!("Invalid {kind} handle '{value}': must match ^[a-z0-9_]+$ (1..=64 chars)."),
            vec![McpErrorDetail {
                field_path: field_path.to_owned(),
                rule: "handle".to_owned(),
                expected: "Lowercase snake_case identifier matching ^[a-z0-9_]+$".to_owned(),
                actual: value.to_owned(),
                fix_hint: format!(
                    "Use lowercase ASCII letters, digits, and underscores only for '{field_path}'."
                ),
            }],
            None,
        ));
    }

    Ok(())
}

/// Validates a URL slug (`^[a-z0-9]+(?:-[a-z0-9]+)*$`), classifying path-escape attempts as
/// `PATH_TRAVERSAL_BLOCKED` and malformed slugs as `BLUEPRINT_VALIDATION_FAILED`.
pub(crate) fn validate_safe_slug_param(slug: &str) -> Result<(), McpToolError> {
    reject_unsafe_path_segment("slug", slug)?;

    let valid = !slug.is_empty()
        && slug.len() <= 200
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');

    if !valid {
        return Err(McpToolError::blueprint_validation_failed(
            format!("Invalid slug '{slug}': must match ^[a-z0-9]+(?:-[a-z0-9]+)*$."),
            vec![McpErrorDetail {
                field_path: "slug".to_owned(),
                rule: "slug".to_owned(),
                expected: "Lowercase hyphenated slug matching ^[a-z0-9]+(?:-[a-z0-9]+)*$".to_owned(),
                actual: slug.to_owned(),
                fix_hint: "Use lowercase letters, digits, and single hyphens (e.g. 'hello-stoke')."
                    .to_owned(),
            }],
            None,
        ));
    }

    Ok(())
}

/// Maps a [`StoreError`] into the canonical self-healing [`McpToolError`] code.
pub(crate) fn map_store_error(err: StoreError, blueprint_key: Option<&str>) -> McpToolError {
    match err {
        StoreError::SafePath(safe_err) => {
            McpToolError::path_traversal_blocked(format!("Unsafe path rejected: {safe_err}"))
        }
        StoreError::NotFound { kind, id } => {
            McpToolError::not_found(format!("{kind} '{id}' was not found."))
        }
        StoreError::EtagMismatch { expected, actual } => McpToolError::conflict_etag_mismatch(
            format!(
                "ETag conflict: expected '{expected}', but current ETag is {}. Refetch the resource and retry with the latest etag.",
                actual.as_deref().unwrap_or("<none>")
            ),
        ),
        StoreError::AlreadyExists { kind, id } => McpToolError::conflict_etag_mismatch(format!(
            "{kind} '{id}' already exists; pass the existing id or expected_etag/overwrite to update."
        )),
        StoreError::ValidationFailed { diagnostics } => {
            McpToolError::from_validation_diagnostics(blueprint_key.unwrap_or(""), &diagnostics)
        }
        StoreError::InUse { kind, id } => McpToolError::broken_reference(format!(
            "Cannot delete {kind} '{id}' because it is still in use."
        )),
        StoreError::UsedByGlobals { globals } => McpToolError::broken_reference(format!(
            "The term is also used by {} global(s), other term(s) or field default(s), which force doesn't cover. Nothing was changed.",
            globals.len()
        ))
        .with_details(globals.iter().map(taxonomies::holder_reference_detail).collect()),
        StoreError::TermInherited {
            entry_id,
            origin_id,
        } => McpToolError::broken_reference(format!(
            "Entry '{entry_id}' inherits the term from entry '{origin_id}', so it can't be taken out there. Nothing was changed."
        ))
        .with_details(vec![McpErrorDetail {
            field_path: "backlinks".to_owned(),
            rule: "inherited_reference".to_owned(),
            expected: "A term stored on the entry itself".to_owned(),
            actual: entry_id,
            fix_hint: format!(
                "Take the term out of '{origin_id}' with upsert_entry, then delete the term."
            ),
        }]),
        StoreError::UsageChanged { usage } => {
            let counts: Vec<String> = usage
                .iter()
                .map(|(slug, count)| format!("{slug}: {count}"))
                .collect();
            McpToolError::conflict_etag_mismatch(format!(
                "More entries use these terms than expected ({}). Nothing was changed; check them with get_term and retry.",
                counts.join(", ")
            ))
        }
        StoreError::CollectionNotEditable { collection } => {
            McpToolError::unauthorized_scope(format!(
                "Caller may not change collection '{collection}', which this has to edit. Nothing was changed."
            ))
        }
        StoreError::EntryNotEditable { entry_id } => {
            McpToolError::draft_policy_enforced(format!(
                "Cannot modify live published entry '{entry_id}' while draft-only policy is active or caller lacks 'mcp:publish' scope. Nothing was changed."
            ))
        }
        StoreError::LinksNotRemovable {
            entry_id,
            diagnostics,
        } => {
            let details = diagnostics
                .iter()
                .map(|diag| McpErrorDetail {
                    fix_hint: format!(
                        "Give entry '{entry_id}' another term first with upsert_entry, then delete this one. {}",
                        diag.fix_hint
                    ),
                    ..McpErrorDetail::from(diag)
                })
                .collect();
            McpToolError::blueprint_validation_failed(
                format!(
                    "Entry '{entry_id}' would be invalid without the deleted term. Nothing was changed."
                ),
                details,
                blueprint_key
                    .filter(|k| !k.is_empty())
                    .map(|k| format!("stoke://blueprints/{k}/schema.json")),
            )
        }
        StoreError::Blueprint(bp_err) => map_blueprint_error(bp_err, blueprint_key),
        StoreError::Model(model_err) => McpToolError::blueprint_validation_failed(
            format!("Invalid content model: {model_err}"),
            vec![McpErrorDetail {
                field_path: "model".to_owned(),
                rule: "model".to_owned(),
                expected: "Valid Stoke YAML content model".to_owned(),
                actual: model_err.to_string(),
                fix_hint: "Check field names, handles, and YAML types against the Stoke schema."
                    .to_owned(),
            }],
            blueprint_key
                .filter(|k| !k.is_empty())
                .map(|k| format!("stoke://blueprints/{k}/schema.json")),
        ),
        StoreError::InvalidInput { message } => {
            if message.contains("..") || message.contains('/') || message.contains('\\') {
                McpToolError::path_traversal_blocked(message)
            } else {
                McpToolError::blueprint_validation_failed(
                    message.clone(),
                    vec![McpErrorDetail {
                        field_path: "input".to_owned(),
                        rule: "invalid_input".to_owned(),
                        expected: "Valid tool input".to_owned(),
                        actual: message,
                        fix_hint: "Inspect the error message and adjust the tool arguments."
                            .to_owned(),
                    }],
                    blueprint_key
                        .filter(|k| !k.is_empty())
                        .map(|k| format!("stoke://blueprints/{k}/schema.json")),
                )
            }
        }
        other => McpToolError::internal_error(format!("Content store operation failed: {other}")),
    }
}

/// Maps a [`BlueprintError`] into a structured [`McpToolError`].
pub(crate) fn map_blueprint_error(
    err: BlueprintError,
    blueprint_key: Option<&str>,
) -> McpToolError {
    match err {
        BlueprintError::SafePath(safe_err) => {
            McpToolError::path_traversal_blocked(format!("Unsafe schema path: {safe_err}"))
        }
        other => McpToolError::blueprint_validation_failed(
            format!("Blueprint schema error: {other}"),
            vec![McpErrorDetail {
                field_path: "schema".to_owned(),
                rule: "blueprint_schema".to_owned(),
                expected: "Valid Stoke Blueprint / Fieldset / Block schema".to_owned(),
                actual: other.to_string(),
                fix_hint: "Ensure all handles match ^[a-z0-9_]+$, widths are valid (25/33/50/66/75/100), and imported fieldsets/blocks exist."
                    .to_owned(),
            }],
            blueprint_key
                .filter(|k| !k.is_empty())
                .map(|k| format!("stoke://blueprints/{k}/schema.json")),
        ),
    }
}

/// Collects all backlinks referencing `target_id` across both entry relation fields
/// (`ContentGraph::backlinks_for`, excluding self-references) and navigation trees
/// (`navigation:<site>/<handle>`), sorted and deduplicated.
///
/// Shared by both `get_entry` and `delete_entry` so introspection backlinks always match
/// deletion guards.
pub(crate) fn collect_entry_backlinks(graph: &ContentGraph, target_id: &str) -> Vec<String> {
    let mut refs: Vec<String> = graph
        .backlinks_for(target_id)
        .map(|set| {
            set.iter()
                .filter(|id| id.as_str() != target_id)
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    for nav in graph.navigations.values() {
        if nav.referenced_entry_ids().contains(&target_id) {
            refs.push(format!("navigation:{}/{}", nav.site, nav.handle));
        }
    }

    refs.sort();
    refs.dedup();
    refs
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use stoke_core::config::{MediaConfig, StokeConfig};
    use stoke_core::search::{SearchIndex, SqliteFts5Search};
    use stoke_core::store::ContentStore;
    use stoke_media::{LocalMediaDisk, MediaService};
    use stoke_templates::TemplateEngine;
    use tempfile::TempDir;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use crate::auth::{
        BoxFuture, EditorialReviewReceipt, EditorialReviewRequest, EditorialReviewSink,
        McpAuditRecord, McpAuditSink, McpPolicy,
    };
    use crate::server::StokeMcpServer;

    #[derive(Debug, Default)]
    pub(crate) struct RecordingAuditSink {
        pub records: Mutex<Vec<McpAuditRecord>>,
    }

    impl RecordingAuditSink {
        pub(crate) fn snapshot(&self) -> Vec<McpAuditRecord> {
            self.records.lock().expect("audit lock").clone()
        }
    }

    impl McpAuditSink for RecordingAuditSink {
        fn record<'a>(&'a self, event: McpAuditRecord) -> BoxFuture<'a, Result<(), String>> {
            self.records.lock().expect("audit lock").push(event);
            Box::pin(async { Ok(()) })
        }
    }

    #[derive(Debug, Default)]
    pub(crate) struct RecordingReviewSink {
        pub requests: Mutex<Vec<EditorialReviewRequest>>,
    }

    impl RecordingReviewSink {
        pub(crate) fn snapshot(&self) -> Vec<EditorialReviewRequest> {
            self.requests.lock().expect("review lock").clone()
        }
    }

    impl EditorialReviewSink for RecordingReviewSink {
        fn submit_for_review<'a>(
            &'a self,
            request: EditorialReviewRequest,
        ) -> BoxFuture<'a, Result<EditorialReviewReceipt, String>> {
            let mut guard = self.requests.lock().expect("review lock");
            guard.push(request);
            let id = guard.len() as i64;
            Box::pin(async move {
                Ok(EditorialReviewReceipt {
                    review_id: Some(id),
                    status: "in_review".to_owned(),
                })
            })
        }
    }

    pub(crate) fn write_fixture_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture parent dir");
        }
        fs::write(&path, content).expect("write fixture file");
    }

    pub(crate) struct FixtureWorkspace {
        pub dir: TempDir,
        pub server: StokeMcpServer,
        pub audit_sink: Arc<RecordingAuditSink>,
        pub review_sink: Arc<RecordingReviewSink>,
    }

    /// Creates a rich realistic Stoke fixture site with collections (`pages`, `articles`),
    /// taxonomies (`tags`), globals (`site`), navigations (`main`), reusable fieldset (`seo`),
    /// reusable block (`callout`), templates, sample asset, and hydrated SQLite FTS5 index.
    pub(crate) async fn build_rich_fixture(policy: McpPolicy) -> FixtureWorkspace {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path();

        write_fixture_file(
            root,
            "config/stoke.yaml",
            r#"
brand:
  name: Stoke Test Studio
sites:
  - handle: default
    name: Default
    locale: en
    url_prefix: /
    url: https://example.com
    default: true
storage:
  default_disk: public
  asset_root: storage/app/public/assets
"#,
        );

        write_fixture_file(
            root,
            "fieldsets/seo.yaml",
            r#"
handle: seo
title: SEO
fields:
  - handle: title
    display: Meta Title
    type: text
  - handle: description
    display: Meta Description
    type: textarea
"#,
        );

        write_fixture_file(
            root,
            "blocks/callout.yaml",
            r#"
handle: callout
title: Callout
sections:
  main:
    display: Main
    fields:
      - handle: heading
        display: Heading
        type: text
        required: true
      - handle: body
        display: Body
        type: textarea
"#,
        );

        write_fixture_file(
            root,
            "blueprints/collections/pages/page.yaml",
            r#"
handle: page
title: Page
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
  seo:
    display: SEO
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"#,
        );

        write_fixture_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r#"
handle: article
title: Article
sections:
  main:
    display: Main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
      - handle: summary
        display: Summary
        type: textarea
      - handle: featured_url
        display: Featured URL
        type: text
        validate:
          - rule: url
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomy: tags
      - handle: related_pages
        display: Related Pages
        type: entries
        config:
          collections:
            - pages
      - handle: rich_body
        display: Rich Body
        type: aesop
        config:
          sets:
            - callout
      - handle: sections
        display: Sections
        type: replicator
        config:
          blocks:
            - callout
"#,
        );

        write_fixture_file(
            root,
            "blueprints/globals/site.yaml",
            r#"
handle: site
title: Site Settings
sections:
  main:
    display: Main
    fields:
      - handle: site_name
        display: Site Name
        type: text
        required: true
      - handle: tagline
        display: Tagline
        type: text
"#,
        );

        write_fixture_file(
            root,
            "content/collections/pages/collection.yaml",
            r#"
title: Pages
route: /{slug}
template: pages/show.html
default_blueprint: collections/pages/page
"#,
        );

        write_fixture_file(
            root,
            "content/collections/articles/collection.yaml",
            r#"
title: Articles
route: /articles/{slug}
template: articles/show.html
dated: false
default_blueprint: collections/articles/article
taxonomies:
  - tags
"#,
        );

        write_fixture_file(
            root,
            "content/taxonomies/tags/taxonomy.yaml",
            r#"
title: Tags
route: /tags/{slug}
"#,
        );

        write_fixture_file(
            root,
            "content/taxonomies/tags/rust.yaml",
            r#"
id: term_rust
slug: rust
title: Rust
"#,
        );

        write_fixture_file(
            root,
            "content/collections/pages/about.md",
            r#"---
id: page_about
blueprint: collections/pages/page
slug: about
status: published
title: About Stoke
summary: Fast Rust flat-file CMS
seo_title: About Stoke Studio
seo_description: Learn about Stoke CMS.
---

Welcome to Stoke CMS.
"#,
        );

        write_fixture_file(
            root,
            "content/collections/articles/hello-stoke.md",
            r#"---
id: art_hello
blueprint: collections/articles/article
slug: hello-stoke
status: published
published_at: 2026-12-01T10:00:00Z
title: Hello Stoke
summary: Building AI-native flat-file websites in Rust
tags:
  - rust
related_pages:
  - page_about
---

Stoke combines flat-file speed with strict YAML Blueprints and embedded MCP tools.
"#,
        );

        write_fixture_file(
            root,
            "content/collections/articles/draft-roadmap.md",
            r#"---
id: art_draft
blueprint: collections/articles/article
slug: draft-roadmap
status: draft
title: Draft Roadmap
summary: Internal draft post for testing draft visibility
---

Draft notes about upcoming features.
"#,
        );

        write_fixture_file(
            root,
            "content/globals/site.yaml",
            r#"
site_name: Stoke Test Studio
tagline: Rust-fast flat-file publishing
"#,
        );

        write_fixture_file(
            root,
            "content/trees/navigations/main.yaml",
            r#"
title: Main Navigation
tree:
  - title: About
    entry_id: page_about
  - title: Articles
    url: /articles
"#,
        );

        write_fixture_file(
            root,
            "templates/layouts/base.html",
            r#"<!doctype html>
<html lang="{{ site.locale }}">
<head>
{{ seo_head() }}
</head>
<body>
<main>{% block content %}{% endblock %}</main>
</body>
</html>
"#,
        );

        write_fixture_file(
            root,
            "templates/pages/show.html",
            r#"{% extends "layouts/base.html" %}
{% block content %}
<h1>{{ title }}</h1>
<p>{{ summary }}</p>
<a href="/articles/hello-stoke">Read Article</a>
{% endblock %}
"#,
        );

        write_fixture_file(
            root,
            "templates/articles/show.html",
            r#"{% extends "layouts/base.html" %}
{% block content %}
<article>
<h1>{{ title }}</h1>
<p>{{ summary }}</p>
<div class="body">{{ entry.body_html | safe }}</div>
<a href="/about">About</a>
</article>
{% endblock %}
"#,
        );

        write_fixture_file(
            root,
            "templates/articles/index.html",
            r#"{% extends "layouts/base.html" %}
{% block content %}
<h1>Articles</h1>
{% for item in collection("articles") %}
<a href="{{ item.uri }}">{{ item.title }}</a>
{% endfor %}
{% endblock %}
"#,
        );

        write_fixture_file(
            root,
            "templates/blocks/callout.html",
            r#"<aside class="callout"><h3>{{ values.heading }}</h3><p>{{ values.body }}</p></aside>"#,
        );

        // Minimal 1x1 PNG asset + sidecar metadata
        let assets_dir = root.join("storage/app/public/assets");
        fs::create_dir_all(&assets_dir).expect("create assets dir");
        let disk = Arc::new(LocalMediaDisk::new(&assets_dir));
        let media = Arc::new(MediaService::new("public", disk, MediaConfig::default()));

        // Valid 1x1 transparent PNG
        let png_bytes: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        media
            .upload("heroes/banner.png", png_bytes, Some("image/png"))
            .await
            .expect("upload fixture png");
        media
            .update_meta(
                "heroes/banner.png",
                stoke_media::AssetMetaUpdate {
                    alt: Some(Some("Studio hero banner".to_owned())),
                    caption: Some(Some("Primary banner".to_owned())),
                    credit: None,
                    focal_point: Some([0.25, 0.75]),
                    custom: None,
                    ..Default::default()
                },
            )
            .await
            .expect("update fixture png meta");

        let config = StokeConfig::load_from_file(root.join("config/stoke.yaml"))
            .expect("load fixture stoke.yaml");
        let store = Arc::new(
            ContentStore::open(root, config)
                .await
                .expect("open content store"),
        );
        let templates =
            Arc::new(TemplateEngine::new(root.join("templates")).expect("open template engine"));
        let fts = Arc::new(
            SqliteFts5Search::in_memory()
                .await
                .expect("in-memory fts5"),
        );
        fts.rebuild_all(&store.load())
            .await
            .expect("hydrate fts5");
        let search: Arc<dyn SearchIndex> = fts;

        let audit_sink = Arc::new(RecordingAuditSink::default());
        let review_sink = Arc::new(RecordingReviewSink::default());

        let server = StokeMcpServer::new(store, templates, media, search, policy)
            .with_audit_sink(Arc::clone(&audit_sink) as Arc<dyn McpAuditSink>)
            .with_review_sink(Arc::clone(&review_sink) as Arc<dyn EditorialReviewSink>);

        FixtureWorkspace {
            dir,
            server,
            audit_sink,
            review_sink,
        }
    }

    /// Executes a single MCP `tools/call` over an in-process duplex pipe and returns
    /// `(is_error, parsed_json_payload)`.
    pub(crate) async fn call_tool_via_mcp(
        server: StokeMcpServer,
        tool_name: &str,
        arguments: Value,
    ) -> (bool, Value) {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve duplex transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "stoke-tool-test", "version": "0.1.0" }
            }
        });
        client_write
            .write_all(format!("{init}\n").as_bytes())
            .await
            .expect("write init");
        client_write.flush().await.expect("flush init");

        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read init resp");

        client_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .expect("write initialized");
        client_write.flush().await.expect("flush initialized");

        let call = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": tool_name,
                "arguments": arguments
            }
        });
        client_write
            .write_all(format!("{call}\n").as_bytes())
            .await
            .expect("write tools/call");
        client_write.flush().await.expect("flush tools/call");

        line.clear();
        reader.read_line(&mut line).await.expect("read call resp");
        let resp: Value = serde_json::from_str(line.trim()).expect("valid jsonrpc response");
        assert_eq!(resp["id"], 2, "unexpected response: {resp}");
        assert!(
            resp.get("error").is_none(),
            "unexpected protocol error for tool '{tool_name}': {resp}"
        );

        let is_error = resp["result"]["isError"].as_bool().unwrap_or(false);
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("tool content text");
        let payload: Value =
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()));

        drop(client_write);
        drop(reader);
        server_task.await.expect("server shutdown");

        (is_error, payload)
    }
}
