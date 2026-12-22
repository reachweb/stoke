//! Control Panel taxonomies index, creation, settings, and deletion.
//!
//! - `GET    /cp/taxonomies` — every taxonomy with its route, terms, usage, and linked collections
//! - `POST   /cp/taxonomies` — create a taxonomy and link it to collections (Precognition)
//! - `PUT    /cp/taxonomies/{handle}` — title, route, and linked collections (Precognition)
//! - `DELETE /cp/taxonomies/{handle}` — only while no entry or Blueprint field uses it

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::store::{SaveTaxonomyInput, SavedTaxonomy, StoreError};

use crate::compat::inertia::{render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    forbidden_response, format_relative_time, json_no_store, load_user_roles, not_found_response,
    parse_query_map, read_json_payload, record_cp_audit, resolve_expected_etag, resolve_site,
    wants_json_api,
};
use crate::http::handlers::cp::taxonomies::{
    TaxonomyCollectionOptionDto, TaxonomyDeleteBlockersDto, associated_collections,
    collection_options, compute_term_usage, diagnostics_to_field_errors,
    store_error_to_response_error, user_can_configure_taxonomy, user_can_link_collections,
    user_can_manage_taxonomy, user_can_view_taxonomy, viewable_taxonomies,
};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::User;
use crate::state::AppState;

/// Row on the taxonomies index.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyIndexRowDto {
    pub handle: String,
    pub title: String,
    pub source_path: String,
    pub route: Option<String>,
    pub term_count: usize,
    pub entry_count: usize,
    pub collections: Vec<TaxonomyCollectionOptionDto>,
    pub blueprint_handle: String,
    pub updated_at: Option<String>,
    pub updated_label: String,
    pub index_url: String,
    pub can_manage: bool,
    pub can_configure: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveTaxonomyPayload {
    #[serde(default)]
    title: String,
    #[serde(default)]
    handle: String,
    #[serde(default)]
    route: Option<String>,
    /// Left out: keep the current links.
    #[serde(default)]
    collections: Option<Vec<String>>,
    #[serde(default)]
    etag: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct DeleteTaxonomyPayload {
    #[serde(default)]
    etag: Option<String>,
}

/// Precognition-aware payload for `POST /cp/taxonomies` and `PUT /cp/taxonomies/{handle}`.
pub struct ValidatedTaxonomySave {
    input: SaveTaxonomyInput,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedTaxonomySave {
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
        let cp_prefix = app_state.config.brand.cp_prefix.trim_end_matches('/');
        let graph = app_state.content_store.load();
        let roles = load_user_roles(&user).await;

        let existing_handle = request.route("handle").map(str::to_owned);
        let create = existing_handle.is_none();
        if let Some(handle) = &existing_handle
            && !graph.taxonomies.contains_key(handle)
        {
            return Err(response_to_axum(not_found_response(
                &request,
                &format!("Taxonomy '{handle}' not found."),
            )));
        }
        if !user_can_configure_taxonomy(&user, &roles, existing_handle.as_deref()) {
            let label = if create {
                "create taxonomies"
            } else {
                "change taxonomy settings"
            };
            return Err(response_to_axum(
                forbidden_response(
                    &user,
                    &request,
                    cp_prefix,
                    "taxonomies.manage",
                    existing_handle.as_deref(),
                    "Taxonomies",
                    label,
                    Some("taxonomies"),
                )
                .await,
            ));
        }

        let payload: SaveTaxonomyPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;
        let handle = existing_handle.unwrap_or_else(|| payload.handle.trim().to_owned());
        let route = payload
            .route
            .map(|route| route.trim().to_owned())
            .filter(|route| !route.is_empty());
        let expected_etag = match resolve_expected_etag(&request, payload.etag.as_deref()) {
            Ok(etag) => etag,
            Err(_) => return Err(response_to_axum(taxonomy_conflict_response())),
        };
        let input = SaveTaxonomyInput {
            handle,
            title: Some(payload.title.trim().to_owned()),
            route: Some(route),
            create,
            collections: payload.collections,
            ensure_fields: false,
            may_edit_collections: user_can_link_collections(&user, &roles),
            expected_etag,
        };

        if let Some(wanted) = &input.collections {
            let links_change = graph.collections.values().any(|col| {
                col.taxonomies.contains(&input.handle) != wanted.contains(&col.handle)
            });
            if links_change && !input.may_edit_collections {
                return Err(response_to_axum(
                    collections_forbidden_response(&user, &request, cp_prefix).await,
                ));
            }
        }

        let errors =
            diagnostics_to_field_errors(&app_state.content_store.validate_taxonomy_input(&input));
        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
        } else if !errors.is_empty() {
            return Err(error_to_axum_response(
                to_invalid_input(&errors, None).into(),
            ));
        }

        Ok(Self { input, request })
    }
}

/// Changing links edits `collection.yaml` and sometimes a Blueprint, which needs its own permission.
async fn collections_forbidden_response(
    user: &User,
    request: &Request,
    cp_prefix: &str,
) -> Response {
    forbidden_response(
        user,
        request,
        cp_prefix,
        "collections.manage",
        None,
        "Collections",
        "change which collections use a taxonomy",
        Some("collections"),
    )
    .await
}

fn taxonomy_conflict_response() -> Response {
    json_no_store(
        StatusCode::CONFLICT,
        json!({
            "error": "etag_mismatch",
            "message": "This taxonomy changed since you opened it. Reload to get the latest settings before saving.",
        }),
    )
}

/// `GET /cp/taxonomies`
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;
    let viewable = viewable_taxonomies(&user, &roles, &graph);
    let can_create = user_can_configure_taxonomy(&user, &roles, None);
    if viewable.is_empty()
        && !can_create
        && !user_can_view_taxonomy(&user, &roles, &graph, None)
    {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "taxonomies.view",
            None,
            "Taxonomies",
            "view taxonomies",
            Some("taxonomies"),
        )
        .await);
    }

    let query = parse_query_map(&request);
    let q = query.get("q").map(|q| q.trim().to_owned()).unwrap_or_default();
    let site = resolve_site(&state, &session, query.get("site").map(String::as_str));
    let now = Utc::now();

    let mut taxonomies: Vec<TaxonomyIndexRowDto> = graph
        .taxonomies
        .values()
        .filter(|cfg| viewable.contains(&cfg.handle))
        .map(|cfg| {
            let mut term_count = 0;
            let mut updated: Option<DateTime<Utc>> = None;
            for term in graph.terms_by_id.values() {
                if term.taxonomy == cfg.handle && term.site == site {
                    term_count += 1;
                    updated = updated.max(Some(term.updated_at));
                }
            }
            let entry_ids: HashSet<String> = graph
                .term_usage(&cfg.handle)
                .into_iter()
                .filter(|(id, _)| graph.term(id).is_some_and(|term| term.site == site))
                .flat_map(|(_, entries)| entries)
                .collect();
            let (_, by_collection) = compute_term_usage(&graph, &cfg.handle, &site);
            let blueprint_handle = graph.default_blueprint_for_taxonomy(cfg).map_or_else(
                || {
                    let key = cfg.default_blueprint.as_deref().unwrap_or("term");
                    key.rsplit('/').next().unwrap_or(key).to_owned()
                },
                |bp| bp.handle.clone(),
            );
            TaxonomyIndexRowDto {
                handle: cfg.handle.clone(),
                title: cfg.title.clone(),
                source_path: format!("taxonomies/{}", cfg.handle),
                route: cfg.route.clone(),
                term_count,
                entry_count: entry_ids.len(),
                collections: associated_collections(&graph, cfg, &by_collection),
                blueprint_handle,
                updated_at: updated.map(|ts| ts.to_rfc3339()),
                updated_label: updated
                    .map_or_else(|| "–".to_owned(), |ts| format_relative_time(ts, now)),
                index_url: format!("{cp_prefix}/taxonomies/{}", cfg.handle),
                can_manage: user_can_manage_taxonomy(&user, &roles, &graph, &cfg.handle),
                can_configure: user_can_configure_taxonomy(&user, &roles, Some(&cfg.handle)),
            }
        })
        .collect();
    taxonomies.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let total_count = taxonomies.len();
    let filters = json!({ "q": q });
    let create_url = format!("{cp_prefix}/taxonomies");
    let collection_options = collection_options(
        &graph,
        can_create && user_can_link_collections(&user, &roles),
    );

    // Like the Collections index, the page filters its rows itself; `q` narrows JSON responses.
    if wants_json_api(&request) {
        let needle = q.to_lowercase();
        taxonomies.retain(|row| {
            row.title.to_lowercase().contains(&needle)
                || row.handle.contains(&needle)
                || row
                    .route
                    .as_deref()
                    .is_some_and(|route| route.to_lowercase().contains(&needle))
        });
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "taxonomies": taxonomies,
                "totalCount": total_count,
                "filters": filters,
                "canCreate": can_create,
                "createUrl": create_url,
                "collectionOptions": collection_options,
            }),
        ));
    }

    Ok(render_cp(
        "Taxonomies/List",
        props! {
            taxonomies,
            totalCount => total_count,
            filters,
            canCreate => can_create,
            createUrl => create_url,
            collectionOptions => collection_options,
        },
    )
    .into_response())
}

/// `POST /cp/taxonomies`
pub async fn store(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedTaxonomySave,
) -> laravel::Result<Response> {
    save(&user, &state, &inertia, validated).await
}

/// `PUT /cp/taxonomies/{handle}`
pub async fn update(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedTaxonomySave,
) -> laravel::Result<Response> {
    save(&user, &state, &inertia, validated).await
}

async fn save(
    user: &User,
    state: &AppState,
    inertia: &Inertia,
    ValidatedTaxonomySave { input, request }: ValidatedTaxonomySave,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let handle = input.handle.clone();
    let create = input.create;
    let SavedTaxonomy {
        config,
        fields_added,
        changed_files,
        ..
    } = match state.content_store.save_taxonomy(input).await {
        Ok(saved) => saved,
        Err(StoreError::EtagMismatch { .. }) => return Ok(taxonomy_conflict_response()),
        Err(StoreError::CollectionNotEditable { .. }) => {
            return Ok(collections_forbidden_response(user, &request, cp_prefix).await);
        }
        Err(err) => return Err(store_error_to_response_error(&err, "handle")),
    };

    let (action, verb) = if create {
        ("create", "Created")
    } else {
        ("update", "Updated")
    };
    if !changed_files.is_empty() {
        record_cp_audit(
            user,
            &format!("cp.taxonomies.{action}"),
            Some(format!("content/taxonomies/{handle}/taxonomy.yaml")),
            Some(format!(
                "{verb} taxonomy '{handle}'. Files: {}",
                changed_files.join(", ")
            )),
            None,
            None,
        )
        .await;
        state
            .auto_commit_if_enabled(
                &changed_files,
                "taxonomies",
                action,
                &handle,
                &stoke_git::GitAuthor::new(&user.name, &user.email),
            )
            .await;
    }

    let index_url = format!("{cp_prefix}/taxonomies/{handle}");
    let message = if create {
        format!("Created taxonomy \"{}\".", config.title)
    } else {
        format!("Saved \"{}\".", config.title)
    };
    if wants_json_api(&request) {
        return Ok(json_no_store(
            if create {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            },
            json!({
                "ok": true,
                "handle": handle,
                "indexUrl": index_url,
                "message": message,
                "fieldsAdded": fields_added,
            }),
        ));
    }
    inertia.flash("success", message);
    Ok(Redirect::to(index_url).into_response())
}

/// `DELETE /cp/taxonomies/{handle}`
pub async fn destroy(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let Some(config) = graph.taxonomies.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Taxonomy '{handle}' not found."),
        ));
    };
    let roles = load_user_roles(&user).await;
    if !user_can_configure_taxonomy(&user, &roles, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "taxonomies.manage",
            Some(&handle),
            &config.title,
            &format!("delete {}", config.title),
            Some("taxonomies"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: DeleteTaxonomyPayload = match request.content() {
        Some(body) if !body.is_empty() => read_json_payload(&mut request).await?,
        _ => DeleteTaxonomyPayload::default(),
    };
    let Ok(expected_etag) = resolve_expected_etag(&request, payload.etag.as_deref()) else {
        return Ok(taxonomy_conflict_response());
    };

    let changed_files = match state
        .content_store
        .delete_taxonomy(
            &handle,
            expected_etag.as_deref(),
            user_can_link_collections(&user, &roles),
        )
        .await
    {
        Ok(files) => files,
        Err(StoreError::InUse { .. }) => {
            let message = format!(
                "\"{}\" is still in use. Take its terms out of the content that uses them, and remove the fields that target it, first.",
                config.title
            );
            if wants_json_api(&request) {
                let latest = state.content_store.load();
                return Ok(json_no_store(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "taxonomy_in_use",
                        "message": message,
                        "deleteBlockers": TaxonomyDeleteBlockersDto::for_taxonomy(&latest, &handle, cp_prefix),
                    }),
                ));
            }
            inertia.flash("error", message);
            return Ok(Redirect::to(format!("{cp_prefix}/taxonomies/{handle}")).into_response());
        }
        Err(StoreError::EtagMismatch { .. }) => return Ok(taxonomy_conflict_response()),
        Err(StoreError::CollectionNotEditable { .. }) => {
            return Ok(collections_forbidden_response(&user, &request, cp_prefix).await);
        }
        Err(err) => return Err(std::io::Error::other(err.to_string()).into()),
    };

    record_cp_audit(
        &user,
        "cp.taxonomies.delete",
        Some(format!("content/taxonomies/{handle}/taxonomy.yaml")),
        Some(format!(
            "Deleted taxonomy '{handle}'. Files: {}",
            changed_files.join(", ")
        )),
        None,
        None,
    )
    .await;
    state
        .auto_commit_if_enabled(
            &changed_files,
            "taxonomies",
            "delete",
            &handle,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    let message = format!("Deleted taxonomy \"{}\".", config.title);
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({ "ok": true, "message": message }),
        ));
    }
    inertia.flash("success", message);
    Ok(Redirect::to(format!("{cp_prefix}/taxonomies")).into_response())
}
