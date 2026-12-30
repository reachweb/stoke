//! Control Panel 3-Panel Visual Form Builder & Blueprint Handlers (`T11.6`, `F4` & `F5`).

use std::collections::HashSet;

use chrono::Utc;
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::inertia::props;
use laravel::routing::Params;
use serde::Deserialize;
use serde_json::{Value, json};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::models::FormConfig;
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, FieldType,
    SectionPlacement, compile_blueprint_to_json_schema,
};
use stoke_core::store::ContentGraph;

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::blueprints::EditableSectionDto;
use crate::http::handlers::cp::entries::{
    build_graph_hints, forbidden_response, json_no_store, load_user_roles, not_found_response,
    read_json_payload, record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::forms::{
    EditableFormBlueprintDto, build_workspace_header, map_store_error_response,
    read_form_blueprint_etag, user_can_manage_form, user_can_view_form_config,
};
use crate::models::User;
use crate::state::AppState;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFormBlueprintPayload {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    sections: Vec<EditableSectionDto>,
    #[serde(default)]
    expected_etag: Option<String>,
}

fn editable_blueprint_from_graph(
    state: &AppState,
    graph: &ContentGraph,
    form: &FormConfig,
) -> EditableFormBlueprintDto {
    let bp_key = form.resolved_blueprint_key();
    let etag = read_form_blueprint_etag(state, &bp_key);
    if let Some(bp) = graph.blueprint_for_form(form) {
        let sections = bp
            .sections
            .iter()
            .map(|(key, sec)| EditableSectionDto {
                key: key.clone(),
                display: sec.display.clone(),
                placement: match sec.placement {
                    SectionPlacement::Main => "main".to_owned(),
                    SectionPlacement::Sidebar => "sidebar".to_owned(),
                },
                fields: sec.fields.clone(),
            })
            .collect();
        EditableFormBlueprintDto {
            handle: form.handle.clone(),
            title: bp.title.clone(),
            description: bp.description.clone(),
            sections,
            etag,
        }
    } else {
        EditableFormBlueprintDto {
            handle: form.handle.clone(),
            title: form.title.clone(),
            description: form.description.clone(),
            sections: vec![EditableSectionDto {
                key: "main".to_owned(),
                display: "Fields".to_owned(),
                placement: "main".to_owned(),
                fields: Vec::new(),
            }],
            etag,
        }
    }
}

fn validate_and_build_form_blueprint(
    state: &AppState,
    form: &FormConfig,
    graph: &ContentGraph,
    title: Option<&str>,
    description: Option<String>,
    sections_in: Vec<EditableSectionDto>,
) -> Result<(Blueprint, String, Value), Vec<FieldError>> {
    let mut errors: Vec<FieldError> = Vec::new();
    if sections_in.is_empty() {
        errors.push(FieldError::new(
            "sections",
            "Form blueprint must have at least one section.",
        ));
    }

    let mut sections = IndexMap::new();
    let mut seen_handles: HashSet<String> = HashSet::new();

    for (sec_idx, sec) in sections_in.into_iter().enumerate() {
        let key = sec.key.trim().to_owned();
        if key.is_empty() {
            errors.push(FieldError::new(
                format!("sections.{sec_idx}.key"),
                "Section key cannot be empty.",
            ));
            continue;
        }
        if sections.contains_key(&key) {
            errors.push(FieldError::new(
                format!("sections.{sec_idx}.key"),
                format!("Duplicate section key '{key}'."),
            ));
            continue;
        }
        let placement = match sec.placement.trim() {
            "sidebar" => SectionPlacement::Sidebar,
            _ => SectionPlacement::Main,
        };

        for (field_idx, entry) in sec.fields.iter().enumerate() {
            let base_path = format!("sections.{sec_idx}.fields.{field_idx}");
            match entry {
                BlueprintFieldEntry::Inline(def) => {
                    validate_form_field_def(def, &base_path, &mut seen_handles, &mut errors);
                }
                BlueprintFieldEntry::Presentation(pres) => {
                    if pres.id.as_deref().is_some_and(|s| s.trim().is_empty()) {
                        errors.push(FieldError::new(
                            format!("{base_path}.id"),
                            "Layout item ID cannot be blank when specified.",
                        ));
                    }
                }
                BlueprintFieldEntry::Import { import, .. } => {
                    if !graph.fieldsets.contains_key(import) {
                        errors.push(FieldError::new(
                            format!("{base_path}.import"),
                            format!("Unknown fieldset '{import}'."),
                        ));
                    }
                }
            }
        }

        sections.insert(
            key,
            BlueprintSection {
                display: if sec.display.trim().is_empty() {
                    "Fields".to_owned()
                } else {
                    sec.display.trim().to_owned()
                },
                placement,
                fields: sec.fields,
            },
        );
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let bp_key = form.resolved_blueprint_key();
    let bp_handle = bp_key
        .strip_prefix("forms/")
        .unwrap_or(&form.handle)
        .to_owned();

    let bp = Blueprint {
        handle: bp_handle,
        namespace: "forms".to_owned(),
        title: title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&form.title)
            .to_owned(),
        description,
        icon: None,
        color: None,
        sections,
    };

    let resolved = match bp.resolve_fields(&graph.fieldsets, &graph.blocks) {
        Ok(fields) => fields,
        Err(err) => return Err(vec![FieldError::new("sections", err.to_string())]),
    };

    if form.spam.honeypot_enabled {
        let hp = form.spam.honeypot_field.trim();
        if resolved.iter().any(|rf| rf.field.handle == hp) {
            return Err(vec![FieldError::new(
                "sections",
                format!("Field handle '{hp}' collides with this form's honeypot field."),
            )]);
        }
    }

    let mut yaml = serde_saphyr::to_string_with_options(&bp, frontmatter_serializer_options())
        .map_err(|e| vec![FieldError::new("sections", e.to_string())])?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    if let Err(err) = Blueprint::from_yaml_str(&yaml) {
        return Err(vec![FieldError::new("sections", err.to_string())]);
    }

    let hints = build_graph_hints(state, graph);
    let json_schema =
        compile_blueprint_to_json_schema(&bp, &graph.fieldsets, &graph.blocks, &hints)
            .map_err(|e| vec![FieldError::new("sections", e.to_string())])?;

    Ok((bp, yaml, json_schema))
}

fn validate_form_field_def(
    def: &FieldDefinition,
    path: &str,
    seen_handles: &mut HashSet<String>,
    errors: &mut Vec<FieldError>,
) {
    let handle = def.handle.trim();
    if handle.is_empty()
        || !handle
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        || handle.starts_with('_')
    {
        errors.push(FieldError::new(
            format!("{path}.handle"),
            format!("Field handle '{handle}' must use lowercase letters, digits, and underscores (not starting with '_')."),
        ));
    } else if !seen_handles.insert(handle.to_owned()) {
        errors.push(FieldError::new(
            format!("{path}.handle"),
            format!("Duplicate field handle '{handle}'."),
        ));
    }

    if !def.field_type.is_form_safe() {
        errors.push(FieldError::new(
            format!("{path}.type"),
            format!(
                "Field type '{}' is not allowed on public forms.",
                def.field_type.as_str()
            ),
        ));
    }

    if def.field_type == FieldType::Group
        && let Some(raw_children) = def.config.get("fields")
        && let Ok(children) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw_children.clone())
    {
        let mut child_seen = HashSet::new();
        for (cidx, child) in children.iter().enumerate() {
            if let BlueprintFieldEntry::Inline(cdef) = child {
                if cdef.field_type == FieldType::Group {
                    errors.push(FieldError::new(
                        format!("{path}.config.fields.{cidx}.type"),
                        "Nested groups inside a group are not supported on forms.",
                    ));
                } else {
                    validate_form_field_def(
                        cdef,
                        &format!("{path}.config.fields.{cidx}"),
                        &mut child_seen,
                        errors,
                    );
                }
            }
        }
    }
}

/// `GET /cp/forms/{handle}/builder` — 3-Panel Visual Form Builder (`Forms/Builder`).
pub async fn builder(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form_config(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.view",
            Some(&handle),
            "Forms",
            "view forms",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let now = Utc::now();
    let workspace = build_workspace_header(&graph, &form, &user, &roles, now).await;
    let blueprint_dto = editable_blueprint_from_graph(&state, &graph, &form);
    let hints = build_graph_hints(&state, &graph);
    let (initial_yaml, initial_json_schema) = graph
        .blueprint_for_form(&form)
        .map(|bp| {
            let yaml =
                serde_saphyr::to_string_with_options(bp.as_ref(), frontmatter_serializer_options())
                    .unwrap_or_default();
            let schema = compile_blueprint_to_json_schema(bp, &graph.fieldsets, &graph.blocks, &hints)
                .unwrap_or_else(|_| json!({}));
            (yaml, schema)
        })
        .unwrap_or_else(|| (String::new(), json!({})));

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "workspace": workspace,
                "blueprint": blueprint_dto,
                "initialYaml": initial_yaml,
                "initialJsonSchema": initial_json_schema,
            }),
        ));
    }

    Ok(render_cp(
        "Forms/Builder",
        props! {
            workspace,
            blueprint => blueprint_dto,
            initialYaml => initial_yaml,
            initialJsonSchema => initial_json_schema,
        },
    )
    .into_response())
}

/// `PUT /cp/forms/{handle}/blueprint` — Save form Blueprint atomically with blueprint-file ETag check.
pub async fn update_blueprint(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_form(&user, &roles, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.manage",
            Some(&handle),
            "Forms",
            "manage forms",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };
    let bp_key = form.resolved_blueprint_key();
    let before_hash = read_form_blueprint_etag(&state, &bp_key);

    let payload: SaveFormBlueprintPayload = read_json_payload(&mut request).await?;

    let (bp, yaml, json_schema) = match validate_and_build_form_blueprint(
        &state,
        &form,
        &graph,
        payload.title.as_deref(),
        payload.description,
        payload.sections,
    ) {
        Ok(res) => res,
        Err(errs) => return Err(to_invalid_input(&errs, None).into()),
    };

    if let Err(err) = state
        .content_store
        .save_blueprint(bp, payload.expected_etag.as_deref())
        .await
    {
        return map_store_error_response(err);
    }

    let new_etag = read_form_blueprint_etag(&state, &bp_key)
        .unwrap_or_else(|| blake3::hash(yaml.as_bytes()).to_hex().to_string());

    record_cp_audit(
        &user,
        "form.blueprint.update",
        Some(format!("blueprints/{bp_key}.yaml")),
        Some(format!("Updated blueprint for form '{handle}'")),
        before_hash,
        Some(new_etag.clone()),
    )
    .await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "etag": new_etag,
            "yaml": yaml,
            "jsonSchema": json_schema,
        }),
    ))
}

/// `POST /cp/forms/{handle}/blueprint/preview` — Compile live YAML + Draft 2020-12 JSON Schema without saving.
pub async fn preview_blueprint(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form_config(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.view",
            Some(&handle),
            "Forms",
            "view forms",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let payload: SaveFormBlueprintPayload = read_json_payload(&mut request).await?;

    match validate_and_build_form_blueprint(
        &state,
        &form,
        &graph,
        payload.title.as_deref(),
        payload.description,
        payload.sections,
    ) {
        Ok((_, yaml, json_schema)) => Ok(json_no_store(
            StatusCode::OK,
            json!({
                "valid": true,
                "yaml": yaml,
                "jsonSchema": json_schema,
                "errors": [],
            }),
        )),
        Err(errs) => {
            let err_list: Vec<Value> = errs
                .iter()
                .map(|e| json!({ "path": e.field_path, "message": e.message }))
                .collect();
            Ok(json_no_store(
                StatusCode::OK,
                json!({
                    "valid": false,
                    "yaml": "",
                    "jsonSchema": {},
                    "errors": err_list,
                }),
            ))
        }
    }
}
