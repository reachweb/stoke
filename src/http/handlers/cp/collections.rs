//! Control Panel Collections Index & Create Collection Handlers (`frame:zt9mxoc1nm`,
//! `frame:x6y7t4if0l`, `frame:08wwm4pca2`).
//!
//! Endpoints:
//! - `GET  /cp/collections` — Overview of all collections visible to the signed-in user with
//!   route patterns, mode cues (`Dated`, `Structured tree`), default blueprint handle, entry
//!   counts, latest entry update timestamp, and row actions (`+ New`, `Tree`, `Configure`).
//! - `POST /cp/collections` — Precognition-enabled creation of a new collection YAML
//!   (`content/collections/{handle}/collection.yaml`), optional structured tree YAML, and starter
//!   default Blueprint if none exists yet.

use std::collections::HashMap;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::models::{CollectionConfig, CollectionTree, SortDirection};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, FieldType,
    SectionPlacement,
};
use stoke_core::store::{ContentGraph, StoreError};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    format_relative_time, json_no_store, load_user_roles, parse_query_map, record_cp_audit,
    resolve_site, roles_allow_any, roles_allow_permission, wants_json_api,
};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::User;
use crate::state::AppState;

const MAX_COLLECTION_TITLE_CHARS: usize = 120;
const MAX_COLLECTION_HANDLE_CHARS: usize = 64;
const MAX_COLLECTION_ROUTE_CHARS: usize = 255;

const SUPPORTED_ROUTE_TOKENS: &[&str] = &[
    "slug",
    "parent_uri",
    "year",
    "month",
    "day",
    "collection",
    "site",
    "id",
];

/// Summary row for a single collection on `Collections/Index.tsx` (`frame:zt9mxoc1nm`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollectionIndexRowDto {
    pub handle: String,
    pub title: String,
    pub source_path: String,
    pub route: Option<String>,
    pub dated: bool,
    pub structured: bool,
    pub blueprint_handle: String,
    pub blueprint_key: Option<String>,
    pub blueprint_icon: Option<String>,
    pub entry_count: usize,
    pub updated_at: Option<String>,
    pub updated_label: String,
    pub index_url: String,
    pub create_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree_url: Option<String>,
    pub configure_url: String,
    pub can_create_entry: bool,
    pub can_configure: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreateCollectionPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    handle: String,
    #[serde(default)]
    route: Option<String>,
    #[serde(default)]
    dated: bool,
    #[serde(default)]
    structured: bool,
}

/// Validates a snake_case collection handle (`^[a-z0-9_]+$`, 1..=64 chars).
fn is_valid_collection_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= MAX_COLLECTION_HANDLE_CHARS
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Validates an optional collection route pattern (e.g., `/podcasts/{slug}`).
fn validate_route_pattern(route: &str) -> Result<(), String> {
    if route.len() > MAX_COLLECTION_ROUTE_CHARS {
        return Err(format!(
            "Route pattern must be {MAX_COLLECTION_ROUTE_CHARS} characters or fewer."
        ));
    }
    if !route.starts_with('/') {
        return Err("Route pattern must start with `/` (for example `/podcasts/{slug}`).".to_owned());
    }
    if route
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '?' | '#'))
        || route.contains("..")
    {
        return Err(
            "Route pattern cannot contain spaces, `..`, backslashes, query strings, or fragments."
                .to_owned(),
        );
    }

    let mut rest = route;
    while let Some(open) = rest.find('{') {
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            return Err("Route pattern contains an unclosed `{` token.".to_owned());
        };
        let token = &after_open[..close];
        if !SUPPORTED_ROUTE_TOKENS.contains(&token) {
            return Err(format!(
                "Unsupported route token `{{{token}}}`. Use one of: {{slug}}, {{parent_uri}}, {{year}}, {{month}}, {{day}}, {{collection}}, {{site}}, {{id}}."
            ));
        }
        rest = &after_open[close + 1..];
    }
    if rest.contains('}') {
        return Err("Route pattern contains an unmatched `}` token.".to_owned());
    }

    Ok(())
}

async fn read_collection_payload(request: &mut Request) -> laravel::Result<CreateCollectionPayload> {
    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if !bytes.is_empty() && bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'{') {
        return serde_json::from_slice::<CreateCollectionPayload>(bytes).map_err(|err| {
            to_invalid_input(
                &[FieldError::new(
                    "payload",
                    format!("Invalid JSON payload: {err}"),
                )],
                None,
            )
            .into()
        });
    }

    let mut fields: HashMap<String, String> = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(bytes) {
        fields.insert(k.into_owned(), v.into_owned());
    }
    let read_str = |key: &str| -> String { fields.get(key).cloned().unwrap_or_default() };
    let read_bool = |key: &str| -> bool {
        fields.get(key).is_some_and(|s| {
            matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
    };

    let route_raw = read_str("route");
    Ok(CreateCollectionPayload {
        title: read_str("title"),
        handle: read_str("handle"),
        route: if route_raw.trim().is_empty() {
            None
        } else {
            Some(route_raw)
        },
        dated: read_bool("dated"),
        structured: read_bool("structured"),
    })
}

fn handle_validation_errors(
    request: &Request,
    errors: Vec<FieldError>,
) -> laravel::Result<Response> {
    if wants_json_api(request) {
        let mut map = HashMap::new();
        for e in &errors {
            map.insert(e.field_path.clone(), e.message.clone());
        }
        let message = errors
            .first()
            .map_or_else(|| "Validation failed.".to_owned(), |e| e.message.clone());
        return Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "validation_failed",
                "message": message,
                "errors": map,
            }),
        ));
    }
    Err(to_invalid_input(&errors, None).into())
}

/// Precognition-aware validated payload for `POST /cp/collections`.
pub struct ValidatedCreateCollection {
    title: String,
    handle: String,
    route: Option<String>,
    dated: bool,
    structured: bool,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedCreateCollection {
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
        let payload = read_collection_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let title = payload.title.trim().to_owned();
        let handle = payload.handle.trim().to_ascii_lowercase();
        let route = payload
            .route
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let mut errors = Vec::new();
        if title.is_empty() {
            errors.push(FieldError::new("title", "Title is required."));
        } else if title.chars().count() > MAX_COLLECTION_TITLE_CHARS {
            errors.push(FieldError::new(
                "title",
                format!("Title must be {MAX_COLLECTION_TITLE_CHARS} characters or fewer."),
            ));
        }

        if !is_valid_collection_handle(&handle) {
            errors.push(FieldError::new(
                "handle",
                "Handle must contain only lowercase letters, digits, and underscores (^[a-z0-9_]+$).",
            ));
        } else {
            let graph = app_state.content_store.load();
            if graph.collections.contains_key(&handle) {
                errors.push(FieldError::new(
                    "handle",
                    format!("Collection '{handle}' already exists."),
                ));
            }
        }

        if let Some(ref pattern) = route
            && let Err(msg) = validate_route_pattern(pattern)
        {
            errors.push(FieldError::new("route", msg));
        }

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                title,
                handle,
                route,
                dated: payload.dated,
                structured: payload.structured,
                request,
            });
        }

        if !errors.is_empty() {
            let resp =
                handle_validation_errors(&request, errors).map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            title,
            handle,
            route,
            dated: payload.dated,
            structured: payload.structured,
            request,
        })
    }
}

fn resolve_primary_blueprint(
    graph: &ContentGraph,
    col: &CollectionConfig,
) -> (String, Option<String>, Option<String>) {
    let prefix = format!("collections/{}/", col.handle);

    if let Some(default_key) = col.default_blueprint.as_deref() {
        let normalized = if default_key.contains('/') {
            default_key.to_owned()
        } else {
            format!("{prefix}{default_key}")
        };
        if let Some(bp) = graph.blueprints.get(&normalized) {
            return (bp.handle.clone(), Some(normalized), bp.icon.clone());
        }
        let short = normalized
            .rsplit('/')
            .next()
            .unwrap_or(&col.handle)
            .to_owned();
        return (short, None, None);
    }

    let mut matching: Vec<(&String, &Blueprint)> = graph
        .blueprints
        .iter()
        .filter(|(k, _)| k.starts_with(&prefix))
        .map(|(k, bp)| (k, bp.as_ref()))
        .collect();
    matching.sort_by(|a, b| a.0.cmp(b.0));

    if let Some((key, bp)) = matching.first() {
        return (bp.handle.clone(), Some((*key).clone()), bp.icon.clone());
    }

    (col.handle.clone(), None, None)
}

fn build_starter_collection_blueprint(namespace: &str, handle: &str, title: &str) -> Blueprint {
    let mut sections = IndexMap::new();
    sections.insert(
        "main".to_owned(),
        BlueprintSection {
            display: "Main".to_owned(),
            placement: SectionPlacement::Main,
            fields: vec![BlueprintFieldEntry::Inline(FieldDefinition {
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
            })],
        },
    );

    Blueprint {
        handle: handle.to_owned(),
        namespace: namespace.to_owned(),
        title: title.to_owned(),
        description: None,
        icon: None,
        color: None,
        sections,
    }
}

/// `GET /cp/collections` — Collections overview index (`frame:zt9mxoc1nm`, `frame:08wwm4pca2`).
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/').to_owned();
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;

    let query_params = parse_query_map(&request);
    let q = query_params
        .get("q")
        .map(|s| s.trim().to_owned())
        .unwrap_or_default();
    let q_lower = q.to_ascii_lowercase();
    let mode_filter = query_params
        .get("mode")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| matches!(s.as_str(), "all" | "dated" | "structured" | "unrouted"))
        .unwrap_or_else(|| "all".to_owned());

    let active_site = resolve_site(
        &state,
        &session,
        query_params.get("site").map(String::as_str),
    );
    let now = Utc::now();

    let can_create = roles_allow_any(
        &user,
        &roles,
        &["collections.manage", "blueprints.manage", "settings.manage"],
        None,
    );
    let can_configure = roles_allow_permission(&user, &roles, "blueprints.manage", None);

    let mut collections: Vec<CollectionIndexRowDto> = graph
        .collections
        .values()
        .filter(|col| {
            can_create
                || can_configure
                || roles_allow_any(
                    &user,
                    &roles,
                    &[
                        "entries.view",
                        "entries.edit",
                        "entries.publish",
                        "entries.create",
                    ],
                    Some(&col.handle),
                )
        })
        .map(|col| {
            let mut entry_count = 0usize;
            let mut latest_updated: Option<DateTime<Utc>> = None;
            if let Some(ids) = graph.entries_by_collection.get(&col.handle) {
                for id in ids {
                    if let Some(entry) = graph.entries_by_id.get(id)
                        && entry.site == active_site
                    {
                        entry_count += 1;
                        latest_updated = Some(match latest_updated {
                            Some(prev) if prev > entry.updated_at => prev,
                            _ => entry.updated_at,
                        });
                    }
                }
            }

            let (blueprint_handle, blueprint_key, blueprint_icon) =
                resolve_primary_blueprint(&graph, col);
            let configure_url = match blueprint_key.as_deref() {
                Some(key) => format!("{cp_prefix}/blueprints/{key}"),
                None => format!("{cp_prefix}/blueprints"),
            };
            let updated_label = latest_updated
                .map(|ts| format_relative_time(ts, now))
                .unwrap_or_else(|| "–".to_owned());
            let site_enabled =
                col.sites.is_empty() || col.sites.iter().any(|site| site == &active_site);
            let can_create_entry = site_enabled
                && roles_allow_any(
                    &user,
                    &roles,
                    &["entries.create", "entries.edit"],
                    Some(&col.handle),
                );

            CollectionIndexRowDto {
                handle: col.handle.clone(),
                title: col.title.clone(),
                source_path: format!("collections/{}", col.handle),
                route: col.route.clone(),
                dated: col.dated,
                structured: col.structured,
                blueprint_handle,
                blueprint_key,
                blueprint_icon,
                entry_count,
                updated_at: latest_updated.map(|ts| ts.to_rfc3339()),
                updated_label,
                index_url: format!("{cp_prefix}/collections/{}", col.handle),
                create_url: format!("{cp_prefix}/collections/{}/create", col.handle),
                tree_url: if col.structured {
                    Some(format!("{cp_prefix}/collections/{}/tree", col.handle))
                } else {
                    None
                },
                configure_url,
                can_create_entry,
                can_configure,
            }
        })
        .collect();

    collections.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));
    let total_count = collections.len();

    let filters = json!({
        "q": q,
        "mode": mode_filter,
    });
    let create_url = format!("{cp_prefix}/collections");

    if wants_json_api(&request) {
        if !q_lower.is_empty() {
            collections.retain(|c| {
                c.title.to_ascii_lowercase().contains(&q_lower)
                    || c.handle.to_ascii_lowercase().contains(&q_lower)
                    || c.source_path.to_ascii_lowercase().contains(&q_lower)
                    || c.blueprint_handle.to_ascii_lowercase().contains(&q_lower)
                    || c.route
                        .as_deref()
                        .is_some_and(|r| r.to_ascii_lowercase().contains(&q_lower))
            });
        }

        match mode_filter.as_str() {
            "dated" => collections.retain(|c| c.dated),
            "structured" => collections.retain(|c| c.structured),
            "unrouted" => collections.retain(|c| c.route.is_none()),
            _ => {}
        }

        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "collections": collections,
                "totalCount": total_count,
                "filters": filters,
                "canCreate": can_create,
                "createUrl": create_url,
            }),
        ));
    }

    Ok(render_cp(
        "Collections/Index",
        props! {
            collections,
            totalCount => total_count,
            filters,
            canCreate => can_create,
            createUrl => create_url,
        },
    )
    .into_response())
}

/// `POST /cp/collections` — Create a new Collection YAML, optional structured tree file,
/// and default starter Blueprint (`frame:x6y7t4if0l`).
pub async fn store(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedCreateCollection,
) -> laravel::Result<Response> {
    let ValidatedCreateCollection {
        title,
        handle,
        route,
        dated,
        structured,
        request,
    } = validated;

    let app_cfg = state.content_store.config();
    let cp_prefix = app_cfg.brand.cp_prefix.trim_end_matches('/').to_owned();
    let default_site = app_cfg
        .sites
        .iter()
        .find(|s| s.default)
        .or_else(|| app_cfg.sites.first())
        .map_or_else(|| "default".to_owned(), |s| s.handle.clone());

    let bp_prefix = format!("collections/{handle}/");
    let preferred_blueprint = format!("{bp_prefix}{handle}");
    let default_blueprint = {
        let existing_graph = state.content_store.load();
        if existing_graph.blueprints.contains_key(&preferred_blueprint) {
            preferred_blueprint
        } else {
            let mut existing_keys: Vec<String> = existing_graph
                .blueprints
                .keys()
                .filter(|k| k.starts_with(&bp_prefix))
                .cloned()
                .collect();
            existing_keys.sort();
            existing_keys
                .into_iter()
                .next()
                .unwrap_or(preferred_blueprint)
        }
    };

    let col_config = CollectionConfig {
        handle: handle.clone(),
        title: title.clone(),
        route,
        // Leave `template` and `layout` unset so `stoke validate` does not fail with
        // `missing_template` before templates are authored; `SiteRouter` automatically resolves
        // `{handle}/show.html` -> `default.html` when public entries are rendered.
        template: None,
        layout: None,
        dated,
        structured,
        sort_field: Some(if dated { "published_at" } else { "title" }.to_owned()),
        sort_dir: if dated {
            SortDirection::Desc
        } else {
            SortDirection::Asc
        },
        default_blueprint: Some(default_blueprint.clone()),
        taxonomies: Vec::new(),
        sites: Vec::new(),
        revisions: true,
    };

    if let Err(err) = state.content_store.create_collection(col_config).await {
        let field_errs = match err {
            StoreError::AlreadyExists { .. } => {
                vec![FieldError::new(
                    "handle",
                    format!("Collection '{handle}' already exists."),
                )]
            }
            StoreError::SafePath(_) => {
                vec![FieldError::new("handle", "Unsafe or invalid collection handle.")]
            }
            StoreError::InvalidInput { message } => vec![FieldError::new("handle", message)],
            other => return Err(other.into()),
        };
        return handle_validation_errors(&request, field_errs);
    }

    if structured {
        let current = state.content_store.load();
        if current.tree_for(&handle, &default_site).is_none() {
            state
                .content_store
                .save_tree(
                    CollectionTree {
                        collection: handle.clone(),
                        site: default_site,
                        tree: Vec::new(),
                        source_path: PathBuf::new(),
                        content_hash: String::new(),
                    },
                    None,
                )
                .await?;
        }
    }

    let updated_graph = state.content_store.load();
    if !updated_graph.blueprints.contains_key(&default_blueprint) {
        let starter_bp = build_starter_collection_blueprint(
            &format!("collections/{handle}"),
            &handle,
            &title,
        );
        state.content_store.save_blueprint(starter_bp, None).await?;
    }

    let rel_path = format!("content/collections/{handle}/collection.yaml");
    record_cp_audit(
        &user,
        "cp.collections.create",
        Some(rel_path),
        Some(format!("Created collection '{handle}'")),
        None,
        None,
    )
    .await;

    let index_url = format!("{cp_prefix}/collections/{handle}");
    let msg = format!("Created collection \"{title}\".");
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "handle": handle,
                "indexUrl": index_url,
                "message": msg,
            }),
        ));
    }

    inertia.flash("success", msg);
    Ok(Redirect::to(index_url).into_response())
}

#[cfg(test)]
mod tests {
    use super::{is_valid_collection_handle, validate_route_pattern};

    #[test]
    fn collection_handle_validation_accepts_snake_case_and_rejects_traversal() {
        for valid in ["articles", "podcasts", "case_studies", "v2_docs", "a"] {
            assert!(is_valid_collection_handle(valid), "expected `{valid}` valid");
        }
        for invalid in [
            "",
            "Articles",
            "case-studies",
            "../evil",
            "a/b",
            "with space",
            "podcasts.yaml",
        ] {
            assert!(
                !is_valid_collection_handle(invalid),
                "expected `{invalid}` invalid"
            );
        }
    }

    #[test]
    fn route_pattern_validation_checks_leading_slash_and_tokens() {
        for valid in [
            "/",
            "/podcasts/{slug}",
            "/articles/{year}/{month}/{slug}",
            "/{parent_uri}/{slug}",
            "/docs/{parent_uri}/{slug}",
            "/{site}/{collection}/{id}",
        ] {
            assert!(validate_route_pattern(valid).is_ok(), "expected `{valid}` valid");
        }

        for invalid in [
            "podcasts/{slug}",
            "/podcasts/{unknown}",
            "/podcasts/{slug",
            "/podcasts/slug}",
            "/podcasts/../secret",
            "/podcasts/{slug}?a=1",
            "/podcasts/{slug}#top",
            "/podcasts/with space/{slug}",
        ] {
            assert!(
                validate_route_pattern(invalid).is_err(),
                "expected `{invalid}` invalid"
            );
        }
    }
}
