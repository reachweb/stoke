//! Control Panel Blueprint Visual Builder, Fieldsets & Global Blocks Handlers (`T4.11`).
//!
//! Endpoints (all RBAC-protected by `blueprints.manage`):
//! - `GET  /cp/blueprints` — Blueprints, Fieldsets & Global Blocks index (Inertia `Blueprints/Index` + JSON)
//! - `POST /cp/blueprints` — Create a new Blueprint, Fieldset, or Global Block
//! - `POST /cp/blueprints/preview` — Live AST validation + deterministic YAML & Draft 2020-12 JSON Schema preview (no disk writes)
//! - `GET  /cp/blueprints/{*key}` — Visual Blueprint/Fieldset/Block Builder (Inertia `Blueprints/Edit` + JSON)
//! - `PUT  /cp/blueprints/{*key}` — Validate full AST + reserved handles + SafePath, atomically write YAML via `serde-saphyr`,
//!   immediately reload `ContentStore`, and return updated YAML + JSON Schema

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::Arc;

use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::axum::body::Body;
use laravel::axum::extract::FromRequest;
use laravel::axum::response::Response as AxumResponse;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::{Inertia, props};
use laravel::routing::Params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::fs::SafePath;
use stoke_core::schema::{
    Blueprint, BlueprintError, BlueprintFieldEntry, BlueprintSection, FieldDefinition, FieldType,
    Fieldset, SectionPlacement, compile_blueprint_to_json_schema,
};
use stoke_core::store::{ContentGraph, StoreError};

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::http::handlers::cp::entries::{
    build_graph_hints, color_presets_from_config, json_no_store, not_found_response,
    parse_query_map, read_json_payload, record_cp_audit, wants_json_api,
};
use crate::http::precognition::{
    error_to_axum_response, precognitive_rejection_for_errors, response_to_axum,
};
use crate::models::User;
use crate::state::AppState;

// ============================================================================
// Wire DTOs
// ============================================================================

/// Summary row for a Blueprint in `Blueprints/Index.tsx` (`frame:5xi7t3ggne`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintListRowDto {
    pub key: String,
    pub handle: String,
    pub namespace: String,
    pub category: String,
    pub group_label: String,
    pub title: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub field_count: usize,
    pub section_count: usize,
    pub import_count: usize,
    pub entry_count: usize,
    pub source_path: String,
    pub edit_url: String,
}

/// Summary row for a reusable Fieldset or Global Block in `Blueprints/Index.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReusableSchemaRowDto {
    pub key: String,
    pub kind: String,
    pub handle: String,
    pub title: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub field_count: usize,
    pub used_by_count: usize,
    pub source_path: String,
    pub edit_url: String,
}

/// Namespace target option for creating a new Blueprint.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlueprintNamespaceOptionDto {
    pub value: String,
    pub label: String,
    pub category: String,
}

/// Catalog metadata for each of Stoke's 18 native field types.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldTypeCatalogItemDto {
    pub value: String,
    pub label: String,
    pub group: String,
    pub description: String,
}

/// Editable section representation preserving exact `BlueprintFieldEntry` order (inline + `import:`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditableSectionDto {
    pub key: String,
    pub display: String,
    pub placement: String,
    pub fields: Vec<BlueprintFieldEntry>,
}

/// Complete editable schema document passed to `Blueprints/Edit.tsx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditableSchemaDocDto {
    /// `"blueprint"`, `"block"`, or `"fieldset"`.
    pub kind: String,
    pub key: String,
    pub handle: String,
    pub namespace: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    pub sections: Vec<EditableSectionDto>,
    #[serde(default)]
    pub source_path: String,
    #[serde(default)]
    pub etag: Option<String>,
}

/// Compact summary of available fieldsets / blocks / collections / taxonomies for builder pickers.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaCatalogOptionDto {
    pub handle: String,
    pub title: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub field_count: usize,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreateSchemaPayload {
    #[serde(default = "default_kind_blueprint")]
    kind: String,
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    handle: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    color: Option<String>,
}

fn default_kind_blueprint() -> String {
    "blueprint".to_owned()
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateSchemaPayload {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    handle: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    sections: Vec<EditableSectionDto>,
    #[serde(default)]
    expected_etag: Option<String>,
}

/// Precognition-aware validated payload for `POST /cp/blueprints`.
pub struct ValidatedBlueprintCreate {
    parsed_key: ParsedSchemaKey,
    title: String,
    payload: CreateSchemaPayload,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedBlueprintCreate {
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
        let payload: CreateSchemaPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let handle = payload.handle.trim().to_ascii_lowercase();
        let title = payload.title.trim().to_owned();
        let kind = payload.kind.trim().to_ascii_lowercase();

        let mut errors = Vec::new();
        if !is_valid_snake_segment(&handle) {
            errors.push(FieldError::new(
                "handle",
                "Handle must contain only lowercase letters, digits, and underscores (^[a-z0-9_]+$).",
            ));
        }
        if title.is_empty() {
            errors.push(FieldError::new("title", "Title is required."));
        }

        let graph = app_state.content_store.load();
        let parsed_key = match kind.as_str() {
            "fieldset" => {
                if graph.fieldsets.contains_key(&handle) {
                    errors.push(FieldError::new(
                        "handle",
                        format!("Fieldset '{handle}' already exists."),
                    ));
                }
                ParsedSchemaKey::Fieldset {
                    handle: handle.clone(),
                }
            }
            "block" => {
                if graph.blocks.contains_key(&handle) {
                    errors.push(FieldError::new(
                        "handle",
                        format!("Block '{handle}' already exists."),
                    ));
                }
                ParsedSchemaKey::Block {
                    handle: handle.clone(),
                }
            }
            "blueprint" => {
                let ns = match validate_blueprint_namespace(&payload.namespace) {
                    Ok(n) => n,
                    Err(msg) => {
                        errors.push(FieldError::new("namespace", msg));
                        String::new()
                    }
                };
                let full_key = format!("{ns}/{handle}");
                if !ns.is_empty() && graph.blueprints.contains_key(&full_key) {
                    errors.push(FieldError::new(
                        "handle",
                        format!("Blueprint '{full_key}' already exists."),
                    ));
                }
                ParsedSchemaKey::Blueprint {
                    namespace: ns,
                    handle: handle.clone(),
                }
            }
            _ => {
                errors.push(FieldError::new(
                    "kind",
                    "Schema kind must be `blueprint`, `fieldset`, or `block`.",
                ));
                ParsedSchemaKey::Blueprint {
                    namespace: String::new(),
                    handle: handle.clone(),
                }
            }
        };

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                parsed_key,
                title,
                payload,
                request,
            });
        }

        if !errors.is_empty() {
            let resp = handle_validation_errors(&request, errors)
                .map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            parsed_key,
            title,
            payload,
            request,
        })
    }
}

/// Validated schema AST produced by [`ValidatedBlueprintUpdate`] without redundant rebuilds.
enum ValidatedSchemaAst {
    Fieldset(Fieldset),
    Blueprint(Blueprint),
}

/// Precognition-aware validated payload for `PUT /cp/blueprints/{*key}`.
pub struct ValidatedBlueprintUpdate {
    parsed_key: ParsedSchemaKey,
    schema: Option<ValidatedSchemaAst>,
    expected_etag: Option<String>,
    request: Request,
}

impl<S: Send + Sync> FromRequest<S> for ValidatedBlueprintUpdate {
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
        let raw_key = request.route("key").unwrap_or_default().to_owned();

        let parsed_key = match parse_schema_key(&raw_key) {
            Ok(k) => k,
            Err(msg) => {
                if wants_json_api(&request) {
                    return Err(response_to_axum(json_no_store(
                        StatusCode::BAD_REQUEST,
                        json!({ "error": "invalid_key", "message": msg }),
                    )));
                }
                return Err(error_to_axum_response(
                    to_invalid_input(&[FieldError::new("key", msg)], None).into(),
                ));
            }
        };

        let payload: UpdateSchemaPayload = read_json_payload(&mut request)
            .await
            .map_err(error_to_axum_response)?;

        let mut errors = Vec::new();
        let mut mismatch_code: Option<&'static str> = None;

        // Defense-in-depth: prevent body kind/handle/namespace mismatch from writing to another target.
        if let Some(body_kind) = payload.kind.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && !body_kind.eq_ignore_ascii_case(parsed_key.kind())
        {
            errors.push(FieldError::new(
                "kind",
                format!(
                    "Payload kind '{body_kind}' does not match URL schema kind '{}'.",
                    parsed_key.kind()
                ),
            ));
        }
        if let Some(body_handle) = payload
            .handle
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && body_handle != parsed_key.handle()
        {
            mismatch_code = Some("handle_mismatch");
            errors.push(FieldError::new(
                "handle",
                format!(
                    "Payload handle '{body_handle}' does not match URL handle '{}'.",
                    parsed_key.handle()
                ),
            ));
        }
        if let Some(body_ns) = payload
            .namespace
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && body_ns != parsed_key.namespace()
        {
            if mismatch_code.is_none() {
                mismatch_code = Some("namespace_mismatch");
            }
            errors.push(FieldError::new(
                "namespace",
                format!(
                    "Payload namespace '{body_ns}' does not match URL namespace '{}'.",
                    parsed_key.namespace()
                ),
            ));
        }

        // Run full Blueprint/Fieldset/Block AST, YAML round-trip, and reserved-handle validation
        // without touching disk or compiling Draft 2020-12 JSON Schema redundantly.
        let graph = app_state.content_store.load();
        let validated_ast = match validate_schema_ast(&graph, &parsed_key, &payload) {
            Ok((ast, _yaml)) => Some(ast),
            Err((_yaml, ast_errors)) => {
                errors.extend(ast_errors);
                None
            }
        };

        let expected_etag = payload
            .expected_etag
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if request.is_precognitive() {
            if let Some(rejection) = precognitive_rejection_for_errors(&request, errors) {
                return Err(rejection);
            }
            return Ok(Self {
                parsed_key,
                schema: validated_ast,
                expected_etag,
                request,
            });
        }

        if !errors.is_empty() {
            if let Some(code) = mismatch_code
                && wants_json_api(&request)
                && errors
                    .first()
                    .is_some_and(|e| matches!(e.field_path.as_str(), "handle" | "namespace"))
            {
                let first = &errors[0];
                return Err(response_to_axum(json_no_store(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": code,
                        "message": first.message,
                        "errors": { first.field_path.clone(): first.message.clone() },
                    }),
                )));
            }
            let resp = handle_validation_errors(&request, errors)
                .map_err(error_to_axum_response)?;
            return Err(response_to_axum(resp));
        }

        Ok(Self {
            parsed_key,
            schema: validated_ast,
            expected_etag,
            request,
        })
    }
}

// ============================================================================
// Pure Helpers (Key Parsing, Validation, Conversion, Serialization)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedSchemaKey {
    Fieldset { handle: String },
    Block { handle: String },
    Blueprint { namespace: String, handle: String },
}

impl ParsedSchemaKey {
    fn kind(&self) -> &'static str {
        match self {
            Self::Fieldset { .. } => "fieldset",
            Self::Block { .. } => "block",
            Self::Blueprint { .. } => "blueprint",
        }
    }

    fn canonical_key(&self) -> String {
        match self {
            Self::Fieldset { handle } => format!("fieldsets/{handle}"),
            Self::Block { handle } => format!("blocks/{handle}"),
            Self::Blueprint { namespace, handle } => {
                if namespace.is_empty() {
                    handle.clone()
                } else {
                    format!("{namespace}/{handle}")
                }
            }
        }
    }

    fn namespace(&self) -> &str {
        match self {
            Self::Fieldset { .. } => "fieldsets",
            Self::Block { .. } => "blocks",
            Self::Blueprint { namespace, .. } => namespace.as_str(),
        }
    }

    fn handle(&self) -> &str {
        match self {
            Self::Fieldset { handle }
            | Self::Block { handle }
            | Self::Blueprint { handle, .. } => handle.as_str(),
        }
    }

    fn rel_path(&self) -> String {
        match self {
            Self::Fieldset { handle } => format!("fieldsets/{handle}.yaml"),
            Self::Block { handle } => format!("blocks/{handle}.yaml"),
            Self::Blueprint { namespace, handle } => {
                if namespace.is_empty() {
                    format!("blueprints/{handle}.yaml")
                } else {
                    format!("blueprints/{namespace}/{handle}.yaml")
                }
            }
        }
    }
}

fn is_valid_snake_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 64
        && seg
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Strictly parses a URL schema key (e.g. `collections/articles/article`, `globals/site`,
/// `blocks/callout`, `fieldsets/seo`) while rejecting any path traversal or unsafe segment.
fn parse_schema_key(raw: &str) -> Result<ParsedSchemaKey, String> {
    let decoded = url::form_urlencoded::parse(format!("k={raw}").as_bytes())
        .next()
        .map_or_else(|| raw.to_owned(), |(_, v)| v.into_owned());
    let trimmed = decoded.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err("Invalid schema path.".to_owned());
    }

    let segments: Vec<&str> = trimmed.split('/').collect();
    if segments.is_empty() || segments.len() > 3 {
        return Err("Invalid schema key depth.".to_owned());
    }
    for seg in &segments {
        if !is_valid_snake_segment(seg) {
            return Err(format!(
                "Invalid identifier '{seg}' (must match ^[a-z0-9_]+$)."
            ));
        }
    }

    match segments.as_slice() {
        ["fieldsets", handle] => Ok(ParsedSchemaKey::Fieldset {
            handle: (*handle).to_owned(),
        }),
        ["blocks", handle] => Ok(ParsedSchemaKey::Block {
            handle: (*handle).to_owned(),
        }),
        ["globals", handle] => Ok(ParsedSchemaKey::Blueprint {
            namespace: "globals".to_owned(),
            handle: (*handle).to_owned(),
        }),
        ["collections", collection, handle] => Ok(ParsedSchemaKey::Blueprint {
            namespace: format!("collections/{collection}"),
            handle: (*handle).to_owned(),
        }),
        ["taxonomies", taxonomy, handle] => Ok(ParsedSchemaKey::Blueprint {
            namespace: format!("taxonomies/{taxonomy}"),
            handle: (*handle).to_owned(),
        }),
        [handle] => Ok(ParsedSchemaKey::Blueprint {
            namespace: String::new(),
            handle: (*handle).to_owned(),
        }),
        _ => Err(format!(
            "Unsupported blueprint namespace '{}'. Expected collections/<handle>, taxonomies/<handle>, globals, blocks, or fieldsets.",
            trimmed
        )),
    }
}

fn validate_blueprint_namespace(ns: &str) -> Result<String, String> {
    let trimmed = ns.trim().trim_matches('/');
    if trimmed == "globals" {
        return Ok("globals".to_owned());
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    match parts.as_slice() {
        ["collections", col] if is_valid_snake_segment(col) => Ok(format!("collections/{col}")),
        ["taxonomies", tax] if is_valid_snake_segment(tax) => Ok(format!("taxonomies/{tax}")),
        _ => Err(
            "Namespace must be `collections/<collection>`, `taxonomies/<taxonomy>`, or `globals`."
                .to_owned(),
        ),
    }
}

fn field_type_catalog() -> Vec<FieldTypeCatalogItemDto> {
    vec![
        FieldTypeCatalogItemDto {
            value: "text".to_owned(),
            label: "Text".to_owned(),
            group: "Text".to_owned(),
            description: "Single-line plain text input".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "textarea".to_owned(),
            label: "Textarea".to_owned(),
            group: "Text".to_owned(),
            description: "Multi-line plain text box".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "slug".to_owned(),
            label: "Slug".to_owned(),
            group: "Text".to_owned(),
            description: "URL-safe identifier auto-synced from title".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "aesop".to_owned(),
            label: "Aesop Rich Text".to_owned(),
            group: "Rich Content".to_owned(),
            description: "Structured TipTap prose editor with inline block sets".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "markdown".to_owned(),
            label: "Markdown".to_owned(),
            group: "Rich Content".to_owned(),
            description: "Raw Markdown editor with syntax preview".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "code".to_owned(),
            label: "Code".to_owned(),
            group: "Rich Content".to_owned(),
            description: "Monospace code editor with language selector".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "replicator".to_owned(),
            label: "Replicator".to_owned(),
            group: "Structured".to_owned(),
            description: "Ordered modular page-builder blocks".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "group".to_owned(),
            label: "Group".to_owned(),
            group: "Structured".to_owned(),
            description: "Nested object containing sub-fields".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "asset".to_owned(),
            label: "Asset".to_owned(),
            group: "Media".to_owned(),
            description: "Image or file reference with focal point support".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "entries".to_owned(),
            label: "Entries".to_owned(),
            group: "Relations".to_owned(),
            description: "Reference one or more collection entries".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "terms".to_owned(),
            label: "Terms".to_owned(),
            group: "Relations".to_owned(),
            description: "Tag or categorize with taxonomy terms".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "link".to_owned(),
            label: "Link".to_owned(),
            group: "Relations".to_owned(),
            description: "Structured URL, internal entry, or email link".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "select".to_owned(),
            label: "Select".to_owned(),
            group: "Choices".to_owned(),
            description: "Single or multi-value dropdown selector".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "checkboxes".to_owned(),
            label: "Checkboxes".to_owned(),
            group: "Choices".to_owned(),
            description: "Multi-value checkbox group".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "toggle".to_owned(),
            label: "Toggle".to_owned(),
            group: "Choices".to_owned(),
            description: "Boolean true/false switch".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "number".to_owned(),
            label: "Number".to_owned(),
            group: "Data".to_owned(),
            description: "Integer or decimal scalar value".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "date".to_owned(),
            label: "Date".to_owned(),
            group: "Data".to_owned(),
            description: "ISO date or timestamp picker".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "time".to_owned(),
            label: "Time".to_owned(),
            group: "Data".to_owned(),
            description: "Standalone wall-clock time (HH:MM)".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "file".to_owned(),
            label: "File Upload".to_owned(),
            group: "Media".to_owned(),
            description: "Private or ephemeral visitor file upload".to_owned(),
        },
        FieldTypeCatalogItemDto {
            value: "color".to_owned(),
            label: "Color".to_owned(),
            group: "Data".to_owned(),
            description: "Hex color swatch picker".to_owned(),
        },
    ]
}

fn read_file_etag(state: &AppState, rel_path: &str) -> Option<String> {
    let safe = SafePath::resolve(state.root(), rel_path).ok()?;
    let bytes = std::fs::read(safe.as_path()).ok()?;
    Some(blake3::hash(&bytes).to_hex().to_string())
}

fn serialize_blueprint_yaml(bp: &Blueprint) -> Result<String, String> {
    let mut yaml = serde_saphyr::to_string_with_options(bp, frontmatter_serializer_options())
        .map_err(|err| format!("Failed to serialize blueprint YAML: {err}"))?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    Ok(yaml)
}

fn serialize_fieldset_yaml(fs: &Fieldset) -> Result<String, String> {
    let mut yaml = serde_saphyr::to_string_with_options(fs, frontmatter_serializer_options())
        .map_err(|err| format!("Failed to serialize fieldset YAML: {err}"))?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    Ok(yaml)
}

fn compile_fieldset_json_schema(
    state: &AppState,
    graph: &ContentGraph,
    fs: &Fieldset,
) -> Value {
    let mut candidate_fieldsets = graph.fieldsets.clone();
    candidate_fieldsets.insert(fs.handle.clone(), Arc::new(fs.clone()));
    let synthetic = Blueprint {
        handle: fs.handle.clone(),
        namespace: "fieldsets".to_owned(),
        title: fs.title.clone(),
        description: fs.description.clone(),
        icon: fs.icon.clone(),
        color: None,
        sections: IndexMap::from([(
            "main".to_owned(),
            BlueprintSection {
                display: fs.title.clone(),
                placement: SectionPlacement::Main,
                fields: fs.fields.clone(),
            },
        )]),
    };
    let hints = build_graph_hints(state, graph);
    compile_blueprint_to_json_schema(&synthetic, &candidate_fieldsets, &graph.blocks, &hints)
        .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }))
}

fn blueprint_to_editable(
    state: &AppState,
    bp: &Blueprint,
    kind: &str,
) -> EditableSchemaDocDto {
    let rel_path = if kind == "block" {
        format!("blocks/{}.yaml", bp.handle)
    } else if bp.namespace.is_empty() {
        format!("blueprints/{}.yaml", bp.handle)
    } else {
        format!("blueprints/{}/{}.yaml", bp.namespace, bp.handle)
    };
    let etag = read_file_etag(state, &rel_path);
    let sections = bp
        .sections
        .iter()
        .map(|(sec_key, sec)| EditableSectionDto {
            key: sec_key.clone(),
            display: sec.display.clone(),
            placement: match sec.placement {
                SectionPlacement::Main => "main".to_owned(),
                SectionPlacement::Sidebar => "sidebar".to_owned(),
            },
            fields: sec.fields.clone(),
        })
        .collect();

    EditableSchemaDocDto {
        kind: kind.to_owned(),
        key: if kind == "block" {
            format!("blocks/{}", bp.handle)
        } else {
            bp.key()
        },
        handle: bp.handle.clone(),
        namespace: bp.namespace.clone(),
        title: bp.title.clone(),
        description: bp.description.clone(),
        icon: bp.icon.clone(),
        color: bp.color.clone(),
        sections,
        source_path: rel_path,
        etag,
    }
}

fn fieldset_to_editable(state: &AppState, fs: &Fieldset) -> EditableSchemaDocDto {
    let rel_path = format!("fieldsets/{}.yaml", fs.handle);
    let etag = read_file_etag(state, &rel_path);
    EditableSchemaDocDto {
        kind: "fieldset".to_owned(),
        key: format!("fieldsets/{}", fs.handle),
        handle: fs.handle.clone(),
        namespace: "fieldsets".to_owned(),
        title: fs.title.clone(),
        description: fs.description.clone(),
        icon: fs.icon.clone(),
        color: None,
        sections: vec![EditableSectionDto {
            key: "fields".to_owned(),
            display: "Fields".to_owned(),
            placement: "main".to_owned(),
            fields: fs.fields.clone(),
        }],
        source_path: rel_path,
        etag,
    }
}

fn unique_placeholder_section_key(seen_keys: &mut HashSet<String>, idx: usize) -> String {
    let mut suffix = 0usize;
    loop {
        let candidate = if suffix == 0 {
            format!("section_placeholder_{idx}")
        } else {
            format!("section_placeholder_{idx}_{suffix}")
        };
        if seen_keys.insert(candidate.clone()) {
            return candidate;
        }
        suffix += 1;
    }
}

fn push_unique_field_errors(dst: &mut Vec<FieldError>, incoming: Vec<FieldError>) {
    for err in incoming {
        let exists = dst
            .iter()
            .any(|e| e.field_path == err.field_path && e.message == err.message);
        if !exists {
            dst.push(err);
        }
    }
}

fn build_blueprint_from_payload(
    parsed_key: &ParsedSchemaKey,
    payload: &UpdateSchemaPayload,
) -> (Blueprint, Vec<FieldError>) {
    let mut errors = Vec::new();
    let raw_title = payload.title.trim();
    let effective_title = if raw_title.is_empty()
        || raw_title.chars().count() > 200
        || raw_title.chars().any(char::is_control)
    {
        errors.push(FieldError::new(
            "title",
            "Title is required (1–200 printable characters).",
        ));
        "Untitled".to_owned()
    } else {
        raw_title.to_owned()
    };

    if payload.sections.is_empty() {
        errors.push(FieldError::new(
            "sections",
            "At least one section is required.",
        ));
    }

    let mut sections: IndexMap<String, BlueprintSection> = IndexMap::new();
    let mut seen_keys = HashSet::new();
    for (idx, sec) in payload.sections.iter().enumerate() {
        let sec_key = sec.key.trim();
        let effective_key = if !is_valid_snake_segment(sec_key) {
            errors.push(FieldError::new(
                format!("sections.{idx}.key"),
                format!("Section key '{sec_key}' must match ^[a-z0-9_]+$."),
            ));
            unique_placeholder_section_key(&mut seen_keys, idx)
        } else if !seen_keys.insert(sec_key.to_owned()) {
            errors.push(FieldError::new(
                format!("sections.{idx}.key"),
                format!("Duplicate section key '{sec_key}'."),
            ));
            unique_placeholder_section_key(&mut seen_keys, idx)
        } else {
            sec_key.to_owned()
        };
        let sec_display = sec.display.trim();
        if sec_display.is_empty() {
            errors.push(FieldError::new(
                format!("sections.{idx}.display"),
                "Section label cannot be empty.",
            ));
        }
        let placement = match sec.placement.trim().to_ascii_lowercase().as_str() {
            "sidebar" => SectionPlacement::Sidebar,
            _ => SectionPlacement::Main,
        };
        sections.insert(
            effective_key.clone(),
            BlueprintSection {
                display: if sec_display.is_empty() {
                    effective_key
                } else {
                    sec_display.to_owned()
                },
                placement,
                fields: sec.fields.clone(),
            },
        );
    }

    let bp = Blueprint {
        handle: parsed_key.handle().to_owned(),
        namespace: parsed_key.namespace().to_owned(),
        title: effective_title,
        description: payload
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        icon: payload
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        color: payload
            .color
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        sections,
    };

    (bp, errors)
}

fn build_fieldset_from_payload(
    handle: &str,
    payload: &UpdateSchemaPayload,
) -> (Fieldset, Vec<FieldError>) {
    let mut errors = Vec::new();
    let raw_title = payload.title.trim();
    let effective_title = if raw_title.is_empty()
        || raw_title.chars().count() > 200
        || raw_title.chars().any(char::is_control)
    {
        errors.push(FieldError::new(
            "title",
            "Title is required (1–200 printable characters).",
        ));
        "Untitled".to_owned()
    } else {
        raw_title.to_owned()
    };
    let fields: Vec<BlueprintFieldEntry> = payload
        .sections
        .iter()
        .flat_map(|s| s.fields.iter().cloned())
        .collect();
    let fs = Fieldset {
        handle: handle.to_owned(),
        title: effective_title,
        description: payload
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        icon: payload
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        fields,
    };
    (fs, errors)
}

fn map_blueprint_error_to_field_errors(err: &BlueprintError) -> Vec<FieldError> {
    match err {
        BlueprintError::InvalidHandle { kind, value } => vec![FieldError::new(
            (*kind).to_owned(),
            format!("Invalid {kind} handle '{value}' (must match ^[a-z0-9_]+$)."),
        )],
        BlueprintError::InvalidPrefix { value } => vec![FieldError::new(
            "sections",
            format!("Invalid import prefix '{value}' (must match ^[a-z0-9_]+$)."),
        )],
        BlueprintError::InvalidWidth { handle, width } => vec![FieldError::new(
            format!("fields.{handle}.width"),
            format!("Width {width} on '{handle}' must be one of 25, 33, 50, 66, 75, 100."),
        )],
        BlueprintError::InvalidRegex {
            handle, message, ..
        } => vec![FieldError::new(
            format!("fields.{handle}.validate"),
            format!("Invalid regex on '{handle}': {message}"),
        )],
        BlueprintError::MissingFieldset { handle, .. } => vec![FieldError::new(
            "sections",
            format!("Referenced fieldset '{handle}' does not exist."),
        )],
        BlueprintError::MissingBlock { handle, .. } => vec![FieldError::new(
            "sections",
            format!("Referenced block '{handle}' does not exist."),
        )],
        BlueprintError::DuplicateFieldHandle { handle, .. } => vec![FieldError::new(
            format!("fields.{handle}"),
            err.to_string(),
        )],
        BlueprintError::ReservedBlockFieldHandle { handle, .. } => vec![FieldError::new(
            format!("fields.{handle}"),
            err.to_string(),
        )],
        BlueprintError::InvalidFieldConfig { handle, message } => vec![FieldError::new(
            format!("fields.{handle}.config"),
            message.clone(),
        )],
        BlueprintError::Io { .. } => vec![FieldError::new(
            "schema",
            "Unable to access schema file on disk.",
        )],
        BlueprintError::SafePath(_) => vec![FieldError::new("path", "Unsafe or invalid schema path.")],
        BlueprintError::FileTooLarge { size, limit, .. } => vec![FieldError::new(
            "schema",
            format!("Schema YAML size ({size} bytes) exceeds maximum allowed ({limit} bytes)."),
        )],
        BlueprintError::YamlParse { .. } => vec![FieldError::new(
            "schema",
            "Failed to parse schema YAML.",
        )],
        _ => vec![FieldError::new("schema", err.to_string())],
    }
}

fn count_fieldset_usage(graph: &ContentGraph, fieldset_handle: &str) -> usize {
    fn entries_use_fieldset(entries: &[BlueprintFieldEntry], target: &str) -> bool {
        entries.iter().any(|entry| match entry {
            BlueprintFieldEntry::Import { import, .. } => import == target,
            BlueprintFieldEntry::Inline(_) | BlueprintFieldEntry::Presentation(_) => false,
        })
    }

    let bp_hits = graph
        .blueprints
        .values()
        .filter(|bp| {
            bp.sections
                .values()
                .any(|s| entries_use_fieldset(&s.fields, fieldset_handle))
        })
        .count();
    let blk_hits = graph
        .blocks
        .values()
        .filter(|blk| {
            blk.sections
                .values()
                .any(|s| entries_use_fieldset(&s.fields, fieldset_handle))
        })
        .count();
    let fs_hits = graph
        .fieldsets
        .values()
        .filter(|fs| fs.handle != fieldset_handle && entries_use_fieldset(&fs.fields, fieldset_handle))
        .count();

    bp_hits + blk_hits + fs_hits
}

fn count_block_usage(graph: &ContentGraph, block_handle: &str) -> usize {
    fn field_uses_block(field: &FieldDefinition, target: &str) -> bool {
        let key = match field.field_type {
            FieldType::Replicator => "blocks",
            FieldType::Aesop => "sets",
            _ => return false,
        };
        field
            .config
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|v| v.as_str() == Some(target)))
    }

    let bp_hits = graph
        .blueprints
        .values()
        .filter(|bp| {
            bp.resolve_fields(&graph.fieldsets, &graph.blocks)
                .map(|fields| fields.iter().any(|rf| field_uses_block(&rf.field, block_handle)))
                .unwrap_or(false)
        })
        .count();
    let blk_hits = graph
        .blocks
        .values()
        .filter(|blk| {
            blk.handle != block_handle
                && blk
                    .resolve_fields(&graph.fieldsets, &graph.blocks)
                    .map(|fields| fields.iter().any(|rf| field_uses_block(&rf.field, block_handle)))
                    .unwrap_or(false)
        })
        .count();

    bp_hits + blk_hits
}

fn group_label_for_namespace(graph: &ContentGraph, namespace: &str) -> (String, String) {
    if let Some(col_handle) = namespace.strip_prefix("collections/") {
        let title = graph
            .collections
            .get(col_handle)
            .map_or_else(|| col_handle.to_owned(), |c| c.title.clone());
        return ("collection".to_owned(), format!("Collection · {title}"));
    }
    if let Some(tax_handle) = namespace.strip_prefix("taxonomies/") {
        let title = graph
            .taxonomies
            .get(tax_handle)
            .map_or_else(|| tax_handle.to_owned(), |t| t.title.clone());
        return ("taxonomy".to_owned(), format!("Taxonomy · {title}"));
    }
    if namespace == "globals" {
        return ("global".to_owned(), "Global".to_owned());
    }
    ("other".to_owned(), "Custom".to_owned())
}

fn entry_count_for_blueprint(graph: &ContentGraph, bp: &Blueprint) -> usize {
    let key = bp.key();
    if let Some(col_handle) = bp.namespace.strip_prefix("collections/") {
        return graph
            .entries_by_collection
            .get(col_handle)
            .map(|ids| {
                ids.iter()
                    .filter(|id| {
                        graph.entries_by_id.get(*id).is_some_and(|e| {
                            e.blueprint == key || e.blueprint == bp.handle
                        })
                    })
                    .count()
            })
            .unwrap_or(0);
    }
    if let Some(tax_handle) = bp.namespace.strip_prefix("taxonomies/") {
        return graph
            .terms_by_id
            .values()
            .filter(|t| t.taxonomy == tax_handle)
            .count();
    }
    if bp.namespace == "globals" {
        return graph
            .globals
            .values()
            .filter(|g| g.handle == bp.handle || g.blueprint == key)
            .count();
    }
    0
}

fn build_namespace_options(graph: &ContentGraph) -> Vec<BlueprintNamespaceOptionDto> {
    let mut opts = Vec::new();
    let mut cols: Vec<_> = graph.collections.values().collect();
    cols.sort_by(|a, b| a.title.cmp(&b.title));
    for col in cols {
        opts.push(BlueprintNamespaceOptionDto {
            value: format!("collections/{}", col.handle),
            label: format!("Collection · {}", col.title),
            category: "collection".to_owned(),
        });
    }

    let mut taxes: Vec<_> = graph.taxonomies.values().collect();
    taxes.sort_by(|a, b| a.title.cmp(&b.title));
    for tax in taxes {
        opts.push(BlueprintNamespaceOptionDto {
            value: format!("taxonomies/{}", tax.handle),
            label: format!("Taxonomy · {}", tax.title),
            category: "taxonomy".to_owned(),
        });
    }

    opts.push(BlueprintNamespaceOptionDto {
        value: "globals".to_owned(),
        label: "Globals".to_owned(),
        category: "global".to_owned(),
    });
    opts
}

struct BuilderCatalogs {
    fieldsets: Vec<SchemaCatalogOptionDto>,
    blocks: Vec<SchemaCatalogOptionDto>,
    collections: Vec<SchemaCatalogOptionDto>,
    taxonomies: Vec<SchemaCatalogOptionDto>,
    disks: Vec<String>,
}

fn build_builder_catalogs(state: &AppState, graph: &ContentGraph) -> BuilderCatalogs {
    let mut fieldsets: Vec<SchemaCatalogOptionDto> = graph
        .fieldsets
        .values()
        .map(|fs| SchemaCatalogOptionDto {
            handle: fs.handle.clone(),
            title: fs.title.clone(),
            description: fs.description.clone(),
            icon: fs.icon.clone(),
            field_count: fs.fields.len(),
        })
        .collect();
    fieldsets.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let mut blocks: Vec<SchemaCatalogOptionDto> = graph
        .blocks
        .values()
        .map(|blk| {
            let field_count = blk
                .sections
                .values()
                .map(|s| s.fields.len())
                .sum();
            SchemaCatalogOptionDto {
                handle: blk.handle.clone(),
                title: blk.title.clone(),
                description: blk.description.clone(),
                icon: blk.icon.clone(),
                field_count,
            }
        })
        .collect();
    blocks.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let mut collections: Vec<SchemaCatalogOptionDto> = graph
        .collections
        .values()
        .map(|c| SchemaCatalogOptionDto {
            handle: c.handle.clone(),
            title: c.title.clone(),
            description: None,
            icon: None,
            field_count: graph
                .entries_by_collection
                .get(&c.handle)
                .map_or(0, Vec::len),
        })
        .collect();
    collections.sort_by(|a, b| a.title.cmp(&b.title));

    let mut taxonomies: Vec<SchemaCatalogOptionDto> = graph
        .taxonomies
        .values()
        .map(|t| SchemaCatalogOptionDto {
            handle: t.handle.clone(),
            title: t.title.clone(),
            description: None,
            icon: None,
            field_count: graph
                .terms_by_id
                .values()
                .filter(|term| term.taxonomy == t.handle)
                .count(),
        })
        .collect();
    taxonomies.sort_by(|a, b| a.title.cmp(&b.title));

    let config = state.content_store.config();
    let mut disks: Vec<String> = config.storage.disks.keys().cloned().collect();
    disks.sort();

    BuilderCatalogs {
        fieldsets,
        blocks,
        collections,
        taxonomies,
        disks,
    }
}

/// Builds and validates a Fieldset/Block/Blueprint AST + YAML round-trip + resolved imports +
/// cross-schema dependent resolution without compiling Draft 2020-12 JSON Schema (shared by
/// `ValidatedBlueprintUpdate` and `POST /cp/blueprints/preview`).
fn validate_schema_ast(
    graph: &ContentGraph,
    parsed_key: &ParsedSchemaKey,
    payload: &UpdateSchemaPayload,
) -> Result<(ValidatedSchemaAst, String), (String, Vec<FieldError>)> {
    match parsed_key {
        ParsedSchemaKey::Fieldset { handle } => {
            let (fs, mut errors) = build_fieldset_from_payload(handle, payload);
            let had_meta_errors = !errors.is_empty();
            let yaml = match serialize_fieldset_yaml(&fs) {
                Ok(y) => y,
                Err(msg) => {
                    push_unique_field_errors(&mut errors, vec![FieldError::new("schema", msg)]);
                    return Err((String::new(), errors));
                }
            };
            if let Err(err) = Fieldset::from_yaml_str(&yaml) {
                push_unique_field_errors(&mut errors, map_blueprint_error_to_field_errors(&err));
            }
            let mut candidate_fieldsets = graph.fieldsets.clone();
            candidate_fieldsets.insert(fs.handle.clone(), Arc::new(fs.clone()));
            let probe = Blueprint {
                handle: fs.handle.clone(),
                namespace: "fieldsets".to_owned(),
                title: fs.title.clone(),
                description: fs.description.clone(),
                icon: fs.icon.clone(),
                color: None,
                sections: IndexMap::from([(
                    "main".to_owned(),
                    BlueprintSection {
                        display: fs.title.clone(),
                        placement: SectionPlacement::Main,
                        fields: vec![BlueprintFieldEntry::Import {
                            import: fs.handle.clone(),
                            prefix: None,
                        }],
                    },
                )]),
            };
            if let Err(err) = probe.resolve_fields(&candidate_fieldsets, &graph.blocks) {
                push_unique_field_errors(&mut errors, map_blueprint_error_to_field_errors(&err));
            }
            // Mirror `ContentStore::save_fieldset` cross-schema checks so fieldset->blueprint
            // handle collisions and cycle errors are caught in preview & Precognition before PUT.
            let mut block_keys: Vec<&String> = graph.blocks.keys().collect();
            block_keys.sort();
            for key in block_keys {
                if let Some(blk) = graph.blocks.get(key)
                    && let Err(err) = blk.resolve_fields(&candidate_fieldsets, &graph.blocks)
                {
                    push_unique_field_errors(
                        &mut errors,
                        map_blueprint_error_to_field_errors(&err),
                    );
                }
            }
            let mut bp_keys: Vec<&String> = graph.blueprints.keys().collect();
            bp_keys.sort();
            for key in bp_keys {
                if let Some(bp) = graph.blueprints.get(key)
                    && let Err(err) = bp.resolve_fields(&candidate_fieldsets, &graph.blocks)
                {
                    push_unique_field_errors(
                        &mut errors,
                        map_blueprint_error_to_field_errors(&err),
                    );
                }
            }
            if !errors.is_empty() {
                return Err((if had_meta_errors { String::new() } else { yaml }, errors));
            }
            Ok((ValidatedSchemaAst::Fieldset(fs), yaml))
        }
        ParsedSchemaKey::Block { .. } | ParsedSchemaKey::Blueprint { .. } => {
            let (bp, mut errors) = build_blueprint_from_payload(parsed_key, payload);
            let had_meta_errors = !errors.is_empty();
            let yaml = match serialize_blueprint_yaml(&bp) {
                Ok(y) => y,
                Err(msg) => {
                    push_unique_field_errors(&mut errors, vec![FieldError::new("schema", msg)]);
                    return Err((String::new(), errors));
                }
            };
            if let Err(err) = Blueprint::from_yaml_str(&yaml) {
                push_unique_field_errors(&mut errors, map_blueprint_error_to_field_errors(&err));
            }
            let is_block = matches!(parsed_key, ParsedSchemaKey::Block { .. });
            let mut candidate_blocks = graph.blocks.clone();
            if is_block {
                candidate_blocks.insert(bp.handle.clone(), Arc::new(bp.clone()));
            }
            if let Err(err) = bp.resolve_fields(&graph.fieldsets, &candidate_blocks) {
                push_unique_field_errors(&mut errors, map_blueprint_error_to_field_errors(&err));
            }
            // Mirror `ContentStore::save_blueprint` cross-schema checks for blocks so mutual
            // block cycles and dependent collisions are caught in preview & Precognition.
            if is_block {
                let mut block_keys: Vec<&String> = candidate_blocks.keys().collect();
                block_keys.sort();
                for key in block_keys {
                    if key == &bp.handle {
                        continue;
                    }
                    if let Some(blk) = candidate_blocks.get(key)
                        && let Err(err) = blk.resolve_fields(&graph.fieldsets, &candidate_blocks)
                    {
                        push_unique_field_errors(
                            &mut errors,
                            map_blueprint_error_to_field_errors(&err),
                        );
                    }
                }
                let mut bp_keys: Vec<&String> = graph.blueprints.keys().collect();
                bp_keys.sort();
                for key in bp_keys {
                    if let Some(existing_bp) = graph.blueprints.get(key)
                        && let Err(err) =
                            existing_bp.resolve_fields(&graph.fieldsets, &candidate_blocks)
                    {
                        push_unique_field_errors(
                            &mut errors,
                            map_blueprint_error_to_field_errors(&err),
                        );
                    }
                }
            }
            if !errors.is_empty() {
                return Err((if had_meta_errors { String::new() } else { yaml }, errors));
            }
            Ok((ValidatedSchemaAst::Blueprint(bp), yaml))
        }
    }
}

fn validate_and_render_preview(
    state: &AppState,
    graph: &ContentGraph,
    parsed_key: &ParsedSchemaKey,
    payload: &UpdateSchemaPayload,
) -> (bool, String, Value, Vec<FieldError>) {
    match validate_schema_ast(graph, parsed_key, payload) {
        Err((yaml, errors)) => (false, yaml, json!({}), errors),
        Ok((ValidatedSchemaAst::Fieldset(fs), yaml)) => {
            let schema = compile_fieldset_json_schema(state, graph, &fs);
            (true, yaml, schema, Vec::new())
        }
        Ok((ValidatedSchemaAst::Blueprint(bp), yaml)) => {
            let mut candidate_blocks = graph.blocks.clone();
            if matches!(parsed_key, ParsedSchemaKey::Block { .. }) {
                candidate_blocks.insert(bp.handle.clone(), Arc::new(bp.clone()));
            }
            let hints = build_graph_hints(state, graph);
            let schema = compile_blueprint_to_json_schema(
                &bp,
                &graph.fieldsets,
                &candidate_blocks,
                &hints,
            )
            .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
            (true, yaml, schema, Vec::new())
        }
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/blueprints` — Blueprints, Fieldsets & Global Blocks index (`frame:5xi7t3ggne`).
pub async fn index(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let params = parse_query_map(&request);
    let q = params.get("q").map(|s| s.trim().to_owned()).unwrap_or_default();
    let q_lower = q.to_ascii_lowercase();
    let kind_filter = params
        .get("kind")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_owned());

    let mut blueprints: Vec<BlueprintListRowDto> = graph
        .blueprints
        .values()
        .filter(|bp| bp.namespace != "forms")
        .map(|bp| {
            let (category, group_label) = group_label_for_namespace(&graph, &bp.namespace);
            let resolved_count = bp
                .resolve_fields(&graph.fieldsets, &graph.blocks)
                .map(|f| f.len())
                .unwrap_or_else(|_| bp.sections.values().map(|s| s.fields.len()).sum());
            let import_count: usize = bp
                .sections
                .values()
                .flat_map(|s| s.fields.iter())
                .filter(|entry| matches!(entry, BlueprintFieldEntry::Import { .. }))
                .count();
            let key = bp.key();
            let source_path = if bp.namespace.is_empty() {
                format!("blueprints/{}.yaml", bp.handle)
            } else {
                format!("blueprints/{}/{}.yaml", bp.namespace, bp.handle)
            };
            BlueprintListRowDto {
                edit_url: format!("{cp_prefix}/blueprints/{key}"),
                entry_count: entry_count_for_blueprint(&graph, bp),
                key,
                handle: bp.handle.clone(),
                namespace: bp.namespace.clone(),
                category,
                group_label,
                title: bp.title.clone(),
                description: bp.description.clone(),
                icon: bp.icon.clone(),
                color: bp.color.clone(),
                field_count: resolved_count,
                section_count: bp.sections.len(),
                import_count,
                source_path,
            }
        })
        .collect();
    blueprints.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.title.cmp(&b.title))
            .then_with(|| a.key.cmp(&b.key))
    });

    let mut fieldsets: Vec<ReusableSchemaRowDto> = graph
        .fieldsets
        .values()
        .map(|fs| ReusableSchemaRowDto {
            key: format!("fieldsets/{}", fs.handle),
            kind: "fieldset".to_owned(),
            handle: fs.handle.clone(),
            title: fs.title.clone(),
            description: fs.description.clone(),
            icon: fs.icon.clone(),
            color: None,
            field_count: fs.fields.len(),
            used_by_count: count_fieldset_usage(&graph, &fs.handle),
            source_path: format!("fieldsets/{}.yaml", fs.handle),
            edit_url: format!("{cp_prefix}/blueprints/fieldsets/{}", fs.handle),
        })
        .collect();
    fieldsets.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let mut blocks: Vec<ReusableSchemaRowDto> = graph
        .blocks
        .values()
        .map(|blk| {
            let field_count = blk
                .resolve_fields(&graph.fieldsets, &graph.blocks)
                .map(|f| f.len())
                .unwrap_or_else(|_| blk.sections.values().map(|s| s.fields.len()).sum());
            ReusableSchemaRowDto {
                key: format!("blocks/{}", blk.handle),
                kind: "block".to_owned(),
                handle: blk.handle.clone(),
                title: blk.title.clone(),
                description: blk.description.clone(),
                icon: blk.icon.clone(),
                color: blk.color.clone(),
                field_count,
                used_by_count: count_block_usage(&graph, &blk.handle),
                source_path: format!("blocks/{}.yaml", blk.handle),
                edit_url: format!("{cp_prefix}/blueprints/blocks/{}", blk.handle),
            }
        })
        .collect();
    blocks.sort_by(|a, b| a.title.cmp(&b.title).then_with(|| a.handle.cmp(&b.handle)));

    let total_counts = json!({
        "blueprints": blueprints.len(),
        "fieldsets": fieldsets.len(),
        "blocks": blocks.len(),
        "total": blueprints.len() + fieldsets.len() + blocks.len(),
    });

    if !q_lower.is_empty() {
        blueprints.retain(|b| {
            b.title.to_ascii_lowercase().contains(&q_lower)
                || b.handle.to_ascii_lowercase().contains(&q_lower)
                || b.namespace.to_ascii_lowercase().contains(&q_lower)
                || b.group_label.to_ascii_lowercase().contains(&q_lower)
        });
        fieldsets.retain(|f| {
            f.title.to_ascii_lowercase().contains(&q_lower)
                || f.handle.to_ascii_lowercase().contains(&q_lower)
        });
        blocks.retain(|b| {
            b.title.to_ascii_lowercase().contains(&q_lower)
                || b.handle.to_ascii_lowercase().contains(&q_lower)
        });
    }

    let namespaces = build_namespace_options(&graph);
    let create_url = format!("{cp_prefix}/blueprints");
    let filters = json!({
        "q": q,
        "kind": kind_filter,
    });

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "blueprints": blueprints,
                "fieldsets": fieldsets,
                "blocks": blocks,
                "namespaces": namespaces,
                "filters": filters,
                "counts": total_counts,
                "createUrl": create_url,
            }),
        ));
    }

    Ok(render_cp(
        "Blueprints/Index",
        props! {
            blueprints,
            fieldsets,
            blocks,
            namespaces,
            filters,
            counts => total_counts,
            createUrl => create_url,
        },
    )
    .into_response())
}

/// `POST /cp/blueprints` — Create a new Blueprint, Fieldset, or Global Block.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedBlueprintCreate,
) -> laravel::Result<Response> {
    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let ValidatedBlueprintCreate {
        parsed_key,
        title,
        payload,
        request,
    } = validated;
    let title = title.as_str();

    let save_res = match &parsed_key {
        ParsedSchemaKey::Fieldset { handle } => {
            let fs = Fieldset {
                handle: handle.clone(),
                title: title.to_owned(),
                description: payload
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                icon: payload
                    .icon
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                fields: Vec::new(),
            };
            state
                .content_store
                .save_fieldset(fs, None)
                .await
                .map(|_| ())
        }
        ParsedSchemaKey::Block { .. } | ParsedSchemaKey::Blueprint { .. } => {
            let default_fields = if matches!(parsed_key, ParsedSchemaKey::Blueprint { .. })
                && parsed_key.namespace().starts_with("collections/")
            {
                vec![BlueprintFieldEntry::Inline(FieldDefinition {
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
                })]
            } else {
                Vec::new()
            };

            let mut sections = IndexMap::new();
            sections.insert(
                "main".to_owned(),
                BlueprintSection {
                    display: "Content".to_owned(),
                    placement: SectionPlacement::Main,
                    fields: default_fields,
                },
            );
            let bp = Blueprint {
                handle: parsed_key.handle().to_owned(),
                namespace: parsed_key.namespace().to_owned(),
                title: title.to_owned(),
                description: payload
                    .description
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                icon: payload
                    .icon
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                color: payload
                    .color
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
                sections,
            };
            state
                .content_store
                .save_blueprint(bp, None)
                .await
                .map(|_| ())
        }
    };

    if let Err(err) = save_res {
        let field_errs = match err {
            StoreError::Blueprint(ref bp_err) => map_blueprint_error_to_field_errors(bp_err),
            StoreError::SafePath(_) => {
                vec![FieldError::new("path", "Unsafe or invalid schema path.")]
            }
            StoreError::InvalidInput { message } => vec![FieldError::new("schema", message)],
            other => return Err(other.into()),
        };
        if wants_json_api(&request) {
            let map: HashMap<String, String> = field_errs
                .iter()
                .map(|e| (e.field_path.clone(), e.message.clone()))
                .collect();
            return Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "error": "validation_failed",
                    "message": field_errs[0].message,
                    "errors": map,
                }),
            ));
        }
        return Err(to_invalid_input(&field_errs, None).into());
    }

    let canonical_key = parsed_key.canonical_key();
    let edit_url = format!("{cp_prefix}/blueprints/{canonical_key}");
    let rel_path = parsed_key.rel_path();

    record_cp_audit(
        &user,
        "cp.blueprints.create",
        Some(rel_path),
        Some(format!("Created {} '{canonical_key}'", parsed_key.kind())),
        None,
        None,
    )
    .await;

    let msg = format!("Created \"{title}\".");
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "key": canonical_key,
                "editUrl": edit_url,
                "message": msg,
            }),
        ));
    }

    inertia.flash("success", msg);
    Ok(Redirect::to(edit_url).into_response())
}

/// `POST /cp/blueprints/preview` — Validates a candidate schema AST and returns live deterministic YAML
/// + compiled Draft 2020-12 JSON Schema without mutating disk or `ContentStore`.
pub async fn preview(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let payload: UpdateSchemaPayload = read_json_payload(&mut request).await?;
    let kind = payload.kind.as_deref().unwrap_or("blueprint");
    let handle = payload.handle.as_deref().unwrap_or("preview").trim();
    let namespace = payload.namespace.as_deref().unwrap_or("").trim();

    let raw_key = match kind {
        "fieldset" => format!("fieldsets/{handle}"),
        "block" => format!("blocks/{handle}"),
        _ if namespace.is_empty() => handle.to_owned(),
        _ => format!("{namespace}/{handle}"),
    };

    let parsed_key = match parse_schema_key(&raw_key) {
        Ok(k) => k,
        Err(msg) => {
            return Ok(json_no_store(
                StatusCode::OK,
                json!({
                    "valid": false,
                    "yaml": "",
                    "jsonSchema": {},
                    "errors": [{ "path": "handle", "message": msg }],
                }),
            ));
        }
    };

    let graph = state.content_store.load();
    let (valid, yaml, json_schema, errors) =
        validate_and_render_preview(&state, &graph, &parsed_key, &payload);
    let err_json: Vec<Value> = errors
        .into_iter()
        .map(|e| json!({ "path": e.field_path, "message": e.message }))
        .collect();

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "valid": valid,
            "yaml": yaml,
            "jsonSchema": json_schema,
            "errors": err_json,
        }),
    ))
}

/// `GET /cp/blueprints/{*key}` — Visual Blueprint / Fieldset / Block Builder (`frame:sjkdrretbj`, `frame:ur53ra5f86`).
pub async fn edit(
    Params(raw_key): Params<String>,
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let parsed_key = match parse_schema_key(&raw_key) {
        Ok(k) => k,
        Err(msg) => {
            return Ok(not_found_response(&request, &msg));
        }
    };

    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let (schema_doc, yaml_preview, json_schema, used_by_count) = match &parsed_key {
        ParsedSchemaKey::Fieldset { handle } => {
            let Some(fs) = graph.fieldsets.get(handle) else {
                return Ok(not_found_response(
                    &request,
                    &format!("Fieldset '{handle}' not found."),
                ));
            };
            let doc = fieldset_to_editable(&state, fs);
            let yaml = serialize_fieldset_yaml(fs).unwrap_or_default();
            let schema = compile_fieldset_json_schema(&state, &graph, fs);
            let usage = count_fieldset_usage(&graph, handle);
            (doc, yaml, schema, usage)
        }
        ParsedSchemaKey::Block { handle } => {
            let Some(blk) = graph.blocks.get(handle) else {
                return Ok(not_found_response(
                    &request,
                    &format!("Block '{handle}' not found."),
                ));
            };
            let doc = blueprint_to_editable(&state, blk, "block");
            let yaml = serialize_blueprint_yaml(blk).unwrap_or_default();
            let hints = build_graph_hints(&state, &graph);
            let schema =
                compile_blueprint_to_json_schema(blk, &graph.fieldsets, &graph.blocks, &hints)
                    .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
            let usage = count_block_usage(&graph, handle);
            (doc, yaml, schema, usage)
        }
        ParsedSchemaKey::Blueprint { .. } => {
            let key = parsed_key.canonical_key();
            let Some(bp) = graph.blueprints.get(&key) else {
                return Ok(not_found_response(
                    &request,
                    &format!("Blueprint '{key}' not found."),
                ));
            };
            let doc = blueprint_to_editable(&state, bp, "blueprint");
            let yaml = serialize_blueprint_yaml(bp).unwrap_or_default();
            let hints = build_graph_hints(&state, &graph);
            let schema =
                compile_blueprint_to_json_schema(bp, &graph.fieldsets, &graph.blocks, &hints)
                    .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
            let usage = entry_count_for_blueprint(&graph, bp);
            (doc, yaml, schema, usage)
        }
    };

    let BuilderCatalogs {
        fieldsets: fieldsets_catalog,
        blocks: blocks_catalog,
        collections: collections_catalog,
        taxonomies: taxonomies_catalog,
        disks,
    } = build_builder_catalogs(&state, &graph);
    let field_types = field_type_catalog();
    let canonical_key = parsed_key.canonical_key();
    let save_url = format!("{cp_prefix}/blueprints/{canonical_key}");
    let preview_url = format!("{cp_prefix}/blueprints/preview");
    let index_url = format!("{cp_prefix}/blueprints");
    let color_presets = color_presets_from_config(&state);

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "schema": schema_doc,
                "yamlPreview": yaml_preview,
                "jsonSchema": json_schema,
                "usedByCount": used_by_count,
                "fieldTypes": field_types,
                "fieldsets": fieldsets_catalog,
                "blocks": blocks_catalog,
                "collections": collections_catalog,
                "taxonomies": taxonomies_catalog,
                "disks": disks,
                "colorPresets": color_presets,
                "saveUrl": save_url,
                "previewUrl": preview_url,
                "indexUrl": index_url,
            }),
        ));
    }

    Ok(render_cp(
        "Blueprints/Edit",
        props! {
            schema => schema_doc,
            yamlPreview => yaml_preview,
            jsonSchema => json_schema,
            usedByCount => used_by_count,
            fieldTypes => field_types,
            fieldsets => fieldsets_catalog,
            blocks => blocks_catalog,
            collections => collections_catalog,
            taxonomies => taxonomies_catalog,
            disks,
            colorPresets => color_presets,
            saveUrl => save_url,
            previewUrl => preview_url,
            indexUrl => index_url,
        },
    )
    .into_response())
}

/// `PUT /cp/blueprints/{*key}` — Validate full Blueprint/Fieldset/Block AST + reserved handles + SafePath,
/// atomically write deterministic YAML via `serde-saphyr`, and immediately reload `ContentStore`.
pub async fn update(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    validated: ValidatedBlueprintUpdate,
) -> laravel::Result<Response> {
    let ValidatedBlueprintUpdate {
        parsed_key,
        schema,
        expected_etag,
        request,
    } = validated;
    let expected_etag = expected_etag.as_deref();

    let Some(validated_schema) = schema else {
        return handle_validation_errors(
            &request,
            vec![FieldError::new("schema", "Invalid schema definition.")],
        );
    };

    let save_outcome: Result<(String, Value, String), StoreError> = match validated_schema {
        ValidatedSchemaAst::Fieldset(fs) => {
            match state.content_store.save_fieldset(fs, expected_etag).await {
                Ok(saved) => {
                    let updated_graph = state.content_store.load();
                    let yaml = serialize_fieldset_yaml(&saved).unwrap_or_default();
                    let json_schema = compile_fieldset_json_schema(&state, &updated_graph, &saved);
                    Ok((yaml, json_schema, saved.title.clone()))
                }
                Err(err) => Err(err),
            }
        }
        ValidatedSchemaAst::Blueprint(bp) => {
            match state.content_store.save_blueprint(bp, expected_etag).await {
                Ok(saved) => {
                    let updated_graph = state.content_store.load();
                    let yaml = serialize_blueprint_yaml(&saved).unwrap_or_default();
                    let hints = build_graph_hints(&state, &updated_graph);
                    let json_schema = compile_blueprint_to_json_schema(
                        &saved,
                        &updated_graph.fieldsets,
                        &updated_graph.blocks,
                        &hints,
                    )
                    .unwrap_or_else(|_| json!({ "type": "object", "properties": {} }));
                    Ok((yaml, json_schema, saved.title.clone()))
                }
                Err(err) => Err(err),
            }
        }
    };

    let (yaml, json_schema, saved_title) = match save_outcome {
        Ok(res) => res,
        Err(StoreError::EtagMismatch { .. }) => {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "error": "etag_mismatch",
                    "message": "This schema was modified on disk by another session. Reload to review the latest YAML before saving.",
                }),
            ));
        }
        Err(StoreError::Blueprint(bp_err)) => {
            let errors = map_blueprint_error_to_field_errors(&bp_err);
            return handle_validation_errors(&request, errors);
        }
        Err(StoreError::SafePath(_)) => {
            return handle_validation_errors(
                &request,
                vec![FieldError::new("path", "Unsafe or invalid schema path.")],
            );
        }
        Err(StoreError::InvalidInput { message }) => {
            return handle_validation_errors(&request, vec![FieldError::new("schema", message)]);
        }
        Err(err) => {
            return Err(io::Error::other(err.to_string()).into());
        }
    };

    let rel_path = parsed_key.rel_path();
    let new_etag = read_file_etag(&state, &rel_path);
    let canonical_key = parsed_key.canonical_key();

    record_cp_audit(
        &user,
        "cp.blueprints.update",
        Some(rel_path.clone()),
        Some(format!("Updated {} '{canonical_key}'", parsed_key.kind())),
        None,
        new_etag.clone(),
    )
    .await;

    let message = format!("Saved \"{saved_title}\".");
    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "key": canonical_key,
                "sourcePath": rel_path,
                "etag": new_etag,
                "yaml": yaml,
                "jsonSchema": json_schema,
                "message": message,
            }),
        ));
    }

    let config = state.content_store.config();
    let cp_prefix = config.brand.cp_prefix.trim_end_matches('/');
    inertia.flash("success", message);
    Ok(Redirect::to(format!("{cp_prefix}/blueprints/{canonical_key}")).into_response())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_schema_key_handles_valid_namespaces_and_blocks_traversal() {
        assert_eq!(
            parse_schema_key("collections/articles/article").unwrap(),
            ParsedSchemaKey::Blueprint {
                namespace: "collections/articles".to_owned(),
                handle: "article".to_owned(),
            }
        );
        assert_eq!(
            parse_schema_key("globals/site").unwrap(),
            ParsedSchemaKey::Blueprint {
                namespace: "globals".to_owned(),
                handle: "site".to_owned(),
            }
        );
        assert_eq!(
            parse_schema_key("blocks/callout").unwrap(),
            ParsedSchemaKey::Block {
                handle: "callout".to_owned(),
            }
        );
        assert_eq!(
            parse_schema_key("fieldsets/seo").unwrap(),
            ParsedSchemaKey::Fieldset {
                handle: "seo".to_owned(),
            }
        );

        assert!(parse_schema_key("../config/stoke").is_err());
        assert!(parse_schema_key("collections/../../etc/passwd").is_err());
        assert!(parse_schema_key("collections/articles/Bad-Handle").is_err());
        assert!(parse_schema_key("unknown/foo/bar").is_err());
    }
}
