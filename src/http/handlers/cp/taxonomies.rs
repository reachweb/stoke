//! Control Panel Taxonomy Terms Index & Relation Picker Handlers (`T4.5`, `T4.7`).
//!
//! Endpoints:
//! - `GET  /cp/taxonomies/{handle}` — Paginated Taxonomy Terms index with search, "Used in" collection filter,
//!   usage filter (`all | used | unused`), sorting (`entries | title | updated_at`), and Inertia partial reloads
//!   (`only: ['terms', 'filters']`) matching Paraframe `frame:783sqr249r`
//! - Settings, the taxonomies index, and term editing live in `taxonomy_settings.rs` and `terms.rs`
//! - `GET  /cp/api/relations/terms` — Authenticated term search for `TermsRelationField`
//! - `POST /cp/api/taxonomies/{handle}/terms` — Create a new flat-file term atomically (supports inline
//!   "Create new term" in `TermsRelationField` and `+ New <Term>` on Taxonomy Index)

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::models::{TaxonomyConfig, Term, slugify_term};
use stoke_core::schema::CoercionOptions;
use stoke_core::store::{
    ContentGraph, CreateTermInput, GlobalTermRef, StoreError, TaxonomyFieldRef, TermHolderKind,
};
use stoke_core::validation::ValidationDiagnostic;

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    format_relative_time, format_table_timestamp, json_no_store, load_user_roles, parse_query_map,
    record_cp_audit, resolve_site, roles_allow_any, wants_json_api,
};
use crate::http::handlers::cp::shared::project_shared_user;
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::{Role, User};
use crate::state::AppState;

use laravel::inertia::props;

const DEFAULT_PER_PAGE: usize = 14;
const MAX_PER_PAGE: usize = 100;
const MAX_RELATION_TERMS: usize = 30;

// ============================================================================
// DTOs
// ============================================================================

/// Collection usage badge rendered in the `Used in` column of `Taxonomies/Index.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermCollectionUsageDto {
    pub handle: String,
    pub title: String,
    pub count: usize,
}

/// Taxonomy term row DTO (`GET /cp/taxonomies/{handle}`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyTermRowDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub uri: Option<String>,
    pub entry_count: usize,
    pub unused: bool,
    pub used_in: Vec<TermCollectionUsageDto>,
    pub updated_at: String,
    pub updated_label: String,
    pub updated_relative: String,
    pub source_path: String,
    pub edit_url: String,
}

/// Paginated terms list DTO.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatedTermsDto {
    pub items: Vec<TaxonomyTermRowDto>,
    pub total: usize,
    pub page: usize,
    pub per_page: usize,
    pub total_pages: usize,
    pub has_prev: bool,
    pub has_next: bool,
}

/// Active filter/sort state echoed to `Taxonomies/Index.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyFiltersDto {
    pub q: String,
    pub collection: String,
    pub usage: String,
    pub site: String,
    pub sort: String,
    pub dir: String,
    pub page: usize,
    pub per_page: usize,
}

/// Collection option linked to this taxonomy.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyCollectionOptionDto {
    pub handle: String,
    pub title: String,
}

/// Taxonomy header metadata DTO.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyMetaDto {
    pub handle: String,
    pub title: String,
    pub singular_title: String,
    pub route: Option<String>,
    pub used_by_summary: String,
    pub collections: Vec<TaxonomyCollectionOptionDto>,
    pub index_url: String,
    pub create_term_url: String,
    pub can_manage: bool,
    pub can_configure: bool,
    pub update_url: String,
    pub bulk_url: String,
    pub blueprint_url: Option<String>,
    pub etag: Option<String>,
    /// Handles from `collection.yaml` only, unlike `collections`, which adds observed usage.
    pub linked_collections: Vec<String>,
    pub deletable: bool,
    pub delete_blockers: TaxonomyDeleteBlockersDto,
}

/// Global set, term, or field default that uses terms, with a link to where it is edited.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalUseDto {
    pub kind: TermHolderKind,
    pub handle: String,
    pub title: String,
    pub site: String,
    pub term_slugs: Vec<String>,
    pub edit_url: String,
}

pub(crate) fn global_uses(globals: &[GlobalTermRef], cp_prefix: &str) -> Vec<GlobalUseDto> {
    globals
        .iter()
        .map(|global| GlobalUseDto {
            kind: global.kind,
            handle: global.handle.clone(),
            title: global.title.clone(),
            site: global.site.clone(),
            term_slugs: global.term_slugs.clone(),
            edit_url: match (global.kind, global.container.as_deref()) {
                (TermHolderKind::Term, Some(taxonomy)) => {
                    let query = url::form_urlencoded::Serializer::new(String::new())
                        .append_pair("q", &global.handle)
                        .append_pair("site", &global.site)
                        .finish();
                    format!("{cp_prefix}/taxonomies/{taxonomy}?{query}")
                }
                (TermHolderKind::Default, Some(key)) => format!("{cp_prefix}/blueprints/{key}"),
                _ => format!("{cp_prefix}/globals/{}?site={}", global.handle, global.site),
            },
        })
        .collect()
}

/// What still uses a taxonomy and prevents deleting it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyDeleteBlockersDto {
    pub entry_count: usize,
    pub globals: Vec<GlobalUseDto>,
    pub fields: Vec<TaxonomyFieldRef>,
}

impl TaxonomyDeleteBlockersDto {
    pub(crate) fn for_taxonomy(graph: &ContentGraph, handle: &str, cp_prefix: &str) -> Self {
        let blockers = graph.taxonomy_delete_blockers(handle);
        Self {
            entry_count: blockers.entry_ids.len(),
            globals: global_uses(&blockers.globals, cp_prefix),
            fields: blockers.fields,
        }
    }
}

/// Compact term summary returned by `GET /cp/api/relations/terms` and `POST /cp/api/taxonomies/{handle}/terms`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationTermItemDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub taxonomy: String,
    pub taxonomy_title: String,
    pub entry_count: usize,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreateTermPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    site: Option<String>,
}

/// Precognition-aware validated payload for `POST /cp/api/taxonomies/{handle}/terms`.
pub struct ValidatedTermCreate {
    input: CreateTermInput,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedTermCreate {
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

        let graph = app_state.content_store.load();
        let Some(taxonomy_cfg) = graph.taxonomies.get(&handle) else {
            return Err(response_to_axum(json_no_store(
                StatusCode::NOT_FOUND,
                json!({ "error": "not_found", "message": format!("Taxonomy '{handle}' not found.") }),
            )));
        };

        let roles = load_user_roles(&user).await;
        if !user_can_manage_taxonomy(&user, &roles, &graph, &handle) {
            return Err(response_to_axum(json_no_store(
                StatusCode::FORBIDDEN,
                json!({
                    "error": "forbidden",
                    "message": format!("You do not have permission to create terms in {}.", taxonomy_cfg.title),
                }),
            )));
        }

        request.load_input().await.map_err(error_to_axum_response)?;
        let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
        let payload: CreateTermPayload = serde_json::from_slice(bytes).map_err(|err| {
            error_to_axum_response(
                to_invalid_input(
                    &[FieldError::new("payload", format!("Invalid JSON payload: {err}"))],
                    None,
                )
                .into(),
            )
        })?;

        let title = payload.title.trim().to_owned();
        let slug = payload
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| slugify_term(&title), slugify_term);
        let input = CreateTermInput {
            site: resolve_site(&app_state, &session, payload.site.as_deref()),
            taxonomy: handle,
            slug,
            title,
            data: None,
            coercion_options: CoercionOptions::default(),
        };
        let errors = diagnostics_to_field_errors(&app_state.content_store.validate_new_term(&input));

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
        } else if !errors.is_empty() {
            return Err(error_to_axum_response(
                to_invalid_input(&errors, None).into(),
            ));
        }
        Ok(Self { input })
    }
}

// ============================================================================
// Helpers
// ============================================================================

/// Unscoped grants, and any rights on entries or the site's setup, open every taxonomy. A grant
/// scoped to one taxonomy opens only that one. `None` asks about every taxonomy.
pub(crate) fn can_view_taxonomy(
    graph: &ContentGraph,
    taxonomy_handle: Option<&str>,
    allows: impl Fn(&str, Option<&str>) -> bool,
) -> bool {
    ["taxonomies.view", "taxonomies.manage"]
        .iter()
        .any(|permission| allows(permission, taxonomy_handle))
        || ["entries.view", "entries.edit", "blueprints.manage", "settings.manage"]
            .iter()
            .any(|permission| allows(permission, None))
        || graph.collections.keys().any(|collection| {
            ["entries.view", "entries.edit", "entries.publish", "entries.create"]
                .iter()
                .any(|permission| allows(permission, Some(collection)))
        })
}

pub(crate) fn user_can_view_taxonomy(
    user: &User,
    roles: &[Role],
    graph: &ContentGraph,
    taxonomy_handle: Option<&str>,
) -> bool {
    can_view_taxonomy(graph, taxonomy_handle, |permission, scope| {
        roles_allow_any(user, roles, &[permission], scope)
    })
}

/// Handles of the taxonomies the user may view.
pub(crate) fn viewable_taxonomies(
    user: &User,
    roles: &[Role],
    graph: &ContentGraph,
) -> HashSet<String> {
    graph
        .taxonomies
        .keys()
        .filter(|handle| user_can_view_taxonomy(user, roles, graph, Some(handle)))
        .cloned()
        .collect()
}

/// Returns `true` when the user may change a taxonomy's settings or delete it, or create one when
/// `taxonomy_handle` is `None`.
pub(crate) fn user_can_configure_taxonomy(
    user: &User,
    roles: &[Role],
    taxonomy_handle: Option<&str>,
) -> bool {
    roles_allow_any(user, roles, &["taxonomies.manage"], taxonomy_handle)
        || roles_allow_any(user, roles, &["blueprints.manage", "settings.manage"], None)
}

/// Returns `true` when the user may edit `collection.yaml` and Blueprints by linking a taxonomy.
pub(crate) fn user_can_link_collections(user: &User, roles: &[Role]) -> bool {
    roles_allow_any(user, roles, &["blueprints.manage", "collections.manage"], None)
}

/// Collections offered in the create dialog and settings; empty when the user can't link them.
pub(crate) fn collection_options(
    graph: &ContentGraph,
    can_link: bool,
) -> Vec<TaxonomyCollectionOptionDto> {
    let mut options: Vec<TaxonomyCollectionOptionDto> = graph
        .collections
        .values()
        .filter(|_| can_link)
        .map(|col| TaxonomyCollectionOptionDto {
            handle: col.handle.clone(),
            title: col.title.clone(),
        })
        .collect();
    options.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));
    options
}

/// CP URL of a term's JSON editor (`GET` and `PUT`).
pub(crate) fn term_editor_url(cp_prefix: &str, term: &Term) -> String {
    let encode = |raw: &str| -> String {
        // Form encoding writes a space as `+`, which is a literal plus sign in a path.
        url::form_urlencoded::byte_serialize(raw.as_bytes())
            .collect::<String>()
            .replace('+', "%20")
    };
    format!(
        "{cp_prefix}/taxonomies/{}/terms/{}?site={}",
        term.taxonomy,
        encode(&term.slug),
        encode(&term.site)
    )
}

pub(crate) fn user_can_manage_taxonomy(
    user: &User,
    roles: &[Role],
    graph: &ContentGraph,
    taxonomy_handle: &str,
) -> bool {
    roles_allow_any(user, roles, &["taxonomies.manage"], Some(taxonomy_handle))
        || roles_allow_any(user, roles, &["entries.edit", "entries.create"], None)
        || graph
            .collections
            .values()
            .filter(|col| col.taxonomies.iter().any(|t| t == taxonomy_handle))
            .any(|col| {
                roles_allow_any(
                    user,
                    roles,
                    &["entries.edit", "entries.create"],
                    Some(&col.handle),
                )
            })
}

pub(crate) fn singularize_title(title: &str) -> String {
    let trimmed = title.trim();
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

/// Computes per-term usage counts and per-collection breakdowns for a taxonomy & site.
pub(crate) fn compute_term_usage(
    graph: &ContentGraph,
    taxonomy_handle: &str,
    site: &str,
) -> (HashMap<String, usize>, HashMap<String, HashMap<String, usize>>) {
    let mut total_counts: HashMap<String, usize> = HashMap::new();
    let mut col_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for (term_id, entry_ids) in graph.term_usage(taxonomy_handle) {
        if graph.term(&term_id).is_none_or(|term| term.site != site) {
            continue;
        }
        let by_collection = col_counts.entry(term_id.clone()).or_default();
        for entry in entry_ids.iter().filter_map(|id| graph.entry(id)) {
            *by_collection.entry(entry.collection.clone()).or_insert(0) += 1;
        }
        total_counts.insert(term_id, entry_ids.len());
    }
    (total_counts, col_counts)
}

pub(crate) fn diagnostics_to_field_errors(diagnostics: &[ValidationDiagnostic]) -> Vec<FieldError> {
    diagnostics
        .iter()
        .map(|d| FieldError::new(d.field_path.as_deref().unwrap_or("data"), d.message.clone()))
        .collect()
}

/// Turns a store error the user can fix into field errors, and anything else into a 500.
///
/// `conflict_field` is the field to blame when the taxonomy or term already exists.
pub(crate) fn store_error_to_response_error(
    err: &StoreError,
    conflict_field: &str,
) -> laravel::Error {
    let errors = match err {
        StoreError::ValidationFailed { diagnostics } => diagnostics_to_field_errors(diagnostics),
        StoreError::AlreadyExists { .. } => vec![FieldError::new(
            conflict_field,
            format!("This {conflict_field} is already in use."),
        )],
        StoreError::InvalidInput { message } => vec![FieldError::new(conflict_field, message)],
        StoreError::Model(err) => vec![FieldError::new(
            conflict_field,
            format!("A YAML file this change needs is invalid: {err}"),
        )],
        other => return std::io::Error::other(other.to_string()).into(),
    };
    to_invalid_input(&errors, None).into()
}

pub(crate) fn associated_collections(
    graph: &ContentGraph,
    taxonomy: &TaxonomyConfig,
    observed_col_counts: &HashMap<String, HashMap<String, usize>>,
) -> Vec<TaxonomyCollectionOptionDto> {
    let mut handles: HashSet<String> = HashSet::new();
    for col in graph.collections.values() {
        if col.taxonomies.iter().any(|t| t == &taxonomy.handle) {
            handles.insert(col.handle.clone());
        }
    }
    for col_map in observed_col_counts.values() {
        for handle in col_map.keys() {
            handles.insert(handle.clone());
        }
    }

    let mut opts: Vec<TaxonomyCollectionOptionDto> = handles
        .into_iter()
        .filter_map(|h| {
            graph
                .collections
                .get(&h)
                .map(|c| TaxonomyCollectionOptionDto {
                    handle: c.handle.clone(),
                    title: c.title.clone(),
                })
        })
        .collect();
    opts.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));
    opts
}

fn format_used_by_summary(cols: &[TaxonomyCollectionOptionDto]) -> String {
    match cols.len() {
        0 => "Not yet linked to a collection".to_owned(),
        1 => format!("Used by {}", cols[0].title),
        2 => format!("Used by {} and {}", cols[0].title, cols[1].title),
        _ => {
            let head: Vec<&str> = cols[..cols.len() - 1]
                .iter()
                .map(|c| c.title.as_str())
                .collect();
            format!("Used by {}, and {}", head.join(", "), cols[cols.len() - 1].title)
        }
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/taxonomies/{handle}` — Paginated Taxonomy Terms Index (`T4.5`, Paraframe `frame:783sqr249r`).
pub async fn index(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(taxonomy_cfg) = graph.taxonomies.get(&handle) else {
        if wants_json_api(&request) {
            return Ok(json_no_store(
                StatusCode::NOT_FOUND,
                json!({ "error": "not_found", "message": format!("Taxonomy '{handle}' not found.") }),
            ));
        }
        return Ok((StatusCode::NOT_FOUND, format!("Taxonomy '{handle}' not found.")).into_response());
    };

    let roles = load_user_roles(&user).await;
    let can_view = user_can_view_taxonomy(&user, &roles, &graph, Some(&handle));

    if !can_view {
        let shared_user = project_shared_user(&user).await;
        if let Some(inertia) = request.inertia() {
            return Ok(inertia
                .render(
                    "Errors/Forbidden",
                    props! {
                        resource => taxonomy_cfg.title.as_str(),
                        permission => format!("taxonomies.view:{handle}"),
                        permissionLabel => format!("view {}", taxonomy_cfg.title),
                        roleSummary => shared_user.primary_role,
                        backUrl => cp_prefix,
                        backLabel => "Home",
                        lockedSection => Some("taxonomies"),
                    },
                )
                .with_status(StatusCode::FORBIDDEN)
                .into_response());
        }
        return Ok((StatusCode::FORBIDDEN, "Forbidden").into_response());
    }

    let query = parse_query_map(&request);
    let q = query
        .get("q")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let q_lower = q.to_ascii_lowercase();
    let col_filter = query
        .get("collection")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_owned());
    let usage_filter = query
        .get("usage")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "all" | "used" | "unused"))
        .unwrap_or_else(|| "all".to_owned());
    let site = resolve_site(&state, &session, query.get("site").map(String::as_str));

    let sort_param = query
        .get("sort")
        .map(|s| s.trim().to_owned())
        .filter(|s| matches!(s.as_str(), "entries" | "title" | "updated_at"))
        .unwrap_or_else(|| "entries".to_owned());
    let dir_param = query
        .get("dir")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "asc" || s == "desc")
        .unwrap_or_else(|| {
            if sort_param == "title" {
                "asc".to_owned()
            } else {
                "desc".to_owned()
            }
        });
    let page = query
        .get("page")
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    let per_page = query
        .get("per_page")
        .and_then(|p| p.parse::<usize>().ok())
        .unwrap_or(DEFAULT_PER_PAGE)
        .clamp(1, MAX_PER_PAGE);

    let (total_counts, col_counts) = compute_term_usage(&graph, &handle, &site);
    let assoc_collections = associated_collections(&graph, taxonomy_cfg, &col_counts);
    let now = Utc::now();

    let all_site_terms: Vec<&Term> = graph
        .terms_by_id
        .values()
        .filter(|t| t.taxonomy == handle && t.site == site)
        .map(std::sync::Arc::as_ref)
        .collect();
    let total_in_taxonomy = all_site_terms.len();

    let mut rows: Vec<(TaxonomyTermRowDto, DateTime<Utc>)> = all_site_terms
        .into_iter()
        .filter_map(|term| {
            let entry_count = total_counts.get(&term.id).copied().unwrap_or(0);
            let unused = entry_count == 0;

            let mut used_in: Vec<TermCollectionUsageDto> = col_counts
                .get(&term.id)
                .map(|map| {
                    map.iter()
                        .map(|(col_handle, count)| {
                            let col_title = graph
                                .collections
                                .get(col_handle)
                                .map_or_else(|| col_handle.clone(), |c| c.title.clone());
                            TermCollectionUsageDto {
                                handle: col_handle.clone(),
                                title: col_title,
                                count: *count,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            used_in.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

            if !q_lower.is_empty()
                && !term.title.to_ascii_lowercase().contains(&q_lower)
                && !term.slug.to_ascii_lowercase().contains(&q_lower)
            {
                return None;
            }
            if col_filter != "all" && !used_in.iter().any(|u| u.handle == col_filter) {
                return None;
            }
            if usage_filter == "used" && unused {
                return None;
            }
            if usage_filter == "unused" && !unused {
                return None;
            }

            Some((
                TaxonomyTermRowDto {
                    id: term.id.clone(),
                    slug: term.slug.clone(),
                    title: term.title.clone(),
                    uri: Some(graph.public_term_uri(term)),
                    entry_count,
                    unused,
                    used_in,
                    updated_at: term.updated_at.to_rfc3339(),
                    updated_label: format_table_timestamp(term.updated_at, now),
                    updated_relative: format_relative_time(term.updated_at, now),
                    source_path: term.source_path.to_string_lossy().replace('\\', "/"),
                    edit_url: term_editor_url(cp_prefix, term),
                },
                term.updated_at,
            ))
        })
        .collect();

    rows.sort_by(|(a, a_ts), (b, b_ts)| {
        let ord = match sort_param.as_str() {
            "title" => a.title.to_ascii_lowercase().cmp(&b.title.to_ascii_lowercase()),
            "updated_at" => a_ts.cmp(b_ts),
            _ => a.entry_count.cmp(&b.entry_count),
        };
        let directed = if dir_param == "asc" { ord } else { ord.reverse() };
        directed.then_with(|| a.title.cmp(&b.title)).then_with(|| a.slug.cmp(&b.slug))
    });

    let total = rows.len();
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
    let page_items: Vec<TaxonomyTermRowDto> = if start >= total {
        Vec::new()
    } else {
        rows.into_iter()
            .skip(start)
            .take(per_page)
            .map(|(dto, _)| dto)
            .collect()
    };

    let terms = PaginatedTermsDto {
        items: page_items,
        total,
        page: clamped_page,
        per_page,
        total_pages,
        has_prev: clamped_page > 1 && total > 0,
        has_next: clamped_page < total_pages,
    };

    let filters = TaxonomyFiltersDto {
        q,
        collection: col_filter,
        usage: usage_filter,
        site,
        sort: sort_param,
        dir: dir_param,
        page: clamped_page,
        per_page,
    };

    let can_manage = user_can_manage_taxonomy(&user, &roles, &graph, &handle);
    let used_by_summary = format_used_by_summary(&assoc_collections);
    let delete_blockers = TaxonomyDeleteBlockersDto::for_taxonomy(&graph, &handle, cp_prefix);
    let mut linked_collections: Vec<String> = graph
        .collections
        .values()
        .filter(|col| col.taxonomies.contains(&handle))
        .map(|col| col.handle.clone())
        .collect();
    linked_collections.sort();
    let taxonomy = TaxonomyMetaDto {
        handle: taxonomy_cfg.handle.clone(),
        title: taxonomy_cfg.title.clone(),
        singular_title: singularize_title(&taxonomy_cfg.title),
        route: taxonomy_cfg.route.clone(),
        used_by_summary,
        collections: assoc_collections,
        index_url: format!("{cp_prefix}/taxonomies/{handle}"),
        create_term_url: format!("{cp_prefix}/api/taxonomies/{handle}/terms"),
        can_manage,
        can_configure: user_can_configure_taxonomy(&user, &roles, Some(&handle)),
        update_url: format!("{cp_prefix}/taxonomies/{handle}"),
        bulk_url: format!("{cp_prefix}/taxonomies/{handle}/bulk"),
        blueprint_url: graph
            .default_blueprint_for_taxonomy(taxonomy_cfg)
            .map(|bp| format!("{cp_prefix}/blueprints/{}", bp.key())),
        etag: state.content_store.taxonomy_etag(&handle),
        linked_collections,
        deletable: graph.taxonomy_delete_blockers(&handle).is_empty(),
        delete_blockers,
    };
    let collection_options =
        collection_options(&graph, user_can_link_collections(&user, &roles));

    Ok(render_cp(
        "Taxonomies/Index",
        props! {
            taxonomy,
            terms,
            filters,
            totalInTaxonomy => total_in_taxonomy,
            collectionOptions => collection_options,
        },
    )
    .into_response())
}

/// `GET /cp/api/relations/terms?taxonomies=...&q=...&site=...` — Term picker search API (`T4.7`).
pub async fn search_relations(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;
    let viewable = viewable_taxonomies(&user, &roles, &graph);
    if viewable.is_empty() && !user_can_view_taxonomy(&user, &roles, &graph, None) {
        return Ok(json_no_store(
            StatusCode::FORBIDDEN,
            json!({
                "error": "forbidden",
                "message": "You do not have permission to view taxonomy terms.",
            }),
        ));
    }
    let params = parse_query_map(&request);
    let site = resolve_site(&state, &session, params.get("site").map(String::as_str));
    let q_lower = params
        .get("q")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();

    let allowed_taxonomies: HashSet<String> = params
        .get("taxonomies")
        .map(|raw| {
            raw.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let mut items: Vec<RelationTermItemDto> = graph
        .terms_by_id
        .values()
        .filter(|term| {
            term.site == site
                && viewable.contains(&term.taxonomy)
                && (allowed_taxonomies.is_empty() || allowed_taxonomies.contains(&term.taxonomy))
                && (q_lower.is_empty()
                    || term.title.to_ascii_lowercase().contains(&q_lower)
                    || term.slug.to_ascii_lowercase().contains(&q_lower))
        })
        .map(|term| {
            let tax_title = graph
                .taxonomies
                .get(&term.taxonomy)
                .map_or_else(|| term.taxonomy.clone(), |t| t.title.clone());
            RelationTermItemDto {
                id: term.id.clone(),
                slug: term.slug.clone(),
                title: term.title.clone(),
                taxonomy: term.taxonomy.clone(),
                taxonomy_title: tax_title,
                entry_count: 0,
            }
        })
        .collect();

    items.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.slug.cmp(&b.slug)));
    items.truncate(MAX_RELATION_TERMS);

    Ok(json_no_store(StatusCode::OK, json!({ "items": items })))
}

/// `POST /cp/api/taxonomies/{handle}/terms` — Create a new flat-file term YAML atomically (`T4.7`).
pub async fn store_term(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    validated: ValidatedTermCreate,
) -> laravel::Result<Response> {
    let input = validated.input;
    let term = match state.content_store.create_term(input.clone()).await {
        Ok(saved) => saved.term,
        Err(err) => return Err(store_error_to_response_error(&err, "slug")),
    };
    let CreateTermInput {
        taxonomy: handle,
        slug,
        title,
        ..
    } = input;
    let taxonomy_title = state
        .content_store
        .load()
        .taxonomies
        .get(&handle)
        .map_or_else(|| handle.clone(), |cfg| cfg.title.clone());

    let rel_path = term.source_path.to_string_lossy().replace('\\', "/");
    record_cp_audit(
        &user,
        "cp.terms.create",
        Some(rel_path.clone()),
        Some(format!("Created term '{title}' ({slug}) in {taxonomy_title}")),
        None,
        Some(term.content_hash.clone()),
    )
    .await;
    state
        .auto_commit_if_enabled(
            &[rel_path],
            &handle,
            "create",
            &slug,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    let item = RelationTermItemDto {
        id: term.id.clone(),
        slug,
        title,
        taxonomy: handle,
        taxonomy_title,
        entry_count: 0,
    };

    Ok(json_no_store(
        StatusCode::CREATED,
        json!({ "ok": true, "term": item }),
    ))
}
