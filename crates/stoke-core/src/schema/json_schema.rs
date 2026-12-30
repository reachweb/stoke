//! Blueprint-to-JSON-Schema (Draft 2020-12) compiler and example YAML generator.
//!
//! Compiles resolved Stoke [`Blueprint`] definitions into strict JSON Schema Draft 2020-12
//! documents aligned with Craft CMS 5 `InputSchemaFieldInterface` conventions (`R1.1 §2`),
//! and generates deterministic example YAML frontmatter documents populated with canonical
//! system envelope keys and valid example field values.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::{Arc, LazyLock};

use indexmap::IndexMap;
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value, json};

use crate::codec::frontmatter::{SYSTEM_KEYS, serialize_frontmatter};
use crate::schema::blueprint::{
    Blueprint, BlueprintError, BlueprintFieldEntry, FieldDefinition, FieldType, MAX_NESTING_DEPTH,
    ResolvedField, ValidationRule, is_valid_phone_number, is_valid_wall_clock_time,
};
use crate::schema::condition::ConditionExpr;
use crate::schema::fieldset::Fieldset;

/// JSON Schema Draft 2020-12 meta-schema URI.
const DRAFT_2020_12_SCHEMA_URI: &str = "https://json-schema.org/draft/2020-12/schema";

/// Canonical slug regex pattern (`^[a-z0-9]+(?:-[a-z0-9]+)*$`).
const SLUG_PATTERN: &str = "^[a-z0-9]+(?:-[a-z0-9]+)*$";

static SLUG_REGEX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(SLUG_PATTERN).expect("valid slug regex"));

/// Canonical hex color regex pattern (`#RGB`, `#RRGGBB`, or `#RRGGBBAA`).
const COLOR_PATTERN: &str = "^#([0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$";

/// Canonical URL regex pattern accepting `http(s)://...` or site-relative `/path`.
const URL_PATTERN: &str = "^(https?://.+|/.*)$";

/// Canonical 24-hour wall-clock time regex pattern (`HH:MM` or `HH:MM:SS`).
const TIME_PATTERN: &str = "^([01][0-9]|2[0-3]):[0-5][0-9](:[0-5][0-9])?$";

/// Canonical international/local phone regex pattern (7–32 chars, optional leading `+`, no newlines/control chars).
const PHONE_PATTERN: &str = "^\\+?[0-9 \\-().]{7,31}$";

/// Optional graph-level hints passed into [`compile_blueprint_to_json_schema`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphSchemaHints {
    /// Known collection handles (e.g., `["articles", "pages"]`).
    #[serde(default)]
    pub collections: Vec<String>,
    /// Known taxonomy handles (e.g., `["tags", "categories"]`).
    #[serde(default)]
    pub taxonomies: Vec<String>,
    /// Known storage disk handles (e.g., `["public"]`).
    #[serde(default)]
    pub disks: Vec<String>,
}

/// Compiles a resolved [`Blueprint`] into a strict JSON Schema (Draft 2020-12) document
/// aligned with Craft CMS 5 `InputSchemaFieldInterface` conventions (`R1.1 §2`).
pub fn compile_blueprint_to_json_schema(
    blueprint: &Blueprint,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    graph_hints: &GraphSchemaHints,
) -> Result<Value, BlueprintError> {
    let resolved = blueprint.resolve_fields(fieldsets, blocks)?;
    let fields: Vec<FieldDefinition> = resolved.into_iter().map(|rf| rf.field).collect();

    let mut active_blocks = Vec::new();
    if blueprint.namespace == "blocks" {
        active_blocks.push(blueprint.handle.clone());
    }

    let (required, properties) = compile_fields_object(
        &fields,
        fieldsets,
        blocks,
        graph_hints,
        &mut active_blocks,
        0,
    )?;

    let mut root = Map::new();
    root.insert(
        "$schema".to_owned(),
        Value::String(DRAFT_2020_12_SCHEMA_URI.to_owned()),
    );
    root.insert("title".to_owned(), Value::String(blueprint.title.clone()));
    if let Some(desc) = blueprint
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        root.insert("description".to_owned(), Value::String(desc.to_owned()));
    }
    root.insert("type".to_owned(), Value::String("object".to_owned()));
    root.insert("additionalProperties".to_owned(), Value::Bool(false));
    root.insert("required".to_owned(), Value::Array(required));
    root.insert("properties".to_owned(), Value::Object(properties));

    Ok(Value::Object(root))
}

/// Generates a deterministic example YAML frontmatter document (`---\n...\n---\n`)
/// populated with canonical system keys and valid example values for `blueprint`.
pub fn generate_example_frontmatter_yaml(
    blueprint: &Blueprint,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
) -> Result<String, BlueprintError> {
    let resolved = blueprint.resolve_fields(fieldsets, blocks)?;
    let fields: Vec<FieldDefinition> = resolved.into_iter().map(|rf| rf.field).collect();

    let mut active_blocks = Vec::new();
    if blueprint.namespace == "blocks" {
        active_blocks.push(blueprint.handle.clone());
    }

    let mut generated = generate_example_object(
        &fields,
        fieldsets,
        blocks,
        &mut active_blocks,
        0,
        None,
    )?;

    let blueprint_order_owned: Vec<String> = fields.iter().map(|f| f.handle.clone()).collect();
    let blueprint_order: Vec<&str> = blueprint_order_owned.iter().map(String::as_str).collect();

    let mut doc_map: IndexMap<String, Value> = IndexMap::with_capacity(generated.len() + SYSTEM_KEYS.len());

    // Ensure all canonical system envelope keys are populated if absent from blueprint fields.
    doc_map.insert(
        "id".to_owned(),
        Value::String("01J00000000000000000000000".to_owned()),
    );
    doc_map.insert("blueprint".to_owned(), Value::String(blueprint.key()));

    let fallback_title = if blueprint.title.trim().is_empty() {
        "Example Entry".to_owned()
    } else {
        format!("Example {}", blueprint.title.trim())
    };
    doc_map.insert(
        "title".to_owned(),
        generated
            .shift_remove("title")
            .unwrap_or_else(|| Value::String(fallback_title)),
    );

    let fallback_slug = make_valid_slug(&blueprint.handle, None, None);
    doc_map.insert(
        "slug".to_owned(),
        generated
            .shift_remove("slug")
            .unwrap_or_else(|| Value::String(fallback_slug)),
    );

    doc_map.insert("status".to_owned(), Value::String("draft".to_owned()));
    doc_map.insert(
        "published_at".to_owned(),
        generated
            .shift_remove("published_at")
            .unwrap_or(Value::Null),
    );

    for (key, value) in generated {
        doc_map.insert(key, value);
    }

    serialize_frontmatter(&doc_map, "", &blueprint_order).map_err(|err| {
        BlueprintError::InvalidFieldConfig {
            handle: blueprint.handle.clone(),
            message: format!("failed to serialize example frontmatter: {err}"),
        }
    })
}

fn compile_fields_object(
    fields: &[FieldDefinition],
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    graph_hints: &GraphSchemaHints,
    active_blocks: &mut Vec<String>,
    nesting_depth: usize,
) -> Result<(Vec<Value>, Map<String, Value>), BlueprintError> {
    let mut required = Vec::new();
    let mut properties = Map::new();

    for field in fields {
        let is_unconditionally_required = is_field_unconditionally_required(field);
        if is_unconditionally_required {
            required.push(Value::String(field.handle.clone()));
        }
        let schema = compile_field_schema(
            field,
            is_unconditionally_required,
            fieldsets,
            blocks,
            graph_hints,
            active_blocks,
            nesting_depth,
        )?;
        properties.insert(field.handle.clone(), schema);
    }

    Ok((required, properties))
}

fn is_field_required_when_visible(field: &FieldDefinition) -> bool {
    field.required
        || field
            .validate
            .iter()
            .any(|rule| matches!(rule, ValidationRule::Required | ValidationRule::Accepted))
}

fn is_field_unconditionally_required(field: &FieldDefinition) -> bool {
    is_field_required_when_visible(field) && field.show_when.is_none() && field.hide_when.is_none()
}

struct ExtractedRules {
    min_length: Option<usize>,
    max_length: Option<usize>,
    min_num: Option<f64>,
    max_num: Option<f64>,
    min_items: Option<u64>,
    max_items: Option<u64>,
    has_email: bool,
    has_phone: bool,
    has_url: bool,
    has_accepted: bool,
    has_unique: bool,
    regex_rules: Vec<(String, Option<String>)>,
    allowed_mime_types: Vec<String>,
    allowed_values: Option<Vec<String>>,
}

fn extract_rules(field: &FieldDefinition) -> Result<ExtractedRules, BlueprintError> {
    let mut min_length: Option<usize> = None;
    let mut max_length: Option<usize> = None;
    let mut min_num: Option<f64> = None;
    let mut max_num: Option<f64> = None;
    let mut min_items = field.config.get("min_items").and_then(Value::as_u64);
    let mut max_items = match (
        field.config.get("max_items").and_then(Value::as_u64),
        field.config.get("max_files").and_then(Value::as_u64),
    ) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    let mut has_email = false;
    let mut has_phone = false;
    let mut has_url = false;
    let mut has_accepted = false;
    let mut has_unique = false;
    let mut regex_rules = Vec::new();
    let mut allowed_mime_types = extract_string_list(field.config.get("allowed_mimes"));
    let mut rule_allowed_values: Option<Vec<String>> = None;

    for rule in &field.validate {
        match rule {
            ValidationRule::Required => {}
            ValidationRule::Accepted => has_accepted = true,
            ValidationRule::MinLength { value } => {
                min_length = Some(min_length.map_or(*value, |prev| prev.max(*value)));
            }
            ValidationRule::MaxLength { value } => {
                max_length = Some(max_length.map_or(*value, |prev| prev.min(*value)));
            }
            ValidationRule::Min { value } => {
                min_num = Some(min_num.map_or(*value, |prev| prev.max(*value)));
            }
            ValidationRule::Max { value } => {
                max_num = Some(max_num.map_or(*value, |prev| prev.min(*value)));
            }
            ValidationRule::Regex { pattern, message } => {
                regex_rules.push((pattern.clone(), message.clone()));
            }
            ValidationRule::Email => has_email = true,
            ValidationRule::Phone => has_phone = true,
            ValidationRule::Url => has_url = true,
            ValidationRule::UniqueInCollection => has_unique = true,
            ValidationRule::AllowedValues { values } => {
                rule_allowed_values = Some(match rule_allowed_values {
                    None => dedup_strings(values),
                    Some(prev) => {
                        let set: HashSet<&str> = values.iter().map(String::as_str).collect();
                        prev.into_iter().filter(|v| set.contains(v.as_str())).collect()
                    }
                });
            }
            ValidationRule::AllowedMimeTypes { types } => {
                for mime in types {
                    if !allowed_mime_types.contains(mime) {
                        allowed_mime_types.push(mime.clone());
                    }
                }
            }
            ValidationRule::MinItems { value } => {
                let v = *value as u64;
                min_items = Some(min_items.map_or(v, |prev| prev.max(v)));
            }
            ValidationRule::MaxItems { value } => {
                let v = *value as u64;
                max_items = Some(max_items.map_or(v, |prev| prev.min(v)));
            }
        }
    }

    let config_options = extract_config_options(&field.handle, &field.config)?;
    let allowed_values = match (config_options, rule_allowed_values) {
        (Some(opts), Some(rule_vals)) => {
            let allowed_set: HashSet<&str> = rule_vals.iter().map(String::as_str).collect();
            Some(
                opts.into_iter()
                    .filter(|opt| allowed_set.contains(opt.as_str()))
                    .collect(),
            )
        }
        (Some(opts), None) => Some(opts),
        (None, Some(rule_vals)) => Some(rule_vals),
        (None, None) => None,
    };

    Ok(ExtractedRules {
        min_length,
        max_length,
        min_num,
        max_num,
        min_items,
        max_items,
        has_email,
        has_phone,
        has_url,
        has_accepted,
        has_unique,
        regex_rules,
        allowed_mime_types,
        allowed_values,
    })
}

fn extract_config_options(
    handle: &str,
    config: &IndexMap<String, Value>,
) -> Result<Option<Vec<String>>, BlueprintError> {
    let Some(raw) = config.get("options") else {
        return Ok(None);
    };
    match raw {
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(BlueprintError::InvalidFieldConfig {
                        handle: handle.to_owned(),
                        message: "config.options array entries must be strings".to_owned(),
                    });
                };
                if !out.iter().any(|existing| existing == s) {
                    out.push(s.to_owned());
                }
            }
            Ok(Some(out))
        }
        Value::Object(map) => Ok(Some(map.keys().cloned().collect())),
        _ => Err(BlueprintError::InvalidFieldConfig {
            handle: handle.to_owned(),
            message: "config.options must be an array of strings or key-label map".to_owned(),
        }),
    }
}

fn dedup_strings(items: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

#[allow(clippy::too_many_lines)]
fn compile_field_schema(
    field: &FieldDefinition,
    is_unconditionally_required: bool,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    graph_hints: &GraphSchemaHints,
    active_blocks: &mut Vec<String>,
    nesting_depth: usize,
) -> Result<Value, BlueprintError> {
    let rules = extract_rules(field)?;
    let mut schema = Map::new();
    let mut description_parts: Vec<String> = Vec::new();

    if let Some(instructions) = field
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        description_parts.push(ensure_sentence(instructions));
    }

    match field.field_type {
        FieldType::Text | FieldType::Textarea => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            apply_string_constraints(
                &mut schema,
                &rules,
                None,
                is_unconditionally_required,
                &mut description_parts,
            );
        }

        FieldType::Markdown => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            schema.insert(
                "contentMediaType".to_owned(),
                Value::String("text/markdown".to_owned()),
            );
            apply_string_constraints(
                &mut schema,
                &rules,
                None,
                is_unconditionally_required,
                &mut description_parts,
            );
        }

        FieldType::Code => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            apply_string_constraints(
                &mut schema,
                &rules,
                None,
                is_unconditionally_required,
                &mut description_parts,
            );
            if let Some(lang) = field
                .config
                .get("language")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                description_parts.push(format!("Code snippet (language: {lang})."));
            }
        }

        FieldType::Slug => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            apply_string_constraints(
                &mut schema,
                &rules,
                Some(SLUG_PATTERN),
                is_unconditionally_required,
                &mut description_parts,
            );
        }

        FieldType::Color => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            apply_string_constraints(
                &mut schema,
                &rules,
                Some(COLOR_PATTERN),
                is_unconditionally_required,
                &mut description_parts,
            );
            let presets = extract_string_list(field.config.get("presets"));
            if !presets.is_empty() {
                description_parts.push(format!("Suggested color presets: {}.", presets.join(", ")));
            }
        }

        FieldType::Toggle => {
            insert_type(&mut schema, "boolean", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            if rules.has_accepted {
                if is_unconditionally_required {
                    schema.insert("const".to_owned(), Value::Bool(true));
                } else {
                    schema.insert("enum".to_owned(), json!([true, null]));
                }
                description_parts.push("Must be explicitly accepted (true).".to_owned());
            }
        }

        FieldType::Number => {
            let is_integer = field
                .config
                .get("integer")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let base = if is_integer { "integer" } else { "number" };
            insert_type(&mut schema, base, is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            if let Some(min) = rules.min_num
                && let Some(num) = json_number(min)
            {
                schema.insert("minimum".to_owned(), Value::Number(num));
            }
            if let Some(max) = rules.max_num
                && let Some(num) = json_number(max)
            {
                schema.insert("maximum".to_owned(), Value::Number(num));
            }
            if let Some(step) = field.config.get("step").and_then(Value::as_f64)
                && step.is_finite()
                && step > 0.0
                && let Some(num) = json_number(step)
            {
                schema.insert("multipleOf".to_owned(), Value::Number(num));
            }
        }

        FieldType::Date => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            let time_enabled = field
                .config
                .get("time_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            schema.insert(
                "format".to_owned(),
                Value::String(if time_enabled { "date-time" } else { "date" }.to_owned()),
            );
        }

        FieldType::Time => {
            insert_type(&mut schema, "string", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            schema.insert("pattern".to_owned(), Value::String(TIME_PATTERN.to_owned()));
            let mut time_hints = Vec::new();
            if let Some(min_t) = field.config.get("min_time").and_then(Value::as_str) {
                time_hints.push(format!("min {min_t}"));
            }
            if let Some(max_t) = field.config.get("max_time").and_then(Value::as_str) {
                time_hints.push(format!("max {max_t}"));
            }
            if time_hints.is_empty() {
                description_parts.push("24-hour wall-clock time (HH:MM or HH:MM:SS).".to_owned());
            } else {
                description_parts.push(format!(
                    "24-hour wall-clock time (HH:MM or HH:MM:SS; {}).",
                    time_hints.join(", ")
                ));
            }
        }

        FieldType::Select => {
            if field.is_multiple() {
                insert_type(&mut schema, "array", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("uniqueItems".to_owned(), Value::Bool(true));
                apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
                let mut items = Map::new();
                items.insert("type".to_owned(), Value::String("string".to_owned()));
                if let Some(opts) = &rules.allowed_values {
                    items.insert(
                        "enum".to_owned(),
                        Value::Array(opts.iter().cloned().map(Value::String).collect()),
                    );
                }
                schema.insert("items".to_owned(), Value::Object(items));
            } else {
                insert_type(&mut schema, "string", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                apply_string_constraints(
                    &mut schema,
                    &rules,
                    None,
                    is_unconditionally_required,
                    &mut description_parts,
                );
            }
        }

        FieldType::Checkboxes => {
            insert_type(&mut schema, "array", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            schema.insert("uniqueItems".to_owned(), Value::Bool(true));
            apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
            let mut items = Map::new();
            items.insert("type".to_owned(), Value::String("string".to_owned()));
            if let Some(opts) = &rules.allowed_values {
                items.insert(
                    "enum".to_owned(),
                    Value::Array(opts.iter().cloned().map(Value::String).collect()),
                );
            }
            schema.insert("items".to_owned(), Value::Object(items));
        }

        FieldType::Asset => {
            let min_len = rules.min_length.unwrap_or(1).max(1);
            if field.is_multiple() {
                insert_type(&mut schema, "array", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
                let mut item = Map::new();
                item.insert("type".to_owned(), Value::String("string".to_owned()));
                item.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
                if let Some(max_len) = rules.max_length {
                    item.insert("maxLength".to_owned(), Value::Number((max_len as u64).into()));
                }
                schema.insert("items".to_owned(), Value::Object(item));
            } else {
                insert_type(&mut schema, "string", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
                if let Some(max_len) = rules.max_length {
                    schema.insert("maxLength".to_owned(), Value::Number((max_len as u64).into()));
                }
            }

            let explicit_disk = field.config.get("disk").and_then(Value::as_str);
            let disk = explicit_disk.unwrap_or("public");
            let mut hint = format!("Asset path on disk '{disk}'");
            if let Some(folder) = field
                .config
                .get("folder")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let _ = write!(hint, ", folder '{folder}'");
            }
            if explicit_disk.is_none() && !graph_hints.disks.is_empty() {
                let _ = write!(hint, " (available disks: {})", graph_hints.disks.join(", "));
            }
            if !rules.allowed_mime_types.is_empty() {
                let _ = write!(
                    hint,
                    ", allowed MIME: {}",
                    rules.allowed_mime_types.join(", ")
                );
            }
            hint.push('.');
            description_parts.push(hint);
        }

        FieldType::File => {
            let min_len = rules.min_length.unwrap_or(1).max(1);
            if field.is_multiple() {
                insert_type(&mut schema, "array", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
                let mut item = Map::new();
                item.insert("type".to_owned(), Value::String("string".to_owned()));
                item.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
                schema.insert("items".to_owned(), Value::Object(item));
            } else {
                insert_type(&mut schema, "string", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
            }
            let storage_mode = field
                .config
                .get("storage_mode")
                .and_then(Value::as_str)
                .unwrap_or("private");
            let max_mb = field
                .config
                .get("max_size_mb")
                .and_then(Value::as_u64)
                .unwrap_or(10);
            let mut hint = format!(
                "Uploaded file reference (storage: {storage_mode}, max {max_mb} MB)"
            );
            let exts = extract_string_list(field.config.get("allowed_extensions"));
            if !exts.is_empty() {
                let _ = write!(hint, ", allowed extensions: {}", exts.join(", "));
            }
            if !rules.allowed_mime_types.is_empty() {
                let _ = write!(
                    hint,
                    ", allowed MIME: {}",
                    rules.allowed_mime_types.join(", ")
                );
            }
            hint.push('.');
            description_parts.push(hint);
        }

        FieldType::Entries => {
            let min_len = rules.min_length.unwrap_or(1).max(1);
            if field.is_multiple() {
                insert_type(&mut schema, "array", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("uniqueItems".to_owned(), Value::Bool(true));
                apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
                let mut item = Map::new();
                item.insert("type".to_owned(), Value::String("string".to_owned()));
                item.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
                schema.insert("items".to_owned(), Value::Object(item));
            } else {
                insert_type(&mut schema, "string", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
            }

            let configured = extract_string_list(field.config.get("collections"));
            let targets = if !configured.is_empty() {
                &configured
            } else {
                &graph_hints.collections
            };
            if targets.is_empty() {
                description_parts.push("Entry ULID or slug.".to_owned());
            } else {
                description_parts.push(format!(
                    "Entry ULID or slug in collections: [{}].",
                    targets.join(", ")
                ));
            }
        }

        FieldType::Terms => {
            let min_len = rules.min_length.unwrap_or(1).max(1);
            if field.is_multiple() {
                insert_type(&mut schema, "array", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("uniqueItems".to_owned(), Value::Bool(true));
                apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
                let mut item = Map::new();
                item.insert("type".to_owned(), Value::String("string".to_owned()));
                item.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
                schema.insert("items".to_owned(), Value::Object(item));
            } else {
                insert_type(&mut schema, "string", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("minLength".to_owned(), Value::Number((min_len as u64).into()));
            }

            let configured = extract_string_list(field.config.get("taxonomies"));
            let targets = if !configured.is_empty() {
                &configured
            } else {
                &graph_hints.taxonomies
            };
            if targets.is_empty() {
                description_parts.push("Term slug or ULID.".to_owned());
            } else {
                description_parts.push(format!(
                    "Term slug or ULID in taxonomies: [{}].",
                    targets.join(", ")
                ));
            }
        }

        FieldType::Link => {
            let configured = extract_string_list(field.config.get("collections"));
            let target_collections = if !configured.is_empty() {
                &configured
            } else {
                &graph_hints.collections
            };
            let mut branches = build_link_one_of_branches(target_collections);
            if !is_unconditionally_required {
                branches.push(json!({ "type": "null" }));
            }
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            schema.insert("oneOf".to_owned(), Value::Array(branches));
        }

        FieldType::Group => {
            let next_depth = nesting_depth + 1;
            if next_depth > MAX_NESTING_DEPTH {
                return Err(BlueprintError::MaxNestingDepthExceeded {
                    kind: "schema container",
                    max_depth: MAX_NESTING_DEPTH,
                    context: field.handle.clone(),
                });
            }
            let child_fields = extract_group_child_fields(field)?;
            let (child_required, child_props) = compile_fields_object(
                &child_fields,
                fieldsets,
                blocks,
                graph_hints,
                active_blocks,
                next_depth,
            )?;
            insert_type(&mut schema, "object", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            schema.insert("additionalProperties".to_owned(), Value::Bool(false));
            schema.insert("required".to_owned(), Value::Array(child_required));
            schema.insert("properties".to_owned(), Value::Object(child_props));
        }

        FieldType::Replicator => {
            insert_type(&mut schema, "array", is_unconditionally_required);
            schema.insert("title".to_owned(), Value::String(field.display.clone()));
            apply_array_bounds(&mut schema, rules.min_items, rules.max_items);

            let items_schema = match extract_optional_handle_list(&field.handle, &field.config, "blocks")? {
                None => build_generic_replicator_block_schema(),
                Some(handles) if handles.is_empty() => Value::Bool(false),
                Some(handles) => {
                    let next_depth = nesting_depth + 1;
                    if next_depth > MAX_NESTING_DEPTH {
                        return Err(BlueprintError::MaxNestingDepthExceeded {
                            kind: "schema container",
                            max_depth: MAX_NESTING_DEPTH,
                            context: field.handle.clone(),
                        });
                    }
                    let mut one_of = Vec::with_capacity(handles.len());
                    for handle in handles {
                        let block_schema = compile_replicator_block_schema(
                            &field.handle,
                            &handle,
                            fieldsets,
                            blocks,
                            graph_hints,
                            active_blocks,
                            next_depth,
                        )?;
                        one_of.push(block_schema);
                    }
                    let mut items_map = Map::new();
                    items_map.insert("oneOf".to_owned(), Value::Array(one_of));
                    Value::Object(items_map)
                }
            };
            schema.insert("items".to_owned(), items_schema);
        }

        FieldType::Aesop => {
            let allow_markdown_input = field
                .config
                .get("allow_markdown_input")
                .and_then(Value::as_bool)
                .unwrap_or(true);

            let mut item_one_of = vec![build_aesop_prose_node_schema()];
            match extract_optional_handle_list(&field.handle, &field.config, "sets")? {
                None => {
                    item_one_of.push(build_generic_aesop_set_schema());
                }
                Some(handles) if handles.is_empty() => {}
                Some(handles) => {
                    let next_depth = nesting_depth + 1;
                    if next_depth > MAX_NESTING_DEPTH {
                        return Err(BlueprintError::MaxNestingDepthExceeded {
                            kind: "schema container",
                            max_depth: MAX_NESTING_DEPTH,
                            context: field.handle.clone(),
                        });
                    }
                    for handle in handles {
                        let set_schema = compile_aesop_set_schema(
                            &field.handle,
                            &handle,
                            fieldsets,
                            blocks,
                            graph_hints,
                            active_blocks,
                            next_depth,
                        )?;
                        item_one_of.push(set_schema);
                    }
                }
            }

            let mut items_map = Map::new();
            items_map.insert("oneOf".to_owned(), Value::Array(item_one_of));

            let mut array_branch = Map::new();
            if allow_markdown_input {
                array_branch.insert("type".to_owned(), Value::String("array".to_owned()));
                apply_array_bounds(&mut array_branch, rules.min_items, rules.max_items);
                array_branch.insert("items".to_owned(), Value::Object(items_map));

                let mut md_branch = Map::new();
                md_branch.insert("type".to_owned(), Value::String("string".to_owned()));
                md_branch.insert(
                    "contentMediaType".to_owned(),
                    Value::String("text/markdown".to_owned()),
                );
                md_branch.insert(
                    "description".to_owned(),
                    Value::String(
                        "Plain Markdown convenience input (auto-converted to ProseMirror JSON on save)."
                            .to_owned(),
                    ),
                );

                let mut one_of = vec![Value::Object(array_branch), Value::Object(md_branch)];
                if !is_unconditionally_required {
                    one_of.push(json!({ "type": "null" }));
                }
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                schema.insert("oneOf".to_owned(), Value::Array(one_of));
            } else {
                insert_type(&mut schema, "array", is_unconditionally_required);
                schema.insert("title".to_owned(), Value::String(field.display.clone()));
                apply_array_bounds(&mut schema, rules.min_items, rules.max_items);
                schema.insert("items".to_owned(), Value::Object(items_map));
            }
        }
    }

    if let Some(default_val) = &field.default {
        let json_default =
            default_val
                .to_json_value()
                .map_err(|err| BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: format!("invalid default value: {err}"),
                })?;
        schema.insert("default".to_owned(), json_default);
    }

    if rules.has_unique {
        description_parts.push("Must be unique within collection.".to_owned());
    }

    let is_conditional = field.show_when.is_some() || field.hide_when.is_some();
    if is_conditional {
        if is_field_required_when_visible(field) {
            let cond_clause = format_condition_clause(
                field.show_when.as_ref(),
                field.hide_when.as_ref(),
            );
            description_parts.push(format!("Conditionally required when {cond_clause}."));
        } else {
            if let Some(show) = &field.show_when {
                description_parts.push(format!("Shown when {}.", summarize_condition(show)));
            }
            if let Some(hide) = &field.hide_when {
                description_parts.push(format!("Hidden when {}.", summarize_condition(hide)));
            }
        }
    }

    if !description_parts.is_empty() {
        schema.insert(
            "description".to_owned(),
            Value::String(description_parts.join(" ")),
        );
    }

    // Extension annotations (`x-stoke-*`)
    if rules.has_unique {
        schema.insert("x-stoke-unique".to_owned(), Value::Bool(true));
    }
    if !rules.allowed_mime_types.is_empty() {
        schema.insert(
            "x-stoke-allowed-mimes".to_owned(),
            Value::Array(
                rules
                    .allowed_mime_types
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if is_conditional && is_field_required_when_visible(field) {
        schema.insert("x-stoke-conditional-required".to_owned(), Value::Bool(true));
    }
    if let Some(show) = &field.show_when {
        let serialized =
            serde_json::to_value(show).map_err(|err| BlueprintError::InvalidFieldConfig {
                handle: field.handle.clone(),
                message: format!("failed to serialize show_when condition: {err}"),
            })?;
        schema.insert("x-stoke-show-when".to_owned(), serialized);
    }
    if let Some(hide) = &field.hide_when {
        let serialized =
            serde_json::to_value(hide).map_err(|err| BlueprintError::InvalidFieldConfig {
                handle: field.handle.clone(),
                message: format!("failed to serialize hide_when condition: {err}"),
            })?;
        schema.insert("x-stoke-hide-when".to_owned(), serialized);
    }

    Ok(Value::Object(schema))
}

fn insert_type(schema: &mut Map<String, Value>, base: &str, is_unconditionally_required: bool) {
    if is_unconditionally_required {
        schema.insert("type".to_owned(), Value::String(base.to_owned()));
    } else {
        schema.insert(
            "type".to_owned(),
            Value::Array(vec![
                Value::String(base.to_owned()),
                Value::String("null".to_owned()),
            ]),
        );
    }
}

fn apply_string_constraints(
    schema: &mut Map<String, Value>,
    rules: &ExtractedRules,
    intrinsic_pattern: Option<&str>,
    is_unconditionally_required: bool,
    description_parts: &mut Vec<String>,
) {
    if rules.has_email {
        schema.insert("format".to_owned(), Value::String("email".to_owned()));
    }

    let mut patterns: Vec<String> = Vec::new();
    if let Some(pat) = intrinsic_pattern {
        patterns.push(pat.to_owned());
    }
    if rules.has_url && !patterns.iter().any(|p| p == URL_PATTERN) {
        patterns.push(URL_PATTERN.to_owned());
    }
    if rules.has_phone && !patterns.iter().any(|p| p == PHONE_PATTERN) {
        patterns.push(PHONE_PATTERN.to_owned());
    }
    for (pat, msg) in &rules.regex_rules {
        if !patterns.contains(pat) {
            patterns.push(pat.clone());
        }
        if let Some(m) = msg.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            description_parts.push(ensure_sentence(m));
        }
    }

    match patterns.len() {
        0 => {}
        1 => {
            schema.insert("pattern".to_owned(), Value::String(patterns.remove(0)));
        }
        _ => {
            let all_of = patterns
                .into_iter()
                .map(|pat| {
                    let mut m = Map::new();
                    m.insert("pattern".to_owned(), Value::String(pat));
                    Value::Object(m)
                })
                .collect();
            schema.insert("allOf".to_owned(), Value::Array(all_of));
        }
    }

    if let Some(min_len) = rules.min_length {
        schema.insert(
            "minLength".to_owned(),
            Value::Number((min_len as u64).into()),
        );
    }
    if let Some(max_len) = rules.max_length {
        schema.insert(
            "maxLength".to_owned(),
            Value::Number((max_len as u64).into()),
        );
    }

    if let Some(allowed) = &rules.allowed_values {
        let mut enum_vals: Vec<Value> = allowed.iter().cloned().map(Value::String).collect();
        if !is_unconditionally_required && !enum_vals.contains(&Value::Null) {
            enum_vals.push(Value::Null);
        }
        schema.insert("enum".to_owned(), Value::Array(enum_vals));
    }
}

fn apply_array_bounds(
    schema: &mut Map<String, Value>,
    min_items: Option<u64>,
    max_items: Option<u64>,
) {
    if let Some(min) = min_items {
        schema.insert("minItems".to_owned(), Value::Number(min.into()));
    }
    if let Some(max) = max_items {
        schema.insert("maxItems".to_owned(), Value::Number(max.into()));
    }
}

fn build_link_one_of_branches(target_collections: &[String]) -> Vec<Value> {
    // 1. UrlLinkSchema
    let mut url_props = Map::new();
    url_props.insert("kind".to_owned(), json!({ "const": "url" }));
    url_props.insert(
        "url".to_owned(),
        json!({ "type": "string", "pattern": URL_PATTERN }),
    );
    url_props.insert("label".to_owned(), json!({ "type": ["string", "null"] }));
    url_props.insert(
        "new_tab".to_owned(),
        json!({ "type": ["boolean", "null"], "default": false }),
    );
    let mut url_schema = Map::new();
    url_schema.insert("type".to_owned(), Value::String("object".to_owned()));
    url_schema.insert("required".to_owned(), json!(["kind", "url"]));
    url_schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    url_schema.insert("properties".to_owned(), Value::Object(url_props));

    // 2. EntryLinkSchema
    let mut entry_id_prop = Map::new();
    entry_id_prop.insert("type".to_owned(), Value::String("string".to_owned()));
    entry_id_prop.insert("minLength".to_owned(), Value::Number(1.into()));
    if !target_collections.is_empty() {
        entry_id_prop.insert(
            "description".to_owned(),
            Value::String(format!(
                "Entry ULID or slug in collections: [{}].",
                target_collections.join(", ")
            )),
        );
    }

    let mut entry_props = Map::new();
    entry_props.insert("kind".to_owned(), json!({ "const": "entry" }));
    entry_props.insert("entry_id".to_owned(), Value::Object(entry_id_prop));
    entry_props.insert("label".to_owned(), json!({ "type": ["string", "null"] }));
    entry_props.insert(
        "new_tab".to_owned(),
        json!({ "type": ["boolean", "null"], "default": false }),
    );
    let mut entry_schema = Map::new();
    entry_schema.insert("type".to_owned(), Value::String("object".to_owned()));
    entry_schema.insert("required".to_owned(), json!(["kind", "entry_id"]));
    entry_schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    entry_schema.insert("properties".to_owned(), Value::Object(entry_props));

    // 3. EmailLinkSchema
    let mut email_props = Map::new();
    email_props.insert("kind".to_owned(), json!({ "const": "email" }));
    email_props.insert(
        "email".to_owned(),
        json!({ "type": "string", "format": "email" }),
    );
    email_props.insert("label".to_owned(), json!({ "type": ["string", "null"] }));
    let mut email_schema = Map::new();
    email_schema.insert("type".to_owned(), Value::String("object".to_owned()));
    email_schema.insert("required".to_owned(), json!(["kind", "email"]));
    email_schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    email_schema.insert("properties".to_owned(), Value::Object(email_props));

    vec![
        Value::Object(url_schema),
        Value::Object(entry_schema),
        Value::Object(email_schema),
    ]
}

fn build_generic_replicator_block_schema() -> Value {
    let mut props = Map::new();
    props.insert(
        "type".to_owned(),
        json!({ "type": "string", "minLength": 1 }),
    );
    props.insert("id".to_owned(), build_block_id_schema());
    props.insert("enabled".to_owned(), json!({ "type": "boolean", "default": true }));

    let mut block = Map::new();
    block.insert("type".to_owned(), Value::String("object".to_owned()));
    block.insert("additionalProperties".to_owned(), Value::Bool(true));
    block.insert("required".to_owned(), json!(["type"]));
    block.insert("properties".to_owned(), Value::Object(props));
    Value::Object(block)
}

fn build_aesop_prose_node_schema() -> Value {
    let mut node_props = Map::new();
    node_props.insert(
        "type".to_owned(),
        json!({ "type": "string", "minLength": 1 }),
    );
    let mut node_schema = Map::new();
    node_schema.insert("type".to_owned(), Value::String("object".to_owned()));
    node_schema.insert("required".to_owned(), json!(["type"]));
    node_schema.insert("properties".to_owned(), Value::Object(node_props));
    node_schema.insert("additionalProperties".to_owned(), Value::Bool(true));

    let mut props = Map::new();
    props.insert("kind".to_owned(), json!({ "const": "prose" }));
    props.insert("node".to_owned(), Value::Object(node_schema));

    let mut prose = Map::new();
    prose.insert("type".to_owned(), Value::String("object".to_owned()));
    prose.insert("required".to_owned(), json!(["kind", "node"]));
    prose.insert("additionalProperties".to_owned(), Value::Bool(false));
    prose.insert("properties".to_owned(), Value::Object(props));
    Value::Object(prose)
}

fn build_generic_aesop_set_schema() -> Value {
    let mut props = Map::new();
    props.insert("kind".to_owned(), json!({ "const": "set" }));
    props.insert("id".to_owned(), build_block_id_schema());
    props.insert(
        "type".to_owned(),
        json!({ "type": "string", "minLength": 1 }),
    );
    props.insert("enabled".to_owned(), json!({ "type": "boolean", "default": true }));
    props.insert(
        "values".to_owned(),
        json!({ "type": "object", "additionalProperties": true }),
    );

    let mut set_obj = Map::new();
    set_obj.insert("type".to_owned(), Value::String("object".to_owned()));
    set_obj.insert("required".to_owned(), json!(["kind", "type", "values"]));
    set_obj.insert("additionalProperties".to_owned(), Value::Bool(false));
    set_obj.insert("properties".to_owned(), Value::Object(props));
    Value::Object(set_obj)
}

fn build_block_id_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "description": "Unique block ID (ULID; auto-generated if omitted)."
    })
}

fn resolve_block_fields_guarded(
    owner_handle: &str,
    block_handle: &str,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_blocks: &[String],
) -> Result<(Arc<Blueprint>, Vec<FieldDefinition>), BlueprintError> {
    if let Some(pos) = active_blocks.iter().position(|b| b == block_handle) {
        let mut cycle = active_blocks[pos..].to_vec();
        cycle.push(block_handle.to_owned());
        return Err(BlueprintError::CircularBlockReference { cycle });
    }
    let block = blocks
        .get(block_handle)
        .ok_or_else(|| BlueprintError::MissingBlock {
            handle: block_handle.to_owned(),
            referenced_by: owner_handle.to_owned(),
        })?
        .clone();

    let resolved: Vec<ResolvedField> = block.resolve_fields(fieldsets, blocks)?;
    let fields = resolved.into_iter().map(|rf| rf.field).collect();
    Ok((block, fields))
}

#[allow(clippy::too_many_arguments)]
fn compile_replicator_block_schema(
    owner_handle: &str,
    block_handle: &str,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    graph_hints: &GraphSchemaHints,
    active_blocks: &mut Vec<String>,
    nesting_depth: usize,
) -> Result<Value, BlueprintError> {
    let (block, block_fields) =
        resolve_block_fields_guarded(owner_handle, block_handle, fieldsets, blocks, active_blocks)?;

    active_blocks.push(block_handle.to_owned());
    let compiled = compile_fields_object(
        &block_fields,
        fieldsets,
        blocks,
        graph_hints,
        active_blocks,
        nesting_depth,
    );
    active_blocks.pop();
    let (child_required, child_props) = compiled?;

    let mut required = Vec::with_capacity(1 + child_required.len());
    required.push(Value::String("type".to_owned()));
    required.extend(child_required);

    let mut props = Map::with_capacity(3 + child_props.len());
    props.insert("type".to_owned(), json!({ "const": block_handle }));
    props.insert("id".to_owned(), build_block_id_schema());
    props.insert("enabled".to_owned(), json!({ "type": "boolean", "default": true }));
    for (k, v) in child_props {
        props.insert(k, v);
    }

    let mut out = Map::new();
    out.insert("type".to_owned(), Value::String("object".to_owned()));
    out.insert("title".to_owned(), Value::String(block.title.clone()));
    if let Some(desc) = block
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert("description".to_owned(), Value::String(desc.to_owned()));
    }
    out.insert("additionalProperties".to_owned(), Value::Bool(false));
    out.insert("required".to_owned(), Value::Array(required));
    out.insert("properties".to_owned(), Value::Object(props));
    Ok(Value::Object(out))
}

#[allow(clippy::too_many_arguments)]
fn compile_aesop_set_schema(
    owner_handle: &str,
    block_handle: &str,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    graph_hints: &GraphSchemaHints,
    active_blocks: &mut Vec<String>,
    nesting_depth: usize,
) -> Result<Value, BlueprintError> {
    let (block, block_fields) =
        resolve_block_fields_guarded(owner_handle, block_handle, fieldsets, blocks, active_blocks)?;

    active_blocks.push(block_handle.to_owned());
    let compiled = compile_fields_object(
        &block_fields,
        fieldsets,
        blocks,
        graph_hints,
        active_blocks,
        nesting_depth,
    );
    active_blocks.pop();
    let (child_required, child_props) = compiled?;

    let mut values_schema = Map::new();
    values_schema.insert("type".to_owned(), Value::String("object".to_owned()));
    values_schema.insert("additionalProperties".to_owned(), Value::Bool(false));
    values_schema.insert("required".to_owned(), Value::Array(child_required));
    values_schema.insert("properties".to_owned(), Value::Object(child_props));

    let mut props = Map::new();
    props.insert("kind".to_owned(), json!({ "const": "set" }));
    props.insert("id".to_owned(), build_block_id_schema());
    props.insert("type".to_owned(), json!({ "const": block_handle }));
    props.insert("enabled".to_owned(), json!({ "type": "boolean", "default": true }));
    props.insert("values".to_owned(), Value::Object(values_schema));

    let mut out = Map::new();
    out.insert("type".to_owned(), Value::String("object".to_owned()));
    out.insert("title".to_owned(), Value::String(block.title.clone()));
    if let Some(desc) = block
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.insert("description".to_owned(), Value::String(desc.to_owned()));
    }
    out.insert("required".to_owned(), json!(["kind", "type", "values"]));
    out.insert("additionalProperties".to_owned(), Value::Bool(false));
    out.insert("properties".to_owned(), Value::Object(props));
    Ok(Value::Object(out))
}

fn extract_group_child_fields(field: &FieldDefinition) -> Result<Vec<FieldDefinition>, BlueprintError> {
    let Some(raw) = field.config.get("fields") else {
        return Ok(Vec::new());
    };
    if let Ok(defs) = serde_json::from_value::<Vec<FieldDefinition>>(raw.clone()) {
        return Ok(defs);
    }
    let entries = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()).map_err(|err| {
        BlueprintError::InvalidFieldConfig {
            handle: field.handle.clone(),
            message: format!("invalid group 'fields' definition: {err}"),
        }
    })?;
    let mut defs = Vec::with_capacity(entries.len());
    for entry in entries {
        match entry {
            BlueprintFieldEntry::Inline(def) => defs.push(def),
            BlueprintFieldEntry::Presentation(_) => {}
            BlueprintFieldEntry::Import { import, .. } => {
                return Err(BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: format!("unresolved fieldset import '{import}' inside group"),
                });
            }
        }
    }
    Ok(defs)
}

fn extract_optional_handle_list(
    field_handle: &str,
    config: &IndexMap<String, Value>,
    key: &str,
) -> Result<Option<Vec<String>>, BlueprintError> {
    let Some(raw) = config.get(key) else {
        return Ok(None);
    };
    let Some(arr) = raw.as_array() else {
        return Err(BlueprintError::InvalidFieldConfig {
            handle: field_handle.to_owned(),
            message: format!("config.{key} must be an array of block handles"),
        });
    };
    let mut handles = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(BlueprintError::InvalidFieldConfig {
                handle: field_handle.to_owned(),
                message: format!("config.{key} entries must be strings"),
            });
        };
        handles.push(s.to_owned());
    }
    Ok(Some(handles))
}

fn extract_string_list(value: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(arr)) = value else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn json_number(v: f64) -> Option<Number> {
    if !v.is_finite() {
        return None;
    }
    #[allow(clippy::cast_precision_loss)]
    let min_i64 = i64::MIN as f64;
    let max_i64_exclusive = 9_223_372_036_854_775_808.0_f64;
    if v.fract() == 0.0 && v >= min_i64 && v < max_i64_exclusive {
        #[allow(clippy::cast_possible_truncation)]
        let i = v as i64;
        Some(i.into())
    } else {
        Number::from_f64(v)
    }
}

fn ensure_sentence(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.ends_with(['.', '!', '?']) {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.")
    }
}

fn format_condition_clause(
    show_when: Option<&ConditionExpr>,
    hide_when: Option<&ConditionExpr>,
) -> String {
    match (show_when, hide_when) {
        (Some(show), Some(hide)) => format!(
            "{} and unless {}",
            summarize_condition(show),
            summarize_condition(hide)
        ),
        (Some(show), None) => summarize_condition(show),
        (None, Some(hide)) => format!("NOT ({})", summarize_condition(hide)),
        (None, None) => String::new(),
    }
}

fn summarize_condition(expr: &ConditionExpr) -> String {
    match expr {
        ConditionExpr::Equals { field, value } => format!("{field} == {value}"),
        ConditionExpr::NotEquals { field, value } => format!("{field} != {value}"),
        ConditionExpr::Truthy { field } => format!("{field} is truthy"),
        ConditionExpr::In { field, values } => {
            let items: Vec<String> = values.iter().map(Value::to_string).collect();
            format!("{field} in [{}]", items.join(", "))
        }
        ConditionExpr::All { conditions } => {
            if conditions.is_empty() {
                "always".to_owned()
            } else {
                let parts: Vec<String> = conditions.iter().map(summarize_condition).collect();
                parts.join(" AND ")
            }
        }
        ConditionExpr::Any { conditions } => {
            if conditions.is_empty() {
                "never".to_owned()
            } else {
                let parts: Vec<String> = conditions.iter().map(summarize_condition).collect();
                parts.join(" OR ")
            }
        }
        ConditionExpr::Not(inner) => format!("NOT ({})", summarize_condition(inner)),
    }
}

// ---------------------------------------------------------------------------
// Example Frontmatter Generator
// ---------------------------------------------------------------------------

fn generate_example_object(
    fields: &[FieldDefinition],
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_blocks: &mut Vec<String>,
    nesting_depth: usize,
    root_context: Option<&IndexMap<String, crate::schema::field_value::FieldValue>>,
) -> Result<IndexMap<String, Value>, BlueprintError> {
    let mut local_fv = IndexMap::with_capacity(fields.len());
    let mut generated: Vec<Option<Value>> = vec![None; fields.len()];

    for _ in 0..fields.len().max(1) {
        let mut changed = false;

        for (idx, field) in fields.iter().enumerate() {
            let is_visible = {
                let root_map = root_context.unwrap_or(&local_fv);
                let cond_ctx = crate::schema::condition::ConditionContext {
                    root: root_map,
                    local: &local_fv,
                };
                field.is_visible_in(&cond_ctx)
            };

            if !is_visible {
                if generated[idx].take().is_some() {
                    local_fv.shift_remove(&field.handle);
                    changed = true;
                }
                continue;
            }

            let val = generate_example_field_value(
                field,
                fieldsets,
                blocks,
                active_blocks,
                nesting_depth,
                Some(root_context.unwrap_or(&local_fv)),
            )?;

            if generated[idx].as_ref() != Some(&val) {
                if let Ok(fv) = crate::schema::field_value::FieldValue::from_json_value(&val) {
                    local_fv.insert(field.handle.clone(), fv);
                }
                generated[idx] = Some(val);
                changed = true;
            }
        }

        if !changed {
            break;
        }
    }

    let mut out = IndexMap::with_capacity(fields.len());
    for (field, maybe_val) in fields.iter().zip(generated) {
        if let Some(val) = maybe_val {
            out.insert(field.handle.clone(), val);
        }
    }

    Ok(out)
}

#[allow(clippy::too_many_lines)]
fn generate_example_field_value(
    field: &FieldDefinition,
    fieldsets: &HashMap<String, Arc<Fieldset>>,
    blocks: &HashMap<String, Arc<Blueprint>>,
    active_blocks: &mut Vec<String>,
    nesting_depth: usize,
    root_context: Option<&IndexMap<String, crate::schema::field_value::FieldValue>>,
) -> Result<Value, BlueprintError> {
    let rules = extract_rules(field)?;

    if let Some(default_fv) = &field.default {
        let json_default =
            default_fv
                .to_json_value()
                .map_err(|err| BlueprintError::InvalidFieldConfig {
                    handle: field.handle.clone(),
                    message: format!("invalid default value: {err}"),
                })?;
        if is_default_compatible_with_field(field, &rules, &json_default) {
            return Ok(json_default);
        }
    }

    match field.field_type {
        FieldType::Text | FieldType::Textarea => {
            if let Some(allowed) = &rules.allowed_values
                && let Some(first) = allowed.first()
            {
                return Ok(Value::String(first.clone()));
            }
            if rules.has_email {
                return Ok(Value::String(fit_email_length(
                    rules.min_length,
                    rules.max_length,
                )));
            }
            if rules.has_url {
                return Ok(Value::String(fit_url_length(
                    rules.min_length,
                    rules.max_length,
                )));
            }
            if rules.has_phone {
                return Ok(Value::String("+1-555-010-9999".to_owned()));
            }
            if !rules.regex_rules.is_empty() {
                return Ok(Value::String(generate_regex_matching_string(
                    &rules.regex_rules,
                    rules.min_length,
                    rules.max_length,
                    &field.handle,
                )));
            }
            let base = if field.handle == "title" {
                "Example Title".to_owned()
            } else {
                format!("Example {}", field.display.trim())
            };
            Ok(Value::String(fit_string_length(
                &base,
                rules.min_length,
                rules.max_length,
            )))
        }

        FieldType::Markdown => {
            let base = if !rules.regex_rules.is_empty() {
                generate_regex_matching_string(
                    &rules.regex_rules,
                    rules.min_length,
                    rules.max_length,
                    &field.handle,
                )
            } else if let Some(allowed) = &rules.allowed_values
                && let Some(first) = allowed.first()
            {
                first.clone()
            } else {
                fit_string_length(
                    "Example **markdown** content.",
                    rules.min_length,
                    rules.max_length,
                )
            };
            Ok(Value::String(base))
        }

        FieldType::Code => {
            if let Some(allowed) = &rules.allowed_values
                && let Some(first) = allowed.first()
            {
                return Ok(Value::String(first.clone()));
            }
            let snippet = match field
                .config
                .get("language")
                .and_then(Value::as_str)
                .unwrap_or("")
            {
                "rust" => "fn main() { println!(\"hello\"); }",
                "html" => "<p>Hello Stoke</p>",
                "json" => "{\"hello\": \"stoke\"}",
                _ => "example_code = true",
            };
            Ok(Value::String(fit_string_length(
                snippet,
                rules.min_length,
                rules.max_length,
            )))
        }

        FieldType::Slug => {
            if let Some(allowed) = &rules.allowed_values
                && let Some(first) = allowed.first()
            {
                return Ok(Value::String(first.clone()));
            }
            Ok(Value::String(make_valid_slug(
                &field.handle,
                rules.min_length,
                rules.max_length,
            )))
        }

        FieldType::Color => {
            if let Some(allowed) = &rules.allowed_values
                && let Some(first) = allowed.first()
            {
                return Ok(Value::String(first.clone()));
            }
            let preset = extract_string_list(field.config.get("presets"))
                .into_iter()
                .find(|p| is_valid_hex_color(p));
            Ok(Value::String(preset.unwrap_or_else(|| "#C84E1D".to_owned())))
        }

        FieldType::Toggle => Ok(Value::Bool(rules.has_accepted)),

        FieldType::Number => Ok(Value::Number(generate_example_number(
            field.config.get("integer").and_then(Value::as_bool).unwrap_or(false),
            rules.min_num,
            rules.max_num,
            field.config.get("step").and_then(Value::as_f64),
        ))),

        FieldType::Date => {
            let time_enabled = field
                .config
                .get("time_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            Ok(Value::String(if time_enabled {
                "2026-12-01T12:00:00Z".to_owned()
            } else {
                "2026-12-01".to_owned()
            }))
        }

        FieldType::Time => {
            let normalize_hms = |t: &str| {
                if t.len() == 5 {
                    format!("{t}:00")
                } else {
                    t.to_owned()
                }
            };
            let min_t = field
                .config
                .get("min_time")
                .and_then(Value::as_str)
                .filter(|t| is_valid_wall_clock_time(t));
            let max_t = field
                .config
                .get("max_time")
                .and_then(Value::as_str)
                .filter(|t| is_valid_wall_clock_time(t));
            let seed = if let Some(min_v) = min_t {
                min_v
            } else if let Some(max_v) = max_t
                && normalize_hms("09:00") > normalize_hms(max_v)
            {
                max_v
            } else {
                "09:00"
            };
            Ok(Value::String(seed.to_owned()))
        }

        FieldType::Select | FieldType::Checkboxes => {
            let options = rules.allowed_values.unwrap_or_default();
            if field.is_multiple() {
                let target = example_array_count(rules.min_items, rules.max_items, options.len());
                let items: Vec<Value> = options
                    .into_iter()
                    .take(target)
                    .map(Value::String)
                    .collect();
                Ok(Value::Array(items))
            } else if let Some(first) = options.into_iter().next() {
                Ok(Value::String(first))
            } else if is_field_required_when_visible(field) {
                Ok(Value::String("example".to_owned()))
            } else {
                Ok(Value::Null)
            }
        }

        FieldType::Asset => {
            let ext = choose_asset_extension(&rules.allowed_mime_types);
            let folder = field
                .config
                .get("folder")
                .and_then(Value::as_str)
                .map(|s| s.trim_matches('/'))
                .filter(|s| !s.is_empty());

            if field.is_multiple() {
                let count = example_array_count(rules.min_items, rules.max_items, usize::MAX);
                let mut items = Vec::with_capacity(count);
                for idx in 1..=count {
                    let filename = format!("example-{idx}.{ext}");
                    let path = match folder {
                        Some(f) => format!("{f}/{filename}"),
                        None => filename,
                    };
                    items.push(Value::String(path));
                }
                Ok(Value::Array(items))
            } else {
                let filename = format!("example.{ext}");
                let path = match folder {
                    Some(f) => format!("{f}/{filename}"),
                    None => filename,
                };
                Ok(Value::String(path))
            }
        }

        FieldType::File => {
            if field.is_multiple() {
                let count = example_array_count(rules.min_items, rules.max_items, usize::MAX);
                let items = (1..=count)
                    .map(|idx| Value::String(format!("fil_01J0000000000000000000{idx:02}")))
                    .collect();
                Ok(Value::Array(items))
            } else {
                Ok(Value::String("fil_01J000000000000000000001".to_owned()))
            }
        }

        FieldType::Entries => {
            if field.is_multiple() {
                let count = example_array_count(rules.min_items, rules.max_items, usize::MAX);
                let items = (1..=count)
                    .map(|idx| Value::String(format!("01J000000000000000000000{idx:02}")))
                    .collect();
                Ok(Value::Array(items))
            } else {
                Ok(Value::String("01J00000000000000000000001".to_owned()))
            }
        }

        FieldType::Terms => {
            if field.is_multiple() {
                let count = example_array_count(rules.min_items, rules.max_items, usize::MAX);
                let items = (1..=count)
                    .map(|idx| Value::String(format!("example-term-{idx}")))
                    .collect();
                Ok(Value::Array(items))
            } else {
                Ok(Value::String("example-term".to_owned()))
            }
        }

        FieldType::Link => Ok(json!({
            "kind": "url",
            "url": "https://example.com",
            "label": "Example Link",
            "new_tab": false
        })),

        FieldType::Group => {
            let next_depth = nesting_depth + 1;
            if next_depth > MAX_NESTING_DEPTH {
                return Err(BlueprintError::MaxNestingDepthExceeded {
                    kind: "schema container",
                    max_depth: MAX_NESTING_DEPTH,
                    context: field.handle.clone(),
                });
            }
            let children = extract_group_child_fields(field)?;
            let child_map = generate_example_object(
                &children,
                fieldsets,
                blocks,
                active_blocks,
                next_depth,
                root_context,
            )?;
            let mut obj = Map::with_capacity(child_map.len());
            for (k, v) in child_map {
                obj.insert(k, v);
            }
            Ok(Value::Object(obj))
        }

        FieldType::Replicator => {
            let handles = extract_optional_handle_list(&field.handle, &field.config, "blocks")?;
            let max_items = rules.max_items;
            if max_items == Some(0) || matches!(handles.as_deref(), Some([])) {
                return Ok(Value::Array(Vec::new()));
            }
            let count = example_array_count(rules.min_items, max_items, usize::MAX);
            let mut out = Vec::with_capacity(count);
            for idx in 0..count {
                let id = format!("01J00000000000000000001{:03}", idx + 1);
                match &handles {
                    Some(list) => {
                        let block_handle = &list[idx % list.len()];
                        let next_depth = nesting_depth + 1;
                        if next_depth > MAX_NESTING_DEPTH {
                            return Err(BlueprintError::MaxNestingDepthExceeded {
                                kind: "schema container",
                                max_depth: MAX_NESTING_DEPTH,
                                context: field.handle.clone(),
                            });
                        }
                        let (_block, block_fields) = resolve_block_fields_guarded(
                            &field.handle,
                            block_handle,
                            fieldsets,
                            blocks,
                            active_blocks,
                        )?;
                        active_blocks.push(block_handle.clone());
                        let values_res = generate_example_object(
                            &block_fields,
                            fieldsets,
                            blocks,
                            active_blocks,
                            next_depth,
                            root_context,
                        );
                        active_blocks.pop();
                        let values = values_res?;

                        let mut block_obj = Map::with_capacity(3 + values.len());
                        block_obj.insert("id".to_owned(), Value::String(id));
                        block_obj.insert("type".to_owned(), Value::String(block_handle.clone()));
                        block_obj.insert("enabled".to_owned(), Value::Bool(true));
                        for (k, v) in values {
                            block_obj.insert(k, v);
                        }
                        out.push(Value::Object(block_obj));
                    }
                    None => {
                        out.push(json!({
                            "id": id,
                            "type": "example",
                            "enabled": true
                        }));
                    }
                }
            }
            Ok(Value::Array(out))
        }

        FieldType::Aesop => {
            if rules.max_items == Some(0) {
                return Ok(Value::Array(Vec::new()));
            }
            let count = example_array_count(rules.min_items, rules.max_items, usize::MAX);
            let mut nodes = Vec::with_capacity(count);
            for idx in 0..count {
                let text = if idx == 0 {
                    "Example rich text content.".to_owned()
                } else {
                    format!("Paragraph {}.", idx + 1)
                };
                nodes.push(json!({
                    "kind": "prose",
                    "node": {
                        "type": "doc",
                        "content": [
                            {
                                "type": "paragraph",
                                "content": [
                                    { "type": "text", "text": text }
                                ]
                            }
                        ]
                    }
                }));
            }
            Ok(Value::Array(nodes))
        }
    }
}

fn is_default_compatible_with_field(
    field: &FieldDefinition,
    rules: &ExtractedRules,
    val: &Value,
) -> bool {
    if val.is_null() {
        return !is_field_required_when_visible(field);
    }
    match field.field_type {
        FieldType::Text | FieldType::Textarea | FieldType::Markdown | FieldType::Code => {
            let Some(s) = val.as_str() else {
                return false;
            };
            let char_len = s.chars().count();
            if rules.min_length.is_some_and(|min| char_len < min) {
                return false;
            }
            if rules.max_length.is_some_and(|max| char_len > max) {
                return false;
            }
            if let Some(allowed) = &rules.allowed_values
                && !allowed.iter().any(|a| a == s)
            {
                return false;
            }
            if rules.has_email && !s.contains('@') {
                return false;
            }
            if rules.has_url && !(s.starts_with("https://") || s.starts_with("http://") || s.starts_with('/')) {
                return false;
            }
            if rules.has_phone && !is_valid_phone_number(s) {
                return false;
            }
            for (pat, _) in &rules.regex_rules {
                if let Ok(re) = RegexBuilder::new(pat)
                    .size_limit(1 << 20)
                    .dfa_size_limit(1 << 20)
                    .build()
                    && !re.is_match(s)
                {
                    return false;
                }
            }
            true
        }
        FieldType::Slug => {
            let Some(s) = val.as_str() else {
                return false;
            };
            SLUG_REGEX.is_match(s)
                && rules.min_length.is_none_or(|min| s.chars().count() >= min)
                && rules.max_length.is_none_or(|max| s.chars().count() <= max)
        }
        FieldType::Color => val.as_str().is_some_and(is_valid_hex_color),
        FieldType::Toggle => {
            val.as_bool()
                .is_some_and(|b| !rules.has_accepted || b)
        }
        FieldType::Number => {
            let is_int = field
                .config
                .get("integer")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let Some(num) = val.as_f64() else {
                return false;
            };
            if !num.is_finite() {
                return false;
            }
            if is_int && num.fract() != 0.0 {
                return false;
            }
            if let Some(step) = field.config.get("step").and_then(Value::as_f64)
                && step.is_finite()
                && step > 0.0
            {
                let ratio = num / step;
                if (ratio - ratio.round()).abs() > 1e-9 * ratio.abs().max(1.0) {
                    return false;
                }
            }
            rules.min_num.is_none_or(|min| num >= min)
                && rules.max_num.is_none_or(|max| num <= max)
        }
        FieldType::Select => {
            if field.is_multiple() {
                let Some(arr) = val.as_array() else {
                    return false;
                };
                arr.iter().all(|v| {
                    v.as_str().is_some_and(|s| {
                        rules
                            .allowed_values
                            .as_ref()
                            .is_none_or(|allowed| allowed.iter().any(|a| a == s))
                    })
                })
            } else {
                val.as_str().is_some_and(|s| {
                    rules
                        .allowed_values
                        .as_ref()
                        .is_none_or(|allowed| allowed.iter().any(|a| a == s))
                })
            }
        }
        FieldType::Checkboxes => val.as_array().is_some_and(|arr| {
            arr.iter().all(|v| {
                v.as_str().is_some_and(|s| {
                    rules
                        .allowed_values
                        .as_ref()
                        .is_none_or(|allowed| allowed.iter().any(|a| a == s))
                })
            })
        }),
        FieldType::Date => val.is_string(),
        FieldType::Time => val.as_str().is_some_and(|s| {
            if !is_valid_wall_clock_time(s) {
                return false;
            }
            let norm = |t: &str| {
                if t.len() == 5 {
                    format!("{t}:00")
                } else {
                    t.to_owned()
                }
            };
            let s_norm = norm(s);
            if let Some(min_t) = field.config.get("min_time").and_then(Value::as_str)
                && is_valid_wall_clock_time(min_t)
                && s_norm < norm(min_t)
            {
                return false;
            }
            if let Some(max_t) = field.config.get("max_time").and_then(Value::as_str)
                && is_valid_wall_clock_time(max_t)
                && s_norm > norm(max_t)
            {
                return false;
            }
            true
        }),
        FieldType::Asset | FieldType::File | FieldType::Entries | FieldType::Terms => {
            if field.is_multiple() {
                val.as_array()
                    .is_some_and(|arr| arr.iter().all(|v| v.as_str().is_some_and(|s| !s.is_empty())))
            } else {
                val.as_str().is_some_and(|s| !s.is_empty())
            }
        }
        FieldType::Link => val.is_object(),
        FieldType::Group => val.is_object(),
        FieldType::Replicator | FieldType::Aesop => val.is_array(),
    }
}

fn example_array_count(min_items: Option<u64>, max_items: Option<u64>, cap: usize) -> usize {
    let min = usize::try_from(min_items.unwrap_or(1)).unwrap_or(1).max(1);
    let max = max_items
        .map(|m| usize::try_from(m).unwrap_or(usize::MAX))
        .unwrap_or(usize::MAX);
    min.min(max).min(cap)
}

fn fit_string_length(seed: &str, min_len: Option<usize>, max_len: Option<usize>) -> String {
    let mut out = seed.to_owned();
    if let Some(max) = max_len
        && out.chars().count() > max
    {
        out = out.chars().take(max).collect();
    }
    if let Some(min) = min_len {
        let mut current = out.chars().count();
        while current < min {
            out.push('x');
            current += 1;
        }
    }
    out
}

fn fit_email_length(min_len: Option<usize>, max_len: Option<usize>) -> String {
    let min = min_len.unwrap_or(0);
    let max = max_len.unwrap_or(usize::MAX);
    if max < 6 {
        return "a@b.co".to_owned();
    }
    if max < 18 {
        let domain = "@b.co";
        let target_len = min.min(max).max(6);
        let local_len = target_len - domain.len();
        return format!("{}{domain}", "a".repeat(local_len));
    }
    let mut local = "editor".to_owned();
    let domain = "@example.com";
    while local.len() + domain.len() < min && local.len() + domain.len() < max {
        local.push('x');
    }
    format!("{local}{domain}")
}

fn fit_url_length(min_len: Option<usize>, max_len: Option<usize>) -> String {
    let min = min_len.unwrap_or(0);
    let max = max_len.unwrap_or(usize::MAX);
    if max < 19 {
        let mut path = "/docs".to_owned();
        if path.len() > max {
            path.truncate(max.max(1));
        }
        while path.len() < min && path.len() < max {
            path.push('a');
        }
        return path;
    }
    let mut url = "https://example.com/example".to_owned();
    if url.len() > max {
        url.truncate(max);
    }
    while url.len() < min && url.len() < max {
        url.push('a');
    }
    url
}

fn make_valid_slug(handle: &str, min_len: Option<usize>, max_len: Option<usize>) -> String {
    let mut slug: String = handle
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    while slug.contains("--") {
        slug = slug.replace("--", "-");
    }
    slug = slug.trim_matches('-').to_owned();
    if slug.is_empty() {
        slug = "example-slug".to_owned();
    }
    if let Some(max) = max_len
        && slug.len() > max
    {
        slug.truncate(max);
        slug = slug.trim_end_matches('-').to_owned();
        if slug.is_empty() && max > 0 {
            slug.push('a');
        }
    }
    if let Some(min) = min_len {
        while slug.len() < min {
            slug.push('a');
        }
    }
    slug
}

fn generate_regex_matching_string(
    regex_rules: &[(String, Option<String>)],
    min_len: Option<usize>,
    max_len: Option<usize>,
    handle: &str,
) -> String {
    let compiled: Vec<Regex> = regex_rules
        .iter()
        .filter_map(|(pat, _)| {
            RegexBuilder::new(pat)
                .size_limit(1 << 20)
                .dfa_size_limit(1 << 20)
                .build()
                .ok()
        })
        .collect();

    let candidates = [
        fit_string_length("example", min_len, max_len),
        fit_string_length("abc-123", min_len, max_len),
        fit_string_length("ABC-123", min_len, max_len),
        fit_string_length("123456", min_len, max_len),
        fit_string_length("example_value", min_len, max_len),
        make_valid_slug(handle, min_len, max_len),
        fit_url_length(min_len, max_len),
        fit_email_length(min_len, max_len),
        "#C84E1D".to_owned(),
        "2026-12-01".to_owned(),
    ];

    for candidate in candidates {
        let len = candidate.chars().count();
        if min_len.is_some_and(|min| len < min) || max_len.is_some_and(|max| len > max) {
            continue;
        }
        if compiled.iter().all(|re| re.is_match(&candidate)) {
            return candidate;
        }
    }

    fit_string_length("example", min_len, max_len)
}

fn generate_example_number(
    is_integer: bool,
    min: Option<f64>,
    max: Option<f64>,
    step: Option<f64>,
) -> Number {
    let lo = min.unwrap_or(f64::NEG_INFINITY);
    let hi = max.unwrap_or(f64::INFINITY);
    let valid_step = step.filter(|s| s.is_finite() && *s > 0.0);

    let raw = if let Some(s) = valid_step {
        let base = if lo.is_finite() {
            (lo / s).ceil() * s
        } else if hi.is_finite() {
            (hi / s).floor() * s
        } else {
            s
        };
        if base <= hi && base >= lo {
            base
        } else if lo.is_finite() {
            lo
        } else {
            1.0
        }
    } else if 1.0 >= lo && 1.0 <= hi {
        1.0
    } else if lo.is_finite() && hi.is_finite() {
        let mid = (lo + hi) / 2.0;
        if is_integer {
            let c = lo.ceil();
            if c <= hi { c } else { mid.floor() }
        } else {
            mid
        }
    } else if lo.is_finite() {
        if is_integer { lo.ceil() } else { lo }
    } else if hi.is_finite() {
        if is_integer { hi.floor() } else { hi }
    } else {
        1.0
    };

    if is_integer {
        let rounded = raw.round();
        json_number(rounded).unwrap_or_else(|| 1.into())
    } else {
        json_number(raw).unwrap_or_else(|| 1.into())
    }
}

fn choose_asset_extension(allowed_mimes: &[String]) -> &'static str {
    let Some(first) = allowed_mimes.first() else {
        return "jpg";
    };
    match first.as_str() {
        "image/png" => "png",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "image/gif" => "gif",
        "application/pdf" => "pdf",
        "video/mp4" => "mp4",
        _ => "jpg",
    }
}

fn is_valid_hex_color(s: &str) -> bool {
    let Some(hex) = s.strip_prefix('#') else {
        return false;
    };
    matches!(hex.len(), 3 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::frontmatter::parse_frontmatter;
    use crate::schema::blueprint::BlueprintRegistry;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn build_validator(schema: &Value) -> jsonschema::Validator {
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(schema)
            .expect("schema must compile as valid Draft 2020-12")
    }

    fn write_file(root: &Path, rel: &str, contents: &str) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, contents).unwrap();
    }

    fn build_fixture_a_registry() -> (TempDir, BlueprintRegistry) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        write_file(
            root,
            "fieldsets/social_meta.yaml",
            r#"
handle: social_meta
title: Social Share Metadata
fields:
  - handle: share_image
    display: Share Image
    type: asset
    config:
      disk: public
      folder: og
    validate:
      - rule: allowed_mime_types
        types: ["image/jpeg", "image/png", "image/webp"]
  - handle: share_title
    display: Share Title
    type: text
    localizable: true
    show_when:
      truthy:
        field: share_image
"#,
        );

        write_file(
            root,
            "fieldsets/seo.yaml",
            r#"
handle: seo
title: SEO Settings
fields:
  - handle: title
    display: Meta Title
    type: text
    localizable: true
    validate:
      - rule: max_length
        value: 60
  - handle: description
    display: Meta Description
    type: textarea
    localizable: true
    validate:
      - rule: max_length
        value: 160
  - handle: noindex
    display: Exclude from Search Engines
    type: toggle
    default: false
  - handle: canonical_url
    display: Canonical URL
    type: text
    hide_when:
      equals:
        field: noindex
        value: true
    show_when:
      not:
        equals:
          field: root.featured
          value: false
    validate:
      - rule: url
  - import: social_meta
    prefix: og_
"#,
        );

        write_file(
            root,
            "blocks/hero.yaml",
            r##"
handle: hero
namespace: blocks
title: Hero Banner
icon: sparkles
color: "#C84E1D"
sections:
  main:
    display: Hero
    fields:
      - handle: headline
        display: Headline
        type: text
        required: true
        localizable: true
      - handle: cta_label
        display: CTA Label
        type: text
        localizable: true
      - handle: cta_url
        display: CTA URL
        type: text
        required: true
        show_when:
          truthy:
            field: cta_label
        validate:
          - rule: url
"##,
        );

        write_file(
            root,
            "blocks/callout.yaml",
            r#"
handle: callout
namespace: blocks
title: Callout Notice
sections:
  main:
    display: Callout
    fields:
      - handle: tone
        display: Tone
        type: select
        required: true
        default: info
        config:
          options: ["info", "warning", "tip"]
      - handle: body
        display: Callout Body
        type: markdown
        required: true
"#,
        );

        write_file(
            root,
            "blueprints/collections/articles/article.yaml",
            r##"
handle: article
namespace: collections/articles
title: Article
description: Long-form technical article covering all 18 Stoke fieldtypes.
icon: file-text
color: "#4F46E5"
sections:
  main:
    display: Content
    placement: main
    fields:
      - handle: title
        display: Title
        type: text
        required: true
        localizable: true
        validate:
          - rule: min_length
            value: 3
          - rule: max_length
            value: 120
      - handle: slug
        display: Slug
        type: slug
        required: true
        config:
          from: title
        validate:
          - rule: unique_in_collection
      - handle: excerpt
        display: Excerpt
        type: textarea
        localizable: true
      - handle: intro_md
        display: Intro Markdown
        type: markdown
        localizable: true
      - handle: content
        display: Rich Body (Aesop)
        type: aesop
        localizable: true
        config:
          sets: ["callout"]
      - handle: blocks
        display: Page Builder Blocks
        type: replicator
        config:
          blocks: ["hero", "callout"]
        validate:
          - rule: max_items
            value: 20
      - handle: code_example
        display: Code Example
        type: code
        config:
          language: rust
      - handle: author_note
        display: Author Card Group
        type: group
        config:
          fields:
            - handle: display_name
              display: Display Name
              type: text
              required: true
            - handle: contact_email
              display: Contact Email
              type: text
              validate:
                - rule: email
  sidebar:
    display: Metadata
    placement: sidebar
    fields:
      - handle: featured
        display: Featured Post
        type: toggle
        default: false
      - handle: read_minutes
        display: Estimated Read Minutes
        type: number
        config:
          integer: true
        validate:
          - rule: min
            value: 1
          - rule: max
            value: 180
      - handle: category
        display: Category
        type: select
        required: true
        config:
          options: ["engineering", "design", "releases"]
      - handle: optional_badge
        display: Optional Badge
        type: select
        config:
          options: ["new", "updated"]
      - handle: channels
        display: Distribution Channels
        type: checkboxes
        config:
          options: ["web", "rss", "newsletter"]
      - handle: publish_date
        display: Publish Date
        type: date
        config:
          time_enabled: false
      - handle: cover_image
        display: Cover Image
        type: asset
        config:
          disk: public
          folder: articles
        validate:
          - rule: allowed_mime_types
            types: ["image/jpeg", "image/png", "image/webp", "image/avif"]
      - handle: authors
        display: Authors
        type: entries
        config:
          collections: ["authors"]
        validate:
          - rule: min_items
            value: 1
      - handle: tags
        display: Tags
        type: terms
        config:
          taxonomies: ["tags"]
      - handle: external_link
        display: Primary Link
        type: link
      - handle: accent_color
        display: Accent Color
        type: color
  seo:
    display: SEO & Social
    placement: sidebar
    fields:
      - import: seo
        prefix: seo_
"##,
        );

        let registry = BlueprintRegistry::load_from_disk(root).unwrap();
        (dir, registry)
    }

    #[test]
    fn compiles_fixture_a_matching_fixture_e_and_validates_payloads() {
        let (_dir, registry) = build_fixture_a_registry();
        let bp = registry.get_blueprint("collections/articles/article").unwrap();
        let hints = GraphSchemaHints {
            collections: vec!["articles".into(), "authors".into()],
            taxonomies: vec!["tags".into()],
            disks: vec!["public".into()],
        };

        let schema = compile_blueprint_to_json_schema(
            bp,
            &registry.fieldsets,
            &registry.blocks,
            &hints,
        )
        .unwrap();

        // Fixture E assertions.
        assert_eq!(schema["$schema"], DRAFT_2020_12_SCHEMA_URI);
        assert_eq!(schema["title"], "Article");
        assert_eq!(
            schema["description"],
            "Long-form technical article covering all 18 Stoke fieldtypes."
        );
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["title", "slug", "category"]));

        // Exact declaration order preserved across sections and expanded seo_ fieldset.
        let prop_keys: Vec<&str> = schema["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            prop_keys,
            vec![
                "title",
                "slug",
                "excerpt",
                "intro_md",
                "content",
                "blocks",
                "code_example",
                "author_note",
                "featured",
                "read_minutes",
                "category",
                "optional_badge",
                "channels",
                "publish_date",
                "cover_image",
                "authors",
                "tags",
                "external_link",
                "accent_color",
                "seo_title",
                "seo_description",
                "seo_noindex",
                "seo_canonical_url",
                "seo_og_share_image",
                "seo_og_share_title",
            ]
        );

        // Slug constraints & x-stoke-unique
        assert_eq!(schema["properties"]["slug"]["pattern"], SLUG_PATTERN);
        assert_eq!(schema["properties"]["slug"]["x-stoke-unique"], true);

        // Optional select includes null in enum (Fixture E)
        assert_eq!(
            schema["properties"]["optional_badge"],
            json!({
                "type": ["string", "null"],
                "title": "Optional Badge",
                "enum": ["new", "updated", null]
            })
        );

        // Cover image MIME annotation & description
        assert_eq!(
            schema["properties"]["cover_image"]["description"],
            "Asset path on disk 'public', folder 'articles', allowed MIME: image/jpeg, image/png, image/webp, image/avif."
        );
        assert_eq!(
            schema["properties"]["cover_image"]["x-stoke-allowed-mimes"],
            json!(["image/jpeg", "image/png", "image/webp", "image/avif"])
        );

        // Replicator hero block cta_url conditional required annotation
        let hero_schema = &schema["properties"]["blocks"]["items"]["oneOf"][0];
        assert_eq!(hero_schema["required"], json!(["type", "headline"]));
        assert_eq!(hero_schema["additionalProperties"], false);
        assert_eq!(
            hero_schema["properties"]["cta_url"]["x-stoke-conditional-required"],
            true
        );
        assert_eq!(
            hero_schema["properties"]["cta_url"]["x-stoke-show-when"],
            json!({ "truthy": { "field": "cta_label" } })
        );
        assert_eq!(
            hero_schema["properties"]["cta_url"]["description"],
            "Conditionally required when cta_label is truthy."
        );

        // Compile Draft 2020-12 validator with format validation enabled.
        let validator = build_validator(&schema);

        // Minimal valid payload (only required fields).
        let minimal = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering"
        });
        assert!(validator.validate(&minimal).is_ok());

        // Full valid payload exercising all 18 fieldtypes.
        let full_valid = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "excerpt": null,
            "intro_md": "# Intro",
            "content": [
                { "kind": "prose", "node": { "type": "doc", "content": [] } },
                {
                    "kind": "set",
                    "id": "01J00000000000000000000001",
                    "type": "callout",
                    "enabled": true,
                    "values": { "tone": "tip", "body": "Watch this." }
                }
            ],
            "blocks": [
                {
                    "type": "hero",
                    "headline": "Build in Rust",
                    "cta_label": "Docs",
                    "cta_url": "/docs"
                },
                {
                    "id": "01J00000000000000000000002",
                    "type": "callout",
                    "enabled": false,
                    "tone": "warning",
                    "body": "Heads up"
                }
            ],
            "code_example": "fn main() {}",
            "author_note": {
                "display_name": "Ada",
                "contact_email": "ada@example.com"
            },
            "featured": true,
            "read_minutes": 10,
            "category": "engineering",
            "optional_badge": null,
            "channels": ["web", "rss"],
            "publish_date": "2026-12-01",
            "cover_image": "articles/hero.jpg",
            "authors": ["01J00000000000000000000099"],
            "tags": ["rust"],
            "external_link": {
                "kind": "entry",
                "entry_id": "01J00000000000000000000088",
                "label": "Related",
                "new_tab": false
            },
            "accent_color": "#C84E1D",
            "seo_title": "Hello Stoke",
            "seo_noindex": false,
            "seo_canonical_url": "https://example.com/hello-stoke"
        });
        assert!(
            validator.validate(&full_valid).is_ok(),
            "expected full valid payload to pass: {:?}",
            validator.iter_errors(&full_valid).collect::<Vec<_>>()
        );

        // Markdown convenience input on Aesop is also accepted.
        let aesop_markdown = json!({
            "title": "Markdown Aesop",
            "slug": "markdown-aesop",
            "category": "design",
            "content": "# Plain Markdown\n\nConverted on save."
        });
        assert!(validator.validate(&aesop_markdown).is_ok());

        // Reject unknown root field (additionalProperties: false).
        let extra_root = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "undeclared": true
        });
        assert!(!validator.is_valid(&extra_root));

        // Reject unknown field inside group.
        let extra_group = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "author_note": { "display_name": "Ada", "extra": 1 }
        });
        assert!(!validator.is_valid(&extra_group));

        // Reject invalid email, date, color, url, slug, and enum.
        let invalid_email = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "author_note": { "display_name": "Ada", "contact_email": "not-an-email" }
        });
        assert!(!validator.is_valid(&invalid_email));

        let invalid_date = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "publish_date": "12/01/2026"
        });
        assert!(!validator.is_valid(&invalid_date));

        let invalid_color = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "accent_color": "red"
        });
        assert!(!validator.is_valid(&invalid_color));

        let invalid_url = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "blocks": [{ "type": "hero", "headline": "Hi", "cta_url": "not-a-url" }]
        });
        assert!(!validator.is_valid(&invalid_url));

        // Reject unknown replicator block type & unknown block field.
        let unknown_block = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "blocks": [{ "type": "unknown_block" }]
        });
        assert!(!validator.is_valid(&unknown_block));

        let extra_block_field = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "blocks": [{ "type": "callout", "tone": "info", "body": "Hi", "extra": 1 }]
        });
        assert!(!validator.is_valid(&extra_block_field));

        // Reject invalid Aesop set or extra field on Aesop set values.
        let invalid_aesop_set = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "content": [{ "kind": "set", "type": "callout", "values": { "tone": "invalid", "body": "x" } }]
        });
        assert!(!validator.is_valid(&invalid_aesop_set));

        // Reject wrong Link discriminator fields (e.g. email branch with new_tab).
        let invalid_link = json!({
            "title": "Hello Stoke",
            "slug": "hello-stoke",
            "category": "engineering",
            "external_link": { "kind": "email", "email": "ada@example.com", "new_tab": true }
        });
        assert!(!validator.is_valid(&invalid_link));
    }

    #[test]
    fn enforces_optional_enum_null_on_text_slug_code_and_excludes_null_from_array_items_enum() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: enum_test
namespace: collections/test
title: Enum Test
sections:
  main:
    display: Main
    fields:
      - handle: opt_text_enum
        display: Optional Text Enum
        type: text
        validate:
          - rule: allowed_values
            values: ["alpha", "beta"]
      - handle: req_slug_enum
        display: Required Slug Enum
        type: slug
        required: true
        validate:
          - rule: allowed_values
            values: ["one", "two"]
      - handle: opt_code_enum
        display: Optional Code Enum
        type: code
        validate:
          - rule: allowed_values
            values: ["json", "yaml"]
      - handle: opt_multi_select
        display: Optional Multi Select
        type: select
        config:
          multiple: true
          options:
            draft: Draft Label
            live: Live Label
        validate:
          - rule: allowed_values
            values: ["live", "other"]
"#,
        )
        .unwrap();

        let empty_fs = HashMap::new();
        let empty_blocks = HashMap::new();
        let schema = compile_blueprint_to_json_schema(
            &bp,
            &empty_fs,
            &empty_blocks,
            &GraphSchemaHints::default(),
        )
        .unwrap();

        assert_eq!(
            schema["properties"]["opt_text_enum"]["enum"],
            json!(["alpha", "beta", null])
        );
        assert_eq!(
            schema["properties"]["req_slug_enum"]["enum"],
            json!(["one", "two"])
        );
        assert_eq!(
            schema["properties"]["opt_code_enum"]["enum"],
            json!(["json", "yaml", null])
        );
        // Multi-select intersects config.options with AllowedValues and keeps items.enum string-only.
        assert_eq!(
            schema["properties"]["opt_multi_select"]["type"],
            json!(["array", "null"])
        );
        assert_eq!(
            schema["properties"]["opt_multi_select"]["items"]["enum"],
            json!(["live"])
        );

        let validator = build_validator(&schema);
        assert!(
            validator
                .validate(&json!({
                    "req_slug_enum": "one",
                    "opt_text_enum": null,
                    "opt_code_enum": null,
                    "opt_multi_select": null
                }))
                .is_ok()
        );
        assert!(
            !validator.is_valid(&json!({
                "req_slug_enum": "one",
                "opt_multi_select": [null]
            }))
        );
        assert!(
            !validator.is_valid(&json!({
                "req_slug_enum": "one",
                "opt_multi_select": ["draft"]
            }))
        );
        assert!(
            validator
                .validate(&json!({
                    "req_slug_enum": "two",
                    "opt_multi_select": ["live"]
                }))
                .is_ok()
        );
    }

    #[test]
    fn handles_replicator_omitted_vs_empty_blocks_and_aesop_no_markdown() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: containers
namespace: collections/test
title: Containers
sections:
  main:
    display: Main
    fields:
      - handle: open_rep
        display: Open Replicator
        type: replicator
      - handle: closed_rep
        display: Closed Replicator
        type: replicator
        config:
          blocks: []
      - handle: strict_aesop
        display: Strict Aesop
        type: aesop
        required: true
        config:
          allow_markdown_input: false
          sets: []
      - handle: published_dt
        display: Published DateTime
        type: date
        required: true
        config:
          time_enabled: true
"#,
        )
        .unwrap();

        let schema = compile_blueprint_to_json_schema(
            &bp,
            &HashMap::new(),
            &HashMap::new(),
            &GraphSchemaHints::default(),
        )
        .unwrap();

        // Omitted blocks -> fallback object with additionalProperties: true
        assert_eq!(
            schema["properties"]["open_rep"]["items"]["additionalProperties"],
            true
        );
        // Explicit empty blocks: [] -> items: false
        assert_eq!(schema["properties"]["closed_rep"]["items"], false);
        // allow_markdown_input: false -> direct array schema (no oneOf string branch)
        assert_eq!(schema["properties"]["strict_aesop"]["type"], "array");
        assert_eq!(schema["properties"]["published_dt"]["format"], "date-time");

        let validator = build_validator(&schema);
        assert!(
            validator
                .validate(&json!({
                    "open_rep": [{ "type": "anything", "custom_key": 123 }],
                    "closed_rep": [],
                    "strict_aesop": [{ "kind": "prose", "node": { "type": "doc" } }],
                    "published_dt": "2026-12-01T14:30:00Z"
                }))
                .is_ok()
        );
        // Non-empty closed_rep fails because items: false
        assert!(
            !validator.is_valid(&json!({
                "closed_rep": [{ "type": "hero" }],
                "strict_aesop": [],
                "published_dt": "2026-12-01T14:30:00Z"
            }))
        );
        // String markdown rejected when allow_markdown_input: false
        assert!(
            !validator.is_valid(&json!({
                "strict_aesop": "# Not allowed",
                "published_dt": "2026-12-01T14:30:00Z"
            }))
        );
        // Invalid date-time rejected when should_validate_formats(true)
        assert!(
            !validator.is_valid(&json!({
                "strict_aesop": [],
                "published_dt": "2026-12-01"
            }))
        );
    }

    #[test]
    fn enriches_relation_and_asset_descriptions_from_graph_hints_and_validates_all_rules() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: hints_rules
namespace: collections/test
title: Hints and Rules
sections:
  main:
    display: Main
    fields:
      - handle: related_entries
        display: Related Entries
        type: entries
      - handle: related_terms
        display: Related Terms
        type: terms
      - handle: hero_asset
        display: Hero Asset
        type: asset
      - handle: price
        display: Price
        type: number
        required: true
        config:
          step: 0.5
        validate:
          - rule: min
            value: 1.0
          - rule: max
            value: 100.0
      - handle: code
        display: Promo Code
        type: text
        required: true
        validate:
          - rule: regex
            pattern: "^[A-Z]{3}-[0-9]{3}$"
            message: Must be three uppercase letters, hyphen, three digits.
"#,
        )
        .unwrap();

        let hints = GraphSchemaHints {
            collections: vec!["articles".into(), "pages".into()],
            taxonomies: vec!["tags".into()],
            disks: vec!["public".into(), "private".into()],
        };

        let schema =
            compile_blueprint_to_json_schema(&bp, &HashMap::new(), &HashMap::new(), &hints)
                .unwrap();

        assert!(
            schema["properties"]["related_entries"]["description"]
                .as_str()
                .unwrap()
                .contains("articles, pages")
        );
        assert!(
            schema["properties"]["related_terms"]["description"]
                .as_str()
                .unwrap()
                .contains("tags")
        );
        assert!(
            schema["properties"]["hero_asset"]["description"]
                .as_str()
                .unwrap()
                .contains("public, private")
        );
        assert_eq!(schema["properties"]["price"]["multipleOf"], 0.5);
        assert_eq!(schema["properties"]["price"]["minimum"], 1);
        assert_eq!(schema["properties"]["price"]["maximum"], 100);
        assert_eq!(schema["properties"]["code"]["pattern"], "^[A-Z]{3}-[0-9]{3}$");

        let validator = build_validator(&schema);
        assert!(
            validator
                .validate(&json!({ "price": 12.5, "code": "ABC-123" }))
                .is_ok()
        );
        assert!(
            !validator.is_valid(&json!({ "price": 12.3, "code": "ABC-123" }))
        );
        assert!(
            !validator.is_valid(&json!({ "price": 12.5, "code": "abc-123" }))
        );
    }

    #[test]
    fn generates_deterministic_example_frontmatter_validating_against_compiled_schema() {
        let (_dir, registry) = build_fixture_a_registry();
        let bp = registry.get_blueprint("collections/articles/article").unwrap();

        let yaml1 =
            generate_example_frontmatter_yaml(bp, &registry.fieldsets, &registry.blocks).unwrap();
        let yaml2 =
            generate_example_frontmatter_yaml(bp, &registry.fieldsets, &registry.blocks).unwrap();
        assert_eq!(yaml1, yaml2, "example frontmatter generation must be deterministic");

        let parsed = parse_frontmatter(&yaml1).unwrap();
        // System keys must appear in canonical SYSTEM_KEYS order first.
        let keys: Vec<&str> = parsed.data.keys().map(String::as_str).collect();
        assert_eq!(
            &keys[..SYSTEM_KEYS.len()],
            SYSTEM_KEYS,
            "expected canonical SYSTEM_KEYS prefix, got: {keys:?}"
        );

        // Strip non-blueprint system envelope keys before jsonschema validation (`SPEC.md §6.2.5`).
        let declared_handles: HashSet<String> = bp
            .resolve_fields(&registry.fieldsets, &registry.blocks)
            .unwrap()
            .into_iter()
            .map(|rf| rf.field.handle)
            .collect();

        let mut blueprint_data = Map::new();
        for (k, v) in &parsed.data {
            if declared_handles.contains(k) {
                blueprint_data.insert(k.clone(), v.clone());
            }
        }

        let schema = compile_blueprint_to_json_schema(
            bp,
            &registry.fieldsets,
            &registry.blocks,
            &GraphSchemaHints::default(),
        )
        .unwrap();
        let validator = build_validator(&schema);
        let instance = Value::Object(blueprint_data);
        let errors: Vec<String> = validator
            .iter_errors(&instance)
            .map(|e| format!("{} at {}", e, e.instance_path()))
            .collect();
        assert!(
            errors.is_empty(),
            "generated example frontmatter failed compiled JSON Schema validation:\n{yaml1}\nErrors: {errors:?}"
        );
    }

    #[test]
    fn example_generator_honors_defaults_and_constraints_without_declared_slug() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: landing_page
namespace: collections/pages
title: Landing Page
sections:
  main:
    display: Main
    fields:
      - handle: headline
        display: Headline
        type: text
        required: true
        default: Welcome Home
        validate:
          - rule: min_length
            value: 5
          - rule: max_length
            value: 30
      - handle: contact_email
        display: Contact Email
        type: text
        required: true
        validate:
          - rule: email
      - handle: cta_url
        display: CTA URL
        type: text
        required: true
        validate:
          - rule: url
      - handle: priority
        display: Priority
        type: number
        required: true
        config:
          integer: true
        validate:
          - rule: min
            value: 5
          - rule: max
            value: 10
      - handle: theme_color
        display: Theme Color
        type: color
        required: true
      - handle: go_live
        display: Go Live
        type: date
        required: true
        config:
          time_enabled: true
"#,
        )
        .unwrap();

        let yaml =
            generate_example_frontmatter_yaml(&bp, &HashMap::new(), &HashMap::new()).unwrap();
        let parsed = parse_frontmatter(&yaml).unwrap();

        assert_eq!(parsed.data.get("headline"), Some(&json!("Welcome Home")));
        assert_eq!(parsed.data.get("slug"), Some(&json!("landing-page")));

        // Strip system envelope keys not declared in blueprint (`id`, `blueprint`, `title`, `slug`, `status`, `published_at`).
        let declared: HashSet<String> = bp
            .resolve_fields(&HashMap::new(), &HashMap::new())
            .unwrap()
            .into_iter()
            .map(|rf| rf.field.handle)
            .collect();
        let mut instance_map = Map::new();
        for (k, v) in &parsed.data {
            if declared.contains(k) {
                instance_map.insert(k.clone(), v.clone());
            }
        }

        let schema = compile_blueprint_to_json_schema(
            &bp,
            &HashMap::new(),
            &HashMap::new(),
            &GraphSchemaHints::default(),
        )
        .unwrap();
        let validator = build_validator(&schema);
        let instance = Value::Object(instance_map);
        assert!(
            validator.validate(&instance).is_ok(),
            "errors: {:?}",
            validator.iter_errors(&instance).collect::<Vec<_>>()
        );
    }

    #[test]
    fn handles_hide_when_combined_conditions_multiple_patterns_and_is_multiple_precedence() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: edge_cases
namespace: collections/test
title: Edge Cases
sections:
  main:
    display: Main
    fields:
      - handle: archived
        display: Archived
        type: toggle
      - handle: reason
        display: Archive Reason
        type: text
        required: true
        show_when:
          truthy:
            field: archived
        hide_when:
          equals:
            field: slug_extra
            value: skip
      - handle: opt_hint
        display: Optional Hint
        type: text
        show_when:
          truthy:
            field: archived
      - handle: slug_extra
        display: Slug With Regex
        type: slug
        validate:
          - rule: regex
            pattern: "^[a-z]+-[0-9]+$"
      - handle: multi_asset
        display: Gallery
        type: asset
        config:
          max_items: 3
      - handle: single_entry
        display: Primary Author
        type: entries
        config:
          max_items: 1
      - handle: single_term
        display: Primary Tag
        type: terms
        config:
          multiple: false
"#,
        )
        .unwrap();

        let schema = compile_blueprint_to_json_schema(
            &bp,
            &HashMap::new(),
            &HashMap::new(),
            &GraphSchemaHints::default(),
        )
        .unwrap();

        // Required conditional field is omitted from root `required` and carries annotations.
        assert_eq!(schema["required"], json!([]));
        assert_eq!(
            schema["properties"]["reason"]["x-stoke-conditional-required"],
            true
        );
        assert!(schema["properties"]["reason"]["x-stoke-show-when"].is_object());
        assert!(schema["properties"]["reason"]["x-stoke-hide-when"].is_object());
        assert!(
            schema["properties"]["reason"]["description"]
                .as_str()
                .unwrap()
                .contains("Conditionally required when")
        );

        // Non-required conditional field must NOT emit x-stoke-conditional-required.
        assert!(schema["properties"]["opt_hint"].get("x-stoke-conditional-required").is_none());
        assert!(schema["properties"]["opt_hint"]["x-stoke-show-when"].is_object());

        // Slug + extra Regex emits allOf with both patterns while permitting null.
        assert!(schema["properties"]["slug_extra"]["allOf"].is_array());
        assert_eq!(schema["properties"]["slug_extra"]["type"], json!(["string", "null"]));

        // is_multiple precedence
        assert_eq!(schema["properties"]["multi_asset"]["type"], json!(["array", "null"]));
        assert_eq!(schema["properties"]["single_entry"]["type"], json!(["string", "null"]));
        assert_eq!(schema["properties"]["single_term"]["type"], json!(["string", "null"]));

        let validator = build_validator(&schema);
        assert!(
            validator
                .validate(&json!({
                    "slug_extra": "abc-123",
                    "multi_asset": ["a.jpg", "b.jpg"],
                    "single_entry": "01J00000000000000000000001",
                    "single_term": "rust"
                }))
                .is_ok()
        );
        assert!(
            !validator.is_valid(&json!({
                "slug_extra": "ABC-123"
            }))
        );
        assert!(
            !validator.is_valid(&json!({
                "slug_extra": "onlyletters"
            }))
        );
    }

    #[test]
    fn propagates_missing_block_and_circular_block_errors() {
        let bp_missing = Blueprint::from_yaml_str(
            r#"
handle: missing_blk
namespace: collections/test
title: Missing Block
sections:
  main:
    display: Main
    fields:
      - handle: rep
        display: Rep
        type: replicator
        config:
          blocks: ["nope"]
"#,
        )
        .unwrap();

        assert!(matches!(
            compile_blueprint_to_json_schema(
                &bp_missing,
                &HashMap::new(),
                &HashMap::new(),
                &GraphSchemaHints::default()
            ),
            Err(BlueprintError::MissingBlock { ref handle, .. }) if handle == "nope"
        ));

        let block_a = Arc::new(
            Blueprint::from_yaml_str(
                r#"
handle: block_a
namespace: blocks
title: Block A
sections:
  main:
    display: Main
    fields:
      - handle: nested
        display: Nested
        type: replicator
        config:
          blocks: ["block_b"]
"#,
            )
            .unwrap(),
        );
        let block_b = Arc::new(
            Blueprint::from_yaml_str(
                r#"
handle: block_b
namespace: blocks
title: Block B
sections:
  main:
    display: Main
    fields:
      - handle: inner
        display: Inner
        type: aesop
        config:
          sets: ["block_a"]
"#,
            )
            .unwrap(),
        );

        let mut blocks = HashMap::new();
        blocks.insert("block_a".to_owned(), block_a);
        blocks.insert("block_b".to_owned(), block_b);

        let bp_cycle = Blueprint::from_yaml_str(
            r#"
handle: cycle_bp
namespace: collections/test
title: Cycle BP
sections:
  main:
    display: Main
    fields:
      - handle: body
        display: Body
        type: replicator
        config:
          blocks: ["block_a"]
"#,
        )
        .unwrap();

        assert!(matches!(
            compile_blueprint_to_json_schema(
                &bp_cycle,
                &HashMap::new(),
                &blocks,
                &GraphSchemaHints::default()
            ),
            Err(BlueprintError::CircularBlockReference { .. })
        ));
    }

    #[test]
    fn example_email_with_short_length_bounds_passes_jsonschema_and_runtime_validator() {
        use crate::schema::field_value::FieldValue;
        use crate::validation::{ValidationContext, validate_data};

        let bp = Blueprint::from_yaml_str(
            r#"
handle: short_emails
namespace: collections/test
title: Short Emails
sections:
  main:
    display: Main
    fields:
      - handle: short_email
        display: Short Email
        type: text
        required: true
        validate:
          - rule: email
          - rule: max_length
            value: 10
      - handle: bounded_email
        display: Bounded Email
        type: text
        required: true
        validate:
          - rule: email
          - rule: min_length
            value: 8
          - rule: max_length
            value: 12
"#,
        )
        .unwrap();

        let empty_fs = HashMap::new();
        let empty_blocks = HashMap::new();
        let yaml = generate_example_frontmatter_yaml(&bp, &empty_fs, &empty_blocks).unwrap();
        let parsed = parse_frontmatter(&yaml).unwrap();

        let short_email = parsed
            .data
            .get("short_email")
            .and_then(Value::as_str)
            .unwrap();
        let bounded_email = parsed
            .data
            .get("bounded_email")
            .and_then(Value::as_str)
            .unwrap();
        assert_eq!(short_email, "a@b.co");
        assert_eq!(bounded_email, "aaa@b.co");

        let declared: HashSet<String> = bp
            .resolve_fields(&empty_fs, &empty_blocks)
            .unwrap()
            .into_iter()
            .map(|rf| rf.field.handle)
            .collect();
        let mut json_map = Map::new();
        let mut fv_map = IndexMap::new();
        for (k, v) in &parsed.data {
            if declared.contains(k) {
                json_map.insert(k.clone(), v.clone());
                fv_map.insert(k.clone(), FieldValue::from_json_value(v).unwrap());
            }
        }

        let schema = compile_blueprint_to_json_schema(
            &bp,
            &empty_fs,
            &empty_blocks,
            &GraphSchemaHints::default(),
        )
        .unwrap();
        let validator = build_validator(&schema);
        let instance = Value::Object(json_map);
        assert!(
            validator.validate(&instance).is_ok(),
            "jsonschema errors: {:?}",
            validator.iter_errors(&instance).collect::<Vec<_>>()
        );

        let ctx = ValidationContext::new(&empty_fs, &empty_blocks).with_strict(true);
        let diagnostics = validate_data(&bp, &fv_map, &ctx);
        assert!(
            diagnostics.is_empty(),
            "runtime validation diagnostics: {diagnostics:?}"
        );
    }

    #[test]
    fn example_generator_resolves_forward_show_when_and_hide_when_in_declaration_order() {
        use crate::schema::field_value::FieldValue;
        use crate::validation::{ValidationContext, validate_data};

        let bp = Blueprint::from_yaml_str(
            r#"
handle: forward_conditions
namespace: collections/test
title: Forward Conditions
sections:
  main:
    display: Main
    fields:
      - handle: external_url
        display: External URL
        type: text
        required: true
        show_when:
          equals:
            field: kind
            value: external
        validate:
          - rule: url
      - handle: internal_note
        display: Internal Note
        type: text
        required: true
        hide_when:
          equals:
            field: kind
            value: external
      - handle: kind
        display: Kind
        type: select
        required: true
        default: external
        config:
          options: ["internal", "external"]
"#,
        )
        .unwrap();

        let empty_fs = HashMap::new();
        let empty_blocks = HashMap::new();
        let yaml = generate_example_frontmatter_yaml(&bp, &empty_fs, &empty_blocks).unwrap();
        let parsed = parse_frontmatter(&yaml).unwrap();

        assert!(parsed.data.contains_key("external_url"));
        assert!(!parsed.data.contains_key("internal_note"));
        assert_eq!(parsed.data.get("kind"), Some(&json!("external")));

        // Verify exact declaration order for blueprint keys after system keys.
        let bp_keys: Vec<&str> = parsed
            .data
            .keys()
            .map(String::as_str)
            .filter(|k| !SYSTEM_KEYS.contains(k))
            .collect();
        assert_eq!(bp_keys, vec!["external_url", "kind"]);

        let declared: HashSet<String> = bp
            .resolve_fields(&empty_fs, &empty_blocks)
            .unwrap()
            .into_iter()
            .map(|rf| rf.field.handle)
            .collect();
        let mut json_map = Map::new();
        let mut fv_map = IndexMap::new();
        for (k, v) in &parsed.data {
            if declared.contains(k) {
                json_map.insert(k.clone(), v.clone());
                fv_map.insert(k.clone(), FieldValue::from_json_value(v).unwrap());
            }
        }

        let schema = compile_blueprint_to_json_schema(
            &bp,
            &empty_fs,
            &empty_blocks,
            &GraphSchemaHints::default(),
        )
        .unwrap();
        let validator = build_validator(&schema);
        let instance = Value::Object(json_map);
        assert!(
            validator.validate(&instance).is_ok(),
            "jsonschema errors: {:?}",
            validator.iter_errors(&instance).collect::<Vec<_>>()
        );

        let ctx = ValidationContext::new(&empty_fs, &empty_blocks).with_strict(true);
        let diagnostics = validate_data(&bp, &fv_map, &ctx);
        assert!(
            diagnostics.is_empty(),
            "runtime validation diagnostics: {diagnostics:?}"
        );
    }

    #[test]
    fn example_generator_skips_default_violating_number_step_constraint() {
        let bp = Blueprint::from_yaml_str(
            r#"
handle: stepped_default
namespace: collections/test
title: Stepped Default
sections:
  main:
    display: Main
    fields:
      - handle: price
        display: Price
        type: number
        required: true
        default: 1.3
        config:
          step: 0.5
        validate:
          - rule: min
            value: 1.0
"#,
        )
        .unwrap();

        let empty_fs = HashMap::new();
        let empty_blocks = HashMap::new();
        let yaml = generate_example_frontmatter_yaml(&bp, &empty_fs, &empty_blocks).unwrap();
        let parsed = parse_frontmatter(&yaml).unwrap();
        let schema = compile_blueprint_to_json_schema(
            &bp,
            &empty_fs,
            &empty_blocks,
            &GraphSchemaHints::default(),
        )
        .unwrap();
        let validator = build_validator(&schema);
        let instance = json!({ "price": parsed.data["price"] });
        assert!(
            validator.validate(&instance).is_ok(),
            "expected step-valid example number, got: {instance}"
        );
    }
}
