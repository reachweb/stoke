//! Blueprint-guided form payload coercion, conditional visibility pruning, `datetime-local`
//! normalization, and visible `File` field tracking (including `Group` children).

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::NaiveDateTime;
use indexmap::IndexMap;
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use stoke_core::schema::{
    Blueprint, BlueprintFieldEntry, ConditionContext, FieldDefinition, FieldType, FieldValue,
    ResolvedField,
};
use stoke_core::store::ContentGraph;
use stoke_core::validation::{ValidationContext, validate_data};

use crate::http::handlers::forms::parser::{ParsedSubmissionBody, RawUploadedPart};

pub(crate) type CoercedFormResult = (
    IndexMap<String, FieldValue>,
    BTreeMap<String, Vec<String>>,
    BTreeMap<String, JsonValue>,
);

/// Describes a visible `FieldType::File` field (either top-level or inside a visible `Group`).
pub(crate) struct VisibleFileField {
    pub field: FieldDefinition,
    pub error_key: String,
    pub data_path: Vec<String>,
}

/// Normalizes Precognition `Precognition-Validate-Only` header keys (e.g. `address[street]` or
/// `topics[]`) into Blueprint dotted paths (`address.street`, `topics`).
pub(crate) fn normalize_validate_only_key(raw: &str) -> String {
    let trimmed = raw.trim().strip_suffix("[]").unwrap_or(raw.trim());
    if let Some((parent, rest)) = trimmed.split_once('[')
        && let Some(child) = rest.strip_suffix(']')
        && !parent.is_empty()
        && !child.is_empty()
    {
        return format!("{parent}.{child}");
    }
    trimmed.to_owned()
}

fn resolve_group_children(field: &FieldDefinition, graph: &ContentGraph) -> Vec<FieldDefinition> {
    let Some(raw) = field.config.get("fields") else {
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries {
        match entry {
            BlueprintFieldEntry::Inline(def) => out.push(def),
            BlueprintFieldEntry::Import { import, prefix } => {
                if let Some(fs) = graph.fieldsets.get(&import) {
                    for fs_entry in &fs.fields {
                        if let BlueprintFieldEntry::Inline(def) = fs_entry {
                            let mut cloned = def.clone();
                            if let Some(pref) = prefix.as_deref().filter(|p| !p.is_empty()) {
                                cloned.handle = format!("{pref}{}", cloned.handle);
                            }
                            out.push(cloned);
                        }
                    }
                }
            }
            BlueprintFieldEntry::Presentation(_) => {}
        }
    }
    out
}

pub(crate) fn form_has_any_file_field(graph: &ContentGraph, blueprint: &Blueprint) -> bool {
    !collect_all_file_field_handles(graph, blueprint).is_empty()
}

pub(crate) fn collect_all_file_field_handles(
    graph: &ContentGraph,
    blueprint: &Blueprint,
) -> HashSet<String> {
    let mut handles = HashSet::new();
    let resolved = blueprint
        .resolve_fields(&graph.fieldsets, &graph.blocks)
        .unwrap_or_default();
    fn visit(field: &FieldDefinition, prefix: Option<&str>, graph: &ContentGraph, out: &mut HashSet<String>) {
        let part_name = match prefix {
            Some(p) => format!("{p}[{}]", field.handle),
            None => field.handle.clone(),
        };
        if field.field_type == FieldType::File {
            out.insert(part_name);
        } else if field.field_type == FieldType::Group {
            for child in resolve_group_children(field, graph) {
                visit(&child, Some(&part_name), graph, out);
            }
        }
    }
    for ResolvedField { field, .. } in &resolved {
        visit(field, None, graph, &mut handles);
    }
    handles
}

/// Collects ONLY conditionally visible `FieldType::File` fields (top-level and inside visible
/// `Group`s), keyed by the HTML multipart field name (`attachment` or `group[attachment]`).
pub(crate) fn collect_visible_file_fields(
    graph: &ContentGraph,
    blueprint: &Blueprint,
    root_data: &IndexMap<String, FieldValue>,
) -> HashMap<String, VisibleFileField> {
    let mut out = HashMap::new();
    let resolved = blueprint
        .resolve_fields(&graph.fieldsets, &graph.blocks)
        .unwrap_or_default();

    for ResolvedField { field, .. } in &resolved {
        if !field.is_visible(root_data) {
            continue;
        }
        if field.field_type == FieldType::File {
            out.insert(
                field.handle.clone(),
                VisibleFileField {
                    field: field.clone(),
                    error_key: field.handle.clone(),
                    data_path: vec![field.handle.clone()],
                },
            );
        } else if field.field_type == FieldType::Group {
            let local_map = match root_data.get(&field.handle) {
                Some(FieldValue::Map(m)) => m,
                _ => root_data,
            };
            let child_ctx = ConditionContext {
                root: root_data,
                local: local_map,
            };
            for child in resolve_group_children(field, graph) {
                if !child.is_visible_in(&child_ctx) {
                    continue;
                }
                if child.field_type == FieldType::File {
                    let part_key = format!("{}[{}]", field.handle, child.handle);
                    let err_key = format!("{}.{}", field.handle, child.handle);
                    out.insert(
                        part_key,
                        VisibleFileField {
                            field: child.clone(),
                            error_key: err_key,
                            data_path: vec![field.handle.clone(), child.handle.clone()],
                        },
                    );
                }
            }
        }
    }
    out
}

pub(crate) fn insert_file_value_at_path(
    data: &mut IndexMap<String, FieldValue>,
    path: &[String],
    val: FieldValue,
) {
    match path {
        [single] => {
            data.insert(single.clone(), val);
        }
        [parent, child] => {
            let entry = data
                .entry(parent.clone())
                .or_insert_with(|| FieldValue::Map(IndexMap::new()));
            if let FieldValue::Map(map) = entry {
                map.insert(child.clone(), val);
            }
        }
        _ => {}
    }
}

pub(crate) fn coerce_and_validate_form_input(
    graph: &ContentGraph,
    blueprint: &Blueprint,
    parsed: &ParsedSubmissionBody,
    is_precognitive: bool,
) -> CoercedFormResult {
    let mut data: IndexMap<String, FieldValue> = IndexMap::new();
    let mut errors: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut old_map: BTreeMap<String, JsonValue> = BTreeMap::new();

    let resolved = blueprint
        .resolve_fields(&graph.fieldsets, &graph.blocks)
        .unwrap_or_default();

    for ResolvedField { field, .. } in &resolved {
        coerce_single_field(
            graph,
            field,
            &parsed.raw_fields,
            &parsed.nested_fields,
            &parsed.files,
            None,
            None,
            is_precognitive,
            &mut data,
            &mut errors,
            &mut old_map,
        );
    }

    // Prune conditionally hidden fields (and any nested child errors like `group.child`) before validation.
    let snapshot_root = data.clone();
    for ResolvedField { field, .. } in &resolved {
        if !field.is_visible(&snapshot_root) {
            data.shift_remove(&field.handle);
            let child_prefix = format!("{}.", field.handle);
            errors.retain(|k, _| k != &field.handle && !k.starts_with(&child_prefix));
        }
    }

    let ctx = ValidationContext {
        file: format!("content/forms/{}.yaml", blueprint.handle),
        site: "default".to_owned(),
        collection: None,
        entry_id: None,
        fieldsets: &graph.fieldsets,
        blocks: &graph.blocks,
        referential: None,
        strict: false,
        allow_unknown_fields: false,
        resolved_blueprints: Some(graph.resolved_blueprints_map()),
    };
    let diags = validate_data(blueprint, &data, &ctx);
    for diag in diags {
        if diag.severity != stoke_core::validation::DiagnosticSeverity::Error {
            continue;
        }
        let key = diag
            .field_path
            .as_deref()
            .unwrap_or("_form")
            .strip_prefix("data.")
            .unwrap_or(diag.field_path.as_deref().unwrap_or("_form"))
            .to_owned();
        errors.entry(key).or_default().push(diag.message);
    }

    (data, errors, old_map)
}

#[allow(clippy::too_many_arguments)]
fn coerce_single_field(
    graph: &ContentGraph,
    field: &FieldDefinition,
    raw_fields: &IndexMap<String, Vec<String>>,
    nested_fields: &HashMap<String, IndexMap<String, Vec<String>>>,
    files: &[RawUploadedPart],
    err_prefix: Option<&str>,
    part_prefix: Option<&str>,
    is_precognitive: bool,
    out_data: &mut IndexMap<String, FieldValue>,
    errors: &mut BTreeMap<String, Vec<String>>,
    old_map: &mut BTreeMap<String, JsonValue>,
) {
    let err_key = match err_prefix {
        Some(p) => format!("{p}.{}", field.handle),
        None => field.handle.clone(),
    };
    let file_part_name = match part_prefix {
        Some(p) => format!("{p}[{}]", field.handle),
        None => field.handle.clone(),
    };

    match field.field_type {
        FieldType::Group => {
            let empty_map = IndexMap::new();
            let child_raw = nested_fields.get(&field.handle).unwrap_or(&empty_map);
            let mut group_data = IndexMap::new();
            let mut group_old = BTreeMap::new();
            let children = resolve_group_children(field, graph);
            for child in &children {
                coerce_single_field(
                    graph,
                    child,
                    child_raw,
                    nested_fields,
                    files,
                    Some(&err_key),
                    Some(&file_part_name),
                    is_precognitive,
                    &mut group_data,
                    errors,
                    &mut group_old,
                );
            }
            if !group_data.is_empty() {
                out_data.insert(field.handle.clone(), FieldValue::Map(group_data));
            }
            if !group_old.is_empty() {
                let mut map = JsonMap::new();
                for (k, v) in group_old {
                    map.insert(k, v);
                }
                old_map.insert(field.handle.clone(), JsonValue::Object(map));
            }
        }
        FieldType::Toggle => {
            let raw_first = raw_fields
                .get(&field.handle)
                .and_then(|v| v.last())
                .map(|s| s.trim().to_ascii_lowercase());
            let b = matches!(raw_first.as_deref(), Some("true" | "1" | "yes" | "on"));
            out_data.insert(field.handle.clone(), FieldValue::Bool(b));
            old_map.insert(field.handle.clone(), JsonValue::Bool(b));
        }
        FieldType::Number => {
            let raw_str = raw_fields
                .get(&field.handle)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            if !raw_str.is_empty() {
                old_map.insert(field.handle.clone(), JsonValue::String(raw_str.to_owned()));
                if let Ok(i) = raw_str.parse::<i64>() {
                    out_data.insert(field.handle.clone(), FieldValue::Integer(i));
                } else if let Ok(f) = raw_str.parse::<f64>()
                    && f.is_finite()
                {
                    out_data.insert(field.handle.clone(), FieldValue::Float(f));
                } else {
                    errors
                        .entry(err_key)
                        .or_default()
                        .push("Enter a valid number.".to_owned());
                }
            }
        }
        FieldType::Checkboxes => {
            let vals: Vec<String> = raw_fields
                .get(&field.handle)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !vals.is_empty() {
                old_map.insert(field.handle.clone(), json!(vals));
                out_data.insert(
                    field.handle.clone(),
                    FieldValue::List(vals.into_iter().map(FieldValue::String).collect()),
                );
            }
        }
        FieldType::Select if field.is_multiple() => {
            let vals: Vec<String> = raw_fields
                .get(&field.handle)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !vals.is_empty() {
                old_map.insert(field.handle.clone(), json!(vals));
                out_data.insert(
                    field.handle.clone(),
                    FieldValue::List(vals.into_iter().map(FieldValue::String).collect()),
                );
            }
        }
        FieldType::Date
            if field.config.get("mode").and_then(JsonValue::as_str) == Some("range") =>
        {
            let start_key = format!("{}_start", field.handle);
            let end_key = format!("{}_end", field.handle);
            let start_v = raw_fields
                .get(&start_key)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            let end_v = raw_fields
                .get(&end_key)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            let combined = if !start_v.is_empty() || !end_v.is_empty() {
                format!("{start_v}..{end_v}")
            } else {
                raw_fields
                    .get(&field.handle)
                    .and_then(|v| v.first())
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default()
            };
            if !combined.is_empty() {
                old_map.insert(field.handle.clone(), JsonValue::String(combined.clone()));
                out_data.insert(field.handle.clone(), FieldValue::String(combined));
            }
        }
        FieldType::Date
            if field
                .config
                .get("time_enabled")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false) =>
        {
            let raw_str = raw_fields
                .get(&field.handle)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            if !raw_str.is_empty() {
                old_map.insert(field.handle.clone(), JsonValue::String(raw_str.to_owned()));
                // Normalize HTML5 `<input type="datetime-local">` (`YYYY-MM-DDTHH:MM[:SS]`) to RFC 3339 UTC.
                let normalized = normalize_html_datetime_local(raw_str);
                out_data.insert(field.handle.clone(), FieldValue::String(normalized));
            }
        }
        FieldType::File => {
            let matching_files: Vec<&RawUploadedPart> = files
                .iter()
                .filter(|f| f.field_handle == file_part_name)
                .collect();
            if !matching_files.is_empty() {
                let names: Vec<FieldValue> = matching_files
                    .iter()
                    .map(|f| FieldValue::String(f.filename.clone()))
                    .collect();
                if field.is_multiple() {
                    out_data.insert(field.handle.clone(), FieldValue::List(names));
                } else if let Some(first) = names.into_iter().next() {
                    out_data.insert(field.handle.clone(), first);
                }
            } else if is_precognitive
                && let Some(vals) = raw_fields.get(&field.handle)
                && !vals.is_empty()
            {
                let non_empty: Vec<FieldValue> = vals
                    .iter()
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| FieldValue::String(s.to_owned()))
                    .collect();
                if !non_empty.is_empty() {
                    if field.is_multiple() {
                        out_data.insert(field.handle.clone(), FieldValue::List(non_empty));
                    } else if let Some(first) = non_empty.into_iter().next() {
                        out_data.insert(field.handle.clone(), first);
                    }
                }
            }
        }
        _ => {
            let raw_str = raw_fields
                .get(&field.handle)
                .and_then(|v| v.first())
                .map(|s| s.trim())
                .unwrap_or("");
            if !raw_str.is_empty() {
                old_map.insert(field.handle.clone(), JsonValue::String(raw_str.to_owned()));
                out_data.insert(
                    field.handle.clone(),
                    FieldValue::String(raw_str.to_owned()),
                );
            }
        }
    }
}

fn normalize_html_datetime_local(raw: &str) -> String {
    if chrono::DateTime::parse_from_rfc3339(raw).is_ok() {
        return raw.to_owned();
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M") {
        return naive.and_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S") {
        return naive.and_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    }
    raw.to_owned()
}
