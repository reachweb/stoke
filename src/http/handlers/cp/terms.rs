//! Control Panel term editor and bulk delete.
//!
//! - `GET  /cp/taxonomies/{handle}/terms/{slug}?site=` — JSON editor payload for the term slideout
//! - `PUT  /cp/taxonomies/{handle}/terms/{slug}?site=` — save fields, and the slug while unused
//! - `POST /cp/taxonomies/{handle}/bulk` — delete terms, optionally taking them out of entries

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use chrono::Utc;
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::models::{Entry, TaxonomyConfig, Term};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, CoercionOptions, EntryStatus, FieldDefinition,
    FieldType, SectionPlacement, compile_blueprint_to_json_schema,
};
use stoke_core::store::{
    ContentGraph, DeleteTermsInput, SavedTerm, StoreError, TermHolderKind, UpdateTermInput,
};

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::http::handlers::cp::entries::{
    HydratedRelationsDto, ResolvedBlueprintDto, ResolvedFieldDto, broadcast_entry_saved,
    build_graph_hints, collect_asset_paths_for_data, entry_display_title, forbidden_response,
    format_relative_time, hydrate_relations_for_data, json_map_to_field_values, json_no_store,
    load_user_roles, not_found_response, parse_query_map,
    read_json_payload, record_cp_audit, resolve_blueprint_dto, resolve_expected_etag, resolve_site,
    roles_allow_any, roles_allow_permission, status_slug,
};
use crate::http::handlers::cp::revisions::record_entry_revision_best_effort;
use crate::http::handlers::cp::taxonomies::{
    GlobalUseDto, global_uses, singularize_title, store_error_to_response_error, term_editor_url,
    user_can_manage_taxonomy, user_can_view_taxonomy,
};
use crate::models::{Role, User};
use crate::state::AppState;

const MAX_USED_BY: usize = 20;
const MAX_BULK_TERMS: usize = 200;

/// Term as shown in the editor.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermEditorDto {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub taxonomy: String,
    pub site: String,
    pub uri: Option<String>,
    pub source_path: String,
    pub etag: String,
    pub data: Value,
    pub entry_count: usize,
    pub slug_locked: bool,
    pub updated_label: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermTaxonomyDto {
    pub handle: String,
    pub title: String,
    pub singular_title: String,
    pub route: Option<String>,
}

/// Entry that uses the term.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermUsedByDto {
    pub entry_id: String,
    pub title: String,
    pub collection: String,
    pub collection_title: String,
    pub status: String,
    pub edit_url: String,
    pub inherited_from: Option<TermOriginDto>,
}

/// Entry a localized entry inherits the term from. The term can only be taken out there.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermOriginDto {
    pub entry_id: String,
    pub title: String,
    pub edit_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermUsedByCollectionDto {
    pub handle: String,
    pub title: String,
    pub count: usize,
}

/// `GET /cp/taxonomies/{handle}/terms/{slug}` response.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermEditorPayloadDto {
    pub term: TermEditorDto,
    pub taxonomy: TermTaxonomyDto,
    pub blueprint: ResolvedBlueprintDto,
    pub json_schema: Value,
    pub hydrated_relations: HydratedRelationsDto,
    pub used_by: Vec<TermUsedByDto>,
    pub used_by_collections: Vec<TermUsedByCollectionDto>,
    pub used_by_globals: Vec<GlobalUseDto>,
    pub can_manage: bool,
    pub update_url: String,
}

/// Entry listed when a delete is refused because terms are in use.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TermBacklinkDto {
    pub entry_id: String,
    pub title: String,
    pub collection: String,
    pub collection_title: String,
    pub edit_url: String,
    pub term_slugs: Vec<String>,
    pub inherited_from: Option<TermOriginDto>,
}

#[derive(Debug, Deserialize)]
struct UpdateTermPayload {
    slug: String,
    #[serde(default)]
    data: Map<String, Value>,
    #[serde(default)]
    etag: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BulkTermsPayload {
    action: String,
    #[serde(default)]
    slugs: Vec<String>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    remove_links: bool,
    /// Entry count per slug that the confirmation dialog showed.
    #[serde(default)]
    expected_usage: Option<HashMap<String, usize>>,
}

/// Resolves the site, refusing an unknown one: falling back would edit another site's term.
fn requested_site(state: &AppState, session: &Session, requested: Option<&str>) -> Option<String> {
    let site = resolve_site(state, session, requested);
    match requested.map(str::trim).filter(|s| !s.is_empty()) {
        Some(asked) if asked != site => None,
        _ => Some(site),
    }
}

fn can_view_entry(user: &User, roles: &[Role], entry: &Entry) -> bool {
    roles_allow_any(
        user,
        roles,
        &["entries.view", "entries.edit", "entries.publish", "entries.create"],
        Some(&entry.collection),
    )
}

fn collection_title(graph: &ContentGraph, handle: &str) -> String {
    graph
        .collections
        .get(handle)
        .map_or_else(|| handle.to_owned(), |col| col.title.clone())
}

fn entry_edit_url(cp_prefix: &str, entry: &Entry) -> String {
    format!(
        "{cp_prefix}/collections/{}/entries/{}",
        entry.collection, entry.id
    )
}

fn term_origin(
    graph: &ContentGraph,
    entry: &Entry,
    term_ids: &HashSet<String>,
    cp_prefix: &str,
) -> Option<TermOriginDto> {
    let origin = graph.entry(&graph.inherited_term_source(entry, term_ids)?)?;
    Some(TermOriginDto {
        entry_id: origin.id.clone(),
        title: entry_display_title(origin),
        edit_url: entry_edit_url(cp_prefix, origin),
    })
}

fn field_errors(errors: &[FieldError]) -> laravel::Error {
    to_invalid_input(errors, None).into()
}

/// The term's Blueprint as the editor needs it.
///
/// It always has a title field, and never a slug field, because the editor shows the slug itself.
fn editor_blueprint(graph: &ContentGraph, taxonomy: &TaxonomyConfig, term: &Term) -> Blueprint {
    let mut blueprint = graph.blueprint_for_term(term).map_or_else(
        || Blueprint {
            handle: "term".to_owned(),
            namespace: format!("taxonomies/{}", taxonomy.handle),
            title: singularize_title(&taxonomy.title),
            description: None,
            icon: None,
            color: None,
            sections: IndexMap::new(),
        },
        |bp| (**bp).clone(),
    );
    for section in blueprint.sections.values_mut() {
        section.fields.retain(
            |entry| !matches!(entry, BlueprintFieldEntry::Inline(field) if field.handle == "slug"),
        );
    }

    if !graph.blueprint_declares_field(&blueprint, "title") {
        let title = BlueprintFieldEntry::Inline(FieldDefinition {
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
        });
        if let Some((_, first)) = blueprint.sections.first_mut() {
            first.fields.insert(0, title);
        } else {
            blueprint.sections.insert(
                "main".to_owned(),
                BlueprintSection {
                    display: "Content".to_owned(),
                    placement: SectionPlacement::Main,
                    fields: vec![title],
                },
            );
        }
    }
    blueprint
}

fn editor_fields(blueprint: &ResolvedBlueprintDto) -> Vec<ResolvedFieldDto> {
    blueprint
        .sections
        .iter()
        .flat_map(|section| section.fields.iter().cloned())
        .collect()
}

fn term_editor_dto(graph: &ContentGraph, term: &Term) -> TermEditorDto {
    let entry_count = graph
        .term_usage(&term.taxonomy)
        .get(&term.id)
        .map_or(0, BTreeSet::len);
    let mut data = Map::new();
    for (key, value) in &term.data {
        if key != "slug"
            && let Ok(json) = value.to_json_value()
        {
            data.insert(key.clone(), json);
        }
    }
    data.entry("title")
        .or_insert_with(|| Value::String(term.title.clone()));

    TermEditorDto {
        id: term.id.clone(),
        slug: term.slug.clone(),
        title: term.title.clone(),
        taxonomy: term.taxonomy.clone(),
        site: term.site.clone(),
        uri: Some(graph.public_term_uri(term)),
        source_path: term.source_path.to_string_lossy().replace('\\', "/"),
        etag: term.content_hash.clone(),
        data: Value::Object(data),
        entry_count,
        slug_locked: entry_count > 0
            || !graph
                .globals_using_terms(std::slice::from_ref(&term.id))
                .is_empty(),
        updated_label: format_relative_time(term.updated_at, Utc::now()),
    }
}

async fn hydrate_relations(
    state: &AppState,
    graph: &ContentGraph,
    fields: &[ResolvedFieldDto],
    term: &TermEditorDto,
    user: &User,
    roles: &[Role],
) -> HydratedRelationsDto {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let mut entries = HashMap::new();
    let mut terms = HashMap::new();
    hydrate_relations_for_data(
        graph,
        fields,
        &term.data,
        &term.site,
        cp_prefix,
        user,
        roles,
        &mut entries,
        &mut terms,
    );
    let mut asset_paths = Vec::new();
    collect_asset_paths_for_data(fields, &term.data, &mut asset_paths);
    let assets =
        crate::http::handlers::cp::assets::hydrate_assets_map(state, graph, &asset_paths, cp_prefix)
            .await;
    HydratedRelationsDto {
        entries,
        terms,
        assets,
    }
}

/// `GET /cp/taxonomies/{handle}/terms/{slug}`
pub async fn edit(
    Params((handle, slug)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;
    if !user_can_view_taxonomy(&user, &roles, &graph, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "taxonomies.view",
            Some(&handle),
            "Taxonomies",
            "view terms",
            Some("taxonomies"),
        )
        .await);
    }

    let query = parse_query_map(&request);
    let site = requested_site(&state, &session, query.get("site").map(String::as_str));
    let found = graph.taxonomies.get(&handle).zip(
        site.as_deref()
            .and_then(|site| graph.term_by_slug(&handle, site, &slug)),
    );
    let Some((taxonomy, term)) = found else {
        return Ok(not_found_response(
            &request,
            &format!("Term '{slug}' not found."),
        ));
    };

    let blueprint = editor_blueprint(&graph, taxonomy, term);
    let blueprint_dto = resolve_blueprint_dto(&graph, &blueprint);
    let json_schema = compile_blueprint_to_json_schema(
        &blueprint,
        &graph.fieldsets,
        &graph.blocks,
        &build_graph_hints(&state, &graph),
    )
    .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));

    let term_dto = term_editor_dto(&graph, term);
    let hydrated_relations = hydrate_relations(
        &state,
        &graph,
        &editor_fields(&blueprint_dto),
        &term_dto,
        &user,
        &roles,
    )
    .await;

    let term_ids = HashSet::from([term.id.clone()]);
    let mut users: Vec<&Entry> = graph
        .term_usage(&handle)
        .remove(&term.id)
        .unwrap_or_default()
        .iter()
        .filter_map(|id| graph.entry(id))
        .map(AsRef::as_ref)
        .filter(|entry| can_view_entry(&user, &roles, entry))
        .collect();
    users.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &users {
        *counts.entry(entry.collection.clone()).or_default() += 1;
    }
    let mut used_by_collections: Vec<TermUsedByCollectionDto> = counts
        .into_iter()
        .map(|(handle, count)| TermUsedByCollectionDto {
            title: collection_title(&graph, &handle),
            handle,
            count,
        })
        .collect();
    used_by_collections.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.title.cmp(&b.title)));

    Ok(json_no_store(
        StatusCode::OK,
        TermEditorPayloadDto {
            update_url: term_editor_url(cp_prefix, term),
            term: term_dto,
            taxonomy: TermTaxonomyDto {
                handle: taxonomy.handle.clone(),
                title: taxonomy.title.clone(),
                singular_title: singularize_title(&taxonomy.title),
                route: taxonomy.route.clone(),
            },
            blueprint: blueprint_dto,
            json_schema,
            hydrated_relations,
            used_by: users
                .iter()
                .take(MAX_USED_BY)
                .map(|entry| TermUsedByDto {
                    entry_id: entry.id.clone(),
                    title: entry_display_title(entry),
                    collection: entry.collection.clone(),
                    collection_title: collection_title(&graph, &entry.collection),
                    status: status_slug(entry.status).to_owned(),
                    edit_url: entry_edit_url(cp_prefix, entry),
                    inherited_from: term_origin(&graph, entry, &term_ids, cp_prefix),
                })
                .collect(),
            used_by_collections,
            used_by_globals: global_uses(
                &graph.globals_using_terms(std::slice::from_ref(&term.id)),
                cp_prefix,
            ),
            can_manage: user_can_manage_taxonomy(&user, &roles, &graph, &handle),
        },
    ))
}

/// `PUT /cp/taxonomies/{handle}/terms/{slug}`
pub async fn update(
    Params((handle, slug)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;
    if !user_can_manage_taxonomy(&user, &roles, &graph, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "taxonomies.manage",
            Some(&handle),
            "Taxonomies",
            "edit terms",
            Some("taxonomies"),
        )
        .await);
    }
    let query = parse_query_map(&request);
    let site = requested_site(&state, &session, query.get("site").map(String::as_str));
    let Some(existing) = site
        .as_deref()
        .and_then(|site| graph.term_by_slug(&handle, site, &slug))
    else {
        return Ok(not_found_response(
            &request,
            &format!("Term '{slug}' not found."),
        ));
    };

    let payload: UpdateTermPayload = read_json_payload(&mut request).await?;
    let new_slug = payload.slug.trim().to_owned();
    let data = json_map_to_field_values(&payload.data).map_err(|errors| field_errors(&errors))?;

    let expected_etag = match resolve_expected_etag(&request, payload.etag.as_deref()) {
        Ok(etag) => etag,
        Err(conflicting) => {
            let actual = Some(existing.content_hash.clone());
            return Ok(
                term_conflict_response(&state, &existing.id, conflicting, actual, &user, &roles)
                    .await,
            );
        }
    };
    let before_hash = existing.content_hash.clone();
    let SavedTerm {
        term: saved,
        changed_files,
    } = match state
        .content_store
        .update_term(UpdateTermInput {
            taxonomy: handle.clone(),
            site: existing.site.clone(),
            current_slug: slug,
            slug: new_slug,
            data,
            partial: false,
            coercion_options: CoercionOptions::default(),
            expected_etag,
        })
        .await
    {
        Ok(saved) => saved,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(
                term_conflict_response(&state, &existing.id, expected, actual, &user, &roles).await,
            );
        }
        Err(err) => return Err(store_error_to_response_error(&err, "slug")),
    };

    if let Some(path) = changed_files.first() {
        record_cp_audit(
            &user,
            "cp.terms.update",
            Some(path.clone()),
            Some(format!("Updated term '{}' ({})", saved.title, saved.slug)),
            Some(before_hash),
            Some(saved.content_hash.clone()),
        )
        .await;
        state
            .auto_commit_if_enabled(
                &changed_files,
                &handle,
                "update",
                &saved.slug,
                &stoke_git::GitAuthor::new(&user.name, &user.email),
            )
            .await;
    }

    let latest = state.content_store.load();
    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "term": term_editor_dto(&latest, &saved),
            "message": format!("Saved \"{}\".", saved.title),
        }),
    ))
}

async fn term_conflict_response(
    state: &AppState,
    term_id: &str,
    expected: String,
    actual: Option<String>,
    user: &User,
    roles: &[Role],
) -> Response {
    let graph = state.content_store.load();
    let latest = match graph
        .term(term_id)
        .and_then(|term| Some((term, graph.taxonomies.get(&term.taxonomy)?)))
    {
        Some((term, taxonomy)) => {
            let blueprint = resolve_blueprint_dto(&graph, &editor_blueprint(&graph, taxonomy, term));
            let dto = term_editor_dto(&graph, term);
            let relations =
                hydrate_relations(state, &graph, &editor_fields(&blueprint), &dto, user, roles)
                    .await;
            Some(json!({
                "id": dto.id,
                "slug": dto.slug,
                "updatedAt": term.updated_at.to_rfc3339(),
                "updatedRelative": dto.updated_label,
                "etag": dto.etag,
                "data": dto.data,
                "hydratedRelations": relations,
            }))
        }
        None => None,
    };
    json_no_store(
        StatusCode::CONFLICT,
        json!({
            "error": "etag_mismatch",
            "expected": expected,
            "actual": actual,
            "message": "Saving now would overwrite changes made since you opened this term.",
            "latest": latest,
        }),
    )
}

/// The 409 the delete dialog turns into a list of entries. `usage` has the current entry count of every
/// selected term, including entries the user can't view.
fn backlinks_response(
    graph: &ContentGraph,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
    taxonomy: &str,
    term_ids: &[String],
) -> Response {
    let entry_terms = graph.term_backlinks(taxonomy, term_ids);
    let message = match (entry_terms.len(), term_ids.len()) {
        (1, 1) => "1 entry uses this term.".to_owned(),
        (n, 1) => format!("{n} entries use this term."),
        (1, _) => "1 entry uses these terms.".to_owned(),
        (n, _) => format!("{n} entries use these terms."),
    };
    let mut usage: BTreeMap<&str, usize> = term_ids
        .iter()
        .filter_map(|id| graph.term(id))
        .map(|term| (term.slug.as_str(), 0))
        .collect();
    for slug in entry_terms.values().flatten() {
        if let Some(count) = usage.get_mut(slug.as_str()) {
            *count += 1;
        }
    }

    let targets: HashSet<String> = term_ids.iter().cloned().collect();
    let mut backlinks: Vec<TermBacklinkDto> = entry_terms
        .iter()
        .filter_map(|(id, term_slugs)| {
            let entry = graph.entry(id)?;
            can_view_entry(user, roles, entry).then(|| TermBacklinkDto {
                entry_id: id.clone(),
                title: entry_display_title(entry),
                collection: entry.collection.clone(),
                collection_title: collection_title(graph, &entry.collection),
                edit_url: entry_edit_url(cp_prefix, entry),
                term_slugs: term_slugs.clone(),
                inherited_from: term_origin(graph, entry, &targets, cp_prefix),
            })
        })
        .collect();
    backlinks.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.entry_id.cmp(&b.entry_id)));
    json_no_store(
        StatusCode::CONFLICT,
        json!({
            "error": "backlinks_exist",
            "message": message,
            "backlinks": backlinks,
            "usage": usage,
        }),
    )
}

/// Returns the permission the user lacks to change `entry`, if any.
fn missing_edit_permission(user: &User, roles: &[Role], entry: &Entry) -> Option<&'static str> {
    let allowed =
        |permission| roles_allow_permission(user, roles, permission, Some(&entry.collection));
    if !allowed("entries.edit") {
        Some("entries.edit")
    } else if matches!(entry.status, EntryStatus::Published | EntryStatus::Scheduled)
        && !allowed("entries.publish")
    {
        Some("entries.publish")
    } else {
        None
    }
}

/// Explains why [`stoke_core::store::ContentStore::delete_terms`] refused. Nothing was changed.
#[allow(clippy::too_many_arguments)]
async fn bulk_delete_refused(
    state: &AppState,
    user: &User,
    roles: &[Role],
    request: &Request,
    cp_prefix: &str,
    taxonomy: &str,
    term_ids: &[String],
    err: &StoreError,
) -> laravel::Result<Response> {
    let graph = state.content_store.load();
    match err {
        StoreError::InUse { .. } | StoreError::UsageChanged { .. } => Ok(backlinks_response(
            &graph, user, roles, cp_prefix, taxonomy, term_ids,
        )),
        StoreError::UsedByGlobals { globals } => {
            let names: Vec<String> = globals
                .iter()
                .map(|holder| match holder.kind {
                    TermHolderKind::Global => format!("the global \"{}\"", holder.title),
                    TermHolderKind::Term => format!("the term \"{}\"", holder.title),
                    TermHolderKind::Default => format!("the default of {}", holder.title),
                })
                .collect();
            Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "error": "term_in_global",
                    "message": format!(
                        "Used by {}. Take it out there first.",
                        names.join(", ")
                    ),
                    "globals": global_uses(globals, cp_prefix),
                }),
            ))
        }
        StoreError::TermInherited {
            entry_id,
            origin_id,
        } => {
            let title = |id: &String| {
                graph.entry(id).map_or_else(|| id.clone(), |entry| entry_display_title(entry))
            };
            let url = |id: &String| graph.entry(id).map(|entry| entry_edit_url(cp_prefix, entry));
            let (entry, origin) = (title(entry_id), title(origin_id));
            Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": "term_inherited",
                    "message": format!(
                        "\"{entry}\" gets this term from \"{origin}\". Take it out of \"{origin}\" first."
                    ),
                    "entryId": entry_id,
                    "editUrl": url(entry_id),
                    "originId": origin_id,
                    "originEditUrl": url(origin_id),
                }),
            ))
        }
        StoreError::EtagMismatch { .. } => Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "etag_mismatch",
                "message": "An entry that uses these terms just changed. No terms were deleted. Try again.",
            }),
        )),
        StoreError::EntryNotEditable { entry_id } => {
            let (permission, collection) = graph.entry(entry_id).map_or(
                ("entries.edit", String::new()),
                |entry| {
                    (
                        missing_edit_permission(user, roles, entry).unwrap_or("entries.edit"),
                        entry.collection.clone(),
                    )
                },
            );
            let title = collection_title(&graph, &collection);
            Ok(forbidden_response(
                user,
                request,
                cp_prefix,
                permission,
                Some(&collection),
                &title,
                &format!("change every entry in {title} that uses these terms"),
                Some("collections"),
            )
            .await)
        }
        StoreError::LinksNotRemovable {
            entry_id,
            diagnostics,
        } => {
            let entry = graph.entry(entry_id);
            let title = entry.map_or_else(|| entry_id.clone(), |entry| entry_display_title(entry));
            let reason = diagnostics.first().map_or("", |d| d.message.as_str());
            Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": "links_not_removable",
                    "message": format!("\"{title}\" can't be saved without the term. {reason}"),
                    "entryId": entry_id,
                    "editUrl": entry.map(|entry| entry_edit_url(cp_prefix, entry)),
                }),
            ))
        }
        other => Err(store_error_to_response_error(other, "slugs")),
    }
}

/// `POST /cp/taxonomies/{handle}/bulk`
pub async fn bulk(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let Some(taxonomy) = graph.taxonomies.get(&handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Taxonomy '{handle}' not found."),
        ));
    };
    let roles = load_user_roles(&user).await;
    if !user_can_manage_taxonomy(&user, &roles, &graph, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "taxonomies.manage",
            Some(&handle),
            &taxonomy.title,
            "delete terms",
            Some("taxonomies"),
        )
        .await);
    }

    let payload: BulkTermsPayload = read_json_payload(&mut request).await?;
    if payload.action != "delete" {
        return Err(field_errors(&[FieldError::new(
            "action",
            "Bulk action must be 'delete'.",
        )]));
    }
    let slugs: BTreeSet<&str> = payload.slugs.iter().map(String::as_str).collect();
    if slugs.is_empty() || slugs.len() > MAX_BULK_TERMS {
        return Err(field_errors(&[FieldError::new(
            "slugs",
            format!("Select between 1 and {MAX_BULK_TERMS} terms."),
        )]));
    }
    let Some(site) = requested_site(&state, &session, payload.site.as_deref()) else {
        return Err(field_errors(&[FieldError::new("site", "Unknown site.")]));
    };

    let mut term_ids = Vec::with_capacity(slugs.len());
    for slug in slugs {
        let Some(term) = graph.term_by_slug(&handle, &site, slug) else {
            return Err(field_errors(&[FieldError::new(
                "slugs",
                format!("Term '{slug}' was not found."),
            )]));
        };
        term_ids.push(term.id.clone());
    }
    // The store makes every check under its write lock.
    let result = state
        .content_store
        .delete_terms(
            DeleteTermsInput {
                taxonomy: handle.clone(),
                term_ids: term_ids.clone(),
                force: payload.force,
                remove_links: payload.remove_links,
                expected_usage: payload.expected_usage,
                updated_by: Some(user.name.clone()),
            },
            |entry| missing_edit_permission(&user, &roles, entry).is_none(),
        )
        .await;
    let deleted = match result {
        Ok(deleted) => deleted,
        Err(err) => {
            return bulk_delete_refused(
                &state, &user, &roles, &request, cp_prefix, &handle, &term_ids, &err,
            )
            .await;
        }
    };

    for entry in &deleted.unlinked_entries {
        let path = entry.source_path.to_string_lossy().replace('\\', "/");
        let title = entry_display_title(entry);
        record_entry_revision_best_effort(
            &state,
            entry,
            Some(user.id),
            Some(format!("Removed deleted terms from {}", taxonomy.title)),
        )
        .await;
        record_cp_audit(
            &user,
            "cp.entries.update",
            Some(path),
            Some(format!("Removed deleted {} terms from '{title}'", taxonomy.title)),
            None,
            Some(entry.content_hash.clone()),
        )
        .await;
        broadcast_entry_saved(entry, &title).await;
    }

    let message = match deleted.terms.as_slice() {
        [term] => format!("Deleted \"{}\".", term.title),
        terms => format!("Deleted {} terms.", terms.len()),
    };
    for term in &deleted.terms {
        let path = term.source_path.to_string_lossy().replace('\\', "/");
        record_cp_audit(
            &user,
            "cp.terms.delete",
            Some(path),
            Some(format!("Deleted term '{}' ({})", term.title, term.slug)),
            Some(term.content_hash.clone()),
            None,
        )
        .await;
    }
    let subject = match deleted.terms.as_slice() {
        [term] => term.slug.clone(),
        terms => format!("{} terms", terms.len()),
    };
    state
        .auto_commit_if_enabled(
            &deleted.changed_files,
            &handle,
            "delete",
            &subject,
            &stoke_git::GitAuthor::new(&user.name, &user.email),
        )
        .await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "deleted": deleted.terms.len(),
            "unlinkedEntries": deleted.unlinked_entries.len(),
            "message": message,
        }),
    ))
}
