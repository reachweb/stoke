//! Minimal-diff edits to hand-authored YAML files.
//!
//! Re-serializing a whole config drops comments and writes every default value. These helpers edit
//! only the lines that change, then parse the result and compare it with the intended value. When a
//! file is written in a style they can't edit safely, they fall back to serializing the document.

use serde::Serialize;
use serde_json::{Map, Value};

use crate::codec::frontmatter_serializer_options;
use crate::models::{MAX_MODEL_YAML_BYTES, parse_yaml_mapping};
use crate::schema::{
    Blueprint, BlueprintFieldEntry, BlueprintSection, FieldDefinition, SectionPlacement,
};
use crate::store::StoreError;
use crate::validation::{DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic};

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
        _ => Err(unstorable(rewritten.len())),
    }
}

/// The values can't be written to a file that loads again.
pub(super) fn unstorable(size: usize) -> StoreError {
    let message = if size > MAX_MODEL_YAML_BYTES {
        "This is larger than the 1 MB a content file can hold."
    } else {
        "These values are nested too deeply, or there are too many, for a content file."
    };
    StoreError::ValidationFailed {
        diagnostics: vec![ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file: String::new(),
            field_path: Some("data".to_owned()),
            rule: "unstorable".to_owned(),
            expected: "Values that fit the limits of a content file".to_owned(),
            actual: format!("{size} bytes"),
            message: message.to_owned(),
            fix_hint: "Shorten or flatten the data and try again.".to_owned(),
        }],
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
        Err(unstorable(rewritten.len()))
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
}
