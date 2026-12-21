//! Control Panel Taxonomy Terms Index & Relation Picker Handlers (`T4.5`, `T4.7`).
//!
//! Endpoints:
//! - `GET  /cp/taxonomies/{handle}` — Paginated Taxonomy Terms index with search, "Used in" collection filter,
//!   usage filter (`all | used | unused`), sorting (`entries | title | updated_at`), and Inertia partial reloads
//!   (`only: ['terms', 'filters']`) matching Paraframe `frame:783sqr249r`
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
use laravel::http::header::{CACHE_CONTROL, HeaderValue, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::model::create;
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::fs::{SafePath, atomic_write_string};
use stoke_core::models::{Entry, TaxonomyConfig, Term};
use stoke_core::schema::{FieldType, FieldValue};
use stoke_core::store::ContentGraph;

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::shared::{ACTIVE_SITE_SESSION_KEY, project_shared_user};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::{AuditLog, Role, User};
use crate::state::AppState;

use laravel::inertia::props;

const DEFAULT_PER_PAGE: usize = 14;
const MAX_PER_PAGE: usize = 100;
const MAX_RELATION_TERMS: usize = 30;
const RESERVED_TERM_SLUGS: &[&str] = &["taxonomy", "collection", "nav", "global", "globals"];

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
    handle: String,
    taxonomy_title: String,
    default_blueprint: Option<String>,
    title: String,
    slug: String,
    site: String,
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

        let mut errors = Vec::new();
        let title = payload.title.trim().to_owned();
        if title.is_empty() || title.len() > 160 {
            errors.push(FieldError::new(
                "title",
                "Term title must be between 1 and 160 characters.",
            ));
        }

        let explicit_slug = payload
            .slug
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let slug = explicit_slug
            .map(slugify_term)
            .unwrap_or_else(|| slugify_term(&title));
        let site = resolve_site(&app_state, &session, payload.site.as_deref());

        if !is_valid_slug(&slug) {
            errors.push(FieldError::new(
                "slug",
                "Slug must contain only lowercase letters, numbers, and single hyphens.",
            ));
        } else if RESERVED_TERM_SLUGS.contains(&slug.as_str()) {
            errors.push(FieldError::new(
                "slug",
                format!("Slug '{slug}' is reserved and cannot be used for a term."),
            ));
        } else if graph
            .terms_by_id
            .values()
            .any(|t| t.taxonomy == handle && t.site == site && t.slug == slug)
        {
            errors.push(FieldError::new(
                "slug",
                format!("Term '{slug}' already exists in {}.", taxonomy_cfg.title),
            ));
        }

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                handle,
                taxonomy_title: taxonomy_cfg.title.clone(),
                default_blueprint: taxonomy_cfg.default_blueprint.clone(),
                title,
                slug,
                site,
            });
        }

        if !errors.is_empty() {
            return Err(error_to_axum_response(
                to_invalid_input(&errors, None).into(),
            ));
        }

        Ok(Self {
            handle,
            taxonomy_title: taxonomy_cfg.title.clone(),
            default_blueprint: taxonomy_cfg.default_blueprint.clone(),
            title,
            slug,
            site,
        })
    }
}

// ============================================================================
// Helpers
// ============================================================================

async fn load_user_roles(user: &User) -> Vec<Role> {
    if user.is_super_admin {
        return Vec::new();
    }
    if let Some(loaded) = user.roles.try_loaded() {
        loaded.to_vec()
    } else {
        user.roles().get().await.unwrap_or_default()
    }
}

fn roles_allow_any(user: &User, roles: &[Role], permissions: &[&str], scope: Option<&str>) -> bool {
    if user.is_super_admin {
        return true;
    }
    roles.iter().any(|role| {
        role.permissions_iter().any(|granted| {
            permissions
                .iter()
                .any(|perm| User::permission_matches(granted, perm, scope))
        })
    })
}

fn user_can_view_taxonomies(user: &User, roles: &[Role], graph: &ContentGraph) -> bool {
    roles_allow_any(
        user,
        roles,
        &["taxonomies.view", "taxonomies.manage", "entries.view", "entries.edit"],
        None,
    ) || graph.collections.keys().any(|col| {
        roles_allow_any(
            user,
            roles,
            &["entries.view", "entries.edit", "entries.publish", "entries.create"],
            Some(col),
        )
    })
}

fn user_can_manage_taxonomy(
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

fn wants_json_api(request: &Request) -> bool {
    let is_inertia = request.header("x-inertia").is_some();
    (request.wants_json() || request.expects_json()) && !is_inertia
}

fn json_no_store(status: StatusCode, body: impl Serialize) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
        .headers_mut()
        .insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn parse_query_map(request: &Request) -> HashMap<String, String> {
    let raw = request.uri().query().unwrap_or("");
    url::form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn resolve_site(state: &AppState, session: &Session, requested: Option<&str>) -> String {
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

fn singularize_title(title: &str) -> String {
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

fn slugify_term(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    out.trim_matches('-').to_owned()
}

fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 120
        && !slug.starts_with('-')
        && !slug.ends_with('-')
        && !slug.contains("--")
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn format_table_timestamp(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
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

fn format_relative_time(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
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

fn extract_term_refs_for_taxonomy(
    graph: &ContentGraph,
    entry: &Entry,
    taxonomy_handle: &str,
) -> HashSet<String> {
    let mut refs = HashSet::new();

    // 1. Check fields declared as `FieldType::Terms` targeting this taxonomy in the entry's Blueprint.
    let mut candidate_handles: Vec<String> = Vec::new();
    let bp = graph.blueprints.get(&entry.blueprint).or_else(|| {
        let key = format!("collections/{}/{}", entry.collection, entry.blueprint);
        graph.blueprints.get(&key)
    });
    if let Some(bp) = bp
        && let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for rf in resolved {
            if rf.field.field_type == FieldType::Terms {
                let targets: Vec<&str> = rf
                    .field
                    .config
                    .get("taxonomies")
                    .and_then(Value::as_array)
                    .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if targets.is_empty() || targets.contains(&taxonomy_handle) {
                    candidate_handles.push(rf.field.handle);
                }
            }
        }
    }

    // 2. Also include the conventional field matching `taxonomy_handle` directly.
    if !candidate_handles.iter().any(|h| h == taxonomy_handle) {
        candidate_handles.push(taxonomy_handle.to_owned());
    }

    for handle in candidate_handles {
        match entry.data.get(&handle) {
            Some(FieldValue::String(s)) if !s.trim().is_empty() => {
                refs.insert(s.clone());
            }
            Some(FieldValue::List(items)) => {
                for item in items {
                    if let FieldValue::String(s) = item
                        && !s.trim().is_empty()
                    {
                        refs.insert(s.clone());
                    }
                }
            }
            _ => {}
        }
    }

    refs
}

/// Computes per-term usage counts and per-collection breakdowns for a taxonomy & site.
fn compute_term_usage(
    graph: &ContentGraph,
    taxonomy_handle: &str,
    site: &str,
) -> (HashMap<String, usize>, HashMap<String, HashMap<String, usize>>) {
    let mut slug_to_id: HashMap<String, String> = HashMap::new();
    let mut id_set: HashSet<String> = HashSet::new();
    for term in graph.terms_by_id.values() {
        if term.taxonomy == taxonomy_handle && term.site == site {
            slug_to_id.insert(term.slug.clone(), term.id.clone());
            id_set.insert(term.id.clone());
        }
    }

    let mut total_counts: HashMap<String, usize> = HashMap::new();
    let mut col_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();

    for entry in graph.entries_by_id.values() {
        if entry.site != site {
            continue;
        }
        let refs = extract_term_refs_for_taxonomy(graph, entry, taxonomy_handle);
        let mut matched_term_ids: HashSet<&str> = HashSet::new();
        for r in &refs {
            if let Some(tid) = id_set.get(r) {
                matched_term_ids.insert(tid.as_str());
            } else if let Some(tid) = slug_to_id.get(r) {
                matched_term_ids.insert(tid.as_str());
            }
        }
        for tid in matched_term_ids {
            *total_counts.entry(tid.to_owned()).or_insert(0) += 1;
            *col_counts
                .entry(tid.to_owned())
                .or_default()
                .entry(entry.collection.clone())
                .or_insert(0) += 1;
        }
    }

    (total_counts, col_counts)
}

fn associated_collections(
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
    let can_view = user_can_view_taxonomies(&user, &roles, &graph);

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
                    uri: term.uri.clone(),
                    entry_count,
                    unused,
                    used_in,
                    updated_at: term.updated_at.to_rfc3339(),
                    updated_label: format_table_timestamp(term.updated_at, now),
                    updated_relative: format_relative_time(term.updated_at, now),
                    source_path: term.source_path.to_string_lossy().replace('\\', "/"),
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
    };

    Ok(render_cp(
        "Taxonomies/Index",
        props! {
            taxonomy,
            terms,
            filters,
            totalInTaxonomy => total_in_taxonomy,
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
    if !user_can_view_taxonomies(&user, &roles, &graph) {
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
    let ValidatedTermCreate {
        handle,
        taxonomy_title,
        default_blueprint,
        title,
        slug,
        site,
    } = validated;

    let config = state.content_store.config();
    let multi_site = config.sites.len() > 1;
    let default_site = config
        .default_site()
        .map_or_else(|| "default".to_owned(), |s| s.handle.clone());

    let rel_path = if multi_site && site != default_site {
        format!("content/taxonomies/{handle}/{site}/{slug}.yaml")
    } else {
        format!("content/taxonomies/{handle}/{slug}.yaml")
    };

    let safe_path = SafePath::resolve(state.root(), &rel_path)
        .map_err(|err| std::io::Error::other(err.to_string()))?;
    let term_id = format!("{handle}:{site}:{slug}");
    let mut map = serde_json::Map::new();
    map.insert("id".to_owned(), Value::String(term_id.clone()));
    map.insert("title".to_owned(), Value::String(title.clone()));
    if let Some(bp) = &default_blueprint {
        map.insert("blueprint".to_owned(), Value::String(bp.clone()));
    }
    let yaml = serde_saphyr::to_string(&map)
        .map_err(|err| std::io::Error::other(format!("term YAML serialization failed: {err}")))?;
    let yaml = if yaml.ends_with('\n') {
        yaml
    } else {
        format!("{yaml}\n")
    };

    let write_path = safe_path.as_path().to_path_buf();
    tokio::task::spawn_blocking(move || atomic_write_string(&write_path, &yaml))
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))?
        .map_err(|err| std::io::Error::other(err.to_string()))?;

    state
        .content_store
        .reload_full()
        .await
        .map_err(|err| std::io::Error::other(err.to_string()))?;

    let actor_id = Some(user.id.to_string());
    let _ = create!(AuditLog {
        actor_type: "human",
        actor_id: actor_id,
        transport: Some("cp".to_owned()),
        action: "cp.terms.create",
        target_path: Some(rel_path),
        diff_summary: Some(format!("Created term '{title}' ({slug}) in {taxonomy_title}")),
        before_hash: None,
        after_hash: None,
        outcome: "ok",
        duration_ms: None,
    })
    .await;

    let item = RelationTermItemDto {
        id: term_id,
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
