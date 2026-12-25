//! Shared invariants, error constructors, V2.3 lineage guards, diagnostic RBAC filters, and
//! synchronous sidecar metadata helpers for the CMS AI tool bridge.

use std::collections::HashSet;
use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::json;
use stoke_core::models::Entry;
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, EntryStatus, Fieldset, GraphSchemaHints,
    SectionPlacement,
};
use stoke_core::store::{ContentGraph, ContentStore, MAX_LINEAGE_HOPS, StoreError};
use stoke_core::validation::{DiagnosticCategory, ValidationDiagnostic};
use stoke_media::{
    AssetMeta, MAX_SIDECAR_BYTES, MediaError, parse_sidecar_yaml, sidecar_path_for,
};
use stoke_templates::{LinkChecker, ProjectValidator, TemplateEngine, ValidationReport};

use super::session::EditorSession;

// ============================================================================
// Client-Visible Tool Errors (4xx returned to model for self-repair)
// ============================================================================

pub(super) fn tool_forbidden(message: impl Into<String>) -> laravel::Error {
    laravel::Error::new(
        403,
        std::io::Error::new(std::io::ErrorKind::PermissionDenied, message.into()),
    )
}

pub(super) fn tool_not_found(message: impl Into<String>) -> laravel::Error {
    laravel::Error::new(
        404,
        std::io::Error::new(std::io::ErrorKind::NotFound, message.into()),
    )
}

pub(super) fn tool_bad_request(message: impl Into<String>) -> laravel::Error {
    laravel::Error::new(
        400,
        std::io::Error::new(std::io::ErrorKind::InvalidInput, message.into()),
    )
}

pub(super) fn tool_conflict(message: impl Into<String>) -> laravel::Error {
    laravel::Error::new(409, std::io::Error::other(message.into()))
}

pub(super) fn tool_unprocessable(message: impl Into<String>) -> laravel::Error {
    laravel::Error::new(
        422,
        std::io::Error::new(std::io::ErrorKind::InvalidData, message.into()),
    )
}

pub(super) fn tool_internal(message: impl Into<String>) -> laravel::Error {
    laravel::Error::msg(message.into())
}

// ============================================================================
// Path, Site, Status & Handle Helpers
// ============================================================================

pub(super) fn posix_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(super) fn effective_site_handle(
    graph: &ContentGraph,
    session: &EditorSession,
    requested: Option<&str>,
) -> laravel::Result<String> {
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(handle) => {
            if graph.config.site(handle).is_some() {
                Ok(handle.to_owned())
            } else {
                let available: Vec<&str> =
                    graph.config.sites.iter().map(|s| s.handle.as_str()).collect();
                Err(tool_not_found(format!(
                    "Site '{handle}' is not configured (available sites: [{}]).",
                    available.join(", ")
                )))
            }
        }
        None => {
            if graph.config.site(&session.active_site).is_some() {
                Ok(session.active_site.clone())
            } else {
                Ok(graph
                    .config
                    .default_site()
                    .or_else(|| graph.config.sites.first())
                    .map(|s| s.handle.clone())
                    .unwrap_or_else(|| "default".to_owned()))
            }
        }
    }
}

pub(super) fn parse_optional_status_filter(raw: Option<&str>) -> laravel::Result<Option<EntryStatus>> {
    match raw
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("") | Some("any") => Ok(None),
        Some(other) => parse_entry_status(other).map(Some),
    }
}

pub(super) fn parse_entry_status(raw: &str) -> laravel::Result<EntryStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "draft" => Ok(EntryStatus::Draft),
        "in_review" => Ok(EntryStatus::InReview),
        "scheduled" => Ok(EntryStatus::Scheduled),
        "published" => Ok(EntryStatus::Published),
        "archived" => Ok(EntryStatus::Archived),
        other => Err(tool_unprocessable(format!(
            "Invalid status '{other}': expected 'draft', 'in_review', 'scheduled', 'published', or 'archived'."
        ))),
    }
}

pub(super) const fn is_or_goes_live(status: EntryStatus) -> bool {
    matches!(status, EntryStatus::Published | EntryStatus::Scheduled)
}

fn inherits_from(graph: &ContentGraph, entry: &Entry, ancestor_id: &str) -> bool {
    let mut origin = entry.origin_id.as_deref();
    for _ in 0..MAX_LINEAGE_HOPS {
        match origin {
            Some(id) if id == ancestor_id => return true,
            Some(id) => origin = graph.entry(id).and_then(|parent| parent.origin_id.as_deref()),
            None => return false,
        }
    }
    false
}

/// Checks whether `entry_id` itself is Published/Scheduled OR has a Published/Scheduled
/// translation inheriting from it (`V2.3`).
pub(super) fn find_live_or_scheduled_impact<'a>(
    graph: &'a ContentGraph,
    entry_id: &str,
) -> Option<(&'a Entry, &'static str)> {
    if let Some(entry) = graph.entry(entry_id)
        && is_or_goes_live(entry.status)
    {
        return Some((entry, "it"));
    }
    graph
        .entries_by_id
        .values()
        .filter(|entry| is_or_goes_live(entry.status) && inherits_from(graph, entry, entry_id))
        .min_by(|a, b| a.id.cmp(&b.id))
        .map(|translation| (translation.as_ref(), "a translation that inherits from it"))
}

pub(super) fn require_unpublished_entry(
    graph: &ContentGraph,
    entry_id: &str,
    action: &str,
) -> laravel::Result<()> {
    let Some((affected, relation)) = find_live_or_scheduled_impact(graph, entry_id) else {
        return Ok(());
    };
    let state = if affected.status == EntryStatus::Scheduled {
        "scheduled to be published"
    } else {
        "published"
    };
    Err(tool_forbidden(format!(
        "Cannot {action} entry '{entry_id}': {relation} ('{}') is {state}, and draft_only_policy is active or you lack `entries.publish`. Nothing was changed.",
        affected.id
    )))
}

/// Resolves `(effective_site, existing_entry)` identically for both `requires_entry_write_approval`
/// and `upsert_entry_draft`.
///
/// Always resolves `effective_site` through [`effective_site_handle`] (preventing stale-site
/// divergence between the approval gate and execution), and NEVER falls back to a slug lookup
/// when `explicit_id` is `Some(...)` (preventing an unknown ID + published slug from bypassing
/// the approval predicate while matching on execute).
pub(super) fn resolve_upsert_target<'a>(
    graph: &'a ContentGraph,
    session: &EditorSession,
    collection: &str,
    slug: &str,
    site: Option<&str>,
    explicit_id: Option<&str>,
) -> laravel::Result<(String, Option<&'a Arc<Entry>>)> {
    let trimmed_id = explicit_id.map(str::trim).filter(|s| !s.is_empty());
    let existing_by_id = trimmed_id.and_then(|eid| {
        graph
            .entry(eid)
            .filter(|e| e.collection == collection)
    });

    let effective_site = match site.map(str::trim).filter(|s| !s.is_empty()) {
        Some(requested) => effective_site_handle(graph, session, Some(requested))?,
        None => match existing_by_id {
            Some(entry) => entry.site.clone(),
            None => effective_site_handle(graph, session, None)?,
        },
    };

    let existing = if trimmed_id.is_some() {
        existing_by_id
    } else {
        let slug_trimmed = slug.trim();
        if slug_trimmed.is_empty() {
            None
        } else {
            graph.entries_by_id.values().find(|entry| {
                entry.collection == collection
                    && entry.site == effective_site
                    && entry.slug == slug_trimmed
            })
        }
    };

    Ok((effective_site, existing))
}

/// Collects all entry IDs and navigation references pointing to `target_id` (excluding self).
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

pub(super) fn validate_safe_snake_handle(kind: &str, value: &str) -> laravel::Result<()> {
    if value.contains(['/', '\\', ':', '\0']) || value.contains("..") {
        return Err(tool_bad_request(format!(
            "Unsafe {kind} handle '{value}': path traversal characters are forbidden."
        )));
    }
    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if !valid {
        return Err(tool_unprocessable(format!(
            "Invalid {kind} handle '{value}': must match ^[a-z0-9_]+$ (1..=64 chars)."
        )));
    }
    Ok(())
}

pub(super) fn validate_safe_slug(slug: &str) -> laravel::Result<()> {
    if slug.contains(['/', '\\', ':', '\0']) || slug.contains("..") {
        return Err(tool_bad_request(format!(
            "Unsafe slug '{slug}': path traversal characters are forbidden."
        )));
    }
    let valid = !slug.is_empty()
        && slug.len() <= 200
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid {
        return Err(tool_unprocessable(format!(
            "Invalid slug '{slug}': must match ^[a-z0-9]+(?:-[a-z0-9]+)*$."
        )));
    }
    Ok(())
}

// ============================================================================
// Blueprint Schema & Scoped Diagnostic Helpers
// ============================================================================

pub(super) fn build_graph_schema_hints(graph: &ContentGraph) -> GraphSchemaHints {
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

fn fieldset_as_blueprint(fieldset: &Fieldset) -> Blueprint {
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

pub(super) fn resolve_blueprint_for_schema(
    graph: &ContentGraph,
    raw_key: &str,
) -> laravel::Result<(String, Blueprint)> {
    let normalized = raw_key.trim().trim_matches('/');
    if normalized.is_empty() {
        return Err(tool_not_found(
            "Blueprint key must not be empty (e.g., 'collections/articles/article', 'globals/site', 'blocks/callout').",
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
    if let Some(fs_handle) = normalized.strip_prefix("fieldsets/")
        && let Some(fs) = graph.fieldsets.get(fs_handle)
    {
        return Ok((format!("fieldsets/{}", fs.handle), fieldset_as_blueprint(fs)));
    }
    if !normalized.contains('/')
        && let Some(blk) = graph.blocks.get(normalized)
    {
        return Ok((format!("blocks/{}", blk.handle), (**blk).clone()));
    }

    Err(tool_not_found(format!(
        "Blueprint '{normalized}' was not found."
    )))
}

fn yaml_leaf_handle(rest: &str) -> &str {
    let leaf = rest.rsplit('/').next().unwrap_or("");
    leaf.strip_suffix(".yaml")
        .or_else(|| leaf.strip_suffix(".yml"))
        .unwrap_or(leaf)
}

/// Strips diagnostics belonging to collections, globals, taxonomies, navigations, or config files
/// that `session` is not authorized to view.
pub(super) fn filter_diagnostics_for_session(
    diagnostics: &mut Vec<ValidationDiagnostic>,
    graph: &ContentGraph,
    session: &EditorSession,
) {
    let unrestricted = session.is_super_admin || session.can("settings.manage", None);
    if unrestricted {
        return;
    }

    let can_manage_blueprints = session.can("blueprints.manage", None);
    let allowed_cols: HashSet<&str> = graph
        .collections
        .keys()
        .map(String::as_str)
        .filter(|c| session.can_view_collection(c))
        .collect();

    diagnostics.retain(|d| {
        let file_raw = d.file.replace('\\', "/");
        let mut file_norm = file_raw.as_str();
        loop {
            if let Some(rest) = file_norm.strip_prefix("./") {
                file_norm = rest;
            } else if let Some(rest) = file_norm.strip_prefix('/') {
                file_norm = rest;
            } else {
                break;
            }
        }
        if file_norm.starts_with("blueprints/")
            || file_norm.starts_with("fieldsets/")
            || file_norm.starts_with("blocks/")
        {
            if can_manage_blueprints {
                return true;
            }
            if let Some(rest) = file_norm.strip_prefix("blueprints/collections/") {
                let col = rest.split('/').next().unwrap_or("");
                return allowed_cols.contains(col);
            }
            if let Some(rest) = file_norm.strip_prefix("blueprints/globals/") {
                return session.can_view_global(yaml_leaf_handle(rest));
            }
            if let Some(rest) = file_norm.strip_prefix("blueprints/taxonomies/") {
                let handle = rest.split('/').next().unwrap_or("");
                return session.can_view_taxonomy(yaml_leaf_handle(handle));
            }
            return session.has_any_content_view_access(graph);
        }
        if let Some(rest) = file_norm.strip_prefix("content/collections/") {
            let col = rest.split('/').next().unwrap_or("");
            return allowed_cols.contains(col);
        }
        if let Some(rest) = file_norm.strip_prefix("content/globals/") {
            return session.can_view_global(yaml_leaf_handle(rest));
        }
        if let Some(rest) = file_norm.strip_prefix("content/taxonomies/") {
            let handle = rest.split('/').next().unwrap_or("");
            return session.can_view_taxonomy(yaml_leaf_handle(handle));
        }
        if let Some(rest) = file_norm
            .strip_prefix("content/trees/navigations/")
            .or_else(|| file_norm.strip_prefix("content/navigations/"))
        {
            return session.can_view_navigation(yaml_leaf_handle(rest));
        }
        if let Some(rest) = file_norm.strip_prefix("content/trees/collections/") {
            return allowed_cols.contains(yaml_leaf_handle(rest));
        }
        if file_norm.starts_with("config/") {
            return session.can("settings.manage", None);
        }
        if file_norm.starts_with("templates/") {
            return can_manage_blueprints || session.has_any_content_view_access(graph);
        }
        false
    });
}

pub(super) fn build_scoped_validation_report(
    store: &ContentStore,
    templates: &TemplateEngine,
    scope: &str,
    session: &EditorSession,
) -> ValidationReport {
    let mut diagnostics = match scope {
        "all" => {
            let mut all = ProjectValidator::validate_all(store, templates, None).diagnostics;
            all.extend(LinkChecker::check_all(store, templates).diagnostics);
            all
        }
        "blueprints" => ProjectValidator::validate_all(store, templates, None)
            .diagnostics
            .into_iter()
            .filter(|d| {
                d.category == DiagnosticCategory::Schema
                    || d.file.starts_with("blueprints/")
                    || d.file.starts_with("fieldsets/")
                    || d.file.starts_with("blocks/")
                    || d.file == "config/stoke.yaml"
            })
            .collect(),
        "content" => ProjectValidator::validate_all(store, templates, None)
            .diagnostics
            .into_iter()
            .filter(|d| {
                matches!(
                    d.category,
                    DiagnosticCategory::Validation | DiagnosticCategory::Reference
                ) || d.file.starts_with("content/")
            })
            .collect(),
        "templates" => ProjectValidator::validate_all(store, templates, None)
            .diagnostics
            .into_iter()
            .filter(|d| d.category == DiagnosticCategory::Template)
            .collect(),
        "links" => LinkChecker::check_all(store, templates).diagnostics,
        _ => Vec::new(),
    };

    let graph = store.load();
    filter_diagnostics_for_session(&mut diagnostics, &graph, session);
    ValidationReport::from_diagnostics(diagnostics, false)
}

// ============================================================================
// Domain Error Mapping & Synchronous Sidecar Inspection
// ============================================================================

pub(super) fn map_store_tool_error(err: StoreError, blueprint_key: Option<&str>) -> laravel::Error {
    match err {
        StoreError::SafePath(safe_err) => {
            tool_bad_request(format!("Unsafe path rejected: {safe_err}"))
        }
        StoreError::NotFound { kind, id } => {
            tool_not_found(format!("{kind} '{id}' was not found."))
        }
        StoreError::EtagMismatch { expected, actual } => tool_conflict(format!(
            "ETag conflict: expected '{expected}', but current ETag is {}. Refetch the entry and retry.",
            actual.as_deref().unwrap_or("<none>")
        )),
        StoreError::AlreadyExists { kind, id } => tool_conflict(format!(
            "{kind} '{id}' already exists; pass the existing `id` or `expected_etag` to update."
        )),
        StoreError::ValidationFailed { diagnostics } => {
            let payload = json!({
                "code": "blueprint_validation_failed",
                "blueprint": blueprint_key,
                "message": "Entry failed Blueprint or V2.4 readback validation. Fix the diagnostics and retry.",
                "diagnostics": diagnostics,
            });
            tool_unprocessable(payload.to_string())
        }
        StoreError::InUse { kind, id } => {
            tool_conflict(format!("Cannot delete {kind} '{id}' because it is still in use."))
        }
        other => tool_internal(other.to_string()),
    }
}

pub(super) fn map_media_tool_error(err: MediaError) -> laravel::Error {
    match err {
        MediaError::InvalidPath(_) => tool_bad_request(err.to_string()),
        MediaError::AssetNotFound(_) => tool_not_found(err.to_string()),
        MediaError::AssetAlreadyExists(_) | MediaError::AssetReferenced { .. } => {
            tool_conflict(err.to_string())
        }
        MediaError::FileTooLarge { .. }
        | MediaError::EmptyUpload
        | MediaError::DisallowedMimeType { .. }
        | MediaError::MimeMismatch { .. }
        | MediaError::UnsafeSvg(_)
        | MediaError::DimensionsExceeded { .. }
        | MediaError::UnsupportedImageDimensions(_)
        | MediaError::InvalidFocalPoint { .. }
        | MediaError::SidecarParse(_) => tool_unprocessable(err.to_string()),
        other => tool_internal(other.to_string()),
    }
}

/// Synchronously inspects an asset's `.meta/*.yaml` sidecar for the synchronous approval predicate.
///
/// Returns `Ok(Some(meta))` when the sidecar exists, `Ok(None)` when absent, or `Err(())` when
/// running against a remote disk where synchronous I/O isn't available (caller fails closed).
pub(super) fn read_asset_meta_sync(
    media_service: &stoke_media::MediaService,
    clean_asset_path: &str,
) -> Result<Option<AssetMeta>, ()> {
    let sidecar_rel = sidecar_path_for(clean_asset_path).map_err(|_| ())?;
    if let Some(local_path) = media_service.disk().local_path(&sidecar_rel) {
        let file = match File::open(&local_path) {
            Ok(f) => f,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        };
        let mut raw = String::new();
        let limit = u64::try_from(MAX_SIDECAR_BYTES).unwrap_or(u64::MAX);
        if file
            .take(limit.saturating_add(1))
            .read_to_string(&mut raw)
            .is_err()
        {
            return Err(());
        }
        if raw.len() > MAX_SIDECAR_BYTES {
            return Err(());
        }
        return parse_sidecar_yaml(&raw).map(Some).map_err(|_| ());
    }

    // Remote disk (e.g. S3): fail closed so the caller requests approval safely.
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Role;
    use crate::state::AppState;
    use laravel::model::create;
    use laravel::testing::prelude::*;
    use stoke_core::validation::{DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic};
    use tempfile::TempDir;

    fn diag(file: &str) -> ValidationDiagnostic {
        ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file: file.to_owned(),
            field_path: None,
            rule: "test".to_owned(),
            expected: String::new(),
            actual: String::new(),
            message: format!("err in {file}"),
            fix_hint: String::new(),
        }
    }

    #[tokio::test]
    async fn filter_diagnostics_normalizes_prefixes_and_default_denies_unknown_paths() {
        let dir = TempDir::new().expect("temp dir");
        std::fs::create_dir_all(dir.path().join("content/collections/articles")).unwrap();
        std::fs::create_dir_all(dir.path().join("content/collections/pages")).unwrap();
        std::fs::write(
            dir.path().join("content/collections/articles/collection.yaml"),
            "title: Articles\nroute: /articles/{slug}\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("content/collections/pages/collection.yaml"),
            "title: Pages\nroute: /{slug}\n",
        )
        .unwrap();

        let app = crate::app::configure_with_root(dir.path())
            .for_testing(env!("CARGO_MANIFEST_DIR"))
            .with_envs([
                ("APP_ENV", "testing"),
                (
                    "APP_KEY",
                    "base64:dGVzdC1zdG9rZS1kaWFnLWZpbHRlci1rZXktMzJieXRl=",
                ),
                ("DB_CONNECTION", "sqlite"),
                ("DATABASE_URL", "sqlite::memory:"),
            ])
            .create();
        app.command("migrate --force").await.assert_successful();

        app.scope(async || {
            let role = create!(Role {
                handle: "articles_viewer",
                title: "Articles Viewer",
                permissions: json!(["entries.view:articles"]),
            })
            .await
            .expect("create role");
            let state = laravel::resolve::<AppState>().await.expect("resolve state");
            let graph = state.content_store.load();

            let articles_only = EditorSession {
                user_id: 1,
                is_super_admin: false,
                roles: vec![role],
                active_site: "en".to_owned(),
                draft_only_policy: false,
            };

            let mut diags = vec![
                diag("./content/collections/articles/en/ok.md"),
                diag("/content/collections/pages/en/secret.md"),
                diag("./content/collections/pages/en/secret2.md"),
                diag("/config/stoke.yaml"),
                diag("./config/stoke.yaml"),
                diag("templates/articles/show.html"),
                diag("./templates/articles/show.html"),
                diag("/Volumes/1TB/Sites/stoke/templates/secret.html"),
                diag("storage/private/internal.log"),
                diag(""),
            ];

            filter_diagnostics_for_session(&mut diags, &graph, &articles_only);
            let kept: Vec<&str> = diags.iter().map(|d| d.file.as_str()).collect();
            assert_eq!(
                kept,
                vec![
                    "./content/collections/articles/en/ok.md",
                    "templates/articles/show.html",
                    "./templates/articles/show.html",
                ]
            );
        })
        .await;
    }
}
