//! Control Panel Collection Index, Bulk Actions, Entry Editor, Slideout JSON & Structured Tree Handlers (`T4.5`, `T4.6`, `T4.7`, `T4.8`, `T4.9`).
//!
//! Endpoints:
//! - `GET  /cp/collections/{handle}` — Paginated Collection Index with search, status/blueprint/site filters,
//!   sorting, MCP origin badges, backlink metadata, and Inertia partial reload support (`only: ['entries', 'filters']`)
//! - `POST /cp/collections/{handle}/bulk` — Bulk publish, move to draft, or delete (with RBAC, site isolation,
//!   and fail-closed backlink guard + optional link stripping)
//! - `GET  /cp/collections/{handle}/tree` — Hierarchical Page Tree view for structured collections (`T4.9`)
//! - `PUT  /cp/collections/{handle}/tree` — Persist structured collection tree with cycle/depth/isolation checks
//!   and immediate `{parent_uri}` URI recomputation (`T4.9`)
//! - `GET  /cp/collections/{handle}/create` — Entry Editor in create mode with compiled Draft 2020-12 JSON Schema
//! - `POST /cp/collections/{handle}` — Create entry (Inertia redirect or `201` JSON for Slideout create)
//! - `GET  /cp/collections/{handle}/entries/{id}` — Entry Editor (Inertia page) OR JSON payload (`Accept: application/json`)
//!   for Craft 5-style stacked `SlideoutDrawer`
//! - `PUT  /cp/collections/{handle}/entries/{id}` — Update entry with Blueprint validation, `to_invalid_input` dot-path
//!   errors, ETag check, and JSON response support for `SlideoutDrawer`
//! - `DELETE /cp/collections/{handle}/entries/{id}` — Single entry delete with backlink guard
//! - `GET  /cp/api/relations/entries` — Authenticated RBAC-scoped entry search for `EntriesRelationField` & `LinkField`

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::broadcast;
use laravel::container::Inject;
use laravel::db;
use laravel::http::header::{CACHE_CONTROL, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Json, Redirect, Request, Response, StatusCode};
use laravel::inertia::{self, Inertia, props};
use laravel::model::create;
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::models::{
    CollectionConfig, CollectionTree, Entry, MAX_TREE_DEPTH, ModelError, SortDirection, TreeNode,
};
use stoke_core::query::EntryQuery;
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, CoercionOptions, EntryStatus, FieldDefinition, FieldType,
    FieldValue, GraphSchemaHints, MAX_NESTING_DEPTH, ResolvedField, SectionPlacement,
    compile_blueprint_to_json_schema,
};
use stoke_core::search::{MAX_SEARCH_QUERY_CHARS, SearchIndex};
use stoke_core::store::{ContentGraph, StoreError, UpsertEntryInput};
use stoke_media::preset_url;
use tokio::sync::OnceCell;

use crate::compat::workflow::chrono_to_jiff;
use crate::compat::inertia::{FieldError, live_on_private, render_cp, to_invalid_input};
use crate::events::EntrySaved;
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::http::handlers::cp::revisions::{
    ProvisionalAutosaveDto, delete_all_autosaves_for_entry, delete_user_autosave,
    load_entry_revision_summary, record_entry_revision_best_effort,
};
use crate::http::handlers::cp::shared::{
    ACTIVE_SITE_SESSION_KEY, extract_site_domain, initials_for_name, project_shared_user,
};
use crate::http::handlers::cp::sites::{
    EntryLocalizationDto, delete_localization_states_for_entry, load_localization_context_for_entry,
    load_outdated_counts_for_entries, sync_origin_entry_lineage, walk_to_root_origin,
};
use crate::http::handlers::cp::workflows::{
    EditorialReviewSummaryDto, EntryScheduleDto, MAX_NOTE_CHARS, ReviewerOptionDto,
    cancel_open_reviews_for_entry, cleanup_entry_workflows_on_delete,
    create_review_for_new_entry, create_schedule_for_new_entry, current_wall_utc,
    load_eligible_reviewers, load_entry_workflow_context, user_is_eligible_reviewer,
};
use crate::workflows::cancel_active_schedule_for_entry;
use crate::models::{AuditLog, EditorialReview, Role, User};
use crate::state::AppState;

const DEFAULT_PER_PAGE: usize = 14;
const MAX_PER_PAGE: usize = 100;
const MAX_BULK_IDS: usize = 200;
const MAX_RELATION_RESULTS: usize = 25;
const MAX_TREE_NODES: usize = 2_000;

/// Default warm-studio palette presets injected into `ColorField` so React components contain zero hardcoded hex literals.
const DEFAULT_COLOR_PRESETS: &[&str] = &[
    "#C84E1D", "#F07542", "#047857", "#B45309", "#4F46E5", "#6D5CE7", "#DC2626", "#1C1917",
    "#57534E", "#FAFAF9",
];

// ============================================================================
// Shared DTOs (Collection Index, Bulk Actions, Entry Editor, Relations)
// ============================================================================

/// Backlink summary pointing from a referencing entry to a target entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryBacklinkDto {
    pub entry_id: String,
    pub title: String,
    pub collection: String,
    pub collection_title: String,
    pub field: String,
    pub url: String,
}

/// Collection Index table row DTO (`GET /cp/collections/{handle}`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionEntryRowDto {
    pub id: String,
    pub title: String,
    pub slug: String,
    pub uri: Option<String>,
    pub blueprint: String,
    pub blueprint_title: String,
    pub status: String,
    pub origin: String,
    pub origin_label: String,
    pub author_name: String,
    pub author_initials: String,
    pub updated_at: String,
    pub updated_label: String,
    pub updated_relative: String,
    pub published_at: Option<String>,
    pub source_path: String,
    pub etag: String,
    pub edit_url: String,
    pub backlinks: Vec<EntryBacklinkDto>,
}

/// Paginated entries response matching `PaginatedResult` ergonomics.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatedEntriesDto {
    pub items: Vec<CollectionEntryRowDto>,
    pub total: usize,
    pub page: usize,
    pub per_page: usize,
    pub total_pages: usize,
    pub has_prev: bool,
    pub has_next: bool,
}

/// Active filter/sort state echoed to `Entries/Index.tsx` for URL & partial reload syncing.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionFiltersDto {
    pub q: String,
    pub status: String,
    pub blueprint: String,
    pub site: String,
    pub sort: String,
    pub dir: String,
    pub page: usize,
    pub per_page: usize,
}

/// Collection Blueprint option shown in filter dropdowns & create switcher.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionBlueprintOptionDto {
    pub key: String,
    pub handle: String,
    pub title: String,
    pub icon: Option<String>,
    pub color: Option<String>,
}

/// Site option available for a collection.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionSiteOptionDto {
    pub handle: String,
    pub name: String,
    pub locale: String,
    pub code: String,
}

/// User RBAC permissions scoped to the current collection.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionPermissionsDto {
    pub can_create: bool,
    pub can_edit: bool,
    pub can_publish: bool,
    pub can_delete: bool,
}

/// Collection metadata header DTO for `Entries/Index.tsx` & `Entries/Edit.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionMetaDto {
    pub handle: String,
    pub title: String,
    pub singular_title: String,
    pub route: Option<String>,
    pub dated: bool,
    pub structured: bool,
    pub sort_field: Option<String>,
    pub sort_dir: String,
    pub content_dir: String,
    pub create_url: String,
    pub index_url: String,
    pub bulk_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree_url: Option<String>,
    pub blueprints: Vec<CollectionBlueprintOptionDto>,
    pub sites: Vec<CollectionSiteOptionDto>,
    pub permissions: CollectionPermissionsDto,
}

/// Resolved global Block definition attached to `replicator` and `aesop` fields (`T4.8`, `T4.9`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBlockDto {
    pub handle: String,
    pub title: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub fields: Vec<ResolvedFieldDto>,
}

/// Resolved field definition passed to `BlueprintForm` & `FieldRenderer`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedFieldDto {
    pub handle: String,
    pub display: String,
    #[serde(rename = "type")]
    pub field_type: String,
    pub instructions: Option<String>,
    pub required: bool,
    pub localizable: bool,
    pub width: u8,
    pub is_multiple: bool,
    pub default_value: Option<Value>,
    pub validate: Vec<Value>,
    pub show_when: Option<Value>,
    pub hide_when: Option<Value>,
    pub config: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<ResolvedFieldDto>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<ResolvedBlockDto>,
}

/// Blueprint section (tab or sidebar) passed to `BlueprintForm`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintSectionDto {
    pub key: String,
    pub display: String,
    pub placement: String,
    pub fields: Vec<ResolvedFieldDto>,
}

/// Full resolved Blueprint descriptor passed to `Entries/Edit.tsx` & `SlideoutDrawer`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedBlueprintDto {
    pub key: String,
    pub handle: String,
    pub namespace: String,
    pub title: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub sections: Vec<BlueprintSectionDto>,
}

/// Hydrated entry summary used by `ElementChip`, `ElementCard`, `EntriesRelationField`, and `LinkField`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ElementSummaryDto {
    pub id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub slug: String,
    pub collection: String,
    pub collection_title: String,
    pub blueprint: String,
    pub blueprint_title: String,
    pub blueprint_icon: Option<String>,
    pub blueprint_color: Option<String>,
    pub status: String,
    pub uri: Option<String>,
    pub excerpt: Option<String>,
    pub avatar_url: Option<String>,
    pub initials: String,
    pub edit_url: String,
    pub json_url: String,
}

/// Hydrated taxonomy term summary used by `TermsRelationField`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermSummaryDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub taxonomy: String,
    pub taxonomy_title: String,
    pub entry_count: usize,
}

/// Multi-site locale status entry for the Entry Editor locale switcher & inspector.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryLocaleDto {
    pub site: String,
    pub locale: String,
    pub code: String,
    pub name: String,
    pub is_origin: bool,
    pub is_current: bool,
    pub status: Option<String>,
    pub entry_id: Option<String>,
    pub edit_url: Option<String>,
    pub outdated_count: usize,
}

/// Entry payload rendered in `Entries/Edit.tsx` and returned from Slideout JSON endpoints.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryEditorDataDto {
    pub id: Option<String>,
    pub collection: String,
    pub blueprint: String,
    pub site: String,
    pub origin_id: Option<String>,
    pub slug: String,
    pub uri: Option<String>,
    pub parent_uri: Option<String>,
    pub status: String,
    pub published_at: Option<String>,
    pub updated_at: Option<String>,
    pub updated_label: Option<String>,
    pub updated_by: Option<String>,
    pub source_path: String,
    pub etag: Option<String>,
    pub data: Value,
    pub body_markdown: String,
    pub backlinks: Vec<EntryBacklinkDto>,
}

/// Pre-hydrated relation maps so initial editor render needs zero extra fetches.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HydratedRelationsDto {
    pub entries: HashMap<String, ElementSummaryDto>,
    pub terms: HashMap<String, TermSummaryDto>,
    pub assets: HashMap<String, crate::http::handlers::cp::assets::AssetItemDto>,
}

/// Complete Entry Editor payload shared between Inertia pages and JSON Slideout fetches.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryEditorPayloadDto {
    pub mode: String,
    pub collection: CollectionMetaDto,
    pub blueprint: ResolvedBlueprintDto,
    pub json_schema: Value,
    pub entry: EntryEditorDataDto,
    pub locales: Vec<EntryLocaleDto>,
    pub hydrated_relations: HydratedRelationsDto,
    pub color_presets: Vec<String>,
    pub submit_url: String,
    pub delete_url: Option<String>,
    pub revision_count: usize,
    pub provisional_autosave: Option<ProvisionalAutosaveDto>,
    pub active_schedule: Option<EntryScheduleDto>,
    pub active_review: Option<EditorialReviewSummaryDto>,
    pub latest_feedback_review: Option<EditorialReviewSummaryDto>,
    pub reviewers: Vec<ReviewerOptionDto>,
    pub localization: EntryLocalizationDto,
}

/// Structured Collection Tree node DTO rendered by `Entries/Tree.tsx` (`T4.9`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionTreeNodeDto {
    pub entry_id: String,
    pub title: String,
    pub slug: String,
    pub uri: String,
    pub status: String,
    pub blueprint_title: String,
    pub updated_label: String,
    pub updated_relative: String,
    pub edit_url: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_orphan: bool,
    pub children: Vec<CollectionTreeNodeDto>,
}

/// Complete Structured Collection Tree payload shared between Inertia & JSON (`T4.9`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionTreePayloadDto {
    pub collection: CollectionMetaDto,
    pub site: String,
    pub site_domain: String,
    pub route_pattern: String,
    pub max_depth: usize,
    pub total_pages: usize,
    pub etag: Option<String>,
    pub save_url: String,
    pub tree: Vec<CollectionTreeNodeDto>,
}

// ============================================================================
// Request Payloads
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkActionPayload {
    action: String,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    force: bool,
    #[serde(default, alias = "remove_links")]
    remove_links: bool,
    #[serde(default)]
    site: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveEntryPayload {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "published_at")]
    published_at: Option<String>,
    #[serde(default, alias = "publish_at")]
    publish_at: Option<String>,
    #[serde(default, alias = "reviewer_id")]
    reviewer_id: Option<i64>,
    #[serde(default, alias = "notes")]
    note: Option<String>,
    #[serde(default)]
    blueprint: Option<String>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default, alias = "origin_id")]
    origin_id: Option<String>,
    #[serde(default)]
    data: Map<String, Value>,
    #[serde(default, alias = "body_markdown")]
    body_markdown: Option<String>,
    #[serde(default, alias = "expected_etag")]
    expected_etag: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct DeleteEntryPayload {
    #[serde(default)]
    force: bool,
    #[serde(default, alias = "remove_links")]
    remove_links: bool,
    #[serde(default, alias = "expected_etag")]
    expected_etag: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateTreePayload {
    #[serde(default)]
    site: Option<String>,
    #[serde(default, alias = "expected_etag")]
    expected_etag: Option<String>,
    #[serde(default)]
    tree: Vec<IncomingTreeNode>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IncomingTreeNode {
    #[serde(alias = "entry_id", alias = "entryId")]
    entry: String,
    #[serde(default)]
    children: Vec<IncomingTreeNode>,
}

// ============================================================================
// Internal Helpers (RBAC, Formatting, Query Parsing, DTO Building)
// ============================================================================

pub(crate) async fn load_user_roles(user: &User) -> Vec<Role> {
    if user.is_super_admin {
        return Vec::new();
    }
    if let Some(loaded) = user.roles.try_loaded() {
        loaded.to_vec()
    } else {
        user.roles().get().await.unwrap_or_default()
    }
}

pub(crate) fn roles_allow_permission(
    user: &User,
    roles: &[Role],
    permission: &str,
    scope: Option<&str>,
) -> bool {
    if user.is_super_admin {
        return true;
    }
    roles.iter().any(|role| {
        role.permissions_iter()
            .any(|granted| User::permission_matches(granted, permission, scope))
    })
}

pub(crate) fn roles_allow_any(
    user: &User,
    roles: &[Role],
    permissions: &[&str],
    scope: Option<&str>,
) -> bool {
    permissions
        .iter()
        .any(|perm| roles_allow_permission(user, roles, perm, scope))
}

pub(crate) fn wants_json_api(request: &Request) -> bool {
    let is_inertia = request.header("x-inertia").is_some();
    (request.wants_json() || request.expects_json()) && !is_inertia
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn forbidden_response(
    user: &User,
    request: &Request,
    cp_prefix: &str,
    permission: &str,
    scope: Option<&str>,
    resource: &str,
    permission_label: &str,
    locked_section: Option<&str>,
) -> Response {
    let effective_permission = match scope {
        Some(s) => format!("{permission}:{s}"),
        None => permission.to_owned(),
    };

    if wants_json_api(request) {
        return json_no_store(
            StatusCode::FORBIDDEN,
            json!({
                "error": "forbidden",
                "permission": effective_permission,
                "resource": resource,
                "message": format!("You do not have permission to {permission_label}."),
            }),
        );
    }

    if let Some(inertia) = request.inertia() {
        let shared_user = project_shared_user(user).await;
        return inertia
            .render(
                "Errors/Forbidden",
                props! {
                    resource => resource,
                    permission => effective_permission,
                    permissionLabel => permission_label,
                    roleSummary => shared_user.primary_role,
                    backUrl => cp_prefix,
                    backLabel => "Home",
                    lockedSection => locked_section,
                },
            )
            .with_status(StatusCode::FORBIDDEN)
            .into_response();
    }

    (
        StatusCode::FORBIDDEN,
        format!("Forbidden: missing permission `{effective_permission}`."),
    )
        .into_response()
}

pub(crate) fn not_found_response(request: &Request, message: &str) -> Response {
    if wants_json_api(request) {
        return json_no_store(
            StatusCode::NOT_FOUND,
            json!({
                "error": "not_found",
                "message": message,
            }),
        );
    }
    (StatusCode::NOT_FOUND, message.to_owned()).into_response()
}

/// Extracts and normalizes an ETag token from HTTP `If-Match` (stripping optional weak `W/` prefix
/// and surrounding quotes) and/or request body `expected_etag`.
///
/// Fails closed if BOTH `If-Match` and `expected_etag` are provided with conflicting values
/// (returning `Err(header_etag)` so callers immediately reject the ambiguous request with `409`).
pub(crate) fn resolve_expected_etag(
    request: &Request,
    body_expected_etag: Option<&str>,
) -> Result<Option<String>, String> {
    let normalize = |raw: &str| -> Option<String> {
        let trimmed = raw.trim();
        let without_weak = trimmed
            .strip_prefix("W/")
            .or_else(|| trimmed.strip_prefix("w/"))
            .unwrap_or(trimmed)
            .trim();
        let unquoted = without_weak
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(without_weak)
            .trim();
        if unquoted.is_empty() || unquoted == "*" {
            None
        } else {
            Some(unquoted.to_owned())
        }
    };

    let header_etag = request.header("if-match").and_then(normalize);
    let body_etag = body_expected_etag.and_then(normalize);

    match (header_etag, body_etag) {
        (Some(h), Some(b)) if h != b => Err(h),
        (Some(h), _) => Ok(Some(h)),
        (None, Some(b)) => Ok(Some(b)),
        (None, None) => Ok(None),
    }
}

/// Latest persisted remote snapshot attached to HTTP `409 Conflict` responses (`T5.3`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictLatestEntryDto {
    pub id: String,
    pub slug: String,
    pub status: String,
    pub published_at: Option<String>,
    pub updated_at: String,
    pub updated_relative: String,
    pub updated_by: Option<String>,
    pub etag: String,
    pub data: Value,
    pub body_markdown: String,
    pub hydrated_relations: HydratedRelationsDto,
}

/// Builds a rich HTTP `409 Conflict` JSON response carrying the latest persisted entry snapshot
/// (`latest`) so the Entry Editor can open the non-destructive conflict modal & field review drawer
/// (`frame:5gdd8s0umz`, `frame:o2iajxn4qe`) without modifying disk.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_etag_conflict_response(
    state: &AppState,
    collection_cfg: &CollectionConfig,
    entry_id: &str,
    expected: String,
    actual: Option<String>,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
) -> Response {
    let latest_graph = state.content_store.load();
    let latest_entry = latest_graph
        .entries_by_id
        .get(entry_id)
        .filter(|e| e.collection == collection_cfg.handle);

    let latest = if let Some(remote) = latest_entry {
        let bp = resolve_blueprint_for_collection(&latest_graph, collection_cfg, Some(&remote.blueprint));
        let blueprint_dto = resolve_blueprint_dto(&latest_graph, &bp);
        let all_fields: Vec<ResolvedFieldDto> = blueprint_dto
            .sections
            .iter()
            .flat_map(|s| s.fields.iter().cloned())
            .collect();

        let data_value = build_effective_editor_data(&latest_graph, remote, &all_fields);
        let mut hydrated_entries = HashMap::new();
        let mut hydrated_terms = HashMap::new();
        hydrate_relations_for_data(
            &latest_graph,
            &all_fields,
            &data_value,
            &remote.site,
            cp_prefix,
            user,
            roles,
            &mut hydrated_entries,
            &mut hydrated_terms,
        );
        let mut asset_paths = Vec::new();
        collect_asset_paths_for_data(&all_fields, &data_value, &mut asset_paths);
        let hydrated_assets = crate::http::handlers::cp::assets::hydrate_assets_map(
            state,
            &latest_graph,
            &asset_paths,
            cp_prefix,
        )
        .await;

        let now = Utc::now();
        let elapsed_secs = now.signed_duration_since(remote.updated_at).num_seconds().max(0);
        let updated_relative = if elapsed_secs < 60 {
            format!("{elapsed_secs}s ago")
        } else {
            format_relative_time(remote.updated_at, now)
        };

        Some(ConflictLatestEntryDto {
            id: remote.id.clone(),
            slug: remote.slug.clone(),
            status: status_slug(remote.status).to_owned(),
            published_at: remote.published_at.map(|dt| dt.to_rfc3339()),
            updated_at: remote.updated_at.to_rfc3339(),
            updated_relative,
            updated_by: remote.updated_by.clone(),
            etag: remote.content_hash.clone(),
            data: data_value,
            body_markdown: remote.body_markdown.clone().unwrap_or_default(),
            hydrated_relations: HydratedRelationsDto {
                entries: hydrated_entries,
                terms: hydrated_terms,
                assets: hydrated_assets,
            },
        })
    } else {
        None
    };

    json_no_store(
        StatusCode::CONFLICT,
        json!({
            "error": "etag_mismatch",
            "expected": expected,
            "actual": actual,
            "message": "Saving now would overwrite changes made since you opened this draft.",
            "latest": latest,
        }),
    )
}

/// Builds the editor's effective JSON data map for `entry`, resolving non-localizable fields
/// from the root origin when `entry.origin_id.is_some()` so localized editors display live
/// synced values without mutating the localized flat file (`T5.8`).
pub(crate) fn build_effective_editor_data(
    graph: &ContentGraph,
    entry: &Entry,
    fields: &[ResolvedFieldDto],
) -> Value {
    let mut data_map = Map::new();
    for (k, v) in &entry.data {
        if let Ok(jv) = v.to_json_value() {
            data_map.insert(k.clone(), jv);
        }
    }

    if entry.origin_id.is_some() {
        for field in fields {
            if !field.localizable && field.handle != "slug" {
                let inherited = graph.resolve_entry_field(entry, &field.handle);
                if let Ok(jv) = inherited.to_json_value() {
                    data_map.insert(field.handle.clone(), jv);
                }
            }
        }
    }

    Value::Object(data_map)
}

pub(crate) fn json_no_store(status: StatusCode, body: impl Serialize) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

pub(crate) fn parse_query_map(request: &Request) -> HashMap<String, String> {
    let raw = request.uri().query().unwrap_or("");
    url::form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

pub(crate) fn resolve_site(state: &AppState, session: &Session, requested: Option<&str>) -> String {
    let config = state.content_store.config();
    if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty())
        && config.sites.iter().any(|s| s.handle == req)
    {
        return req.to_owned();
    }
    if let Some(sess) = session.get::<String>(ACTIVE_SITE_SESSION_KEY)
        && config.sites.iter().any(|s| s.handle == sess)
    {
        return sess;
    }
    config
        .default_site()
        .map_or_else(|| "default".to_owned(), |s| s.handle.clone())
}

pub(crate) fn status_slug(status: EntryStatus) -> &'static str {
    match status {
        EntryStatus::Draft => "draft",
        EntryStatus::InReview => "in_review",
        EntryStatus::Scheduled => "scheduled",
        EntryStatus::Published => "published",
        EntryStatus::Archived => "archived",
    }
}

fn parse_status(raw: &str) -> Option<EntryStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "draft" => Some(EntryStatus::Draft),
        "in_review" => Some(EntryStatus::InReview),
        "scheduled" => Some(EntryStatus::Scheduled),
        "published" => Some(EntryStatus::Published),
        "archived" => Some(EntryStatus::Archived),
        _ => None,
    }
}

fn singularize_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.eq_ignore_ascii_case("changelog") {
        return "Changelog entry".to_owned();
    }
    if let Some(stem) = trimmed.strip_suffix("ies")
        && stem.len() >= 2
    {
        return format!("{stem}y");
    }
    if let Some(stem) = trimmed.strip_suffix('s')
        && !trimmed.ends_with("ss")
        && stem.len() >= 2
    {
        return stem.to_owned();
    }
    trimmed.to_owned()
}

pub(crate) fn entry_display_title(entry: &Entry) -> String {
    for key in ["title", "name", "heading"] {
        if let Some(FieldValue::String(s)) = entry.data.get(key)
            && !s.trim().is_empty()
        {
            return s.clone();
        }
    }
    entry.slug.clone()
}

fn entry_subtitle(entry: &Entry) -> Option<String> {
    for key in ["role", "subtitle", "tagline", "job_title", "position"] {
        if let Some(FieldValue::String(s)) = entry.data.get(key)
            && !s.trim().is_empty()
        {
            return Some(s.clone());
        }
    }
    None
}

fn entry_excerpt(entry: &Entry) -> Option<String> {
    for key in ["excerpt", "summary", "bio", "description"] {
        if let Some(FieldValue::String(s)) = entry.data.get(key) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                let truncated: String = trimmed.chars().take(140).collect();
                return Some(if trimmed.chars().count() > 140 {
                    format!("{truncated}…")
                } else {
                    truncated
                });
            }
        }
    }
    None
}

fn entry_avatar_url(entry: &Entry, cp_prefix: &str, is_public_disk: bool) -> Option<String> {
    for key in ["avatar", "photo", "image", "featured_image", "cover_image"] {
        if let Some(FieldValue::String(path)) = entry.data.get(key) {
            let clean = path.trim().trim_start_matches('/');
            if !clean.is_empty() && !clean.contains("..") {
                if is_public_disk {
                    return Some(preset_url("thumb", clean));
                }
                let encoded = crate::http::handlers::cp::assets::encode_url_path(clean);
                return Some(format!("{cp_prefix}/assets/file/{encoded}"));
            }
        }
    }
    None
}

pub(crate) fn format_table_timestamp(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let today = now.date_naive();
    let date = ts.date_naive();
    if date == today {
        return format!("Today, {}", ts.format("%H:%M"));
    }
    if let Some(yesterday) = today.pred_opt()
        && date == yesterday
    {
        return format!("Yesterday, {}", ts.format("%H:%M"));
    }
    ts.format("%b %d, %H:%M").to_string()
}

pub(crate) fn format_relative_time(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let delta = now.signed_duration_since(ts);
    let secs = delta.num_seconds();
    if secs < 60 {
        return "Just now".to_owned();
    }
    let mins = delta.num_minutes();
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = delta.num_hours();
    if hours < 24 {
        return format!("{hours}h ago");
    }
    let days = delta.num_days();
    if days == 1 {
        return "Yesterday".to_owned();
    }
    ts.format("%b %d").to_string()
}

fn site_locale_code(locale: &str, handle: &str) -> String {
    let base = locale.split(['-', '_']).next().unwrap_or(handle).trim();
    if base.is_empty() {
        handle.to_ascii_uppercase()
    } else {
        base.to_ascii_uppercase()
    }
}

fn field_value_contains_ref(val: &FieldValue, target_id: &str, target_slug: &str) -> bool {
    match val {
        FieldValue::String(s) => s == target_id || (!target_slug.is_empty() && s == target_slug),
        FieldValue::List(items) => items
            .iter()
            .any(|item| field_value_contains_ref(item, target_id, target_slug)),
        FieldValue::Map(map) => map
            .values()
            .any(|v| field_value_contains_ref(v, target_id, target_slug)),
        FieldValue::Replicator(blocks) => blocks.iter().any(|b| {
            b.values
                .values()
                .any(|v| field_value_contains_ref(v, target_id, target_slug))
        }),
        FieldValue::Aesop(nodes) => nodes.iter().any(|n| match n {
            stoke_core::schema::AesopNode::Prose { node } => {
                let raw = node.to_string();
                raw.contains(target_id) || (!target_slug.is_empty() && raw.contains(target_slug))
            }
            stoke_core::schema::AesopNode::Set { values, .. } => values
                .values()
                .any(|v| field_value_contains_ref(v, target_id, target_slug)),
        }),
        _ => false,
    }
}

fn find_referencing_fields(source: &Entry, target: &Entry) -> Vec<String> {
    let mut fields = Vec::new();
    for (handle, value) in &source.data {
        if field_value_contains_ref(value, &target.id, &target.slug) {
            fields.push(handle.clone());
        }
    }
    if fields.is_empty()
        && let Some(body) = source.body_markdown.as_deref()
        && (body.contains(&target.id)
            || target.uri.as_deref().is_some_and(|u| body.contains(u))
            || body.contains(&target.slug))
    {
        fields.push("body".to_owned());
    }
    if fields.is_empty() {
        fields.push("reference".to_owned());
    }
    fields
}

pub(crate) fn collect_backlinks_for_targets(
    graph: &ContentGraph,
    target_ids: &[String],
    cp_prefix: &str,
) -> Vec<EntryBacklinkDto> {
    let target_set: HashSet<&str> = target_ids.iter().map(String::as_str).collect();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out: Vec<EntryBacklinkDto> = Vec::new();

    for target_id in target_ids {
        let Some(target_entry) = graph.entries_by_id.get(target_id) else {
            continue;
        };
        let Some(referencing_ids) = graph.backlinks.get(target_id) else {
            continue;
        };
        for ref_id in referencing_ids {
            if target_set.contains(ref_id.as_str()) {
                continue;
            }
            let Some(source_entry) = graph.entries_by_id.get(ref_id) else {
                continue;
            };
            let col_title = graph
                .collections
                .get(&source_entry.collection)
                .map_or_else(|| source_entry.collection.clone(), |c| c.title.clone());
            let title = entry_display_title(source_entry);
            let url = format!(
                "{cp_prefix}/collections/{}/entries/{}",
                source_entry.collection, source_entry.id
            );
            for field in find_referencing_fields(source_entry, target_entry) {
                if seen.insert((source_entry.id.clone(), field.clone())) {
                    out.push(EntryBacklinkDto {
                        entry_id: source_entry.id.clone(),
                        title: title.clone(),
                        collection: source_entry.collection.clone(),
                        collection_title: col_title.clone(),
                        field,
                        url: url.clone(),
                    });
                }
            }
        }
    }

    out.sort_by(|a, b| {
        a.title
            .cmp(&b.title)
            .then_with(|| a.field.cmp(&b.field))
            .then_with(|| a.entry_id.cmp(&b.entry_id))
    });
    out
}

fn blueprints_for_collection(
    graph: &ContentGraph,
    collection: &CollectionConfig,
) -> Vec<CollectionBlueprintOptionDto> {
    let prefix = format!("collections/{}", collection.handle);
    let mut list: Vec<CollectionBlueprintOptionDto> = graph
        .blueprints
        .iter()
        .filter(|(key, bp)| {
            bp.namespace == prefix
                || collection.default_blueprint.as_deref() == Some(key.as_str())
                || collection.default_blueprint.as_deref() == Some(bp.handle.as_str())
        })
        .map(|(key, bp)| CollectionBlueprintOptionDto {
            key: key.clone(),
            handle: bp.handle.clone(),
            title: bp.title.clone(),
            icon: bp.icon.clone(),
            color: bp.color.clone(),
        })
        .collect();
    list.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.key.cmp(&b.key)));
    list.dedup_by(|a, b| a.key == b.key);
    list
}

fn build_collection_meta(
    state: &AppState,
    graph: &ContentGraph,
    collection: &CollectionConfig,
    user: &User,
    roles: &[Role],
) -> CollectionMetaDto {
    let config = state.content_store.config();
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let sites: Vec<CollectionSiteOptionDto> = config
        .sites
        .iter()
        .filter(|s| collection.sites.is_empty() || collection.sites.iter().any(|h| h == &s.handle))
        .map(|s| CollectionSiteOptionDto {
            handle: s.handle.clone(),
            name: s.name.clone(),
            locale: s.locale.clone(),
            code: site_locale_code(&s.locale, &s.handle),
        })
        .collect();

    let scope = Some(collection.handle.as_str());
    let permissions = CollectionPermissionsDto {
        can_create: roles_allow_any(user, roles, &["entries.create", "entries.edit"], scope),
        can_edit: roles_allow_permission(user, roles, "entries.edit", scope),
        can_publish: roles_allow_permission(user, roles, "entries.publish", scope),
        can_delete: roles_allow_permission(user, roles, "entries.delete", scope),
    };

    CollectionMetaDto {
        handle: collection.handle.clone(),
        title: collection.title.clone(),
        singular_title: singularize_title(&collection.title),
        route: collection.route.clone(),
        dated: collection.dated,
        structured: collection.structured,
        sort_field: collection.sort_field.clone(),
        sort_dir: match collection.sort_dir {
            SortDirection::Asc => "asc".to_owned(),
            SortDirection::Desc => "desc".to_owned(),
        },
        content_dir: format!("content/collections/{}/", collection.handle),
        create_url: format!("{cp_prefix}/collections/{}/create", collection.handle),
        index_url: format!("{cp_prefix}/collections/{}", collection.handle),
        bulk_url: format!("{cp_prefix}/collections/{}/bulk", collection.handle),
        tree_url: if collection.structured {
            Some(format!("{cp_prefix}/collections/{}/tree", collection.handle))
        } else {
            None
        },
        blueprints: blueprints_for_collection(graph, collection),
        sites,
        permissions,
    }
}

pub(crate) fn build_element_summary(
    graph: &ContentGraph,
    entry: &Entry,
    cp_prefix: &str,
) -> ElementSummaryDto {
    let title = entry_display_title(entry);
    let col_title = graph
        .collections
        .get(&entry.collection)
        .map_or_else(|| entry.collection.clone(), |c| c.title.clone());
    let bp = graph
        .blueprints
        .get(&entry.blueprint)
        .or_else(|| {
            let prefixed = format!("collections/{}/{}", entry.collection, entry.blueprint);
            graph.blueprints.get(&prefixed)
        });
    let edit_url = format!(
        "{cp_prefix}/collections/{}/entries/{}",
        entry.collection, entry.id
    );

    ElementSummaryDto {
        id: entry.id.clone(),
        initials: initials_for_name(&title),
        title,
        subtitle: entry_subtitle(entry),
        slug: entry.slug.clone(),
        collection: entry.collection.clone(),
        collection_title: col_title,
        blueprint: entry.blueprint.clone(),
        blueprint_title: bp.map_or_else(|| entry.blueprint.clone(), |b| b.title.clone()),
        blueprint_icon: bp.and_then(|b| b.icon.clone()),
        blueprint_color: bp.and_then(|b| b.color.clone()),
        status: status_slug(entry.status).to_owned(),
        uri: entry.uri.clone(),
        excerpt: entry_excerpt(entry),
        avatar_url: entry_avatar_url(
            entry,
            cp_prefix,
            graph
                .config
                .storage
                .disks
                .get(&graph.config.storage.default_disk)
                .is_none_or(|d| d.visibility.eq_ignore_ascii_case("public")),
        ),
        json_url: edit_url.clone(),
        edit_url,
    }
}

fn extract_group_children_defs(field: &FieldDefinition) -> Vec<FieldDefinition> {
    let Some(raw) = field.config.get("fields") else {
        return Vec::new();
    };
    if let Ok(defs) = serde_json::from_value::<Vec<FieldDefinition>>(raw.clone()) {
        return defs;
    }
    if let Ok(entries) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()) {
        return entries
            .into_iter()
            .filter_map(|entry| match entry {
                BlueprintFieldEntry::Inline(def) => Some(def),
                BlueprintFieldEntry::Import { .. } | BlueprintFieldEntry::Presentation(_) => None,
            })
            .collect();
    }
    Vec::new()
}

fn resolve_blocks_for_field(
    field: &FieldDefinition,
    config_key: &str,
    graph: &ContentGraph,
    depth: usize,
    active_blocks: &mut HashSet<String>,
) -> Vec<ResolvedBlockDto> {
    if depth >= MAX_NESTING_DEPTH {
        return Vec::new();
    }

    let handles: Vec<String> = match field.config.get(config_key) {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => {
            let mut all: Vec<(&String, &Arc<Blueprint>)> = graph.blocks.iter().collect();
            all.sort_by(|(ka, ba), (kb, bb)| ba.title.cmp(&bb.title).then_with(|| ka.cmp(kb)));
            all.into_iter().map(|(k, _)| k.clone()).collect()
        }
    };

    let mut out = Vec::with_capacity(handles.len());
    for handle in handles {
        if active_blocks.contains(&handle) {
            continue;
        }
        let Some(block_bp) = graph.blocks.get(&handle) else {
            continue;
        };
        active_blocks.insert(handle.clone());
        let resolved_fields = block_bp
            .resolve_fields(&graph.fieldsets, &graph.blocks)
            .unwrap_or_default();
        let fields = resolved_fields
            .iter()
            .map(|rf| field_def_to_dto(&rf.field, graph, depth + 1, active_blocks))
            .collect();
        active_blocks.remove(&handle);

        out.push(ResolvedBlockDto {
            handle: block_bp.handle.clone(),
            title: block_bp.title.clone(),
            description: block_bp.description.clone(),
            icon: block_bp.icon.clone(),
            color: block_bp.color.clone(),
            fields,
        });
    }

    out
}

fn field_def_to_dto(
    field: &FieldDefinition,
    graph: &ContentGraph,
    depth: usize,
    active_blocks: &mut HashSet<String>,
) -> ResolvedFieldDto {
    let children = if field.field_type == FieldType::Group && depth < MAX_NESTING_DEPTH {
        extract_group_children_defs(field)
            .iter()
            .map(|child| field_def_to_dto(child, graph, depth + 1, active_blocks))
            .collect()
    } else {
        Vec::new()
    };

    let blocks = match field.field_type {
        FieldType::Replicator => {
            resolve_blocks_for_field(field, "blocks", graph, depth, active_blocks)
        }
        FieldType::Aesop => resolve_blocks_for_field(field, "sets", graph, depth, active_blocks),
        _ => Vec::new(),
    };

    let config_map: Map<String, Value> = field
        .config
        .iter()
        .filter(|(k, _)| k.as_str() != "fields")
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    ResolvedFieldDto {
        handle: field.handle.clone(),
        display: field.display.clone(),
        field_type: field.field_type.as_str().to_owned(),
        instructions: field.instructions.clone(),
        required: field.required,
        localizable: field.localizable,
        width: field.width,
        is_multiple: field.is_multiple(),
        default_value: field
            .default
            .as_ref()
            .and_then(|fv| fv.to_json_value().ok()),
        validate: field
            .validate
            .iter()
            .filter_map(|r| serde_json::to_value(r).ok())
            .collect(),
        show_when: field
            .show_when
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok()),
        hide_when: field
            .hide_when
            .as_ref()
            .and_then(|c| serde_json::to_value(c).ok()),
        config: Value::Object(config_map),
        fields: children,
        blocks,
    }
}

pub(crate) fn resolve_blueprint_dto(graph: &ContentGraph, blueprint: &Blueprint) -> ResolvedBlueprintDto {
    let resolved_fields: Vec<ResolvedField> = blueprint
        .resolve_fields(&graph.fieldsets, &graph.blocks)
        .unwrap_or_default();

    let mut sections_map: IndexMap<String, BlueprintSectionDto> = IndexMap::new();
    for (key, sec) in &blueprint.sections {
        sections_map.insert(
            key.clone(),
            BlueprintSectionDto {
                key: key.clone(),
                display: sec.display.clone(),
                placement: match sec.placement {
                    SectionPlacement::Main => "main".to_owned(),
                    SectionPlacement::Sidebar => "sidebar".to_owned(),
                },
                fields: Vec::new(),
            },
        );
    }

    let mut active_blocks = HashSet::new();
    for rf in &resolved_fields {
        let dto = field_def_to_dto(&rf.field, graph, 0, &mut active_blocks);
        if let Some(sec) = sections_map.get_mut(&rf.section) {
            sec.fields.push(dto);
        } else {
            sections_map.insert(
                rf.section.clone(),
                BlueprintSectionDto {
                    key: rf.section.clone(),
                    display: rf.section.clone(),
                    placement: match rf.placement {
                        SectionPlacement::Main => "main".to_owned(),
                        SectionPlacement::Sidebar => "sidebar".to_owned(),
                    },
                    fields: vec![dto],
                },
            );
        }
    }

    ResolvedBlueprintDto {
        key: blueprint.key(),
        handle: blueprint.handle.clone(),
        namespace: blueprint.namespace.clone(),
        title: blueprint.title.clone(),
        description: blueprint.description.clone(),
        icon: blueprint.icon.clone(),
        color: blueprint.color.clone(),
        sections: sections_map.into_values().collect(),
    }
}

fn fallback_default_blueprint(collection: &CollectionConfig) -> Blueprint {
    let mut sections = IndexMap::new();
    sections.insert(
        "main".to_owned(),
        stoke_core::schema::BlueprintSection {
            display: "Content".to_owned(),
            placement: SectionPlacement::Main,
            fields: vec![
                BlueprintFieldEntry::Inline(FieldDefinition {
                    handle: "title".to_owned(),
                    display: "Title".to_owned(),
                    field_type: FieldType::Text,
                    instructions: None,
                    required: true,
                    localizable: true,
                    width: 100,
                    default: None,
                    validate: Vec::new(),
                    show_when: None,
                    hide_when: None,
                    config: IndexMap::new(),
                }),
                BlueprintFieldEntry::Inline(FieldDefinition {
                    handle: "body".to_owned(),
                    display: "Body".to_owned(),
                    field_type: FieldType::Markdown,
                    instructions: None,
                    required: false,
                    localizable: true,
                    width: 100,
                    default: None,
                    validate: Vec::new(),
                    show_when: None,
                    hide_when: None,
                    config: IndexMap::new(),
                }),
            ],
        },
    );

    Blueprint {
        handle: collection.handle.clone(),
        namespace: format!("collections/{}", collection.handle),
        title: singularize_title(&collection.title),
        description: None,
        icon: None,
        color: None,
        sections,
    }
}

pub(crate) fn resolve_blueprint_for_collection(
    graph: &ContentGraph,
    collection: &CollectionConfig,
    requested_key: Option<&str>,
) -> Blueprint {
    let candidates = [
        requested_key,
        collection.default_blueprint.as_deref(),
    ];
    for candidate in candidates.into_iter().flatten() {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(bp) = graph.blueprints.get(trimmed) {
            return (**bp).clone();
        }
        let prefixed = format!("collections/{}/{trimmed}", collection.handle);
        if let Some(bp) = graph.blueprints.get(&prefixed) {
            return (**bp).clone();
        }
    }

    let ns = format!("collections/{}", collection.handle);
    if let Some((_, bp)) = graph
        .blueprints
        .iter()
        .filter(|(_, bp)| bp.namespace == ns)
        .min_by_key(|(k, _)| *k)
    {
        return (**bp).clone();
    }

    fallback_default_blueprint(collection)
}

/// Validates an explicitly requested `blueprint` key against blueprints registered for `collection`.
///
/// - Absent, empty, or whitespace-only values return `Ok(None)` so callers fall back to the
///   existing entry's blueprint (on update/transition) or collection default (on create).
/// - Non-empty values must resolve to a registered blueprint belonging to `collection` (or match
///   the fallback blueprint when the collection has no registered blueprint files).
/// - Unknown or cross-collection blueprint keys fail closed with a `blueprint` [`FieldError`].
pub(crate) fn resolve_explicit_blueprint_for_collection(
    graph: &ContentGraph,
    collection: &CollectionConfig,
    requested_key: Option<&str>,
    existing_blueprint: Option<&str>,
) -> Result<Option<String>, FieldError> {
    let Some(trimmed) = requested_key.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };

    let expected_ns = format!("collections/{}", collection.handle);
    let belongs_to_collection = |bp: &Blueprint| {
        let key = bp.key();
        bp.namespace == expected_ns
            || collection.default_blueprint.as_deref() == Some(key.as_str())
            || collection.default_blueprint.as_deref() == Some(bp.handle.as_str())
    };

    if let Some(bp) = graph.resolve_collection_blueprint(trimmed, &collection.handle)
        && belongs_to_collection(bp)
    {
        return Ok(Some(bp.key()));
    }

    if blueprints_for_collection(graph, collection).is_empty() {
        if let Some(existing_bp) = existing_blueprint
            && trimmed == existing_bp
        {
            return Ok(Some(existing_bp.to_owned()));
        }
        let fallback_key = format!("collections/{}/{}", collection.handle, collection.handle);
        if trimmed == fallback_key || trimmed == collection.handle {
            return Ok(Some(fallback_key));
        }
    }

    Err(FieldError::new(
        "blueprint",
        format!(
            "Blueprint '{trimmed}' is not registered for collection '{}'.",
            collection.handle
        ),
    ))
}

pub(crate) fn build_graph_hints(state: &AppState, graph: &ContentGraph) -> GraphSchemaHints {
    let config = state.content_store.config();
    let mut collections: Vec<String> = graph.collections.keys().cloned().collect();
    collections.sort();
    let mut taxonomies: Vec<String> = graph.taxonomies.keys().cloned().collect();
    taxonomies.sort();
    let mut disks: Vec<String> = config.storage.disks.keys().cloned().collect();
    disks.sort();
    GraphSchemaHints {
        collections,
        taxonomies,
        disks,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn hydrate_relations_for_data(
    graph: &ContentGraph,
    fields: &[ResolvedFieldDto],
    data: &Value,
    site: &str,
    cp_prefix: &str,
    user: &User,
    roles: &[Role],
    out_entries: &mut HashMap<String, ElementSummaryDto>,
    out_terms: &mut HashMap<String, TermSummaryDto>,
) {
    let Some(obj) = data.as_object() else {
        return;
    };

    for field in fields {
        let Some(val) = obj.get(&field.handle) else {
            continue;
        };
        match field.field_type.as_str() {
            "entries" => {
                let refs = extract_string_refs(val);
                let allowed_cols = extract_config_strings(&field.config, "collections");
                for r in refs {
                    if out_entries.contains_key(&r) {
                        continue;
                    }
                    if let Some(target) = find_entry_by_ref(graph, &r, &allowed_cols, site)
                        && roles_allow_any(
                            user,
                            roles,
                            &["entries.view", "entries.edit", "entries.publish", "entries.create"],
                            Some(&target.collection),
                        )
                    {
                        let summary = build_element_summary(graph, target, cp_prefix);
                        out_entries.insert(r, summary.clone());
                        out_entries.insert(target.id.clone(), summary);
                    }
                }
            }
            "link" => {
                if let Some(link_obj) = val.as_object()
                    && link_obj.get("kind").and_then(Value::as_str) == Some("entry")
                    && let Some(entry_ref) = link_obj.get("entry_id").and_then(Value::as_str)
                    && !out_entries.contains_key(entry_ref)
                {
                    let allowed_cols = extract_config_strings(&field.config, "collections");
                    if let Some(target) = find_entry_by_ref(graph, entry_ref, &allowed_cols, site)
                        && roles_allow_any(
                            user,
                            roles,
                            &["entries.view", "entries.edit", "entries.publish", "entries.create"],
                            Some(&target.collection),
                        )
                    {
                        let summary = build_element_summary(graph, target, cp_prefix);
                        out_entries.insert(entry_ref.to_owned(), summary.clone());
                        out_entries.insert(target.id.clone(), summary);
                    }
                }
            }
            "terms" => {
                let refs = extract_string_refs(val);
                let allowed_tax = extract_config_strings(&field.config, "taxonomies");
                for r in refs {
                    if out_terms.contains_key(&r) {
                        continue;
                    }
                    if let Some(term) = find_term_by_ref(graph, &r, &allowed_tax, site) {
                        let tax_title = graph
                            .taxonomies
                            .get(&term.taxonomy)
                            .map_or_else(|| term.taxonomy.clone(), |t| t.title.clone());
                        let summary = TermSummaryDto {
                            id: term.id.clone(),
                            slug: term.slug.clone(),
                            title: term.title.clone(),
                            taxonomy: term.taxonomy.clone(),
                            taxonomy_title: tax_title,
                            entry_count: 0,
                        };
                        out_terms.insert(r, summary.clone());
                        out_terms.insert(term.slug.clone(), summary);
                    }
                }
            }
            "group" => {
                hydrate_relations_for_data(
                    graph,
                    &field.fields,
                    val,
                    site,
                    cp_prefix,
                    user,
                    roles,
                    out_entries,
                    out_terms,
                );
            }
            "replicator" => {
                if let Some(items) = val.as_array() {
                    for item in items {
                        if let Some(block_type) = item.get("type").and_then(Value::as_str)
                            && let Some(block_def) =
                                field.blocks.iter().find(|b| b.handle == block_type)
                        {
                            hydrate_relations_for_data(
                                graph,
                                &block_def.fields,
                                item,
                                site,
                                cp_prefix,
                                user,
                                roles,
                                out_entries,
                                out_terms,
                            );
                        }
                    }
                }
            }
            "aesop" => {
                if let Some(nodes) = val.as_array() {
                    for node in nodes {
                        if node.get("kind").and_then(Value::as_str) == Some("set")
                            && let Some(set_type) = node.get("type").and_then(Value::as_str)
                            && let Some(values) = node.get("values")
                            && let Some(block_def) =
                                field.blocks.iter().find(|b| b.handle == set_type)
                        {
                            hydrate_relations_for_data(
                                graph,
                                &block_def.fields,
                                values,
                                site,
                                cp_prefix,
                                user,
                                roles,
                                out_entries,
                                out_terms,
                            );
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// Recursively collects all referenced asset relative paths inside a Blueprint's data payload
/// so `AssetField` controls render thumbnails, dimensions, and focal points with zero extra fetches.
pub(crate) fn collect_asset_paths_for_data(
    fields: &[ResolvedFieldDto],
    data: &Value,
    out: &mut Vec<String>,
) {
    let Some(obj) = data.as_object() else {
        return;
    };
    for field in fields {
        let Some(val) = obj.get(&field.handle) else {
            continue;
        };
        match field.field_type.as_str() {
            "asset" => {
                for r in extract_string_refs(val) {
                    let trimmed = r.trim().trim_start_matches('/');
                    if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
                        out.push(trimmed.to_owned());
                    }
                }
            }
            "group" => collect_asset_paths_for_data(&field.fields, val, out),
            "replicator" => {
                if let Some(items) = val.as_array() {
                    for item in items {
                        if let Some(block_type) = item.get("type").and_then(Value::as_str)
                            && let Some(block_def) =
                                field.blocks.iter().find(|b| b.handle == block_type)
                        {
                            collect_asset_paths_for_data(&block_def.fields, item, out);
                        }
                    }
                }
            }
            "aesop" => {
                if let Some(nodes) = val.as_array() {
                    for node in nodes {
                        if node.get("kind").and_then(Value::as_str) == Some("set")
                            && let Some(set_type) = node.get("type").and_then(Value::as_str)
                            && let Some(values) = node.get("values")
                            && let Some(block_def) =
                                field.blocks.iter().find(|b| b.handle == set_type)
                        {
                            collect_asset_paths_for_data(&block_def.fields, values, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn extract_string_refs(val: &Value) -> Vec<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => vec![s.clone()],
        Value::Array(items) => items
            .iter()
            .filter_map(|v| v.as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned))
            .collect(),
        _ => Vec::new(),
    }
}

fn extract_config_strings(config: &Value, key: &str) -> Vec<String> {
    config
        .get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn find_entry_by_ref<'a>(
    graph: &'a ContentGraph,
    reference: &str,
    allowed_cols: &[String],
    site: &str,
) -> Option<&'a Entry> {
    if let Some(entry) = graph.entries_by_id.get(reference)
        && entry.site == site
        && (allowed_cols.is_empty() || allowed_cols.iter().any(|c| c == &entry.collection))
    {
        return Some(entry);
    }
    if let Some(entry) = graph.entries_by_id.values().find(|e| {
        e.slug == reference
            && e.site == site
            && (allowed_cols.is_empty() || allowed_cols.iter().any(|c| c == &e.collection))
    }) {
        return Some(entry.as_ref());
    }
    // Cross-site ID fallback for inherited non-localizable relations (`T5.8`): when a localized
    // entry inherits e.g. `author: <en-author-id>` from its origin site, still hydrate the card.
    graph
        .entries_by_id
        .get(reference)
        .filter(|entry| {
            allowed_cols.is_empty() || allowed_cols.iter().any(|c| c == &entry.collection)
        })
        .map(Arc::as_ref)
}

fn find_term_by_ref<'a>(
    graph: &'a ContentGraph,
    reference: &str,
    allowed_tax: &[String],
    site: &str,
) -> Option<&'a stoke_core::models::Term> {
    if let Some(term) = graph.terms_by_id.get(reference)
        && (allowed_tax.is_empty() || allowed_tax.iter().any(|t| t == &term.taxonomy))
    {
        return Some(term);
    }
    graph.terms_by_id.values().find(|t| {
        t.slug == reference
            && t.site == site
            && (allowed_tax.is_empty() || allowed_tax.iter().any(|tx| tx == &t.taxonomy))
    }).map(Arc::as_ref)
}

async fn build_locales_for_entry(
    state: &AppState,
    graph: &ContentGraph,
    collection: &CollectionConfig,
    current_site: &str,
    entry: Option<&Entry>,
    cp_prefix: &str,
) -> Vec<EntryLocaleDto> {
    let config = state.content_store.config();
    let default_site = config
        .default_site()
        .map_or_else(|| "default".to_owned(), |s| s.handle.clone());

    let root_origin = entry.map(|e| walk_to_root_origin(graph, e));
    let origin_id = root_origin.map(|e| e.id.as_str());

    let mut matched_entries: Vec<(&stoke_core::config::SiteConfig, Option<&Arc<Entry>>)> = config
        .sites
        .iter()
        .filter(|s| collection.sites.is_empty() || collection.sites.iter().any(|h| h == &s.handle))
        .map(|s| {
            let localized = origin_id.and_then(|oid| {
                graph.entries_by_id.values().find(|candidate| {
                    candidate.collection == collection.handle
                        && candidate.site == s.handle
                        && (candidate.id == oid
                            || walk_to_root_origin(graph, candidate).id == oid)
                })
            });
            (s, localized)
        })
        .collect();

    let cluster_ids: Vec<String> = matched_entries
        .iter()
        .filter_map(|(_, loc)| loc.map(|e| e.id.clone()))
        .collect();
    let outdated_counts = load_outdated_counts_for_entries(&cluster_ids).await;

    matched_entries
        .drain(..)
        .map(|(s, localized)| {
            let is_origin = match root_origin {
                Some(root) => localized.is_some_and(|loc| loc.id == root.id) || s.handle == root.site,
                None => s.handle == default_site,
            };
            let outdated_count = localized
                .and_then(|e| outdated_counts.get(&e.id).copied())
                .unwrap_or(0);

            EntryLocaleDto {
                site: s.handle.clone(),
                locale: s.locale.clone(),
                code: site_locale_code(&s.locale, &s.handle),
                name: s.name.clone(),
                is_origin,
                is_current: s.handle == current_site,
                status: localized.map(|e| status_slug(e.status).to_owned()),
                entry_id: localized.map(|e| e.id.clone()),
                edit_url: localized.map(|e| {
                    format!(
                        "{cp_prefix}/collections/{}/entries/{}",
                        collection.handle, e.id
                    )
                }),
                outdated_count,
            }
        })
        .collect()
}

pub(crate) fn color_presets_from_config(state: &AppState) -> Vec<String> {
    let config = state.content_store.config();
    let mut presets = Vec::new();
    let accent = config.brand.accent_hex.trim();
    if !accent.is_empty() {
        presets.push(accent.to_owned());
    }
    for hex in DEFAULT_COLOR_PRESETS {
        if !presets.iter().any(|p| p.eq_ignore_ascii_case(hex)) {
            presets.push((*hex).to_owned());
        }
    }
    presets
}

pub(crate) fn build_default_field_data(fields: &[ResolvedFieldDto]) -> Map<String, Value> {
    let mut out = Map::new();
    for field in fields {
        if let Some(def) = &field.default_value {
            out.insert(field.handle.clone(), def.clone());
            continue;
        }
        let initial = match field.field_type.as_str() {
            "toggle" => Value::Bool(false),
            "checkboxes" => Value::Array(Vec::new()),
            "entries" | "terms" | "select" if field.is_multiple => Value::Array(Vec::new()),
            "replicator" | "aesop" => Value::Array(Vec::new()),
            "group" => Value::Object(build_default_field_data(&field.fields)),
            "text" | "textarea" | "markdown" | "code" => Value::String(String::new()),
            _ => Value::Null,
        };
        out.insert(field.handle.clone(), initial);
    }
    out
}

#[allow(clippy::too_many_arguments)]
async fn build_editor_payload(
    state: &AppState,
    graph: &ContentGraph,
    collection: &CollectionConfig,
    user: &User,
    roles: &[Role],
    site: &str,
    entry_opt: Option<&Entry>,
    requested_blueprint: Option<&str>,
) -> EntryEditorPayloadDto {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let bp = resolve_blueprint_for_collection(
        graph,
        collection,
        entry_opt
            .map(|e| e.blueprint.as_str())
            .or(requested_blueprint),
    );
    let blueprint_dto = resolve_blueprint_dto(graph, &bp);
    let hints = build_graph_hints(state, graph);
    let json_schema = compile_blueprint_to_json_schema(&bp, &graph.fieldsets, &graph.blocks, &hints)
        .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));

    let all_fields: Vec<ResolvedFieldDto> = blueprint_dto
        .sections
        .iter()
        .flat_map(|s| s.fields.iter().cloned())
        .collect();

    let now = Utc::now();
    let (mode, entry_dto, submit_url, delete_url) = match entry_opt {
        Some(entry) => {
            let data_value = build_effective_editor_data(graph, entry, &all_fields);
            let backlinks =
                collect_backlinks_for_targets(graph, std::slice::from_ref(&entry.id), cp_prefix);
            let parent_uri = graph
                .tree_meta_by_entry_id
                .get(&entry.id)
                .map(|meta| meta.parent_uri.clone())
                .filter(|p| !p.is_empty());
            let dto = EntryEditorDataDto {
                id: Some(entry.id.clone()),
                collection: entry.collection.clone(),
                blueprint: bp.key(),
                site: entry.site.clone(),
                origin_id: entry.origin_id.clone(),
                slug: entry.slug.clone(),
                uri: entry.uri.clone(),
                parent_uri,
                status: status_slug(entry.status).to_owned(),
                published_at: entry.published_at.map(|dt| dt.to_rfc3339()),
                updated_at: Some(entry.updated_at.to_rfc3339()),
                updated_label: Some(format!("Saved · {}", format_relative_time(entry.updated_at, now))),
                updated_by: entry.updated_by.clone(),
                source_path: entry.source_path.to_string_lossy().replace('\\', "/"),
                etag: Some(entry.content_hash.clone()),
                data: data_value,
                body_markdown: entry.body_markdown.clone().unwrap_or_default(),
                backlinks,
            };
            let url = format!(
                "{cp_prefix}/collections/{}/entries/{}",
                collection.handle, entry.id
            );
            ("edit".to_owned(), dto, url.clone(), Some(url))
        }
        None => {
            let defaults = build_default_field_data(&all_fields);
            let dto = EntryEditorDataDto {
                id: None,
                collection: collection.handle.clone(),
                blueprint: bp.key(),
                site: site.to_owned(),
                origin_id: None,
                slug: String::new(),
                uri: None,
                parent_uri: None,
                status: "draft".to_owned(),
                published_at: None,
                updated_at: None,
                updated_label: None,
                updated_by: None,
                source_path: format!("content/collections/{}/new-entry.md", collection.handle),
                etag: None,
                data: Value::Object(defaults),
                body_markdown: String::new(),
                backlinks: Vec::new(),
            };
            let url = format!("{cp_prefix}/collections/{}", collection.handle);
            ("create".to_owned(), dto, url, None)
        }
    };

    let mut hydrated_entries = HashMap::new();
    let mut hydrated_terms = HashMap::new();
    hydrate_relations_for_data(
        graph,
        &all_fields,
        &entry_dto.data,
        site,
        cp_prefix,
        user,
        roles,
        &mut hydrated_entries,
        &mut hydrated_terms,
    );
    let mut asset_paths = Vec::new();
    collect_asset_paths_for_data(&all_fields, &entry_dto.data, &mut asset_paths);
    let hydrated_assets =
        crate::http::handlers::cp::assets::hydrate_assets_map(state, graph, &asset_paths, cp_prefix)
            .await;

    let locales = build_locales_for_entry(state, graph, collection, site, entry_opt, cp_prefix).await;
    let (revision_count, provisional_autosave) = match entry_opt {
        Some(entry) => {
            load_entry_revision_summary(&entry.id, &entry.collection, &entry.site, user.id).await
        }
        None => (0, None),
    };
    let (active_schedule, active_review, latest_feedback_review) = match entry_opt {
        Some(entry) => load_entry_workflow_context(&entry.id, &entry.site, user, roles).await,
        None => (None, None, None),
    };
    let reviewers = load_eligible_reviewers(&collection.handle).await;
    let localization = match entry_opt {
        Some(entry) => {
            load_localization_context_for_entry(state, graph, entry, &all_fields, cp_prefix).await
        }
        None => EntryLocalizationDto {
            is_localized: false,
            origin_entry_id: None,
            origin_site: None,
            origin_code: None,
            origin_name: None,
            origin_edit_url: None,
            origin_updated_at: None,
            origin_updated_relative: None,
            origin_updated_by: None,
            non_localizable_fields: all_fields
                .iter()
                .filter(|f| {
                    !f.localizable
                        && f.handle != "slug"
                        && !graph
                            .blueprints
                            .get(&blueprint_dto.key)
                            .and_then(|bp| {
                                bp.resolve_fields(&graph.fieldsets, &graph.blocks)
                                    .ok()
                                    .and_then(|r| {
                                        r.into_iter()
                                            .find(|rf| rf.field.handle == f.handle)
                                            .map(|rf| graph.field_has_nested_localizable(&rf.field))
                                    })
                            })
                            .unwrap_or(false)
                })
                .map(|f| f.handle.clone())
                .collect(),
            outdated_fields: Vec::new(),
        },
    };

    EntryEditorPayloadDto {
        mode,
        collection: build_collection_meta(state, graph, collection, user, roles),
        blueprint: blueprint_dto,
        json_schema,
        entry: entry_dto,
        locales,
        hydrated_relations: HydratedRelationsDto {
            entries: hydrated_entries,
            terms: hydrated_terms,
            assets: hydrated_assets,
        },
        color_presets: color_presets_from_config(state),
        submit_url,
        delete_url,
        revision_count,
        provisional_autosave,
        active_schedule,
        active_review,
        latest_feedback_review,
        reviewers,
        localization,
    }
}

pub(crate) async fn read_json_payload<T: for<'de> Deserialize<'de>>(
    request: &mut Request,
) -> laravel::Result<T> {
    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new(
                "payload",
                format!("Invalid JSON payload: {err}"),
            )],
            None,
        )
        .into()
    })
}

pub(crate) fn map_store_error_to_field_errors(err: &StoreError, collection_title: &str, slug: &str) -> Option<Vec<FieldError>> {
    match err {
        StoreError::ValidationFailed { diagnostics } => {
            let mut field_errors = Vec::with_capacity(diagnostics.len());
            for diag in diagnostics {
                let raw_path = diag.field_path.as_deref().unwrap_or("data");
                let normalized_path = match raw_path {
                    "meta.slug" => "slug".to_owned(),
                    "body_markdown" => "bodyMarkdown".to_owned(),
                    _ => raw_path.to_owned(),
                };
                let message = if diag.rule == "duplicate_uri" {
                    format!("Slug \"{slug}\" is already used by an entry in {collection_title}.")
                } else {
                    diag.message.clone()
                };
                field_errors.push(FieldError::new(normalized_path, message));
            }
            if field_errors.is_empty() {
                field_errors.push(FieldError::new("data", err.to_string()));
            }
            Some(field_errors)
        }
        StoreError::AlreadyExists { kind: "entry_path", .. } => Some(vec![FieldError::new(
            "slug",
            format!("Slug \"{slug}\" is already used by an entry in {collection_title}."),
        )]),
        StoreError::InvalidInput { message } => {
            let field = if message.to_ascii_lowercase().contains("slug") {
                "slug"
            } else {
                "data"
            };
            Some(vec![FieldError::new(field, message.clone())])
        }
        _ => None,
    }
}

pub(crate) fn json_map_to_field_values(
    raw: &Map<String, Value>,
) -> Result<IndexMap<String, FieldValue>, Vec<FieldError>> {
    let mut out = IndexMap::with_capacity(raw.len());
    let mut errors = Vec::new();
    for (k, v) in raw {
        match FieldValue::from_json_value(v) {
            Ok(fv) => {
                out.insert(k.clone(), fv);
            }
            Err(err) => {
                errors.push(FieldError::new(format!("data.{k}"), err.to_string()));
            }
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

fn parse_optional_datetime(raw: Option<&str>) -> Result<Option<DateTime<Utc>>, FieldError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(Some(dt.with_timezone(&Utc)));
    }
    if let Ok(naive_date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        && let Some(ndt) = naive_date.and_hms_opt(0, 0, 0)
    {
        return Ok(Some(ndt.and_utc()));
    }
    Err(FieldError::new(
        "published_at",
        "Publish date must be an ISO-8601 date or timestamp.",
    ))
}

async fn detect_mcp_entry_ids(site: &str) -> HashSet<String> {
    let mut mcp_ids = HashSet::new();
    if let Ok(reviews) = EditorialReview::query()
        .filter(EditorialReview::site.eq(site))
        .filter(EditorialReview::status.eq("in_review"))
        .get()
        .await
    {
        for review in reviews {
            if review.author_id.is_none() {
                mcp_ids.insert(review.entry_id);
            }
        }
    }
    mcp_ids
}

fn strip_entry_refs_from_value(
    val: &FieldValue,
    deleted_ids: &HashSet<&str>,
    deleted_slugs: &HashSet<&str>,
) -> (FieldValue, bool) {
    match val {
        FieldValue::String(s) => {
            if deleted_ids.contains(s.as_str()) || deleted_slugs.contains(s.as_str()) {
                (FieldValue::Null, true)
            } else {
                (val.clone(), false)
            }
        }
        FieldValue::List(items) => {
            let mut changed = false;
            let mut next = Vec::with_capacity(items.len());
            for item in items {
                match item {
                    FieldValue::String(s)
                        if deleted_ids.contains(s.as_str())
                            || deleted_slugs.contains(s.as_str()) =>
                    {
                        changed = true;
                    }
                    other => next.push(other.clone()),
                }
            }
            (FieldValue::List(next), changed)
        }
        FieldValue::Map(map) => {
            if let Some(FieldValue::String(kind)) = map.get("kind")
                && kind == "entry"
                && let Some(FieldValue::String(eid)) = map.get("entry_id")
                && (deleted_ids.contains(eid.as_str()) || deleted_slugs.contains(eid.as_str()))
            {
                return (FieldValue::Null, true);
            }
            let mut changed = false;
            let mut next = IndexMap::with_capacity(map.len());
            for (k, v) in map {
                let (nv, c) = strip_entry_refs_from_value(v, deleted_ids, deleted_slugs);
                if c {
                    changed = true;
                }
                next.insert(k.clone(), nv);
            }
            (FieldValue::Map(next), changed)
        }
        other => (other.clone(), false),
    }
}

pub(crate) async fn record_cp_audit(
    user: &User,
    action: &str,
    target_path: Option<String>,
    diff_summary: Option<String>,
    before_hash: Option<String>,
    after_hash: Option<String>,
) {
    let actor_id = Some(user.id.to_string());
    let action_owned = action.to_owned();
    let _ = db::transaction(async move |_tx| {
        create!(AuditLog {
            actor_type: "human",
            actor_id: actor_id,
            transport: Some("cp".to_owned()),
            action: action_owned,
            target_path: target_path,
            diff_summary: diff_summary,
            before_hash: before_hash,
            after_hash: after_hash,
            outcome: "ok",
            duration_ms: None,
        })
        .await
    })
    .await;
}

/// Dispatches an immediate `EntrySaved` broadcast over `private-cp.collection.{handle}` (`T5.1`).
///
/// Best-effort: flat-file writes remain authoritative even if the Reverb server is disabled or
/// temporarily unreachable, and `.to_others()` excludes the initiating browser tab when a valid
/// `X-Socket-ID` header is attached.
pub(crate) async fn broadcast_entry_saved(saved: &Entry, title: &str) {
    let event = EntrySaved {
        handle: saved.collection.clone(),
        entry_id: saved.id.clone(),
        site: saved.site.clone(),
        slug: saved.slug.clone(),
        title: title.to_owned(),
        status: status_slug(saved.status).to_owned(),
        etag: saved.content_hash.clone(),
        updated_by: saved.updated_by.clone(),
        updated_at: saved.updated_at.to_rfc3339(),
    };

    if let Err(err) = broadcast::event(event).to_others().await {
        tracing::warn!(
            target: "stoke::broadcast",
            collection = %saved.collection,
            entry_id = %saved.id,
            error = %err,
            "failed to broadcast EntrySaved event"
        );
    }
}

/// Dispatches an immediate `EntrySaved` notification when an entry is deleted so open
/// `Entries/Index` live tables refresh cleanly across co-editors.
pub(crate) async fn broadcast_entry_deleted(deleted: &Entry, title: &str, actor: Option<String>) {
    let event = EntrySaved {
        handle: deleted.collection.clone(),
        entry_id: deleted.id.clone(),
        site: deleted.site.clone(),
        slug: deleted.slug.clone(),
        title: title.to_owned(),
        status: "deleted".to_owned(),
        etag: String::new(),
        updated_by: actor,
        updated_at: Utc::now().to_rfc3339(),
    };

    if let Err(err) = broadcast::event(event).to_others().await {
        tracing::warn!(
            target: "stoke::broadcast",
            collection = %deleted.collection,
            entry_id = %deleted.id,
            error = %err,
            "failed to broadcast EntrySaved delete event"
        );
    }
}

/// Snapshot computed lazily (at most once per request via `OnceCell`) for `Entries/Index`
/// so Reverb live reloads (`EntrySaved` on `private-cp.collection.{handle}`) and partial filter
/// reloads never run the collection query or FTS5 lookup twice.
struct EntriesIndexSnapshot {
    entries: PaginatedEntriesDto,
    filters: CollectionFiltersDto,
    total_in_collection: usize,
}

/// Shared lazy loader for `Entries/Index` props, encapsulating query parameters and a single
/// per-request `OnceCell` so `entries`, `filters`, and `totalInCollection` share one query pass.
struct EntriesIndexLoader {
    state: AppState,
    user: User,
    cp_prefix: String,
    handle: String,
    q: String,
    status_param: String,
    blueprint_param: String,
    site: String,
    sort_param: String,
    dir_param: String,
    page: usize,
    per_page: usize,
    snapshot: OnceCell<EntriesIndexSnapshot>,
}

impl EntriesIndexLoader {
    async fn get_snapshot(&self) -> &EntriesIndexSnapshot {
        self.snapshot
            .get_or_init(|| async { self.compute_snapshot().await })
            .await
    }

    async fn compute_snapshot(&self) -> EntriesIndexSnapshot {
        let state = &self.state;
        let user = &self.user;
        let cp_prefix = self.cp_prefix.as_str();
        let handle = self.handle.as_str();
        let q = self.q.clone();
        let status_param = self.status_param.clone();
        let blueprint_param = self.blueprint_param.clone();
        let site = self.site.clone();
        let sort_param = self.sort_param.clone();
        let dir_param = self.dir_param.clone();
        let page = self.page;
        let per_page = self.per_page;

        let graph = state.content_store.load();
    let sort_dir = if dir_param == "asc" {
        SortDirection::Asc
    } else {
        SortDirection::Desc
    };

    let total_in_collection = EntryQuery::new(&graph)
        .collection(handle)
        .site(&site)
        .include_drafts()
        .include_future()
        .count();

    let mut eq = EntryQuery::new(&graph)
        .collection(handle)
        .site(&site)
        .include_drafts()
        .include_future()
        .sort_by(&sort_param, sort_dir);

    if status_param != "all"
        && let Some(parsed_status) = parse_status(&status_param)
    {
        eq = eq.status(parsed_status);
    }

    if blueprint_param != "all" {
        // Match either full blueprint key or short handle.
        let mut allowed_bps = vec![FieldValue::String(blueprint_param.clone())];
        if let Some(short) = blueprint_param.rsplit('/').next()
            && short != blueprint_param
        {
            allowed_bps.push(FieldValue::String(short.to_owned()));
        } else {
            allowed_bps.push(FieldValue::String(format!(
                "collections/{handle}/{blueprint_param}"
            )));
        }
        eq = eq.where_in("blueprint", allowed_bps);
    }

    // Apply full-text search via SQLite FTS5 + in-memory title/slug fallback when `q` is non-empty.
    let mut matching_entries = eq.get();
    if !q.is_empty() {
        let mut fts_ids: HashSet<String> = HashSet::new();
        if let Ok(fts) = state.search_index().await
            && let Ok(hits) = fts.search(&q, Some(handle), Some(&site), 500).await
        {
            for hit in hits {
                fts_ids.insert(hit.entry_id);
            }
        }
        let q_lower = q.to_ascii_lowercase();
        matching_entries.retain(|entry| {
            fts_ids.contains(&entry.id)
                || entry_display_title(entry).to_ascii_lowercase().contains(&q_lower)
                || entry.slug.to_ascii_lowercase().contains(&q_lower)
                || entry
                    .uri
                    .as_deref()
                    .is_some_and(|u| u.to_ascii_lowercase().contains(&q_lower))
        });
    }

    let total = matching_entries.len();
    let total_pages = if total == 0 {
        0
    } else {
        total.div_ceil(per_page)
    };
    let clamped_page = if total_pages == 0 {
        1
    } else {
        page.min(total_pages)
    };
    let start = clamped_page.saturating_sub(1).saturating_mul(per_page);
    let page_items: Vec<Arc<Entry>> = if start >= total {
        Vec::new()
    } else {
        matching_entries.into_iter().skip(start).take(per_page).collect()
    };

    let mcp_entry_ids = detect_mcp_entry_ids(&site).await;
    let now = Utc::now();

    let rows: Vec<CollectionEntryRowDto> = page_items
        .iter()
        .map(|entry| {
            let is_mcp = mcp_entry_ids.contains(&entry.id)
                || entry
                    .updated_by
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().contains("mcp"));
            let (origin, origin_label) = if is_mcp {
                ("mcp".to_owned(), "MCP Draft".to_owned())
            } else {
                ("manual".to_owned(), "Manual".to_owned())
            };
            let author_name = entry
                .updated_by
                .clone()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| user.name.clone());
            let bp_title = graph
                .blueprints
                .get(&entry.blueprint)
                .or_else(|| {
                    let key = format!("collections/{}/{}", entry.collection, entry.blueprint);
                    graph.blueprints.get(&key)
                })
                .map_or_else(|| entry.blueprint.clone(), |b| b.title.clone());
            let backlinks =
                collect_backlinks_for_targets(&graph, std::slice::from_ref(&entry.id), cp_prefix);

            CollectionEntryRowDto {
                id: entry.id.clone(),
                title: entry_display_title(entry),
                slug: entry.slug.clone(),
                uri: entry.uri.clone(),
                blueprint: entry.blueprint.clone(),
                blueprint_title: bp_title,
                status: status_slug(entry.status).to_owned(),
                origin,
                origin_label,
                author_initials: initials_for_name(&author_name),
                author_name,
                updated_at: entry.updated_at.to_rfc3339(),
                updated_label: format_table_timestamp(entry.updated_at, now),
                updated_relative: format_relative_time(entry.updated_at, now),
                published_at: entry.published_at.map(|d| d.to_rfc3339()),
                source_path: entry.source_path.to_string_lossy().replace('\\', "/"),
                etag: entry.content_hash.clone(),
                edit_url: format!(
                    "{cp_prefix}/collections/{}/entries/{}",
                    entry.collection, entry.id
                ),
                backlinks,
            }
        })
        .collect();

    let entries = PaginatedEntriesDto {
        items: rows,
        total,
        page: clamped_page,
        per_page,
        total_pages,
        has_prev: clamped_page > 1 && total > 0,
        has_next: clamped_page < total_pages,
    };

    let filters = CollectionFiltersDto {
        q,
        status: status_param,
        blueprint: blueprint_param,
        site,
        sort: sort_param,
        dir: dir_param,
        page: clamped_page,
        per_page,
    };

    EntriesIndexSnapshot {
        entries,
        filters,
        total_in_collection,
    }
    }
}

/// Converts a JSON map into `IndexMap<String, FieldValue>`, keeping all valid entries even when
/// individual keys fail conversion so Precognition can still validate sibling fields.
fn json_map_to_field_values_lenient(
    raw: &Map<String, Value>,
) -> (IndexMap<String, FieldValue>, Vec<FieldError>) {
    let mut out = IndexMap::with_capacity(raw.len());
    let mut errors = Vec::new();
    for (k, v) in raw {
        match FieldValue::from_json_value(v) {
            Ok(fv) => {
                out.insert(k.clone(), fv);
            }
            Err(err) => {
                errors.push(FieldError::new(format!("data.{k}"), err.to_string()));
            }
        }
    }
    (out, errors)
}

/// Precognition-aware validated payload for `POST /cp/collections/{handle}`.
pub struct ValidatedEntryStore {
    handle: String,
    collection_title: String,
    input: UpsertEntryInput,
    assigned_reviewer: Option<User>,
    review_note: Option<String>,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedEntryStore {
    type Rejection = AxumResponse;

    async fn from_request(
        http_req: laravel::axum::http::Request<Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut request = Request::from_request(http_req, state)
            .await
            .map_err(error_to_axum_response)?;
        let app_state = laravel::resolve::<AppState>()
            .await
            .map_err(error_to_axum_response)?;
        let Some(user): Option<User> = request.user().await.map_err(error_to_axum_response)? else {
            return Err(response_to_axum(json_no_store(
                StatusCode::UNAUTHORIZED,
                json!({ "error": "unauthenticated", "message": "Authentication is required." }),
            )));
        };
        let session = request.session().map_err(error_to_axum_response)?.clone();
        let handle = request.route("handle").unwrap_or_default().to_owned();

        let cp_prefix = app_state.config.brand.cp_prefix.trim_end_matches('/');
        let graph = app_state.content_store.load();

        let Some(collection_cfg) = graph.collections.get(&handle) else {
            return Err(response_to_axum(not_found_response(
                &request,
                &format!("Collection '{handle}' not found."),
            )));
        };

        let roles = load_user_roles(&user).await;
        if !roles_allow_any(&user, &roles, &["entries.create", "entries.edit"], Some(&handle)) {
            return Err(response_to_axum(
                forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "entries.create",
                    Some(&handle),
                    &collection_cfg.title,
                    &format!("create entries in {}", collection_cfg.title),
                    Some("collections"),
                )
                .await,
            ));
        }

        let payload: SaveEntryPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let mut errors = Vec::new();
        let status = match payload.status.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match parse_status(raw) {
                Some(parsed) => parsed,
                None => {
                    errors.push(FieldError::new("status", format!("Invalid status '{raw}'.")));
                    EntryStatus::Draft
                }
            },
            _ => EntryStatus::Draft,
        };

        if matches!(status, EntryStatus::Published | EntryStatus::Scheduled)
            && !roles_allow_permission(&user, &roles, "entries.publish", Some(&handle))
        {
            return Err(response_to_axum(
                forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "entries.publish",
                    Some(&handle),
                    &collection_cfg.title,
                    &format!("publish or schedule entries in {}", collection_cfg.title),
                    Some("collections"),
                )
                .await,
            ));
        }

        let slug = payload.slug.trim().to_owned();
        let raw_publish_at = payload
            .publish_at
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or(payload.published_at.as_deref());
        let published_at = match status {
            EntryStatus::Scheduled => match parse_optional_datetime(raw_publish_at) {
                Ok(Some(dt)) => {
                    if dt <= current_wall_utc() {
                        errors.push(FieldError::new(
                            "publishedAt",
                            "Scheduled publish time must be in the future.",
                        ));
                        None
                    } else {
                        Some(dt)
                    }
                }
                Ok(None) => {
                    errors.push(FieldError::new(
                        "publishedAt",
                        "Scheduled publish time must be a valid RFC 3339 UTC timestamp.",
                    ));
                    None
                }
                Err(_) => {
                    errors.push(FieldError::new(
                        "publishedAt",
                        "Scheduled publish time must be a valid RFC 3339 UTC timestamp.",
                    ));
                    None
                }
            },
            _ => match parse_optional_datetime(raw_publish_at) {
                Ok(dt) => dt.or_else(|| (status == EntryStatus::Published).then(Utc::now)),
                Err(fe) => {
                    errors.push(fe);
                    None
                }
            },
        };

        let mut assigned_reviewer: Option<User> = None;
        let mut review_note: Option<String> = None;
        if status == EntryStatus::InReview {
            let trimmed_note = payload
                .note
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            if let Some(ref n) = trimmed_note
                && n.chars().count() > MAX_NOTE_CHARS
            {
                errors.push(FieldError::new(
                    "note",
                    format!("Review note must be at most {MAX_NOTE_CHARS} characters."),
                ));
            }
            review_note = trimmed_note;

            if let Some(rid) = payload.reviewer_id {
                match User::find(rid).await.map_err(error_to_axum_response)? {
                    Some(candidate) => {
                        if !user_is_eligible_reviewer(&candidate, &handle).await {
                            errors.push(FieldError::new(
                                "reviewerId",
                                "Selected user does not have permission to review or publish in this collection.",
                            ));
                        } else {
                            assigned_reviewer = Some(candidate);
                        }
                    }
                    None => {
                        errors.push(FieldError::new(
                            "reviewerId",
                            "Selected reviewer was not found.",
                        ));
                    }
                }
            }
        }

        let (data, conversion_errors) = json_map_to_field_values_lenient(&payload.data);
        errors.extend(conversion_errors);

        let origin_id = payload
            .origin_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        if let Some(ref oid) = origin_id {
            let valid_origin = graph
                .entries_by_id
                .get(oid)
                .is_some_and(|origin| origin.collection == handle);
            if !valid_origin {
                errors.push(FieldError::new(
                    "originId",
                    format!("Origin entry '{oid}' does not exist in collection '{handle}'."),
                ));
            }
        }

        let site = resolve_site(&app_state, &session, payload.site.as_deref());
        let blueprint_key = match resolve_explicit_blueprint_for_collection(
            &graph,
            collection_cfg,
            payload.blueprint.as_deref(),
            None,
        ) {
            Ok(Some(bp_key)) => bp_key,
            Ok(None) => resolve_blueprint_for_collection(&graph, collection_cfg, None).key(),
            Err(fe) => {
                errors.push(fe);
                resolve_blueprint_for_collection(&graph, collection_cfg, None).key()
            }
        };

        let input = UpsertEntryInput {
            id: None,
            collection: handle.clone(),
            blueprint: Some(blueprint_key),
            site: Some(site),
            origin_id,
            slug: slug.clone(),
            status,
            published_at,
            updated_at: None,
            updated_by: Some(user.name.clone()),
            data,
            body_markdown: payload.body_markdown,
            expected_etag: None,
            coercion_options: CoercionOptions::default(),
        };

        if request.is_precognitive() {
            match app_state.content_store.validate_entry_input(&input) {
                Ok(diagnostics) if !diagnostics.is_empty() => {
                    if let Some(mapped) = map_store_error_to_field_errors(
                        &StoreError::ValidationFailed { diagnostics },
                        &collection_cfg.title,
                        &slug,
                    ) {
                        errors.extend(mapped);
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    if let Some(mapped) =
                        map_store_error_to_field_errors(&err, &collection_cfg.title, &slug)
                    {
                        errors.extend(mapped);
                    } else {
                        return Err(error_to_axum_response(
                            std::io::Error::other(err.to_string()).into(),
                        ));
                    }
                }
            }

            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                handle,
                collection_title: collection_cfg.title.clone(),
                input,
                assigned_reviewer,
                review_note,
                request,
            });
        }

        if !errors.is_empty() {
            return Err(error_to_axum_response(
                to_invalid_input(&errors, None).into(),
            ));
        }

        Ok(Self {
            handle,
            collection_title: collection_cfg.title.clone(),
            input,
            assigned_reviewer,
            review_note,
            request,
        })
    }
}

/// Precognition-aware validated payload for `PUT /cp/collections/{handle}/entries/{id}`.
pub struct ValidatedEntryUpdate {
    handle: String,
    collection_cfg: Arc<CollectionConfig>,
    existing: Arc<Entry>,
    roles: Vec<Role>,
    input: UpsertEntryInput,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedEntryUpdate {
    type Rejection = AxumResponse;

    async fn from_request(
        http_req: laravel::axum::http::Request<Body>,
        state: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut request = Request::from_request(http_req, state)
            .await
            .map_err(error_to_axum_response)?;
        let app_state = laravel::resolve::<AppState>()
            .await
            .map_err(error_to_axum_response)?;
        let Some(user): Option<User> = request.user().await.map_err(error_to_axum_response)? else {
            return Err(response_to_axum(json_no_store(
                StatusCode::UNAUTHORIZED,
                json!({ "error": "unauthenticated", "message": "Authentication is required." }),
            )));
        };
        let handle = request.route("handle").unwrap_or_default().to_owned();
        let id = request.route("id").unwrap_or_default().to_owned();

        let cp_prefix = app_state.config.brand.cp_prefix.trim_end_matches('/');
        let graph = app_state.content_store.load();

        let Some(collection_cfg) = graph.collections.get(&handle).cloned() else {
            return Err(response_to_axum(not_found_response(
                &request,
                &format!("Collection '{handle}' not found."),
            )));
        };

        let Some(existing) = graph.entries_by_id.get(&id).cloned() else {
            return Err(response_to_axum(not_found_response(
                &request,
                &format!("Entry '{id}' not found."),
            )));
        };

        if existing.collection != handle {
            return Err(response_to_axum(not_found_response(
                &request,
                &format!("Entry '{id}' does not belong to collection '{handle}'."),
            )));
        }

        let roles = load_user_roles(&user).await;
        if !roles_allow_permission(&user, &roles, "entries.edit", Some(&handle)) {
            return Err(response_to_axum(
                forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "entries.edit",
                    Some(&handle),
                    &collection_cfg.title,
                    &format!("edit entries in {}", collection_cfg.title),
                    Some("collections"),
                )
                .await,
            ));
        }

        let payload: SaveEntryPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let mut errors = Vec::new();
        let status = match payload.status.as_deref() {
            Some(raw) if !raw.trim().is_empty() => match parse_status(raw) {
                Some(parsed) => parsed,
                None => {
                    errors.push(FieldError::new("status", format!("Invalid status '{raw}'.")));
                    existing.status
                }
            },
            _ => existing.status,
        };

        let requires_publish_perm =
            matches!(status, EntryStatus::Published | EntryStatus::Scheduled)
                || crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(
                    &graph, &existing,
                );
        if requires_publish_perm
            && !roles_allow_permission(&user, &roles, "entries.publish", Some(&handle))
        {
            return Err(response_to_axum(
                forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "entries.publish",
                    Some(&handle),
                    &collection_cfg.title,
                    &format!(
                        "publish, schedule, or unpublish entries in {}",
                        collection_cfg.title
                    ),
                    Some("collections"),
                )
                .await,
            ));
        }

        let slug = payload.slug.trim().to_owned();
        let published_at = match parse_optional_datetime(payload.published_at.as_deref()) {
            Ok(Some(dt)) => Some(dt),
            Ok(None) => {
                if status == EntryStatus::Published {
                    existing.published_at.or_else(|| Some(Utc::now()))
                } else {
                    None
                }
            }
            Err(fe) => {
                errors.push(fe);
                None
            }
        };

        let (data, conversion_errors) = json_map_to_field_values_lenient(&payload.data);
        errors.extend(conversion_errors);

        let expected_etag = if request.is_precognitive() {
            None
        } else {
            match resolve_expected_etag(&request, payload.expected_etag.as_deref()) {
                Ok(tag) => tag,
                Err(conflicting_header) => {
                    return Err(response_to_axum(
                        build_etag_conflict_response(
                            &app_state,
                            &collection_cfg,
                            &existing.id,
                            conflicting_header,
                            Some(existing.content_hash.clone()),
                            &user,
                            &roles,
                            cp_prefix,
                        )
                        .await,
                    ));
                }
            }
        };

        let blueprint_key = match resolve_explicit_blueprint_for_collection(
            &graph,
            &collection_cfg,
            payload.blueprint.as_deref(),
            Some(&existing.blueprint),
        ) {
            Ok(Some(bp_key)) => bp_key,
            Ok(None) => existing.blueprint.clone(),
            Err(fe) => {
                errors.push(fe);
                existing.blueprint.clone()
            }
        };

        let input = UpsertEntryInput {
            id: Some(existing.id.clone()),
            collection: handle.clone(),
            blueprint: Some(blueprint_key),
            site: Some(existing.site.clone()),
            origin_id: existing.origin_id.clone(),
            slug: slug.clone(),
            status,
            published_at,
            updated_at: None,
            updated_by: Some(user.name.clone()),
            data,
            body_markdown: payload.body_markdown.or_else(|| existing.body_markdown.clone()),
            expected_etag,
            coercion_options: CoercionOptions::default(),
        };

        if request.is_precognitive() {
            match app_state.content_store.validate_entry_input(&input) {
                Ok(diagnostics) if !diagnostics.is_empty() => {
                    if let Some(mapped) = map_store_error_to_field_errors(
                        &StoreError::ValidationFailed { diagnostics },
                        &collection_cfg.title,
                        &slug,
                    ) {
                        errors.extend(mapped);
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    if let Some(mapped) =
                        map_store_error_to_field_errors(&err, &collection_cfg.title, &slug)
                    {
                        errors.extend(mapped);
                    } else {
                        return Err(error_to_axum_response(
                            std::io::Error::other(err.to_string()).into(),
                        ));
                    }
                }
            }

            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                handle,
                collection_cfg,
                existing,
                roles,
                input,
                request,
            });
        }

        if !errors.is_empty() {
            return Err(error_to_axum_response(
                to_invalid_input(&errors, None).into(),
            ));
        }

        Ok(Self {
            handle,
            collection_cfg,
            existing,
            roles,
            input,
            request,
        })
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/collections/{handle}` — Paginated Collection Index with search, filter, sort, partial
/// reloads, and Reverb `.live()` props subscribed to `EntrySaved` on `private-cp.collection.{handle}` (`T4.5`, Wave 5).
pub async fn index(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/').to_owned();
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        &["entries.view", "entries.edit", "entries.publish", "entries.create"],
        Some(&handle),
    ) {
        return Ok(forbidden_response(
            &user,
            &request,
            &cp_prefix,
            "entries.view",
            Some(&handle),
            &collection_cfg.title,
            &format!("view {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    let query_params = parse_query_map(&request);
    let q_raw = query_params.get("q").map(String::as_str).unwrap_or("");
    let q: String = q_raw.trim().chars().take(MAX_SEARCH_QUERY_CHARS).collect();
    let status_param = query_params
        .get("status")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_owned());
    let blueprint_param = query_params
        .get("blueprint")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_owned());
    let site = resolve_site(&state, &session, query_params.get("site").map(String::as_str));

    let default_sort = collection_cfg
        .sort_field
        .as_deref()
        .unwrap_or("updated_at")
        .to_owned();
    let sort_param = query_params
        .get("sort")
        .map(|s| s.trim().to_owned())
        .filter(|s| matches!(s.as_str(), "updated_at" | "title" | "status" | "published_at" | "slug"))
        .unwrap_or(default_sort);
    let dir_param = query_params
        .get("dir")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "asc" || s == "desc")
        .unwrap_or_else(|| match sort_param.as_str() {
            "title" | "slug" => "asc".to_owned(),
            _ => "desc".to_owned(),
        });

    let page = query_params
        .get("page")
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = query_params
        .get("per_page")
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(1, MAX_PER_PAGE);

    let collection = build_collection_meta(&state, &graph, collection_cfg, &user, &roles);
    let live_channel = format!("cp.collection.{handle}");
    let loader = Arc::new(EntriesIndexLoader {
        state: (*state).clone(),
        user,
        cp_prefix,
        handle,
        q,
        status_param,
        blueprint_param,
        site,
        sort_param,
        dir_param,
        page,
        per_page,
        snapshot: OnceCell::new(),
    });

    let entries_loader = Arc::clone(&loader);
    let entries_prop = live_on_private::<EntrySaved>(
        inertia::lazy(async move || -> PaginatedEntriesDto {
            entries_loader.get_snapshot().await.entries.clone()
        }),
        &live_channel,
    )?
    .throttle(std::time::Duration::from_millis(500));

    let filters_loader = Arc::clone(&loader);
    let filters_prop = inertia::lazy(async move || -> CollectionFiltersDto {
        filters_loader.get_snapshot().await.filters.clone()
    });

    let total_loader = Arc::clone(&loader);
    let total_prop = live_on_private::<EntrySaved>(
        inertia::lazy(async move || -> usize {
            total_loader.get_snapshot().await.total_in_collection
        }),
        &live_channel,
    )?
    .throttle(std::time::Duration::from_millis(500));

    Ok(render_cp(
        "Entries/Index",
        props! {
            collection,
            entries => entries_prop,
            filters => filters_prop,
            totalInCollection => total_prop,
        },
    )
    .into_response())
}

/// `POST /cp/collections/{handle}/bulk` — Bulk publish, move to draft, or delete entries (`T4.5`).
pub async fn bulk(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let payload: BulkActionPayload = read_json_payload(&mut request).await?;
    let action = payload.action.trim().to_ascii_lowercase();
    if !matches!(action.as_str(), "publish" | "draft" | "delete") {
        return Err(to_invalid_input(
            &[FieldError::new(
                "action",
                "Bulk action must be one of 'publish', 'draft', or 'delete'.",
            )],
            None,
        )
        .into());
    }

    // Deduplicate target IDs while preserving order and enforcing batch ceiling.
    let mut seen_ids = HashSet::new();
    let ids: Vec<String> = payload
        .ids
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && seen_ids.insert(s.clone()))
        .collect();

    if ids.is_empty() {
        return Err(to_invalid_input(
            &[FieldError::new("ids", "Select at least one entry.")],
            None,
        )
        .into());
    }
    if ids.len() > MAX_BULK_IDS {
        return Err(to_invalid_input(
            &[FieldError::new(
                "ids",
                format!("Bulk actions are limited to {MAX_BULK_IDS} entries per request."),
            )],
            None,
        )
        .into());
    }

    let roles = load_user_roles(&user).await;
    let (required_perms, primary_perm, perm_label): (&[&str], &str, &str) = match action.as_str() {
        "publish" => (&["entries.publish"], "entries.publish", "publish entries"),
        "draft" => (
            &["entries.edit", "entries.publish"],
            "entries.edit",
            "move entries to draft",
        ),
        "delete" => (&["entries.delete"], "entries.delete", "delete entries"),
        _ => unreachable!(),
    };
    if !roles_allow_any(&user, &roles, required_perms, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            primary_perm,
            Some(&handle),
            &collection_cfg.title,
            perm_label,
            Some("collections"),
        )
        .await);
    }

    let site = resolve_site(&state, &session, payload.site.as_deref());

    // Fail-closed ownership & site isolation validation before mutating any entry.
    let mut target_entries: Vec<Arc<Entry>> = Vec::with_capacity(ids.len());
    for id in &ids {
        let Some(entry) = graph.entries_by_id.get(id) else {
            return Err(to_invalid_input(
                &[FieldError::new("ids", format!("Entry '{id}' was not found."))],
                None,
            )
            .into());
        };
        if entry.collection != handle || entry.site != site {
            return Err(to_invalid_input(
                &[FieldError::new(
                    "ids",
                    format!(
                        "Entry '{id}' does not belong to collection '{handle}' in site '{site}'."
                    ),
                )],
                None,
            )
            .into());
        }
        target_entries.push(Arc::clone(entry));
    }

    let mut affected_ids: Vec<String> = Vec::with_capacity(target_entries.len());

    match action.as_str() {
        "publish" | "draft" => {
            let can_publish =
                roles_allow_permission(&user, &roles, "entries.publish", Some(&handle));
            // Unpublishing a live `Published`, `Scheduled`, or live-inherited origin entry affects
            // live public delivery and requires `entries.publish:{handle}`.
            if action == "draft"
                && target_entries.iter().any(|e| {
                    crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(
                        &graph, e,
                    )
                })
                && !can_publish
            {
                return Ok(forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "entries.publish",
                    Some(&handle),
                    &collection_cfg.title,
                    "unpublish published or scheduled entries",
                    Some("collections"),
                )
                .await);
            }

            let next_status = if action == "publish" {
                EntryStatus::Published
            } else {
                EntryStatus::Draft
            };
            let now = Utc::now();

            for entry in &target_entries {
                // Pin `expected_etag` for non-publishers to close TOCTOU if an entry is published
                // concurrently between our RBAC check and `upsert_entry`.
                let expected_etag = if !can_publish {
                    Some(entry.content_hash.clone())
                } else {
                    None
                };
                let input = UpsertEntryInput {
                    id: Some(entry.id.clone()),
                    collection: entry.collection.clone(),
                    blueprint: Some(entry.blueprint.clone()),
                    site: Some(entry.site.clone()),
                    origin_id: entry.origin_id.clone(),
                    slug: entry.slug.clone(),
                    status: next_status,
                    published_at: if next_status == EntryStatus::Published {
                        entry.published_at.or(Some(now))
                    } else {
                        entry.published_at
                    },
                    updated_at: None,
                    updated_by: Some(user.name.clone()),
                    data: entry.data.clone(),
                    body_markdown: entry.body_markdown.clone(),
                    expected_etag,
                    coercion_options: CoercionOptions::default(),
                };
                match state.content_store.upsert_entry(input).await {
                    Ok(saved) => {
                        record_entry_revision_best_effort(
                            &state,
                            &saved,
                            Some(user.id),
                            Some(if next_status == EntryStatus::Published {
                                "Bulk published via Control Panel".to_owned()
                            } else {
                                "Bulk moved to draft via Control Panel".to_owned()
                            }),
                        )
                        .await;
                        if next_status != EntryStatus::Scheduled {
                            let _ = cancel_active_schedule_for_entry(
                                &saved.id,
                                &saved.site,
                                "bulk_status_changed",
                            )
                            .await;
                        }
                        if next_status != EntryStatus::InReview {
                            let _ = cancel_open_reviews_for_entry(
                                &saved.id,
                                &saved.site,
                                "bulk_status_changed",
                            )
                            .await;
                        }
                        state.invalidate_entry_caches(&saved.id, &saved.collection);
                        sync_origin_entry_lineage(&state, entry, &saved, Some(&user.name)).await;
                        let saved_title = entry_display_title(&saved);
                        broadcast_entry_saved(&saved, &saved_title).await;
                        affected_ids.push(saved.id.clone());
                    }
                    Err(err) => {
                        if let Some(errs) =
                            map_store_error_to_field_errors(&err, &collection_cfg.title, &entry.slug)
                        {
                            return Err(to_invalid_input(&errs, None).into());
                        }
                        return Err(std::io::Error::other(err.to_string()).into());
                    }
                }
            }

            let count = affected_ids.len();
            let noun = if count == 1 {
                collection_cfg.title.strip_suffix('s').unwrap_or(&collection_cfg.title)
            } else {
                collection_cfg.title.as_str()
            };
            let message = if action == "publish" {
                format!("Published {count} {noun}.")
            } else {
                format!("Moved {count} {noun} to Draft.")
            };

            record_cp_audit(
                &user,
                &format!("cp.entries.bulk_{action}"),
                Some(format!("content/collections/{handle}/")),
                Some(message.clone()),
                None,
                None,
            )
            .await;

            if wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "action": action,
                        "affectedCount": count,
                        "affectedIds": affected_ids,
                        "message": message,
                    }),
                ));
            }
            inertia.flash("success", message);
            Ok(Redirect::back().into_response())
        }
        "delete" => {
            let can_publish =
                roles_allow_permission(&user, &roles, "entries.publish", Some(&handle));
            // Deleting a live `Published`, `Scheduled`, or live-inherited origin entry removes live
            // content from public delivery and requires `entries.publish:{handle}`.
            if target_entries.iter().any(|e| {
                crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(
                    &graph, e,
                )
            }) && !can_publish
            {
                return Ok(forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "entries.publish",
                    Some(&handle),
                    &collection_cfg.title,
                    "delete published or scheduled entries",
                    Some("collections"),
                )
                .await);
            }

            let external_backlinks = collect_backlinks_for_targets(&graph, &ids, cp_prefix);

            // Fail-closed backlink guard: require explicit `force: true` when other entries link here.
            if !external_backlinks.is_empty() && !payload.force {
                if wants_json_api(&request) {
                    return Ok(json_no_store(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        json!({
                            "error": "backlinks_exist",
                            "message": format!(
                                "{} other {} link to the selected entries. Confirm deletion to proceed.",
                                external_backlinks.len(),
                                if external_backlinks.len() == 1 { "entry" } else { "entries" }
                            ),
                            "backlinks": external_backlinks,
                        }),
                    ));
                }
                return Err(to_invalid_input(
                    &[FieldError::new(
                        "ids",
                        format!(
                            "{} other entries link to the selected entries. Confirm deletion to proceed.",
                            external_backlinks.len()
                        ),
                    )],
                    None,
                )
                .into());
            }

            // Optional "Also remove these links" cleanup before deleting targets.
            if payload.remove_links && !external_backlinks.is_empty() {
                let deleted_id_set: HashSet<&str> = target_entries
                    .iter()
                    .map(|e| e.id.as_str())
                    .collect();
                let deleted_slug_set: HashSet<&str> = target_entries
                    .iter()
                    .map(|e| e.slug.as_str())
                    .collect();
                let referencing_entry_ids: HashSet<String> = external_backlinks
                    .iter()
                    .map(|b| b.entry_id.clone())
                    .collect();

                for ref_id in referencing_entry_ids {
                    let latest = state.content_store.load();
                    let Some(ref_entry) = latest.entries_by_id.get(&ref_id) else {
                        continue;
                    };
                    if ref_entry.site != site
                        || !roles_allow_permission(&user, &roles, "entries.edit", Some(&ref_entry.collection))
                        || (crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(
                            &latest, ref_entry,
                        ) && !roles_allow_permission(
                            &user,
                            &roles,
                            "entries.publish",
                            Some(&ref_entry.collection),
                        ))
                    {
                        continue;
                    }
                    let mut next_data = IndexMap::with_capacity(ref_entry.data.len());
                    let mut changed = false;
                    for (k, v) in &ref_entry.data {
                        let (nv, c) = strip_entry_refs_from_value(v, &deleted_id_set, &deleted_slug_set);
                        if c {
                            changed = true;
                        }
                        next_data.insert(k.clone(), nv);
                    }
                    if changed
                        && state
                            .content_store
                            .upsert_entry(UpsertEntryInput {
                                id: Some(ref_entry.id.clone()),
                                collection: ref_entry.collection.clone(),
                                blueprint: Some(ref_entry.blueprint.clone()),
                                site: Some(ref_entry.site.clone()),
                                origin_id: ref_entry.origin_id.clone(),
                                slug: ref_entry.slug.clone(),
                                status: ref_entry.status,
                                published_at: ref_entry.published_at,
                                updated_at: None,
                                updated_by: Some(user.name.clone()),
                                data: next_data,
                                body_markdown: ref_entry.body_markdown.clone(),
                                expected_etag: if !roles_allow_permission(
                                    &user,
                                    &roles,
                                    "entries.publish",
                                    Some(&ref_entry.collection),
                                ) {
                                    Some(ref_entry.content_hash.clone())
                                } else {
                                    None
                                },
                                coercion_options: CoercionOptions::default(),
                            })
                            .await
                            .is_ok()
                    {
                        state.invalidate_entry_caches(&ref_entry.id, &ref_entry.collection);
                    }
                }
            }

            for entry in &target_entries {
                let delete_etag = (!can_publish).then_some(entry.content_hash.as_str());
                state
                    .content_store
                    .delete_entry(&entry.id, delete_etag)
                    .await
                    .map_err(|err| std::io::Error::other(err.to_string()))?;
                delete_all_autosaves_for_entry(&entry.id).await;
                cleanup_entry_workflows_on_delete(&entry.id, &entry.site).await;
                delete_localization_states_for_entry(&entry.id).await;
                {
                    let entry_id_key = entry.id.clone();
                    let now_ts =
                        chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
                    let _ = db::transaction(async move |_tx| {
                        db::query!(
                            "UPDATE ai_proposals SET status = 'rejected', decided_at = {now_ts}, updated_at = {now_ts} WHERE kind = 'seo_metadata' AND status = 'pending' AND target_key = {entry_id_key}"
                        )
                        .update()
                        .await
                    })
                    .await;
                }
                let deleted_title = entry_display_title(entry);
                broadcast_entry_deleted(entry, &deleted_title, Some(user.name.clone())).await;
                affected_ids.push(entry.id.clone());
            }

            for id in &affected_ids {
                state.html_cache.invalidate_tag(&format!("entry:{id}"));
            }
            if !affected_ids.is_empty() {
                state
                    .html_cache
                    .invalidate_tag(&format!("collection:{handle}"));
                if let Ok(mut guard) = state.sitemap_cache.write() {
                    guard.clear();
                }
            }

            let count = affected_ids.len();
            let noun = if count == 1 {
                singularize_title(&collection_cfg.title).to_ascii_lowercase()
            } else {
                collection_cfg.title.to_ascii_lowercase()
            };
            let message = format!("Deleted {count} {noun}.");

            record_cp_audit(
                &user,
                "cp.entries.bulk_delete",
                Some(format!("content/collections/{handle}/")),
                Some(message.clone()),
                None,
                None,
            )
            .await;

            if wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::OK,
                    json!({
                        "ok": true,
                        "action": "delete",
                        "affectedCount": count,
                        "affectedIds": affected_ids,
                        "brokenBacklinks": external_backlinks,
                        "message": message,
                    }),
                ));
            }
            inertia.flash("success", message);
            Ok(Redirect::back().into_response())
        }
        _ => unreachable!(),
    }
}

/// `GET /cp/collections/{handle}/create` — Render Entry Editor for creating a new entry (`T4.6`).
pub async fn create(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["entries.create", "entries.edit"], Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.create",
            Some(&handle),
            &collection_cfg.title,
            &format!("create entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    let query = parse_query_map(&request);
    let site = resolve_site(&state, &session, query.get("site").map(String::as_str));
    let requested_bp = query.get("blueprint").map(String::as_str);

    let payload = build_editor_payload(
        &state,
        &graph,
        collection_cfg,
        &user,
        &roles,
        &site,
        None,
        requested_bp,
    )
    .await;

    if wants_json_api(&request) {
        return Ok(json_no_store(StatusCode::OK, payload));
    }

    Ok(render_cp(
        "Entries/Edit",
        props! {
            mode => payload.mode,
            collection => payload.collection,
            blueprint => payload.blueprint,
            jsonSchema => payload.json_schema,
            entry => payload.entry,
            locales => payload.locales,
            hydratedRelations => payload.hydrated_relations,
            colorPresets => payload.color_presets,
            submitUrl => payload.submit_url,
            deleteUrl => payload.delete_url,
            revisionCount => payload.revision_count,
            provisionalAutosave => payload.provisional_autosave,
            activeSchedule => payload.active_schedule,
            activeReview => payload.active_review,
            latestFeedbackReview => payload.latest_feedback_review,
            reviewers => payload.reviewers,
            localization => payload.localization,
        },
    )
    .into_response())
}

/// `POST /cp/collections/{handle}` — Create a new entry with Blueprint validation (`T4.6`, `T4.7`).
pub async fn store(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedEntryStore,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let ValidatedEntryStore {
        handle,
        collection_title,
        input,
        assigned_reviewer,
        review_note,
        request,
    } = validated;
    let slug = input.slug.clone();

    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_title, &slug)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    let created_schedule = if saved.status == EntryStatus::Scheduled {
        let publish_dt = saved.published_at.ok_or_else(|| {
            laravel::Error::from(to_invalid_input(
                &[FieldError::new(
                    "publishedAt",
                    "Scheduled publish time is required.",
                )],
                None,
            ))
        })?;
        Some(create_schedule_for_new_entry(&state, &user, &saved, publish_dt).await?)
    } else {
        None
    };

    let created_review = if saved.status == EntryStatus::InReview {
        let reviewer_id = assigned_reviewer.as_ref().map(|r| r.id);
        Some(create_review_for_new_entry(&state, &user, &saved, reviewer_id, review_note).await?)
    } else {
        None
    };

    let title = entry_display_title(&saved);
    let flash_message = if let Some(ref sched) = created_schedule {
        format!("Scheduled \"{title}\" for {}.", sched.scheduled_label)
    } else if created_review.is_some() {
        match assigned_reviewer.as_ref() {
            Some(reviewer) => format!("Submitted \"{title}\" to {} for review.", reviewer.name),
            None => format!("Submitted \"{title}\" for editorial review."),
        }
    } else {
        format!("Created \"{title}\".")
    };
    let revision_note = if let Some(ref sched) = created_schedule {
        format!("Created and scheduled for {} via Control Panel", sched.scheduled_label)
    } else if created_review.is_some() {
        "Created and submitted for editorial review via Control Panel".to_owned()
    } else if saved.status == EntryStatus::Published {
        "Created and published via Control Panel".to_owned()
    } else {
        "Created via Control Panel".to_owned()
    };

    record_entry_revision_best_effort(&state, &saved, Some(user.id), Some(revision_note)).await;
    let saved_rel = saved.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.entries.create",
        Some(saved_rel.clone()),
        Some(format!("Created '{title}' ({})", saved.slug)),
        None,
        Some(saved.content_hash.clone()),
    )
    .await;
    state
        .auto_commit_if_enabled(
            &[saved_rel],
            &saved.collection,
            "create",
            &saved.slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;
    broadcast_entry_saved(&saved, &title).await;

    let updated_graph = state.content_store.load();
    if wants_json_api(&request) {
        let summary = build_element_summary(&updated_graph, &saved, cp_prefix);
        let mut resp = json!({
            "ok": true,
            "id": saved.id,
            "etag": saved.content_hash,
            "status": status_slug(saved.status),
            "publishedAt": saved.published_at.map(|dt| dt.to_rfc3339()),
            "summary": summary,
            "message": flash_message,
        });
        if let Some(obj) = resp.as_object_mut() {
            if let Some(ref sched) = created_schedule {
                obj.insert("scheduleNonce".to_owned(), json!(sched.schedule_nonce));
                obj.insert("workflowRunId".to_owned(), json!(sched.workflow_run_id));
                obj.insert("scheduledLabel".to_owned(), json!(sched.scheduled_label));
            }
            if let Some(ref rev) = created_review {
                obj.insert("reviewId".to_owned(), json!(rev.review_id));
                obj.insert("workflowRunId".to_owned(), json!(rev.workflow_run_id));
                obj.insert("reviewerId".to_owned(), json!(rev.reviewer_id));
            }
        }
        return Ok(json_no_store(StatusCode::CREATED, resp));
    }

    inertia.flash("success", flash_message);
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{handle}/entries/{}",
        saved.id
    ))
    .into_response())
}

/// `GET /cp/collections/{handle}/entries/{id}` — Entry Editor (Inertia) OR Slideout JSON payload (`T4.6`, `T4.7`).
pub async fn edit(
    Params((handle, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        &["entries.view", "entries.edit", "entries.publish"],
        Some(&handle),
    ) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.view",
            Some(&handle),
            &collection_cfg.title,
            &format!("view entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    let Some(entry) = graph.entries_by_id.get(&id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' not found."),
        ));
    };

    // Prevent cross-collection IDOR.
    if entry.collection != handle {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' does not belong to collection '{handle}'."),
        ));
    }

    let payload = build_editor_payload(
        &state,
        &graph,
        collection_cfg,
        &user,
        &roles,
        &entry.site,
        Some(entry),
        None,
    )
    .await;

    if wants_json_api(&request) {
        return Ok(json_no_store(StatusCode::OK, payload));
    }

    Ok(render_cp(
        "Entries/Edit",
        props! {
            mode => payload.mode,
            collection => payload.collection,
            blueprint => payload.blueprint,
            jsonSchema => payload.json_schema,
            entry => payload.entry,
            locales => payload.locales,
            hydratedRelations => payload.hydrated_relations,
            colorPresets => payload.color_presets,
            submitUrl => payload.submit_url,
            deleteUrl => payload.delete_url,
            revisionCount => payload.revision_count,
            provisionalAutosave => payload.provisional_autosave,
            activeSchedule => payload.active_schedule,
            activeReview => payload.active_review,
            latestFeedbackReview => payload.latest_feedback_review,
            reviewers => payload.reviewers,
            localization => payload.localization,
        },
    )
    .into_response())
}

/// `PUT /cp/collections/{handle}/entries/{id}` — Update entry via Inertia or Slideout JSON (`T4.6`, `T4.7`).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedEntryUpdate,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let ValidatedEntryUpdate {
        handle,
        collection_cfg,
        existing,
        roles,
        input,
        request,
    } = validated;
    let slug = input.slug.clone();
    let before_hash = existing.content_hash.clone();

    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(build_etag_conflict_response(
                &state,
                &collection_cfg,
                &existing.id,
                expected,
                actual,
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_cfg.title, &slug)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    let title = entry_display_title(&saved);
    if existing.status == EntryStatus::Scheduled && saved.status != EntryStatus::Scheduled {
        let _ = cancel_active_schedule_for_entry(&saved.id, &saved.site, "status_changed").await;
    }
    if existing.status == EntryStatus::InReview && saved.status != EntryStatus::InReview {
        let _ = cancel_open_reviews_for_entry(&saved.id, &saved.site, "status_changed").await;
    }
    record_entry_revision_best_effort(
        &state,
        &saved,
        Some(user.id),
        Some(if saved.status == EntryStatus::Published {
            "Published via Control Panel".to_owned()
        } else {
            "Saved via Control Panel".to_owned()
        }),
    )
    .await;
    let _ = delete_user_autosave(&saved.id, user.id).await;
    sync_origin_entry_lineage(&state, &existing, &saved, Some(&user.name)).await;
    let saved_rel = saved.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.entries.update",
        Some(saved_rel.clone()),
        Some(format!("Updated '{title}' ({})", saved.slug)),
        Some(before_hash),
        Some(saved.content_hash.clone()),
    )
    .await;
    // A new slug or date moves the file, and the old path has to be committed with it.
    let mut saved_paths = vec![saved_rel];
    let old_rel = existing.source_path.to_string_lossy().replace('\\', "/");
    if !saved_paths.contains(&old_rel) {
        saved_paths.push(old_rel);
    }
    state
        .auto_commit_if_enabled(
            &saved_paths,
            &saved.collection,
            if saved.status == EntryStatus::Published {
                "publish"
            } else {
                "update"
            },
            &saved.slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;
    broadcast_entry_saved(&saved, &title).await;

    let updated_graph = state.content_store.load();
    let summary = build_element_summary(&updated_graph, &saved, cp_prefix);

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "id": saved.id,
                "etag": saved.content_hash,
                "status": status_slug(saved.status),
                "uri": saved.uri,
                "summary": summary,
                "message": format!("Saved \"{}\".", title),
            }),
        ));
    }

    inertia.flash(
        "success",
        if saved.status == EntryStatus::Published {
            format!("Published \"{title}\".")
        } else {
            format!("Saved \"{title}\".")
        },
    );
    Ok(Redirect::to(format!(
        "{cp_prefix}/collections/{handle}/entries/{}",
        saved.id
    ))
    .into_response())
}

/// `DELETE /cp/collections/{handle}/entries/{id}` — Delete a single entry with backlink guard.
pub async fn destroy(
    Params((handle, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let Some(existing) = graph.entries_by_id.get(&id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' not found."),
        ));
    };
    if existing.collection != handle {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{id}' does not belong to collection '{handle}'."),
        ));
    }

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.delete", Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.delete",
            Some(&handle),
            &collection_cfg.title,
            &format!("delete entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    let can_publish = roles_allow_permission(&user, &roles, "entries.publish", Some(&handle));
    // Deleting a live `Published`, `Scheduled`, or live-inherited origin entry takes live content
    // offline and requires `entries.publish:{handle}`.
    if crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(&graph, existing)
        && !can_publish
    {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&handle),
            &collection_cfg.title,
            &format!("delete published or scheduled entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    let payload: DeleteEntryPayload = {
        let _ = request.load_input().await;
        request
            .content()
            .and_then(|b| (!b.is_empty()).then(|| serde_json::from_slice(b).ok()).flatten())
            .unwrap_or_default()
    };

    let backlinks = collect_backlinks_for_targets(&graph, std::slice::from_ref(&id), cp_prefix);
    if !backlinks.is_empty() && !payload.force {
        if wants_json_api(&request) {
            return Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": "backlinks_exist",
                    "backlinks": backlinks,
                    "message": format!("{} other entries link to this entry.", backlinks.len()),
                }),
            ));
        }
        return Err(to_invalid_input(
            &[FieldError::new(
                "id",
                format!("{} other entries link to this entry.", backlinks.len()),
            )],
            None,
        )
        .into());
    }

    if payload.remove_links && !backlinks.is_empty() {
        let deleted_id_set = HashSet::from([existing.id.as_str()]);
        let deleted_slug_set = HashSet::from([existing.slug.as_str()]);
        let ref_ids: HashSet<String> = backlinks.iter().map(|b| b.entry_id.clone()).collect();
        for ref_id in ref_ids {
            let latest = state.content_store.load();
            let Some(ref_entry) = latest.entries_by_id.get(&ref_id) else {
                continue;
            };
            if ref_entry.site != existing.site
                || !roles_allow_permission(&user, &roles, "entries.edit", Some(&ref_entry.collection))
                || (crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(
                    &latest, ref_entry,
                ) && !roles_allow_permission(
                    &user,
                    &roles,
                    "entries.publish",
                    Some(&ref_entry.collection),
                ))
            {
                continue;
            }
            let mut next_data = IndexMap::with_capacity(ref_entry.data.len());
            let mut changed = false;
            for (k, v) in &ref_entry.data {
                let (nv, c) = strip_entry_refs_from_value(v, &deleted_id_set, &deleted_slug_set);
                if c {
                    changed = true;
                }
                next_data.insert(k.clone(), nv);
            }
            if changed
                && state
                    .content_store
                    .upsert_entry(UpsertEntryInput {
                        id: Some(ref_entry.id.clone()),
                        collection: ref_entry.collection.clone(),
                        blueprint: Some(ref_entry.blueprint.clone()),
                        site: Some(ref_entry.site.clone()),
                        origin_id: ref_entry.origin_id.clone(),
                        slug: ref_entry.slug.clone(),
                        status: ref_entry.status,
                        published_at: ref_entry.published_at,
                        updated_at: None,
                        updated_by: Some(user.name.clone()),
                        data: next_data,
                        body_markdown: ref_entry.body_markdown.clone(),
                        expected_etag: if !roles_allow_permission(
                            &user,
                            &roles,
                            "entries.publish",
                            Some(&ref_entry.collection),
                        ) {
                            Some(ref_entry.content_hash.clone())
                        } else {
                            None
                        },
                        coercion_options: CoercionOptions::default(),
                    })
                    .await
                    .is_ok()
            {
                state.invalidate_entry_caches(&ref_entry.id, &ref_entry.collection);
            }
        }
    }

    let delete_expected_etag = match resolve_expected_etag(&request, payload.expected_etag.as_deref()) {
        Ok(tag) => {
            if !can_publish {
                tag.or_else(|| Some(existing.content_hash.clone()))
            } else {
                tag
            }
        }
        Err(conflicting) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                conflicting,
                Some(existing.content_hash.clone()),
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
    };

    let title = entry_display_title(existing);
    match state
        .content_store
        .delete_entry(&id, delete_expected_etag.as_deref())
        .await
    {
        Ok(_) => {}
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(build_etag_conflict_response(
                &state,
                collection_cfg,
                &existing.id,
                expected,
                actual,
                &user,
                &roles,
                cp_prefix,
            )
            .await);
        }
        Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
    }
    delete_all_autosaves_for_entry(&id).await;
    cleanup_entry_workflows_on_delete(&id, &existing.site).await;
    delete_localization_states_for_entry(&id).await;
    state.invalidate_entry_caches(&id, &existing.collection);
    {
        let entry_id_key = id.clone();
        let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
        let _ = db::transaction(async move |_tx| {
            db::query!(
                "UPDATE ai_proposals SET status = 'rejected', decided_at = {now_ts}, updated_at = {now_ts} WHERE kind = 'seo_metadata' AND status = 'pending' AND target_key = {entry_id_key}"
            )
            .update()
            .await
        })
        .await;
    }

    let deleted_rel = existing.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.entries.delete",
        Some(deleted_rel.clone()),
        Some(format!("Deleted '{title}'")),
        Some(existing.content_hash.clone()),
        None,
    )
    .await;
    state
        .auto_commit_if_enabled(
            &[deleted_rel],
            &existing.collection,
            "delete",
            &existing.slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;
    broadcast_entry_deleted(existing, &title, Some(user.name.clone())).await;

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "deletedId": id,
                "message": format!("Deleted \"{title}\"."),
            }),
        ));
    }

    inertia.flash("success", format!("Deleted \"{title}\"."));
    Ok(Redirect::to(format!("{cp_prefix}/collections/{handle}")).into_response())
}

/// `GET /cp/api/relations/entries?collections=...&q=...&site=...` — Searchable entry picker API (`T4.7`).
pub async fn search_relations(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;
    let params = parse_query_map(&request);

    let site = resolve_site(&state, &session, params.get("site").map(String::as_str));
    let q_lower = params
        .get("q")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    let requested_cols: Vec<String> = params
        .get("collections")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let allowed_cols: Vec<String> = if requested_cols.is_empty() {
        graph
            .collections
            .keys()
            .filter(|col| {
                roles_allow_any(
                    &user,
                    &roles,
                    &["entries.view", "entries.edit", "entries.publish", "entries.create"],
                    Some(col),
                )
            })
            .cloned()
            .collect()
    } else {
        requested_cols
            .into_iter()
            .filter(|col| {
                graph.collections.contains_key(col)
                    && roles_allow_any(
                        &user,
                        &roles,
                        &["entries.view", "entries.edit", "entries.publish", "entries.create"],
                        Some(col),
                    )
            })
            .collect()
    };

    if allowed_cols.is_empty() {
        return Ok(json_no_store(StatusCode::OK, json!({ "items": [] })));
    }

    let mut entries = EntryQuery::new(&graph)
        .collections(allowed_cols)
        .site(&site)
        .include_drafts()
        .include_future()
        .sort_by("updated_at", SortDirection::Desc)
        .get();

    if !q_lower.is_empty() {
        entries.retain(|entry| {
            entry_display_title(entry).to_ascii_lowercase().contains(&q_lower)
                || entry.slug.to_ascii_lowercase().contains(&q_lower)
                || entry.id.to_ascii_lowercase().contains(&q_lower)
                || entry_subtitle(entry)
                    .is_some_and(|sub| sub.to_ascii_lowercase().contains(&q_lower))
        });
    }

    let items: Vec<ElementSummaryDto> = entries
        .into_iter()
        .take(MAX_RELATION_RESULTS)
        .map(|entry| build_element_summary(&graph, &entry, cp_prefix))
        .collect();

    Ok(json_no_store(StatusCode::OK, json!({ "items": items })))
}

// ============================================================================
// Structured Collection Tree Handlers (`T4.9`)
// ============================================================================

#[allow(clippy::too_many_arguments)]
fn build_tree_node_dto(
    graph: &ContentGraph,
    node: &TreeNode,
    collection: &str,
    site: &str,
    cp_prefix: &str,
    now: DateTime<Utc>,
    seen: &mut HashSet<String>,
) -> Option<CollectionTreeNodeDto> {
    if !seen.insert(node.entry.clone()) {
        return None;
    }
    let entry = graph.entries_by_id.get(&node.entry)?;
    if entry.collection != collection || entry.site != site {
        return None;
    }

    let bp_title = graph
        .blueprints
        .get(&entry.blueprint)
        .or_else(|| {
            let key = format!("collections/{}/{}", entry.collection, entry.blueprint);
            graph.blueprints.get(&key)
        })
        .map_or_else(|| entry.blueprint.clone(), |b| b.title.clone());

    let uri = entry
        .uri
        .clone()
        .or_else(|| {
            graph
                .tree_meta_by_entry_id
                .get(&entry.id)
                .map(|m| m.resolved_uri.clone())
        })
        .unwrap_or_else(|| format!("/{}", entry.slug.trim_start_matches('/')));

    let children: Vec<CollectionTreeNodeDto> = node
        .children
        .iter()
        .filter_map(|child| {
            build_tree_node_dto(graph, child, collection, site, cp_prefix, now, seen)
        })
        .collect();

    Some(CollectionTreeNodeDto {
        entry_id: entry.id.clone(),
        title: entry_display_title(entry),
        slug: entry.slug.clone(),
        uri,
        status: status_slug(entry.status).to_owned(),
        blueprint_title: bp_title,
        updated_label: format_table_timestamp(entry.updated_at, now),
        updated_relative: format_relative_time(entry.updated_at, now),
        edit_url: format!("{cp_prefix}/collections/{}/entries/{}", entry.collection, entry.id),
        is_orphan: false,
        children,
    })
}

fn count_tree_dto_nodes(nodes: &[CollectionTreeNodeDto]) -> usize {
    nodes
        .iter()
        .map(|n| 1 + count_tree_dto_nodes(&n.children))
        .sum()
}

#[allow(clippy::too_many_arguments)]
fn validate_and_convert_tree_nodes(
    incoming: &[IncomingTreeNode],
    graph: &ContentGraph,
    collection: &str,
    site: &str,
    depth: usize,
    total_nodes: &mut usize,
    active_ancestors: &mut HashSet<String>,
    seen: &mut HashSet<String>,
    errors: &mut Vec<FieldError>,
) -> Vec<TreeNode> {
    if depth >= MAX_TREE_DEPTH && !incoming.is_empty() {
        errors.push(FieldError::new(
            "tree",
            format!(
                "Page tree exceeds maximum nesting depth of {MAX_TREE_DEPTH} levels."
            ),
        ));
        return Vec::new();
    }

    let mut out = Vec::with_capacity(incoming.len());
    for node in incoming {
        *total_nodes += 1;
        if *total_nodes > MAX_TREE_NODES {
            errors.push(FieldError::new(
                "tree",
                format!("Page tree cannot contain more than {MAX_TREE_NODES} nodes."),
            ));
            return out;
        }

        let entry_id = node.entry.trim();
        if entry_id.is_empty() {
            errors.push(FieldError::new(
                "tree",
                "Tree node is missing an entry ID.",
            ));
            continue;
        }
        if active_ancestors.contains(entry_id) {
            errors.push(FieldError::new(
                "tree",
                format!("Cycle detected in page tree at entry '{entry_id}'."),
            ));
            continue;
        }
        if !seen.insert(entry_id.to_owned()) {
            errors.push(FieldError::new(
                "tree",
                format!("Duplicate entry '{entry_id}' appears more than once in the page tree."),
            ));
            continue;
        }

        match graph.entries_by_id.get(entry_id) {
            Some(entry) if entry.collection == collection && entry.site == site => {}
            Some(_) => {
                errors.push(FieldError::new(
                    "tree",
                    format!(
                        "Entry '{entry_id}' does not belong to collection '{collection}' in site '{site}'."
                    ),
                ));
                continue;
            }
            None => {
                errors.push(FieldError::new(
                    "tree",
                    format!("Entry '{entry_id}' was not found."),
                ));
                continue;
            }
        }

        active_ancestors.insert(entry_id.to_owned());
        let children = validate_and_convert_tree_nodes(
            &node.children,
            graph,
            collection,
            site,
            depth + 1,
            total_nodes,
            active_ancestors,
            seen,
            errors,
        );
        active_ancestors.remove(entry_id);

        out.push(TreeNode {
            entry: entry_id.to_owned(),
            children,
        });
    }
    out
}

/// `GET /cp/collections/{handle}/tree` — Hierarchical Page Tree view for structured collections (`T4.9`).
pub async fn tree(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        &["entries.view", "entries.edit", "entries.publish", "entries.create"],
        Some(&handle),
    ) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.view",
            Some(&handle),
            &collection_cfg.title,
            &format!("view {} tree", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    if !collection_cfg.structured {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' is not a structured collection."),
        ));
    }

    let query_params = parse_query_map(&request);
    let mut site = resolve_site(&state, &session, query_params.get("site").map(String::as_str));
    if !collection_cfg.sites.is_empty()
        && !collection_cfg.sites.iter().any(|s| s == &site)
        && let Some(first) = collection_cfg.sites.first()
    {
        site = first.clone();
    }

    let now = Utc::now();
    let existing_tree = graph.trees.get(&(site.clone(), handle.clone()));
    let mut seen: HashSet<String> = HashSet::new();
    let mut nodes: Vec<CollectionTreeNodeDto> = existing_tree
        .map(|t| {
            t.tree
                .iter()
                .filter_map(|n| {
                    build_tree_node_dto(&graph, n, &handle, &site, cp_prefix, now, &mut seen)
                })
                .collect()
        })
        .unwrap_or_default();

    // Append any orphan collection entries in this site so every page is visible & draggable.
    let mut orphans: Vec<Arc<Entry>> = EntryQuery::new(&graph)
        .collection(&handle)
        .site(&site)
        .include_drafts()
        .include_future()
        .get()
        .into_iter()
        .filter(|entry| !seen.contains(&entry.id))
        .collect();
    orphans.sort_by(|a, b| {
        let a_home = a.slug == "home" || a.uri.as_deref() == Some("/");
        let b_home = b.slug == "home" || b.uri.as_deref() == Some("/");
        b_home
            .cmp(&a_home)
            .then_with(|| entry_display_title(a).cmp(&entry_display_title(b)))
            .then_with(|| a.slug.cmp(&b.slug))
            .then_with(|| a.id.cmp(&b.id))
    });

    for entry in orphans {
        let bp_title = graph
            .blueprints
            .get(&entry.blueprint)
            .or_else(|| {
                let key = format!("collections/{}/{}", entry.collection, entry.blueprint);
                graph.blueprints.get(&key)
            })
            .map_or_else(|| entry.blueprint.clone(), |b| b.title.clone());
        let uri = entry
            .uri
            .clone()
            .unwrap_or_else(|| format!("/{}", entry.slug.trim_start_matches('/')));
        nodes.push(CollectionTreeNodeDto {
            entry_id: entry.id.clone(),
            title: entry_display_title(&entry),
            slug: entry.slug.clone(),
            uri,
            status: status_slug(entry.status).to_owned(),
            blueprint_title: bp_title,
            updated_label: format_table_timestamp(entry.updated_at, now),
            updated_relative: format_relative_time(entry.updated_at, now),
            edit_url: format!("{cp_prefix}/collections/{}/entries/{}", entry.collection, entry.id),
            is_orphan: true,
            children: Vec::new(),
        });
    }

    let total_pages = count_tree_dto_nodes(&nodes);
    let site_domain = state
        .content_store
        .config()
        .site(&site)
        .map(extract_site_domain)
        .unwrap_or_else(|| "localhost".to_owned());
    let route_pattern = collection_cfg
        .route
        .clone()
        .unwrap_or_else(|| "/{parent_uri}/{slug}".to_owned());
    let save_url = format!("{cp_prefix}/collections/{handle}/tree");
    let etag = existing_tree.map(|t| t.content_hash.clone());
    let collection_meta = build_collection_meta(&state, &graph, collection_cfg, &user, &roles);

    let payload = CollectionTreePayloadDto {
        collection: collection_meta,
        site,
        site_domain,
        route_pattern,
        max_depth: MAX_TREE_DEPTH,
        total_pages,
        etag,
        save_url,
        tree: nodes,
    };

    if wants_json_api(&request) {
        return Ok(json_no_store(StatusCode::OK, payload));
    }

    Ok(render_cp(
        "Entries/Tree",
        props! {
            collection => payload.collection,
            site => payload.site,
            siteDomain => payload.site_domain,
            routePattern => payload.route_pattern,
            maxDepth => payload.max_depth,
            totalPages => payload.total_pages,
            etag => payload.etag,
            saveUrl => payload.save_url,
            tree => payload.tree,
        },
    )
    .into_response())
}

/// `PUT /cp/collections/{handle}/tree` — Save structured page hierarchy & recompute `{parent_uri}` URIs (`T4.9`).
pub async fn update_tree(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(collection_cfg) = graph.collections.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{handle}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.edit", Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.edit",
            Some(&handle),
            &collection_cfg.title,
            &format!("reorder {} tree", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    if !collection_cfg.structured {
        return Err(to_invalid_input(
            &[FieldError::new(
                "collection",
                format!("Collection '{handle}' is not configured as a structured collection."),
            )],
            None,
        )
        .into());
    }

    let payload: UpdateTreePayload = read_json_payload(&mut request).await?;
    let site = if let Some(req_site) = payload
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !state
            .content_store
            .config()
            .sites
            .iter()
            .any(|s| s.handle == req_site)
        {
            return Err(to_invalid_input(
                &[FieldError::new("site", format!("Unknown site '{req_site}'."))],
                None,
            )
            .into());
        }
        req_site.to_owned()
    } else {
        resolve_site(&state, &session, None)
    };

    if !collection_cfg.sites.is_empty() && !collection_cfg.sites.iter().any(|s| s == &site) {
        return Err(to_invalid_input(
            &[FieldError::new(
                "site",
                format!("Collection '{handle}' is not enabled for site '{site}'."),
            )],
            None,
        )
        .into());
    }

    let mut total_nodes = 0usize;
    let mut active_ancestors = HashSet::new();
    let mut seen = HashSet::new();
    let mut errors = Vec::new();
    let converted_nodes = validate_and_convert_tree_nodes(
        &payload.tree,
        &graph,
        &handle,
        &site,
        0,
        &mut total_nodes,
        &mut active_ancestors,
        &mut seen,
        &mut errors,
    );
    if !errors.is_empty() {
        return Err(to_invalid_input(&errors, None).into());
    }

    let before_hash = graph
        .trees
        .get(&(site.clone(), handle.clone()))
        .map(|t| t.content_hash.clone());

    let candidate_tree = CollectionTree {
        collection: handle.clone(),
        site: site.clone(),
        tree: converted_nodes,
        source_path: PathBuf::new(),
        content_hash: String::new(),
    };

    let expected_etag = payload
        .expected_etag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let saved = match state
        .content_store
        .save_tree(candidate_tree, expected_etag)
        .await
    {
        Ok(tree) => tree,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            if wants_json_api(&request) {
                return Ok(json_no_store(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "etag_mismatch",
                        "expected": expected,
                        "actual": actual,
                        "message": "This page tree was modified elsewhere. Reload to inspect the latest version.",
                    }),
                ));
            }
            return Err(to_invalid_input(
                &[FieldError::new(
                    "etag",
                    "This page tree was modified elsewhere. Reload before saving.",
                )],
                None,
            )
            .into());
        }
        Err(StoreError::Model(err)) => {
            let msg = match err {
                ModelError::TreeCycle { entry_id, .. } => {
                    format!("Cycle detected in page tree at entry '{entry_id}'.")
                }
                ModelError::DuplicateTreeEntry { entry_id, .. } => {
                    format!("Duplicate entry '{entry_id}' appears in the page tree.")
                }
                ModelError::MaxTreeDepthExceeded { max_depth, .. } => {
                    format!("Page tree exceeds maximum nesting depth of {max_depth}.")
                }
                ModelError::MissingTreeEntry { entry_id, .. } => {
                    format!("Entry '{entry_id}' does not exist in collection '{handle}'.")
                }
                other => other.to_string(),
            };
            return Err(to_invalid_input(&[FieldError::new("tree", msg)], None).into());
        }
        Err(StoreError::ValidationFailed { diagnostics }) => {
            let errors: Vec<FieldError> = diagnostics
                .iter()
                .map(|d| FieldError::new("tree", d.message.clone()))
                .collect();
            return Err(to_invalid_input(&errors, None).into());
        }
        Err(StoreError::InvalidInput { message }) => {
            return Err(to_invalid_input(&[FieldError::new("tree", message)], None).into());
        }
        Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
    };

    let source_path = saved.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.trees.update",
        Some(source_path.clone()),
        Some(format!(
            "Saved {} tree ({total_nodes} pages, site '{site}')",
            collection_cfg.title
        )),
        before_hash,
        Some(saved.content_hash.clone()),
    )
    .await;

    let updated_graph = state.content_store.load();
    let uris: HashMap<String, String> = updated_graph
        .entries_by_id
        .values()
        .filter(|e| e.collection == handle && e.site == site)
        .filter_map(|e| e.uri.clone().map(|u| (e.id.clone(), u)))
        .collect();

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "etag": saved.content_hash,
                "sourcePath": source_path,
                "nodeCount": total_nodes,
                "uris": uris,
                "message": format!("Saved {} tree.", collection_cfg.title),
            }),
        ));
    }

    inertia.flash("success", format!("Saved {} tree.", collection_cfg.title));
    Ok(Redirect::to(format!("{cp_prefix}/collections/{handle}/tree")).into_response())
}
