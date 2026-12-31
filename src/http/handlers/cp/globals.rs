//! Control Panel Globals Editor Handlers (`T4.11`).
//!
//! Endpoints (RBAC-protected via `globals.view`, `globals.edit`, `globals.manage` scoped per handle):
//! - `GET /cp/globals` — Redirects to first visible global set (or returns JSON list)
//! - `GET /cp/globals/{handle}` — Global Set Editor reusing `BlueprintForm` (`frame:g1zk4a6erw`)
//! - `PUT /cp/globals/{handle}` — Validates against global Blueprint with `to_invalid_input`
//!   dot-notation errors, atomically writes deterministic YAML, and immediately reloads `ContentStore`

use std::collections::{BTreeSet, HashMap};
use std::io;
use std::path::PathBuf;

use chrono::Utc;
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::models::GlobalSet;
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, FieldType, SectionPlacement,
    compile_blueprint_to_json_schema,
};
use stoke_core::store::{ContentGraph, StoreError};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::assets::hydrate_assets_map;
use crate::http::handlers::cp::entries::{
    HydratedRelationsDto, ResolvedFieldDto, build_default_field_data, build_graph_hints,
    collect_asset_paths_for_data, color_presets_from_config, forbidden_response,
    hydrate_relations_for_data, json_map_to_field_values, json_no_store, load_user_roles,
    map_store_error_to_field_errors, not_found_response, parse_query_map, read_json_payload,
    record_cp_audit, resolve_blueprint_dto, resolve_site, roles_allow_any, wants_json_api,
};
use crate::models::{Role, User};
use crate::state::AppState;

// ============================================================================
// Wire DTOs
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalNavItemDto {
    pub handle: String,
    pub title: String,
    pub edit_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalLocaleDto {
    pub site: String,
    pub locale: String,
    pub code: String,
    pub name: String,
    pub is_default: bool,
    pub is_current: bool,
    pub exists: bool,
    pub edit_url: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalEditorMetaDto {
    pub handle: String,
    pub title: String,
    pub site: String,
    pub blueprint: String,
    pub source_path: String,
    pub updated_at: Option<String>,
    pub etag: Option<String>,
    pub data: Value,
    pub save_url: String,
    pub blueprint_edit_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateGlobalPayload {
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    expected_etag: Option<String>,
}

// ============================================================================
// Pure Helpers
// ============================================================================

fn is_valid_global_handle(handle: &str) -> bool {
    !handle.is_empty()
        && handle.len() <= 64
        && handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn humanize_handle(handle: &str) -> String {
    handle
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn site_locale_code(locale: &str, handle: &str) -> String {
    let primary = locale.split(['-', '_']).next().unwrap_or(handle);
    let upper = primary.trim().to_ascii_uppercase();
    if upper.is_empty() {
        handle.to_ascii_uppercase()
    } else {
        upper
    }
}

/// Collects every known global set handle from both `content/globals/` and `blueprints/globals/`.
fn discover_global_handles(graph: &ContentGraph) -> Vec<String> {
    let mut handles = BTreeSet::new();
    for g in graph.globals.values() {
        handles.insert(g.handle.clone());
    }
    for bp in graph.blueprints.values() {
        if bp.namespace == "globals" {
            handles.insert(bp.handle.clone());
        }
    }
    handles.into_iter().collect()
}

fn global_display_title(graph: &ContentGraph, handle: &str, site: &str) -> String {
    if let Some(g) = graph.globals.get(&(site.to_owned(), handle.to_owned()))
        && let Some(t) = g.title.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        return t.to_owned();
    }
    if let Some(bp) = graph.blueprints.get(&format!("globals/{handle}")) {
        return bp.title.clone();
    }
    if let Some(g) = graph.globals.values().find(|g| g.handle == handle)
        && let Some(t) = g.title.as_deref().map(str::trim).filter(|s| !s.is_empty())
    {
        return t.to_owned();
    }
    humanize_handle(handle)
}

fn resolve_blueprint_for_global(
    graph: &ContentGraph,
    handle: &str,
    existing: Option<&GlobalSet>,
) -> (Blueprint, bool) {
    if let Some(g) = existing
        && let Some(bp) = graph.blueprint_for_global(g)
    {
        return ((**bp).clone(), true);
    }
    let default_key = format!("globals/{handle}");
    if let Some(bp) = graph.blueprints.get(&default_key) {
        return ((**bp).clone(), true);
    }

    // Fallback blueprint built from existing keys when a global YAML has no explicit blueprint yet.
    let mut fields = Vec::new();
    if let Some(g) = existing {
        for key in g.data.keys() {
            fields.push(BlueprintFieldEntry::Inline(FieldDefinition {
                handle: key.clone(),
                display: humanize_handle(key),
                field_type: FieldType::Text,
                instructions: None,
                required: false,
                localizable: true,
                width: 100,
                default: None,
                validate: Vec::new(),
                show_when: None,
                hide_when: None,
                config: IndexMap::new(),
            }));
        }
    }
    if fields.is_empty() {
        fields.push(BlueprintFieldEntry::Inline(FieldDefinition {
            handle: "title".to_owned(),
            display: "Title".to_owned(),
            field_type: FieldType::Text,
            instructions: None,
            required: false,
            localizable: true,
            width: 100,
            default: None,
            validate: Vec::new(),
            show_when: None,
            hide_when: None,
            config: IndexMap::new(),
        }));
    }

    let mut sections = IndexMap::new();
    sections.insert(
        "main".to_owned(),
        BlueprintSection {
            display: "General".to_owned(),
            placement: SectionPlacement::Main,
            fields,
        },
    );

    (
        Blueprint {
            handle: handle.to_owned(),
            namespace: "globals".to_owned(),
            title: humanize_handle(handle),
            description: None,
            icon: Some("globe".to_owned()),
            color: None,
            sections,
        },
        false,
    )
}

fn can_view_global(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_any(
        user,
        roles,
        &["globals.view", "globals.edit", "globals.manage"],
        Some(handle),
    )
}

fn can_edit_global(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_any(user, roles, &["globals.edit", "globals.manage"], Some(handle))
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/globals` — Redirects to the first viewable global set (or returns JSON index).
pub async fn index(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;
    let site = resolve_site(&state, &session, None);

    let handles = discover_global_handles(&graph);
    let visible: Vec<GlobalNavItemDto> = handles
        .into_iter()
        .filter(|h| can_view_global(&user, &roles, h))
        .map(|h| GlobalNavItemDto {
            title: global_display_title(&graph, &h, &site),
            edit_url: format!("{cp_prefix}/globals/{h}"),
            handle: h,
        })
        .collect();

    if visible.is_empty()
        && !roles_allow_any(
            &user,
            &roles,
            &["globals.view", "globals.edit", "globals.manage"],
            None,
        )
    {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "globals.view",
            None,
            "Globals",
            "view global settings",
            Some("globals"),
        )
        .await);
    }

    if wants_json_api(&request) {
        return Ok(json_no_store(StatusCode::OK, json!({ "globals": visible })));
    }

    if let Some(first) = visible.first() {
        return Ok(Redirect::to(first.edit_url.clone()).into_response());
    }

    Ok(render_cp(
        "Globals/Edit",
        props! {
            empty => true,
            globalsNav => visible,
            blueprintsUrl => format!("{cp_prefix}/blueprints"),
        },
    )
    .into_response())
}

/// `GET /cp/globals/{handle}` — Global Set Editor (`frame:g1zk4a6erw`).
pub async fn edit(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    if !is_valid_global_handle(&handle) {
        return Ok(not_found_response(
            &request,
            &format!("Invalid global handle '{handle}'."),
        ));
    }

    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;

    if !can_view_global(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "globals.view",
            Some(&handle),
            "Globals",
            &format!("view global set '{handle}'"),
            Some("globals"),
        )
        .await);
    }

    let all_handles = discover_global_handles(&graph);
    if !all_handles.iter().any(|h| h == &handle) {
        return Ok(not_found_response(
            &request,
            &format!("Global set '{handle}' not found."),
        ));
    }

    let params = parse_query_map(&request);
    let site = resolve_site(&state, &session, params.get("site").map(String::as_str));
    let existing = graph
        .globals
        .get(&(site.clone(), handle.clone()))
        .map(std::sync::Arc::as_ref);

    let (bp, has_blueprint_file) = resolve_blueprint_for_global(&graph, &handle, existing);
    let blueprint_dto = resolve_blueprint_dto(&graph, &bp);
    let hints = build_graph_hints(&state, &graph);
    let json_schema =
        compile_blueprint_to_json_schema(&bp, &graph.fieldsets, &graph.blocks, &hints)
            .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));

    let all_fields: Vec<ResolvedFieldDto> = blueprint_dto
        .sections
        .iter()
        .flat_map(|s| s.fields.iter().cloned())
        .collect();

    let mut data_map: Map<String, Value> = build_default_field_data(&all_fields);
    let fallback_chain = graph.global_fallback_chain(&site);
    for candidate_site in fallback_chain.iter().rev() {
        if let Some(g) = graph.globals.get(&(candidate_site.clone(), handle.clone())) {
            for (k, v) in &g.data {
                if let Ok(jv) = v.to_json_value() {
                    data_map.insert(k.clone(), jv);
                }
            }
        }
    }
    let data_val = Value::Object(data_map);

    let mut hydrated_entries = HashMap::new();
    let mut hydrated_terms = HashMap::new();
    hydrate_relations_for_data(
        &graph,
        &all_fields,
        &data_val,
        &site,
        cp_prefix,
        &user,
        &roles,
        &mut hydrated_entries,
        &mut hydrated_terms,
    );
    let mut asset_paths = Vec::new();
    collect_asset_paths_for_data(&all_fields, &data_val, &mut asset_paths);
    let hydrated_assets = hydrate_assets_map(&state, &graph, &asset_paths, cp_prefix).await;

    let default_site = config
        .default_site()
        .map_or_else(|| "default".to_owned(), |s| s.handle.clone());
    let source_path = existing.map_or_else(
        || {
            if config.sites.len() > 1 || site != default_site {
                format!("content/globals/{site}/{handle}.yaml")
            } else {
                format!("content/globals/{handle}.yaml")
            }
        },
        |g| g.source_path.to_string_lossy().replace('\\', "/"),
    );

    let title = global_display_title(&graph, &handle, &site);
    let save_url = format!("{cp_prefix}/globals/{handle}");
    let blueprint_edit_url =
        has_blueprint_file.then(|| format!("{cp_prefix}/blueprints/{}", bp.key()));

    let global_dto = GlobalEditorMetaDto {
        handle: handle.clone(),
        title,
        site: site.clone(),
        blueprint: bp.key(),
        source_path,
        updated_at: existing.map(|g| g.updated_at.to_rfc3339()),
        etag: existing.map(|g| g.content_hash.clone()),
        data: data_val,
        save_url: save_url.clone(),
        blueprint_edit_url,
    };

    let locales: Vec<GlobalLocaleDto> = config
        .sites
        .iter()
        .map(|s| GlobalLocaleDto {
            site: s.handle.clone(),
            locale: s.locale.clone(),
            code: site_locale_code(&s.locale, &s.handle),
            name: s.name.clone(),
            is_default: s.default,
            is_current: s.handle == site,
            exists: graph
                .globals
                .contains_key(&(s.handle.clone(), handle.clone())),
            edit_url: format!("{cp_prefix}/globals/{handle}?site={}", s.handle),
        })
        .collect();

    let globals_nav: Vec<GlobalNavItemDto> = all_handles
        .into_iter()
        .filter(|h| can_view_global(&user, &roles, h))
        .map(|h| GlobalNavItemDto {
            title: global_display_title(&graph, &h, &site),
            edit_url: format!("{cp_prefix}/globals/{h}?site={site}"),
            handle: h,
        })
        .collect();

    let can_edit = can_edit_global(&user, &roles, &handle);
    let hydrated_relations = HydratedRelationsDto {
        entries: hydrated_entries,
        terms: hydrated_terms,
        assets: hydrated_assets,
    };
    let color_presets = color_presets_from_config(&state);

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "empty": false,
                "global": global_dto,
                "blueprint": blueprint_dto,
                "jsonSchema": json_schema,
                "locales": locales,
                "globalsNav": globals_nav,
                "hydratedRelations": hydrated_relations,
                "colorPresets": color_presets,
                "canEdit": can_edit,
            }),
        ));
    }

    Ok(render_cp(
        "Globals/Edit",
        props! {
            empty => false,
            global => global_dto,
            blueprint => blueprint_dto,
            jsonSchema => json_schema,
            locales,
            globalsNav => globals_nav,
            hydratedRelations => hydrated_relations,
            colorPresets => color_presets,
            canEdit => can_edit,
        },
    )
    .into_response())
}

/// `PUT /cp/globals/{handle}` — Validate against Global Blueprint, atomically save YAML, reload store.
pub async fn update(
    Params(handle): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    if !is_valid_global_handle(&handle) {
        return Ok(not_found_response(
            &request,
            &format!("Invalid global handle '{handle}'."),
        ));
    }

    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let roles = load_user_roles(&user).await;

    if !can_edit_global(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "globals.edit",
            Some(&handle),
            "Globals",
            &format!("edit global set '{handle}'"),
            Some("globals"),
        )
        .await);
    }

    let payload: UpdateGlobalPayload = read_json_payload(&mut request).await?;
    let site = resolve_site(&state, &session, payload.site.as_deref());

    let Some(data_obj) = payload.data.as_object() else {
        let errs = vec![FieldError::new("data", "Global data must be a JSON object.")];
        if wants_json_api(&request) {
            return Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": "validation_failed",
                    "message": errs[0].message,
                    "errors": { "data": errs[0].message },
                }),
            ));
        }
        return Err(to_invalid_input(&errs, None).into());
    };

    let field_values = match json_map_to_field_values(data_obj) {
        Ok(vals) => vals,
        Err(errs) => {
            if wants_json_api(&request) {
                let map: HashMap<String, String> = errs
                    .iter()
                    .map(|e| (e.field_path.clone(), e.message.clone()))
                    .collect();
                return Ok(json_no_store(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": "validation_failed",
                        "message": errs[0].message,
                        "errors": map,
                    }),
                ));
            }
            return Err(to_invalid_input(&errs, None).into());
        }
    };

    let existing = graph.globals.get(&(site.clone(), handle.clone()));
    let blueprint_key = existing
        .map(|g| g.blueprint.clone())
        .unwrap_or_else(|| format!("globals/{handle}"));
    // Only persist top-level `title:` into the YAML file when the global's Blueprint
    // actually declares a `title` field (otherwise `GlobalSet::load_from_file` keeps `title`
    // in `data` and `ProjectValidator` flags `data.title` as an unknown field).
    let title = match field_values.get("title") {
        Some(stoke_core::schema::FieldValue::String(s)) if !s.trim().is_empty() => {
            Some(s.trim().to_owned())
        }
        _ => payload
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
    };

    let candidate = GlobalSet {
        handle: handle.clone(),
        site: site.clone(),
        title,
        blueprint: blueprint_key,
        updated_at: Utc::now(),
        data: field_values,
        source_path: existing
            .map(|g| g.source_path.clone())
            .unwrap_or_else(|| PathBuf::from(format!("content/globals/{handle}.yaml"))),
        content_hash: String::new(),
    };

    let expected_etag = payload
        .expected_etag
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let saved = match state.content_store.save_global(candidate, expected_etag).await {
        Ok(saved) => saved,
        Err(StoreError::EtagMismatch { .. }) => {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "error": "etag_mismatch",
                    "message": "This global set was updated elsewhere. Reload to get the latest values before saving.",
                }),
            ));
        }
        Err(err) => {
            if let Some(field_errors) = map_store_error_to_field_errors(&err, "Globals", &handle) {
                if wants_json_api(&request) {
                    let map: HashMap<String, String> = field_errors
                        .iter()
                        .map(|e| (e.field_path.clone(), e.message.clone()))
                        .collect();
                    return Ok(json_no_store(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        json!({
                            "error": "validation_failed",
                            "message": field_errors[0].message,
                            "errors": map,
                        }),
                    ));
                }
                return Err(to_invalid_input(&field_errors, None).into());
            }
            return Err(io::Error::other(err.to_string()).into());
        }
    };

    let rel_path = saved.source_path.to_string_lossy().replace('\\', "/");
    let display_title = saved
        .title
        .clone()
        .unwrap_or_else(|| humanize_handle(&handle));

    record_cp_audit(
        &user,
        "cp.globals.update",
        Some(rel_path.clone()),
        Some(format!("Updated global '{handle}' ({site})")),
        None,
        Some(saved.content_hash.clone()),
    )
    .await;

    let message = format!("Saved \"{display_title}\".");
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "handle": saved.handle,
                "site": saved.site,
                "sourcePath": rel_path,
                "etag": saved.content_hash,
                "updatedAt": saved.updated_at.to_rfc3339(),
                "message": message,
            }),
        ));
    }

    inertia.flash("success", message);
    Ok(Redirect::to(format!("{cp_prefix}/globals/{handle}?site={site}")).into_response())
}
