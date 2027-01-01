//! Minimal-diff edits to hand-authored YAML files.
//!
//! Re-serializing a whole config drops comments and writes every default value. These helpers edit
//! only the lines that change, then parse the result and compare it with the intended value. When a
//! file is written in a style they can't edit safely, they fall back to serializing the document.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::codec::frontmatter_serializer_options;
use crate::config::{ConfigError, StokeConfig, config_yaml_options};
use crate::models::parse_yaml_mapping;
use crate::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, SectionPlacement,
};
use crate::store::StoreError;
use crate::store::readback::{exceeded_model_limit, unstorable};

/// Sets (`Some`) or removes (`None`) top-level keys in a YAML mapping, leaving every other line as is.
pub(super) fn patch_yaml_mapping(
    raw: &str,
    changes: &[(String, Option<Value>)],
) -> Result<String, StoreError> {
    let mut expected = parse_yaml_mapping(raw, None, "YAML root must be a mapping")?;
    let mut patched = raw.to_owned();
    for (key, value) in changes {
        match value {
            Some(value) => {
                expected.insert(key.clone(), value.clone());
            }
            None => {
                expected.shift_remove(key);
            }
        }
        patched = patch_key(&patched, key, value.as_ref())?;
    }

    let matches = parse_yaml_mapping(&patched, None, "YAML root must be a mapping")
        .is_ok_and(|parsed| parsed == expected);
    if matches {
        return Ok(patched);
    }
    let rewritten = to_yaml(&expected)?;
    match parse_yaml_mapping(&rewritten, None, "YAML root must be a mapping") {
        Ok(parsed) if parsed == expected => Ok(rewritten),
        _ => Err(unstorable("data", exceeded_model_limit(&rewritten))),
    }
}

fn patch_key(raw: &str, key: &str, value: Option<&Value>) -> Result<String, StoreError> {
    let rendered = match value {
        Some(value) => {
            let mut single = Map::new();
            single.insert(key.to_owned(), value.clone());
            to_yaml(&single)?
        }
        None => String::new(),
    };

    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let Some(start) = lines
        .iter()
        .position(|line| top_level_key(line).as_deref() == Some(key))
    else {
        let mut out = raw.to_owned();
        if !rendered.is_empty() && !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&rendered);
        return Ok(out);
    };

    let mut end = start + 1;
    for (idx, line) in lines.iter().enumerate().skip(start + 1) {
        let first = line.chars().next();
        let continues = matches!(first, Some(' ' | '\t'))
            || line.starts_with("- ")
            || line.trim_end() == "-";
        if continues && !line.trim().is_empty() {
            end = idx + 1;
        } else if !(line.trim().is_empty() || line.starts_with('#')) {
            break;
        }
    }
    Ok(format!(
        "{}{rendered}{}",
        lines[..start].concat(),
        lines[end..].concat()
    ))
}

/// Appends `field` to a section of a Blueprint file.
///
/// Returns the new file text and the Blueprint it parses to. Uses the first sidebar section, then
/// the first section of any kind.
pub(super) fn append_blueprint_field(
    raw: &str,
    field: &FieldDefinition,
    field_config: &Value,
) -> Result<(String, Blueprint), StoreError> {
    let mut expected = Blueprint::from_yaml_str(raw)?;
    let section_key = expected
        .sections
        .iter()
        .find(|(_, section)| section.placement == SectionPlacement::Sidebar)
        .or_else(|| expected.sections.first())
        .map_or_else(|| "main".to_owned(), |(key, _)| key.clone());
    expected
        .sections
        .entry(section_key.clone())
        .or_insert_with(|| BlueprintSection {
            display: "Main".to_owned(),
            placement: SectionPlacement::Main,
            fields: Vec::new(),
        })
        .fields
        .push(BlueprintFieldEntry::Inline(field.clone()));

    if let Some(patched) = insert_section_item(raw, &section_key, &to_yaml(field_config)?)
        && Blueprint::from_yaml_str(&patched).is_ok_and(|parsed| parsed == expected)
    {
        return Ok((patched, expected));
    }
    let rewritten = to_yaml(&expected)?;
    if Blueprint::from_yaml_str(&rewritten).is_ok_and(|parsed| parsed == expected) {
        Ok((rewritten, expected))
    } else {
        Err(unstorable("data", exceeded_model_limit(&rewritten)))
    }
}

fn insert_section_item(raw: &str, section_key: &str, item_yaml: &str) -> Option<String> {
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let sections = lines
        .iter()
        .position(|line| top_level_key(line).as_deref() == Some("sections"))?;
    let (section_start, section_end) = child_block(&lines, sections + 1, lines.len(), section_key)?;
    let (fields_start, fields_end) = child_block(&lines, section_start, section_end, "fields")?;

    let content = |line: &&str| !line.trim().is_empty() && !line.trim_start().starts_with('#');
    let first_item = lines[fields_start..fields_end].iter().find(|l| content(l))?;
    if !first_item.trim_start().starts_with("- ") {
        return None;
    }
    let pad = " ".repeat(indent(first_item));
    let insert_at = (fields_start..fields_end).rfind(|&i| content(&lines[i]))? + 1;

    let mut out = lines[..insert_at].concat();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    for (idx, line) in item_yaml.lines().enumerate() {
        let marker = if idx == 0 { "- " } else { "  " };
        out.push_str(&format!("{pad}{marker}{line}\n"));
    }
    out.push_str(&lines[insert_at..].concat());
    Some(out)
}

/// Finds `key:` among the direct children in `lines[from..to]` and returns its body's line range.
fn child_block(lines: &[&str], from: usize, to: usize, key: &str) -> Option<(usize, usize)> {
    let content = |line: &str| !line.trim().is_empty() && !line.trim_start().starts_with('#');
    let level = lines[from..to].iter().find(|l| content(l)).map(|l| indent(l))?;
    if level == 0 {
        return None;
    }
    let start = (from..to).find(|&i| {
        content(lines[i])
            && indent(lines[i]) == level
            && top_level_key(lines[i].trim_start()).as_deref() == Some(key)
    })?;
    // A list may sit at the same indentation as its key.
    let end = (start + 1..to)
        .find(|&i| {
            content(lines[i])
                && (indent(lines[i]) < level
                    || (indent(lines[i]) == level && !lines[i].trim_start().starts_with("- ")))
        })
        .unwrap_or(to);
    Some((start + 1, end))
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// Returns the mapping key when `line` starts one at column zero.
fn top_level_key(line: &str) -> Option<String> {
    let first = line.chars().next()?;
    if first.is_whitespace() || matches!(first, '#' | '-' | '{' | '[' | '}' | ']' | '%' | '?') {
        return None;
    }
    let (key, rest) = if matches!(first, '"' | '\'') {
        let close = line[1..].find(first)? + 1;
        (&line[1..close], &line[close + 1..])
    } else {
        let colon = line
            .char_indices()
            .find(|&(i, c)| {
                c == ':' && line[i + 1..].chars().next().is_none_or(char::is_whitespace)
            })
            .map(|(i, _)| i)?;
        (&line[..colon], &line[colon..])
    };
    rest.trim_start()
        .starts_with(':')
        .then(|| key.trim_end().to_owned())
}

fn to_yaml(value: &impl Serialize) -> Result<String, StoreError> {
    let mut yaml = serde_saphyr::to_string_with_options(value, frontmatter_serializer_options())?;
    if !yaml.ends_with('\n') {
        yaml.push('\n');
    }
    Ok(yaml)
}

// =============================================================================
// Surgical `config/stoke.yaml` Patching
// =============================================================================

#[derive(Debug, Clone)]
struct SiteRewriteEntry {
    /// Index in the previous `sites` sequence when the site is completely unchanged.
    unchanged_source_index: Option<usize>,
    /// Minimal ordered mapping for this site (with `None` optional fields omitted).
    value: Map<String, Value>,
}

#[derive(Debug, Clone)]
enum ConfigEdit {
    /// Set or replace a scalar, sequence, or nested mapping at `path`.
    SetPath { path: Vec<String>, value: Value },
    /// Delete a mapping key at `path` (cleaning up any ancestor mapping left empty).
    DeletePath { path: Vec<String> },
    /// Surgically edit or delete a single field inside `sites[index]`.
    PatchSiteField {
        index: usize,
        key: String,
        value: Option<Value>,
    },
    /// Replace the `sites` sequence (preserving raw slices for unchanged items when possible).
    ReplaceSites(Vec<SiteRewriteEntry>),
}

/// Patches `config/stoke.yaml` so only keys that actually changed between `before` and `after`
/// are written, keeping existing key order, quoting, and comments intact and never injecting
/// omitted struct defaults.
///
/// Always verifies that the resulting YAML parses cleanly back to `after` (and matches the
/// minimal expected raw YAML mapping). If the file uses a YAML syntax that the line-level patcher
/// cannot edit safely (such as inline flow mappings `{ ... }` or anchors), falls back to
/// serializing the minimal patched raw mapping (still without injecting omitted defaults).
pub(super) fn patch_stoke_config_yaml(
    raw: &str,
    before: &StokeConfig,
    after: &StokeConfig,
) -> Result<String, StoreError> {
    let raw_doc = parse_raw_config_mapping(raw)?;
    if before == after {
        if raw.trim().is_empty() && !raw.contains('#') {
            return Ok("{}\n".to_owned());
        }
        return Ok(raw.to_owned());
    }

    let before_val = serde_json::to_value(before).map_err(ConfigError::Deserialize)?;
    let after_val = serde_json::to_value(after).map_err(ConfigError::Deserialize)?;
    let (Some(before_map), Some(after_map)) = (before_val.as_object(), after_val.as_object()) else {
        return Err(StoreError::Config(ConfigError::InvalidRootType));
    };

    let mut expected_doc = raw_doc.clone();
    let mut edits = Vec::new();
    diff_fixed_mapping(
        &[],
        &mut expected_doc,
        before_map,
        after_map,
        &mut edits,
    );

    if let Some(patched) = apply_config_edits_surgically(raw, &edits)
        && verify_patched_config(&patched, &expected_doc, after)
    {
        return Ok(patched);
    }

    // Fallback: serialize ONLY the minimal patched raw mapping (preserves existing key order and
    // never dumps omitted defaults from `StokeConfig::default()`).
    let rewritten = if expected_doc.is_empty() {
        "{}\n".to_owned()
    } else {
        to_yaml(&expected_doc)?
    };
    if !verify_patched_config(&rewritten, &expected_doc, after) {
        return Err(StoreError::Config(ConfigError::InvalidField {
            field: "config/stoke.yaml",
            message: "patched configuration did not round-trip to expected state".to_owned(),
        }));
    }
    Ok(rewritten)
}

fn parse_raw_config_mapping(raw: &str) -> Result<Map<String, Value>, StoreError> {
    if raw.lines().all(|line| {
        let trimmed = line.trim();
        trimmed.is_empty() || trimmed.starts_with('#')
    }) {
        return Ok(Map::new());
    }
    let parsed: Value = serde_saphyr::from_str_with_options(raw, config_yaml_options())
        .map_err(ConfigError::YamlParse)?;
    match parsed {
        Value::Null => Ok(Map::new()),
        Value::Object(map) => Ok(map),
        _ => Err(StoreError::Config(ConfigError::InvalidRootType)),
    }
}

fn verify_patched_config(
    yaml: &str,
    expected_doc: &Map<String, Value>,
    expected_cfg: &StokeConfig,
) -> bool {
    let Ok(parsed_raw) = parse_raw_config_mapping(yaml) else {
        return false;
    };
    if parsed_raw != *expected_doc {
        return false;
    }
    StokeConfig::load_from_str_raw(yaml).is_ok_and(|cfg| cfg == *expected_cfg)
}

fn is_fixed_struct_path(path: &[String]) -> bool {
    matches!(
        path.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
        ["brand"]
            | ["storage"]
            | ["media"]
            | ["git"]
            | ["git", "queue"]
            | ["git", "auth"]
            | ["cache"]
            | ["auth"]
            | ["mcp"]
            | ["ai"]
            | ["ai", "embeddings"]
            | ["ai", "media"]
    )
}

fn is_dynamic_defaulted_map_path(path: &[String]) -> bool {
    matches!(
        path.iter().map(String::as_str).collect::<Vec<_>>().as_slice(),
        ["storage", "disks"] | ["media", "presets"]
    )
}

/// Removes `Null` entries from newly constructed config maps (such as newly added `SiteConfig`,
/// `DiskSettings`, or `MediaPreset` objects) so omitted `Option<T>` fields never emit `null`.
fn strip_null_fields(map: &Map<String, Value>) -> Map<String, Value> {
    let mut cleaned = Map::new();
    for (k, v) in map {
        if !v.is_null() {
            cleaned.insert(k.clone(), v.clone());
        }
    }
    cleaned
}

fn prune_new_dynamic_entry(parent_path: &[String], map: &Map<String, Value>) -> Map<String, Value> {
    let mut cleaned = strip_null_fields(map);
    if parent_path.len() == 2 && parent_path[0] == "storage" && parent_path[1] == "disks" {
        if cleaned.get("path_style") == Some(&Value::Bool(false)) {
            cleaned.shift_remove("path_style");
        }
        if cleaned.get("visibility").and_then(Value::as_str) == Some("public") {
            cleaned.shift_remove("visibility");
        }
    }
    cleaned
}

fn diff_fixed_mapping(
    prefix: &[String],
    raw_map: &mut Map<String, Value>,
    before_map: &Map<String, Value>,
    after_map: &Map<String, Value>,
    edits: &mut Vec<ConfigEdit>,
) {
    // Handle keys serialized in `before_map` that vanished in `after_map` (for example fields
    // annotated with `#[serde(skip_serializing_if = ...)]` that returned to their default).
    for key in before_map.keys() {
        if !after_map.contains_key(key) {
            let mut path = prefix.to_vec();
            path.push(key.clone());
            raw_map.shift_remove(key);
            edits.push(ConfigEdit::DeletePath { path });
        }
    }

    for (key, after_val) in after_map {
        let Some(before_val) = before_map.get(key) else {
            // Key was omitted from `before_map` (e.g. `#[serde(skip_serializing_if = ...)]`) and
            // is now populated in `after_map`.
            if after_val.is_null() {
                continue;
            }
            let mut path = prefix.to_vec();
            path.push(key.clone());
            raw_map.insert(key.clone(), after_val.clone());
            edits.push(ConfigEdit::SetPath {
                path,
                value: after_val.clone(),
            });
            continue;
        };
        if before_val == after_val {
            continue;
        }

        let mut path = prefix.to_vec();
        path.push(key.clone());

        if path.len() == 1 && key == "sites" {
            diff_sites(raw_map, before_val, after_val, edits);
            continue;
        }

        if is_fixed_struct_path(&path)
            && let (Some(b_obj), Some(a_obj)) = (before_val.as_object(), after_val.as_object())
        {
            let had_object = raw_map.get(key).is_some_and(Value::is_object);
            if !had_object {
                raw_map.insert(key.clone(), Value::Object(Map::new()));
            }
            let edits_before = edits.len();
            if let Some(Value::Object(child_raw)) = raw_map.get_mut(key) {
                diff_fixed_mapping(&path, child_raw, b_obj, a_obj, edits);
                if child_raw.is_empty() {
                    raw_map.shift_remove(key);
                    edits.truncate(edits_before);
                    if had_object {
                        edits.push(ConfigEdit::DeletePath { path });
                    }
                }
            }
            continue;
        }

        if is_dynamic_defaulted_map_path(&path)
            && let (Some(b_obj), Some(a_obj)) = (before_val.as_object(), after_val.as_object())
        {
            diff_dynamic_map(&path, key, raw_map, b_obj, a_obj, edits);
            continue;
        }

        // Leaf value (scalar, array, or cleared `Option<T>`).
        if after_val.is_null() {
            raw_map.shift_remove(key);
            edits.push(ConfigEdit::DeletePath { path });
        } else {
            raw_map.insert(key.clone(), after_val.clone());
            edits.push(ConfigEdit::SetPath {
                path,
                value: after_val.clone(),
            });
        }
    }
}

fn diff_dynamic_map(
    path: &[String],
    key: &str,
    parent_raw: &mut Map<String, Value>,
    before_map: &Map<String, Value>,
    after_map: &Map<String, Value>,
    edits: &mut Vec<ConfigEdit>,
) {
    if let Some(Value::Object(existing_raw)) = parent_raw.get_mut(key) {
        // The map already exists on disk: diff each entry surgically.
        for b_key in before_map.keys() {
            if !after_map.contains_key(b_key) {
                existing_raw.shift_remove(b_key);
                let mut entry_path = path.to_vec();
                entry_path.push(b_key.clone());
                edits.push(ConfigEdit::DeletePath { path: entry_path });
            }
        }
        for (a_key, a_val) in after_map {
            let mut entry_path = path.to_vec();
            entry_path.push(a_key.clone());
            match before_map.get(a_key) {
                Some(b_val) if b_val == a_val => {}
                Some(b_val) => {
                    if let (Some(b_obj), Some(a_obj)) = (b_val.as_object(), a_val.as_object()) {
                        if !existing_raw.get(a_key).is_some_and(Value::is_object) {
                            let cleaned = prune_new_dynamic_entry(path, a_obj);
                            existing_raw.insert(a_key.clone(), Value::Object(cleaned.clone()));
                            edits.push(ConfigEdit::SetPath {
                                path: entry_path,
                                value: Value::Object(cleaned),
                            });
                        } else if let Some(Value::Object(child_raw)) = existing_raw.get_mut(a_key) {
                            diff_fixed_mapping(&entry_path, child_raw, b_obj, a_obj, edits);
                        }
                    } else {
                        existing_raw.insert(a_key.clone(), a_val.clone());
                        edits.push(ConfigEdit::SetPath {
                            path: entry_path,
                            value: a_val.clone(),
                        });
                    }
                }
                None => {
                    let val = a_val
                        .as_object()
                        .map(|obj| Value::Object(prune_new_dynamic_entry(path, obj)))
                        .unwrap_or_else(|| a_val.clone());
                    existing_raw.insert(a_key.clone(), val.clone());
                    edits.push(ConfigEdit::SetPath {
                        path: entry_path,
                        value: val,
                    });
                }
            }
        }
    } else {
        // The map was omitted on disk (using non-empty serde defaults). Write the full target map
        // with pruned entries so default entries aren't lost on reload.
        let mut full_map = Map::new();
        for (a_key, a_val) in after_map {
            let val = a_val
                .as_object()
                .map(|obj| Value::Object(prune_new_dynamic_entry(path, obj)))
                .unwrap_or_else(|| a_val.clone());
            full_map.insert(a_key.clone(), val);
        }
        let full_value = Value::Object(full_map);
        parent_raw.insert(key.to_owned(), full_value.clone());
        edits.push(ConfigEdit::SetPath {
            path: path.to_vec(),
            value: full_value,
        });
    }
}

fn diff_sites(
    root_raw: &mut Map<String, Value>,
    before_val: &Value,
    after_val: &Value,
    edits: &mut Vec<ConfigEdit>,
) {
    let (Some(before_arr), Some(after_arr)) = (before_val.as_array(), after_val.as_array()) else {
        return;
    };

    let existing_raw_sites = root_raw.get("sites").and_then(Value::as_array).cloned();

    // Fast path: `sites` already exists on disk with the same length, and no two handles swapped
    // positions -> patch only the changed fields of the changed site(s) in place.
    let can_patch_in_place = existing_raw_sites.as_ref().is_some_and(|raw_arr| {
        if raw_arr.len() != after_arr.len() || before_arr.len() != after_arr.len() {
            return false;
        }
        let before_handles: Vec<Option<&str>> = before_arr
            .iter()
            .map(|s| s.get("handle").and_then(Value::as_str))
            .collect();
        after_arr.iter().enumerate().all(|(idx, a_site)| {
            raw_arr[idx].is_object()
                && (before_arr[idx] == *a_site || {
                    let a_handle = a_site.get("handle").and_then(Value::as_str);
                    // Avoid in-place patching when handles moved across indices (reorder).
                    a_handle == before_handles[idx]
                        || !before_handles.iter().enumerate().any(|(j, h)| j != idx && *h == a_handle)
                })
        })
    });

    if can_patch_in_place
        && let Some(Value::Array(raw_arr)) = root_raw.get_mut("sites")
    {
        for idx in 0..after_arr.len() {
            if before_arr[idx] == after_arr[idx] {
                continue;
            }
            let (Some(b_obj), Some(a_obj), Some(r_obj)) = (
                before_arr[idx].as_object(),
                after_arr[idx].as_object(),
                raw_arr[idx].as_object_mut(),
            ) else {
                continue;
            };
            for (field, a_field_val) in a_obj {
                let b_field_val = b_obj.get(field).unwrap_or(&Value::Null);
                if b_field_val == a_field_val {
                    continue;
                }
                if a_field_val.is_null() {
                    r_obj.shift_remove(field);
                    edits.push(ConfigEdit::PatchSiteField {
                        index: idx,
                        key: field.clone(),
                        value: None,
                    });
                } else {
                    r_obj.insert(field.clone(), a_field_val.clone());
                    edits.push(ConfigEdit::PatchSiteField {
                        index: idx,
                        key: field.clone(),
                        value: Some(a_field_val.clone()),
                    });
                }
            }
            for (field, b_field_val) in b_obj {
                if !a_obj.contains_key(field) && !b_field_val.is_null() {
                    r_obj.shift_remove(field);
                    edits.push(ConfigEdit::PatchSiteField {
                        index: idx,
                        key: field.clone(),
                        value: None,
                    });
                }
            }
        }
        return;
    }

    // General path (add / remove / reorder / omitted `sites:`): preserve untouched raw site maps
    // (and raw line slices in the text patcher) while pruning `null` defaults from new entries.
    let mut used_raw: Vec<bool> = vec![false; existing_raw_sites.as_ref().map_or(0, Vec::len)];
    let mut rewrite_entries = Vec::with_capacity(after_arr.len());
    let mut new_raw_array = Vec::with_capacity(after_arr.len());

    for a_site in after_arr {
        let Some(a_obj) = a_site.as_object() else {
            continue;
        };
        // 1. Exact match against an unused previous site -> completely unchanged!
        let exact_match = existing_raw_sites.as_ref().and_then(|raw_arr| {
            before_arr.iter().enumerate().position(|(i, b_site)| {
                i < raw_arr.len()
                    && !used_raw[i]
                    && b_site == a_site
                    && raw_arr[i].is_object()
            })
        });
        if let Some(old_idx) = exact_match
            && let Some(raw_obj) = existing_raw_sites
                .as_ref()
                .and_then(|arr| arr.get(old_idx))
                .and_then(Value::as_object)
        {
            used_raw[old_idx] = true;
            new_raw_array.push(Value::Object(raw_obj.clone()));
            rewrite_entries.push(SiteRewriteEntry {
                unchanged_source_index: Some(old_idx),
                value: raw_obj.clone(),
            });
            continue;
        }

        // 2. Same handle match against an unused previous site -> preserve its key order & patch diff.
        let a_handle = a_obj.get("handle").and_then(Value::as_str);
        let handle_match = existing_raw_sites.as_ref().and_then(|raw_arr| {
            before_arr.iter().enumerate().position(|(i, b_site)| {
                i < raw_arr.len()
                    && !used_raw[i]
                    && a_handle.is_some()
                    && b_site.get("handle").and_then(Value::as_str) == a_handle
                    && raw_arr[i].is_object()
            })
        });
        if let Some(old_idx) = handle_match
            && let Some(raw_obj) = existing_raw_sites
                .as_ref()
                .and_then(|arr| arr.get(old_idx))
                .and_then(Value::as_object)
            && let Some(b_obj) = before_arr.get(old_idx).and_then(Value::as_object)
        {
            used_raw[old_idx] = true;
            let mut merged = raw_obj.clone();
            for (field, a_fval) in a_obj {
                let b_fval = b_obj.get(field).unwrap_or(&Value::Null);
                if b_fval != a_fval {
                    if a_fval.is_null() {
                        merged.shift_remove(field);
                    } else {
                        merged.insert(field.clone(), a_fval.clone());
                    }
                }
            }
            for (field, b_fval) in b_obj {
                if !a_obj.contains_key(field) && !b_fval.is_null() {
                    merged.shift_remove(field);
                }
            }
            new_raw_array.push(Value::Object(merged.clone()));
            rewrite_entries.push(SiteRewriteEntry {
                unchanged_source_index: None,
                value: merged,
            });
            continue;
        }

        // 3. Brand-new site: strip null fields (no `fallback_site: null`).
        let cleaned = strip_null_fields(a_obj);
        new_raw_array.push(Value::Object(cleaned.clone()));
        rewrite_entries.push(SiteRewriteEntry {
            unchanged_source_index: None,
            value: cleaned,
        });
    }

    root_raw.insert("sites".to_owned(), Value::Array(new_raw_array));
    edits.push(ConfigEdit::ReplaceSites(rewrite_entries));
}

fn apply_config_edits_surgically(raw: &str, edits: &[ConfigEdit]) -> Option<String> {
    let mut doc = raw.to_owned();
    for edit in edits {
        doc = match edit {
            ConfigEdit::SetPath { path, value } => patch_nested_mapping_path(&doc, path, Some(value))?,
            ConfigEdit::DeletePath { path } => patch_nested_mapping_path(&doc, path, None)?,
            ConfigEdit::PatchSiteField { index, key, value } => {
                patch_site_field_in_place(&doc, *index, key, value.as_ref())?
            }
            ConfigEdit::ReplaceSites(entries) => replace_sites_sequence(&doc, entries)?,
        };
    }
    Some(doc)
}

fn detect_eol(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

fn is_yaml_content_line(line: &str) -> bool {
    let trimmed = line.trim();
    !trimmed.is_empty() && !trimmed.starts_with('#')
}

fn is_seq_item_line(trimmed_start: &str) -> bool {
    trimmed_start.starts_with("- ")
        || trimmed_start.starts_with("-\t")
        || trimmed_start.trim_end() == "-"
}

fn is_block_scalar_header(val_slice: &str) -> bool {
    let Some(rest) = val_slice
        .strip_prefix('|')
        .or_else(|| val_slice.strip_prefix('>'))
    else {
        return false;
    };
    if rest.len() > 2 {
        return false;
    }
    let mut saw_chomp = false;
    let mut saw_indent = false;
    for ch in rest.chars() {
        match ch {
            '+' | '-' if !saw_chomp => saw_chomp = true,
            '1'..='9' if !saw_indent => saw_indent = true,
            _ => return false,
        }
    }
    true
}

fn top_level_doc_end_line(lines: &[&str]) -> Option<usize> {
    lines.iter().position(|line| {
        indent(line) == 0
            && (line.trim() == "..."
                || line.starts_with("... ")
                || line.starts_with("...\t"))
    })
}

/// Finds the inclusive end line index of a mapping entry starting at `key_line` with indentation
/// `key_indent` inside `lines[..limit]`, without consuming trailing blank lines or sibling comments.
fn mapping_entry_end(lines: &[&str], key_line: usize, key_indent: usize, limit: usize) -> usize {
    let mut last_owned = key_line;
    let mut block_scalar_parent_indent = split_scalar_line(lines[key_line])
        .filter(|&(_, val, _, _)| is_block_scalar_header(val))
        .map(|_| key_indent);

    for (idx, line) in lines.iter().enumerate().take(limit).skip(key_line + 1) {
        if let Some(bs_indent) = block_scalar_parent_indent {
            if line.trim().is_empty() {
                continue;
            }
            if indent(line) > bs_indent {
                // Lines inside a YAML block scalar (`|` / `>`) belong to the scalar even when
                // they start with `#`.
                last_owned = idx;
                continue;
            }
            block_scalar_parent_indent = None;
        }

        if !is_yaml_content_line(line) {
            continue;
        }
        let ind = indent(line);
        let is_same_indent_seq = ind == key_indent && is_seq_item_line(line.trim_start());
        if ind > key_indent || is_same_indent_seq {
            last_owned = idx;
            if split_scalar_line(line).is_some_and(|(_, val, _, _)| is_block_scalar_header(val)) {
                block_scalar_parent_indent = Some(ind);
            }
        } else {
            break;
        }
    }
    last_owned
}

/// Splits a single-line YAML mapping entry (`<prefix>:<rest><eol>`) into
/// `(prefix_including_colon, trimmed_value, trailing_comment_with_leading_space, eol)`.
fn split_scalar_line(line: &str) -> Option<(&str, &str, &str, &str)> {
    let (body, eol) = if let Some(stripped) = line.strip_suffix("\r\n") {
        (stripped, "\r\n")
    } else if let Some(stripped) = line.strip_suffix('\n') {
        (stripped, "\n")
    } else {
        (line, "")
    };

    // Locate the key's separating colon (skipping leading spaces and optional `- ` prefix).
    let mut scan = body.len() - body.trim_start_matches(' ').len();
    if body[scan..].starts_with("- ") {
        scan += 2;
        while scan < body.len() && body.as_bytes()[scan] == b' ' {
            scan += 1;
        }
    }
    let key_part = &body[scan..];
    let colon_rel = if key_part.starts_with('"') || key_part.starts_with('\'') {
        let quote = key_part.as_bytes()[0];
        let mut i = 1;
        let bytes = key_part.as_bytes();
        let mut found_close = None;
        while i < bytes.len() {
            if quote == b'"' && bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if quote == b'\'' && bytes[i] == b'\'' && bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            if bytes[i] == quote {
                found_close = Some(i);
                break;
            }
            i += 1;
        }
        let close = found_close?;
        let after_quote = &key_part[close + 1..];
        let colon_offset = after_quote.find(':')?;
        if !after_quote[..colon_offset].trim().is_empty() {
            return None;
        }
        close + 1 + colon_offset
    } else {
        key_part
            .char_indices()
            .find(|&(i, c)| {
                c == ':' && key_part[i + 1..].chars().next().is_none_or(char::is_whitespace)
            })
            .map(|(i, _)| i)?
    };
    let colon_abs = scan + colon_rel;
    let prefix = &body[..=colon_abs];
    let rest = &body[colon_abs + 1..];

    // Find any unquoted inline `#` comment preceded by whitespace (or at start of `rest`).
    // In YAML 1.2, `'` and `"` only start quoted scalars at the beginning of the value; mid-scalar
    // quotes/apostrophes in plain scalars (e.g. `Gale's Journal # comment`) are literal characters.
    let bytes = rest.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut seen_value_char = false;
    let mut comment_pos = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else {
            match b {
                b'"' if !seen_value_char => {
                    in_double = true;
                    seen_value_char = true;
                }
                b'\'' if !seen_value_char => {
                    in_single = true;
                    seen_value_char = true;
                }
                b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => {
                    // Include leading spaces before `#` as part of the preserved comment suffix.
                    let mut start = i;
                    while start > 0 && bytes[start - 1].is_ascii_whitespace() {
                        start -= 1;
                    }
                    comment_pos = Some(start);
                    break;
                }
                b if !b.is_ascii_whitespace() => {
                    seen_value_char = true;
                }
                _ => {}
            }
        }
        i += 1;
    }

    if in_single || in_double {
        // Multi-line quoted string — decline single-line edit.
        return None;
    }

    let (val_slice, comment_slice) = match comment_pos {
        Some(pos) => (rest[..pos].trim(), &rest[pos..]),
        None => (rest.trim(), ""),
    };

    Some((prefix, val_slice, comment_slice, eol))
}

fn format_scalar_for_inline_edit(val: &Value, existing_raw_val: &str) -> Option<String> {
    // Decline inline replacement if existing value uses flow/block/anchor/tag syntax.
    if let Some(first) = existing_raw_val.chars().next()
        && matches!(first, '|' | '>' | '{' | '[' | '&' | '*' | '!' | '%')
    {
        return None;
    }

    match val {
        Value::Bool(b) => Some(if *b { "true" } else { "false" }.to_owned()),
        Value::Number(n) => Some(n.to_string()),
        Value::Null => Some("null".to_owned()),
        Value::String(s) => {
            if s.contains('\n') || s.contains('\r') {
                return None;
            }
            if existing_raw_val.starts_with('"')
                && existing_raw_val.ends_with('"')
                && existing_raw_val.len() >= 2
            {
                return serde_json::to_string(s).ok();
            }
            if existing_raw_val.starts_with('\'')
                && existing_raw_val.ends_with('\'')
                && existing_raw_val.len() >= 2
                && !s.chars().any(char::is_control)
            {
                return Some(format!("'{}'", s.replace('\'', "''")));
            }
            let rendered =
                serde_saphyr::to_string_with_options(s, frontmatter_serializer_options()).ok()?;
            let trimmed = rendered.trim_end_matches(['\r', '\n']);
            if trimmed.contains('\n') || trimmed.starts_with("---") || trimmed.starts_with("...") {
                return None;
            }
            Some(trimmed.to_owned())
        }
        Value::Array(_) | Value::Object(_) => None,
    }
}

fn render_indented_kv(key: &str, value: &Value, indent_spaces: usize, eol: &str) -> Option<String> {
    let mut single = Map::new();
    single.insert(key.to_owned(), value.clone());
    let rendered = to_yaml(&single).ok()?;
    let pad = " ".repeat(indent_spaces);
    let mut out = String::new();
    for line in rendered.lines() {
        out.push_str(&pad);
        out.push_str(line);
        out.push_str(eol);
    }
    Some(out)
}

fn build_nested_value_for_tail(tail: &[String], value: &Value) -> Value {
    let mut current = value.clone();
    for seg in tail.iter().rev() {
        let mut map = Map::new();
        map.insert(seg.clone(), current);
        current = Value::Object(map);
    }
    current
}

fn patch_nested_mapping_path(raw: &str, path: &[String], value: Option<&Value>) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let eol = detect_eol(raw);
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();

    let doc_end = top_level_doc_end_line(&lines);
    let mut range_start = 0usize;
    let mut range_end = doc_end.unwrap_or(lines.len());
    let mut mapping_indent = 0usize;

    for (depth, key) in path.iter().enumerate() {
        let is_leaf = depth + 1 == path.len();

        let found_line = (range_start..range_end).find(|&i| {
            is_yaml_content_line(lines[i])
                && indent(lines[i]) == mapping_indent
                && top_level_key(lines[i].trim_start()).as_deref() == Some(key.as_str())
        });

        let Some(key_line) = found_line else {
            let Some(val) = value else {
                // Deleting an already-absent key is a no-op.
                return Some(raw.to_owned());
            };
            let tail_value = if is_leaf {
                val.clone()
            } else {
                build_nested_value_for_tail(&path[depth + 1..], val)
            };
            let rendered = render_indented_kv(key, &tail_value, mapping_indent, eol)?;
            let insert_at = if depth == 0 {
                doc_end.unwrap_or(lines.len())
            } else {
                (range_start..range_end)
                    .rfind(|&i| is_yaml_content_line(lines[i]))
                    .map_or(range_end, |i| i + 1)
            };
            let mut prefix = lines[..insert_at].concat();
            if !prefix.is_empty() && !prefix.ends_with('\n') {
                prefix.push_str(eol);
            }
            return Some(format!("{prefix}{rendered}{}", lines[insert_at..].concat()));
        };

        let entry_end = mapping_entry_end(&lines, key_line, mapping_indent, range_end);

        if is_leaf {
            let Some(val) = value else {
                // Delete key_line..=entry_end.
                return Some(format!(
                    "{}{}",
                    lines[..key_line].concat(),
                    lines[entry_end + 1..].concat()
                ));
            };

            // Attempt single-line scalar edit preserving quotes & inline comment.
            if entry_end == key_line
                && let Some((prefix, existing_raw_val, comment, line_eol)) =
                    split_scalar_line(lines[key_line])
                && !existing_raw_val.is_empty()
                && let Some(formatted) = format_scalar_for_inline_edit(val, existing_raw_val)
            {
                let effective_eol = if line_eol.is_empty() { eol } else { line_eol };
                let replacement = format!("{prefix} {formatted}{comment}{effective_eol}");
                return Some(format!(
                    "{}{replacement}{}",
                    lines[..key_line].concat(),
                    lines[key_line + 1..].concat()
                ));
            }

            let rendered = render_indented_kv(key, val, mapping_indent, eol)?;
            return Some(format!(
                "{}{rendered}{}",
                lines[..key_line].concat(),
                lines[entry_end + 1..].concat()
            ));
        }

        // Intermediate mapping segment: ensure the key line has no inline flow/scalar value.
        let (_, inline_val, _, _) = split_scalar_line(lines[key_line])?;
        if !inline_val.is_empty() {
            // Inline value like `ai: {}` or `ai: null` — let fallback rewrite minimal tree.
            return None;
        }

        let body_start = key_line + 1;
        let body_end = entry_end + 1;
        let child_indent = (body_start..body_end)
            .find(|&i| is_yaml_content_line(lines[i]))
            .map(|i| indent(lines[i]))
            .unwrap_or(mapping_indent + 2);
        if child_indent <= mapping_indent {
            return None;
        }

        range_start = body_start;
        range_end = body_end;
        mapping_indent = child_indent;
    }

    None
}

struct SitesBlock<'a> {
    lines: Vec<&'a str>,
    sites_key_line: usize,
    sites_entry_end: usize,
    dash_indent: usize,
    /// `(start_line, inclusive_end_line)` for each `- ...` item in `sites:`.
    items: Vec<(usize, usize)>,
}

fn parse_sites_block(raw: &str) -> Option<SitesBlock<'_>> {
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let sites_key_line = lines.iter().position(|line| {
        is_yaml_content_line(line)
            && indent(line) == 0
            && top_level_key(line).as_deref() == Some("sites")
    })?;
    let (_, inline_val, _, _) = split_scalar_line(lines[sites_key_line])?;
    if !inline_val.is_empty() {
        return None;
    }
    let sites_entry_end = mapping_entry_end(&lines, sites_key_line, 0, lines.len());
    let first_item_line = (sites_key_line + 1..=sites_entry_end)
        .find(|&i| is_yaml_content_line(lines[i]))?;
    let first_trimmed = lines[first_item_line].trim_start();
    if !is_seq_item_line(first_trimmed) {
        return None;
    }
    let dash_indent = indent(lines[first_item_line]);

    let mut item_starts = Vec::new();
    for (idx, line) in lines
        .iter()
        .enumerate()
        .take(sites_entry_end + 1)
        .skip(first_item_line)
    {
        if is_yaml_content_line(line) && indent(line) == dash_indent {
            let trimmed = line.trim_start();
            if is_seq_item_line(trimmed) {
                item_starts.push(idx);
            } else {
                return None;
            }
        }
    }

    let mut items = Vec::with_capacity(item_starts.len());
    for (pos, &start) in item_starts.iter().enumerate() {
        let next_start = item_starts
            .get(pos + 1)
            .copied()
            .unwrap_or(sites_entry_end + 1);
        let end = (start..next_start)
            .rfind(|&i| is_yaml_content_line(lines[i]))
            .unwrap_or(start);
        items.push((start, end));
    }

    Some(SitesBlock {
        lines,
        sites_key_line,
        sites_entry_end,
        dash_indent,
        items,
    })
}

fn patch_site_field_in_place(
    raw: &str,
    index: usize,
    field_key: &str,
    value: Option<&Value>,
) -> Option<String> {
    let eol = detect_eol(raw);
    let block = parse_sites_block(raw)?;
    let &(item_start, item_end) = block.items.get(index)?;
    let lines = &block.lines;

    // Determine field indentation inside this sequence item.
    let first_line_trimmed = lines[item_start].trim_start();
    let first_line_after_dash = first_line_trimmed
        .strip_prefix("- ")
        .map(str::trim_start);
    let field_indent = (item_start + 1..=item_end)
        .find(|&i| is_yaml_content_line(lines[i]))
        .map(|i| indent(lines[i]))
        .unwrap_or(block.dash_indent + 2);

    // Case 1: target key sits on the `- ` line itself (e.g., `  - handle: default`).
    if let Some(after_dash) = first_line_after_dash
        && top_level_key(after_dash).as_deref() == Some(field_key)
    {
        let val = value?;
        let (prefix, existing_raw_val, comment, line_eol) = split_scalar_line(lines[item_start])?;
        if existing_raw_val.is_empty() {
            return None;
        }
        let formatted = format_scalar_for_inline_edit(val, existing_raw_val)?;
        let effective_eol = if line_eol.is_empty() { eol } else { line_eol };
        let replacement = format!("{prefix} {formatted}{comment}{effective_eol}");
        return Some(format!(
            "{}{replacement}{}",
            lines[..item_start].concat(),
            lines[item_start + 1..].concat()
        ));
    }

    // Case 2: target key sits on one of the subsequent lines of this item.
    let found = (item_start + 1..=item_end).find(|&i| {
        is_yaml_content_line(lines[i])
            && indent(lines[i]) == field_indent
            && top_level_key(lines[i].trim_start()).as_deref() == Some(field_key)
    });

    match (found, value) {
        (Some(k_line), Some(val)) => {
            let k_end = mapping_entry_end(lines, k_line, field_indent, item_end + 1);
            if k_end == k_line
                && let Some((prefix, existing_raw_val, comment, line_eol)) =
                    split_scalar_line(lines[k_line])
                && !existing_raw_val.is_empty()
                && let Some(formatted) = format_scalar_for_inline_edit(val, existing_raw_val)
            {
                let effective_eol = if line_eol.is_empty() { eol } else { line_eol };
                let replacement = format!("{prefix} {formatted}{comment}{effective_eol}");
                return Some(format!(
                    "{}{replacement}{}",
                    lines[..k_line].concat(),
                    lines[k_line + 1..].concat()
                ));
            }
            let rendered = render_indented_kv(field_key, val, field_indent, eol)?;
            Some(format!(
                "{}{rendered}{}",
                lines[..k_line].concat(),
                lines[k_end + 1..].concat()
            ))
        }
        (Some(k_line), None) => {
            let k_end = mapping_entry_end(lines, k_line, field_indent, item_end + 1);
            Some(format!(
                "{}{}",
                lines[..k_line].concat(),
                lines[k_end + 1..].concat()
            ))
        }
        (None, Some(val)) => {
            let rendered = render_indented_kv(field_key, val, field_indent, eol)?;
            let mut prefix = lines[..=item_end].concat();
            if !prefix.is_empty() && !prefix.ends_with('\n') {
                prefix.push_str(eol);
            }
            Some(format!("{prefix}{rendered}{}", lines[item_end + 1..].concat()))
        }
        (None, None) => Some(raw.to_owned()),
    }
}

fn render_site_item_yaml(site: &Map<String, Value>, dash_indent: usize, eol: &str) -> Option<String> {
    let rendered = to_yaml(site).ok()?;
    let pad = " ".repeat(dash_indent);
    let mut out = String::new();
    for (idx, line) in rendered.lines().enumerate() {
        let marker = if idx == 0 { "- " } else { "  " };
        out.push_str(&pad);
        out.push_str(marker);
        out.push_str(line);
        out.push_str(eol);
    }
    Some(out)
}

fn replace_sites_sequence(raw: &str, entries: &[SiteRewriteEntry]) -> Option<String> {
    let eol = detect_eol(raw);
    if let Some(block) = parse_sites_block(raw) {
        let mut rendered_items = String::new();
        for entry in entries {
            if let Some(src_idx) = entry.unchanged_source_index
                && let Some(&(start, end)) = block.items.get(src_idx)
            {
                let mut slice = block.lines[start..=end].concat();
                if !slice.ends_with('\n') {
                    slice.push_str(eol);
                }
                rendered_items.push_str(&slice);
            } else {
                rendered_items.push_str(&render_site_item_yaml(&entry.value, block.dash_indent, eol)?);
            }
        }

        let first_item_start = block
            .items
            .first()
            .map_or(block.sites_key_line + 1, |&(s, _)| s);
        let mut prefix = block.lines[..first_item_start].concat();
        if !prefix.is_empty() && !prefix.ends_with('\n') {
            prefix.push_str(eol);
        }
        let suffix = block.lines[block.sites_entry_end + 1..].concat();
        return Some(format!("{prefix}{rendered_items}{suffix}"));
    }

    // `sites:` wasn't present on disk (or wasn't a simple block sequence). If `sites:` is absent,
    // append a clean `sites:` block; otherwise let the minimal tree fallback rewrite cleanly.
    let lines: Vec<&str> = raw.split_inclusive('\n').collect();
    let has_sites_key = lines.iter().any(|line| {
        is_yaml_content_line(line)
            && indent(line) == 0
            && top_level_key(line).as_deref() == Some("sites")
    });
    if has_sites_key {
        return None;
    }

    let insert_at = top_level_doc_end_line(&lines).unwrap_or(lines.len());
    let mut prefix = lines[..insert_at].concat();
    if !prefix.is_empty() && !prefix.ends_with('\n') {
        prefix.push_str(eol);
    }
    let mut inserted = format!("sites:{eol}");
    for entry in entries {
        inserted.push_str(&render_site_item_yaml(&entry.value, 2, eol)?);
    }
    Some(format!("{prefix}{inserted}{}", lines[insert_at..].concat()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn set(key: &str, value: Value) -> (String, Option<Value>) {
        (key.to_owned(), Some(value))
    }

    #[test]
    fn patches_only_the_changed_key_and_keeps_comments_and_order() {
        let raw = "# Blog\ntitle: Articles # shown in the CP\nroute: /blog/{slug}\n\n# dates\ndated: true\n";
        let linked = patch_yaml_mapping(raw, &[set("taxonomies", json!(["tags"]))]).unwrap();
        assert_eq!(linked, format!("{raw}taxonomies:\n  - tags\n"));
        let unlinked = patch_yaml_mapping(&linked, &[("taxonomies".to_owned(), None)]).unwrap();
        assert_eq!(unlinked, raw);
        assert_eq!(patch_yaml_mapping(raw, &[]).unwrap(), raw);
    }

    #[test]
    fn replaces_lists_at_any_indent_without_eating_following_comments() {
        let raw = "title: A\ntaxonomies:\n- tags\n- topics\n\n# keep me\ndated: true\n";
        let out = patch_yaml_mapping(raw, &[set("taxonomies", json!(["tags"]))]).unwrap();
        assert_eq!(out, "title: A\ntaxonomies:\n  - tags\n\n# keep me\ndated: true\n");
    }

    #[test]
    fn falls_back_to_serializing_flow_documents() {
        let out =
            patch_yaml_mapping("{title: Tags, route: /t}", &[set("title", json!("Topics"))]).unwrap();
        let parsed = parse_yaml_mapping(&out, None, "map").unwrap();
        assert_eq!(Value::Object(parsed), json!({"title": "Topics", "route": "/t"}));
    }

    #[test]
    fn quotes_values_that_yaml_would_misread() {
        let out = patch_yaml_mapping("title: A\n", &[set("title", json!("yes: #1"))]).unwrap();
        let parsed = parse_yaml_mapping(&out, None, "map").unwrap();
        assert_eq!(parsed["title"], json!("yes: #1"));
    }

    #[test]
    fn patch_stoke_config_handles_option_clearing_nested_presets_comments_and_zero_indent_sites() {
        // 1. Clearing the sole Option key in a section removes the empty section cleanly while
        //    keeping comments on sibling sections intact.
        let raw = "# Brand comment\nbrand: # inline header comment\n  name: Studio\nai:\n  provider: openai\n";
        let before = StokeConfig::load_from_str_raw(raw).unwrap();
        let mut after = before.clone();
        after.ai.provider = None;
        let out = patch_stoke_config_yaml(raw, &before, &after).unwrap();
        assert_eq!(
            out,
            "# Brand comment\nbrand: # inline header comment\n  name: Studio\n"
        );

        // 2. Updating a single nested media preset field touches only that line.
        let raw_presets = "media:\n  presets:\n    thumb:\n      width: 320\n      height: 240\n      quality: 80\n";
        let before = StokeConfig::load_from_str_raw(raw_presets).unwrap();
        let mut after = before.clone();
        after.media.presets.get_mut("thumb").unwrap().quality = 90;
        let out = patch_stoke_config_yaml(raw_presets, &before, &after).unwrap();
        assert_eq!(out, raw_presets.replace("quality: 80", "quality: 90"));

        // 3. Zero-indented `sites:` sequence items + setting and clearing `fallback_site`.
        let raw_sites = "sites:\n- handle: default\n  name: Default\n  url: \"${APP_URL:-http://127.0.0.1:8000}\"\n  default: true\n- handle: fr\n  name: French\n  locale: fr\n  url_prefix: /fr\n  url: \"${FR_URL:-http://127.0.0.1:8000}\"\n  default: false\n  fallback_site: default\n";
        let before = StokeConfig::load_from_str_raw(raw_sites).unwrap();
        let mut after = before.clone();
        after.sites[1].fallback_site = None;
        let out = patch_stoke_config_yaml(raw_sites, &before, &after).unwrap();
        assert!(!out.contains("fallback_site"));
        assert!(out.contains("url: \"${APP_URL:-http://127.0.0.1:8000}\""));
        assert_eq!(StokeConfig::load_from_str_raw(&out).unwrap(), after);

        // 4. Comments-only file preserves comments and writes only the changed key.
        let raw_comments = "# Hand-maintained config\n";
        let before = StokeConfig::load_from_str_raw(raw_comments).unwrap();
        let mut after = before.clone();
        after.brand.name = "Fresh Studio".to_owned();
        let out = patch_stoke_config_yaml(raw_comments, &before, &after).unwrap();
        assert_eq!(out, "# Hand-maintained config\nbrand:\n  name: Fresh Studio\n");

        // 5. Empty inline section (`ai: {}`) upgrades cleanly without dumping defaults.
        let raw_empty_ai = "brand:\n  name: Studio\nai: {}\n";
        let before = StokeConfig::load_from_str_raw(raw_empty_ai).unwrap();
        let mut after = before.clone();
        after.ai.enabled = true;
        let out = patch_stoke_config_yaml(raw_empty_ai, &before, &after).unwrap();
        assert_eq!(StokeConfig::load_from_str_raw(&out).unwrap(), after);
        assert!(!out.contains("track_media"));
        assert!(!out.contains("provider"));
        assert!(!out.contains("null"));
    }

    #[test]
    fn patch_stoke_config_handles_skip_serializing_if_disk_fields_block_scalars_and_yaml12_edge_cases() {
        // 1. Setting & clearing `#[serde(skip_serializing_if = ...)]` fields on existing disk.
        let raw_s3 = "# Storage\nstorage:\n  disks:\n    s3:\n      driver: s3\n      bucket: my-bucket\n      region: us-east-1\n";
        let before = StokeConfig::load_from_str_raw(raw_s3).unwrap();
        let mut with_sse = before.clone();
        let disk = with_sse.storage.disks.get_mut("s3").unwrap();
        disk.server_side_encryption = Some("aws:kms".to_owned());
        disk.kms_key_id = Some("arn:aws:kms:us-east-1:111122223333:key/abc".to_owned());
        disk.bucket_key_enabled = true;
        disk.storage_class = Some("STANDARD_IA".to_owned());
        let patched = patch_stoke_config_yaml(raw_s3, &before, &with_sse).unwrap();
        assert!(patched.contains("# Storage"));
        assert!(patched.contains("server_side_encryption: aws:kms"));
        assert!(patched.contains("bucket_key_enabled: true"));
        assert!(patched.contains("storage_class: STANDARD_IA"));
        assert_eq!(StokeConfig::load_from_str_raw(&patched).unwrap(), with_sse);

        // Clearing back to defaults removes those keys cleanly.
        let cleared = patch_stoke_config_yaml(&patched, &with_sse, &before).unwrap();
        assert!(cleared.contains("# Storage"));
        assert!(!cleared.contains("server_side_encryption"));
        assert!(!cleared.contains("kms_key_id"));
        assert!(!cleared.contains("bucket_key_enabled"));
        assert!(!cleared.contains("storage_class"));
        assert_eq!(StokeConfig::load_from_str_raw(&cleared).unwrap(), before);

        // 2. Block scalar containing `#`-prefixed line does not leave phantom comments behind.
        let raw_block = "git:\n  enabled: true\n  commit_template: |\n    content({collection}): {action} {slug}\n    # synced by Stoke\nbrand:\n  name: Studio\n";
        let before = StokeConfig::load_from_str_raw(raw_block).unwrap();
        let mut after = before.clone();
        after.git.commit_template = "content: {action} {slug}".to_owned();
        let out = patch_stoke_config_yaml(raw_block, &before, &after).unwrap();
        assert!(
            !out.contains("# synced by Stoke"),
            "orphaned block scalar line leaked into output:\n{out}"
        );
        assert_eq!(StokeConfig::load_from_str_raw(&out).unwrap(), after);

        // 3. Plain scalar containing apostrophe preserves inline `#` comment.
        let raw_plain = "brand:\n  name: Gale's Journal # editor's note\n";
        let before = StokeConfig::load_from_str_raw(raw_plain).unwrap();
        let mut after = before.clone();
        after.brand.name = "Gale & Daughter".to_owned();
        let out = patch_stoke_config_yaml(raw_plain, &before, &after).unwrap();
        assert!(
            out.contains("# editor's note"),
            "inline comment after apostrophe was lost:\n{out}"
        );
        assert_eq!(StokeConfig::load_from_str_raw(&out).unwrap(), after);

        // 4. Bare-dash `-` sequence items in `sites:` preserve sibling comments.
        let raw_bare_dash = "# Keep me\nsites:\n-\n  handle: default\n  name: Default\n  default: true\n";
        let before = StokeConfig::load_from_str_raw(raw_bare_dash).unwrap();
        let mut after = before.clone();
        after.sites[0].name = "Main Site".to_owned();
        let out = patch_stoke_config_yaml(raw_bare_dash, &before, &after).unwrap();
        assert!(out.contains("# Keep me"), "comments lost on bare-dash sites:\n{out}");
        assert_eq!(StokeConfig::load_from_str_raw(&out).unwrap(), after);

        // 5. Appending top-level keys inserts before YAML 1.2 `...` document-end marker.
        let raw_doc_end = "---\n# Keep header comment\nbrand:\n  name: Studio\n...\n";
        let before = StokeConfig::load_from_str_raw(raw_doc_end).unwrap();
        let mut after = before.clone();
        after.ai.enabled = true;
        let out = patch_stoke_config_yaml(raw_doc_end, &before, &after).unwrap();
        assert!(out.contains("# Keep header comment"), "comment lost:\n{out}");
        assert!(out.trim_end().ends_with("..."), "key inserted after `...`:\n{out}");
        assert_eq!(StokeConfig::load_from_str_raw(&out).unwrap(), after);
    }

    #[test]
    fn fixed_struct_paths_cover_all_nested_stoke_config_objects() {
        fn check_object_paths(prefix: &[String], map: &Map<String, Value>) {
            for (k, v) in map {
                let Some(child) = v.as_object() else {
                    continue;
                };
                let mut path = prefix.to_vec();
                path.push(k.clone());
                if is_dynamic_defaulted_map_path(&path) {
                    continue;
                }
                assert!(
                    is_fixed_struct_path(&path),
                    "nested StokeConfig object path {path:?} missing from is_fixed_struct_path"
                );
                check_object_paths(&path, child);
            }
        }

        let default_val = serde_json::to_value(StokeConfig::default()).unwrap();
        check_object_paths(&[], default_val.as_object().unwrap());
    }
}
