//! Translation patch sanitization, recursive Replicator/Aesop block-structure invariant
//! verification (including blocks nested inside `Map` and `List` / `Grid` fields), and V2.4
//! readback validation helpers.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use chrono::Utc;
use indexmap::IndexMap;
use serde_json::Value;
use stoke_core::codec::MAX_FRONTMATTER_BYTES;
use stoke_core::loader::MAX_ENTRY_FILE_BYTES;
use stoke_core::models::Entry;
use stoke_core::schema::{AesopNode, FieldValue};
use stoke_core::store::{UpsertEntryInput, parse_entry_snapshot};
use stoke_core::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationDiagnostic, join_field_path, join_index_path,
    truncate_actual,
};

use crate::state::AppState;

use super::{LocalizableEntrySource, TranslatedEntryPatch};

/// Filters `patch` strictly to allowed `localizable: true` handles and syncs `title` if localizable.
pub(super) fn sanitize_patch_to_localizable(
    source: &LocalizableEntrySource,
    mut patch: TranslatedEntryPatch,
) -> TranslatedEntryPatch {
    let allowed: HashSet<&str> = source
        .localizable_handles
        .iter()
        .map(String::as_str)
        .collect();

    patch.fields.retain(|key, _| allowed.contains(key.as_str()));

    if allowed.contains("title") {
        if !patch.fields.contains_key("title")
            && let Some(ref t) = patch.title
            && !t.trim().is_empty()
        {
            patch
                .fields
                .insert("title".to_owned(), Value::String(t.trim().to_owned()));
        } else if patch.title.is_none()
            && let Some(Value::String(t)) = patch.fields.get("title")
        {
            patch.title = Some(t.clone());
        }
    } else {
        patch.title = None;
    }

    if source.body_markdown.is_none() {
        patch.body_markdown = None;
    }

    patch
}

/// Verifies that every Replicator block and Aesop Set node in `source_values` (including those
/// nested inside `Map` or `List` / `Grid` rows) preserves its exact count, order, `id`, `type`,
/// `kind`, and `enabled` flag in `candidate_fields` (and is never silently omitted).
pub(super) fn verify_block_invariants_against_json(
    source_values: &IndexMap<String, FieldValue>,
    candidate_fields: &BTreeMap<String, Value>,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    for (handle, src_val) in source_values {
        let path = join_field_path("data", handle);
        match candidate_fields.get(handle) {
            Some(cand_val) => {
                verify_value_block_invariants(src_val, cand_val, &path, diagnostics);
            }
            None => {
                check_missing_block_field(src_val, &path, diagnostics);
            }
        }
    }
}

fn check_missing_block_field(
    src_val: &FieldValue,
    field_path: &str,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    match src_val {
        FieldValue::Replicator(blocks) if !blocks.is_empty() => {
            diagnostics.push(immutable_block_diag(
                field_path,
                format!("Replicator array of {} block(s)", blocks.len()),
                "missing".to_owned(),
                format!(
                    "Source Replicator field '{}' contains {} block(s) and must not be omitted.",
                    field_path,
                    blocks.len()
                ),
            ));
        }
        FieldValue::Aesop(nodes) if !nodes.is_empty() => {
            diagnostics.push(immutable_block_diag(
                field_path,
                format!("Aesop array of {} node(s)", nodes.len()),
                "missing".to_owned(),
                format!(
                    "Source Aesop field '{}' contains {} node(s) and must not be omitted.",
                    field_path,
                    nodes.len()
                ),
            ));
        }
        FieldValue::Map(map) => {
            for (child_k, child_v) in map {
                check_missing_block_field(
                    child_v,
                    &join_field_path(field_path, child_k),
                    diagnostics,
                );
            }
        }
        FieldValue::List(items) => {
            for (idx, item) in items.iter().enumerate() {
                check_missing_block_field(item, &join_index_path(field_path, idx), diagnostics);
            }
        }
        _ => {}
    }
}

fn verify_value_block_invariants(
    src_val: &FieldValue,
    cand_val: &Value,
    field_path: &str,
    diagnostics: &mut Vec<ValidationDiagnostic>,
) {
    match src_val {
        FieldValue::Replicator(src_blocks) => {
            let Some(cand_arr) = cand_val.as_array() else {
                diagnostics.push(immutable_block_diag(
                    field_path,
                    format!("Replicator array of {} block(s)", src_blocks.len()),
                    truncate_actual(&cand_val.to_string()),
                    "Translated Replicator field must remain a JSON array of blocks.".to_owned(),
                ));
                return;
            };
            if cand_arr.len() != src_blocks.len() {
                diagnostics.push(immutable_block_diag(
                    field_path,
                    format!(
                        "Exactly {} Replicator block(s) matching source",
                        src_blocks.len()
                    ),
                    format!("{} block(s)", cand_arr.len()),
                    format!(
                        "Replicator block count changed from {} to {}; preserve all blocks in order.",
                        src_blocks.len(),
                        cand_arr.len()
                    ),
                ));
                return;
            }
            for (idx, (src_blk, cand_blk)) in src_blocks.iter().zip(cand_arr.iter()).enumerate() {
                let item_path = join_index_path(field_path, idx);
                let Some(obj) = cand_blk.as_object() else {
                    diagnostics.push(immutable_block_diag(
                        &item_path,
                        "Replicator block object".to_owned(),
                        truncate_actual(&cand_blk.to_string()),
                        "Each Replicator block must be a JSON object.".to_owned(),
                    ));
                    continue;
                };
                if obj.get("id").and_then(Value::as_str) != Some(src_blk.id.as_str()) {
                    diagnostics.push(immutable_block_diag(
                        &join_field_path(&item_path, "id"),
                        format!("id '{}'", src_blk.id),
                        truncate_actual(
                            &obj.get("id")
                                .map_or_else(|| "missing".to_owned(), ToString::to_string),
                        ),
                        format!("Block ID must remain '{}' verbatim.", src_blk.id),
                    ));
                }
                if obj.get("type").and_then(Value::as_str) != Some(src_blk.block_type.as_str()) {
                    diagnostics.push(immutable_block_diag(
                        &join_field_path(&item_path, "type"),
                        format!("type '{}'", src_blk.block_type),
                        truncate_actual(
                            &obj.get("type")
                                .map_or_else(|| "missing".to_owned(), ToString::to_string),
                        ),
                        format!("Block type must remain '{}' verbatim.", src_blk.block_type),
                    ));
                }
                let cand_enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                if cand_enabled != src_blk.enabled {
                    diagnostics.push(immutable_block_diag(
                        &join_field_path(&item_path, "enabled"),
                        format!("enabled {}", src_blk.enabled),
                        format!("enabled {cand_enabled}"),
                        format!("Block enabled flag must remain {}.", src_blk.enabled),
                    ));
                }
                for (child_k, child_src) in &src_blk.values {
                    let child_path = join_field_path(&item_path, child_k);
                    match obj.get(child_k) {
                        Some(child_cand) => {
                            verify_value_block_invariants(
                                child_src,
                                child_cand,
                                &child_path,
                                diagnostics,
                            );
                        }
                        None => check_missing_block_field(child_src, &child_path, diagnostics),
                    }
                }
            }
        }
        FieldValue::Aesop(src_nodes) => {
            let Some(cand_arr) = cand_val.as_array() else {
                diagnostics.push(immutable_block_diag(
                    field_path,
                    format!("Aesop node array of {} node(s)", src_nodes.len()),
                    truncate_actual(&cand_val.to_string()),
                    "Translated Aesop field must remain a JSON array of nodes.".to_owned(),
                ));
                return;
            };
            if cand_arr.len() != src_nodes.len() {
                diagnostics.push(immutable_block_diag(
                    field_path,
                    format!("Exactly {} Aesop node(s) matching source", src_nodes.len()),
                    format!("{} node(s)", cand_arr.len()),
                    format!(
                        "Aesop node count changed from {} to {}; preserve all nodes in order.",
                        src_nodes.len(),
                        cand_arr.len()
                    ),
                ));
                return;
            }
            for (idx, (src_node, cand_node)) in src_nodes.iter().zip(cand_arr.iter()).enumerate() {
                let item_path = join_index_path(field_path, idx);
                let Some(obj) = cand_node.as_object() else {
                    diagnostics.push(immutable_block_diag(
                        &item_path,
                        "Aesop node object".to_owned(),
                        truncate_actual(&cand_node.to_string()),
                        "Each Aesop node must be a JSON object.".to_owned(),
                    ));
                    continue;
                };
                match src_node {
                    AesopNode::Prose { .. } => {
                        if obj.get("kind").and_then(Value::as_str) != Some("prose") {
                            diagnostics.push(immutable_block_diag(
                                &join_field_path(&item_path, "kind"),
                                "kind 'prose'".to_owned(),
                                truncate_actual(
                                    &obj.get("kind")
                                        .map_or_else(|| "missing".to_owned(), ToString::to_string),
                                ),
                                "Aesop prose node kind must remain 'prose'.".to_owned(),
                            ));
                        }
                        if !obj.get("node").is_some_and(Value::is_object) {
                            diagnostics.push(immutable_block_diag(
                                &join_field_path(&item_path, "node"),
                                "ProseMirror JSON object".to_owned(),
                                truncate_actual(
                                    &obj.get("node")
                                        .map_or_else(|| "missing".to_owned(), ToString::to_string),
                                ),
                                "Aesop prose node must contain a valid JSON `node` object."
                                    .to_owned(),
                            ));
                        }
                    }
                    AesopNode::Set {
                        id,
                        block_type,
                        enabled,
                        values,
                    } => {
                        if obj.get("kind").and_then(Value::as_str) != Some("set") {
                            diagnostics.push(immutable_block_diag(
                                &join_field_path(&item_path, "kind"),
                                "kind 'set'".to_owned(),
                                truncate_actual(
                                    &obj.get("kind")
                                        .map_or_else(|| "missing".to_owned(), ToString::to_string),
                                ),
                                "Aesop set node kind must remain 'set'.".to_owned(),
                            ));
                        }
                        if obj.get("id").and_then(Value::as_str) != Some(id.as_str()) {
                            diagnostics.push(immutable_block_diag(
                                &join_field_path(&item_path, "id"),
                                format!("id '{id}'"),
                                truncate_actual(
                                    &obj.get("id")
                                        .map_or_else(|| "missing".to_owned(), ToString::to_string),
                                ),
                                format!("Aesop set block ID must remain '{id}' verbatim."),
                            ));
                        }
                        if obj.get("type").and_then(Value::as_str) != Some(block_type.as_str()) {
                            diagnostics.push(immutable_block_diag(
                                &join_field_path(&item_path, "type"),
                                format!("type '{block_type}'"),
                                truncate_actual(
                                    &obj.get("type")
                                        .map_or_else(|| "missing".to_owned(), ToString::to_string),
                                ),
                                format!(
                                    "Aesop set block type must remain '{block_type}' verbatim."
                                ),
                            ));
                        }
                        let cand_enabled =
                            obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
                        if cand_enabled != *enabled {
                            diagnostics.push(immutable_block_diag(
                                &join_field_path(&item_path, "enabled"),
                                format!("enabled {enabled}"),
                                format!("enabled {cand_enabled}"),
                                format!("Aesop set enabled flag must remain {enabled}."),
                            ));
                        }
                        if let Some(cand_values) = obj.get("values").and_then(Value::as_object) {
                            for (child_k, child_src) in values {
                                let child_path =
                                    join_field_path(&join_field_path(&item_path, "values"), child_k);
                                match cand_values.get(child_k) {
                                    Some(child_cand) => {
                                        verify_value_block_invariants(
                                            child_src,
                                            child_cand,
                                            &child_path,
                                            diagnostics,
                                        );
                                    }
                                    None => {
                                        check_missing_block_field(
                                            child_src,
                                            &child_path,
                                            diagnostics,
                                        );
                                    }
                                }
                            }
                        } else {
                            for (child_k, child_src) in values {
                                let child_path =
                                    join_field_path(&join_field_path(&item_path, "values"), child_k);
                                check_missing_block_field(child_src, &child_path, diagnostics);
                            }
                        }
                    }
                }
            }
        }
        FieldValue::Map(src_map) => {
            if let Some(cand_obj) = cand_val.as_object() {
                for (child_k, child_src) in src_map {
                    let child_path = join_field_path(field_path, child_k);
                    match cand_obj.get(child_k) {
                        Some(child_cand) => {
                            verify_value_block_invariants(
                                child_src,
                                child_cand,
                                &child_path,
                                diagnostics,
                            );
                        }
                        None => check_missing_block_field(child_src, &child_path, diagnostics),
                    }
                }
            } else {
                for (child_k, child_src) in src_map {
                    let child_path = join_field_path(field_path, child_k);
                    check_missing_block_field(child_src, &child_path, diagnostics);
                }
            }
        }
        FieldValue::List(src_items) => {
            if let Some(cand_arr) = cand_val.as_array() {
                for (idx, src_item) in src_items.iter().enumerate() {
                    let item_path = join_index_path(field_path, idx);
                    match cand_arr.get(idx) {
                        Some(cand_item) => {
                            verify_value_block_invariants(
                                src_item,
                                cand_item,
                                &item_path,
                                diagnostics,
                            );
                        }
                        None => check_missing_block_field(src_item, &item_path, diagnostics),
                    }
                }
            } else {
                for (idx, src_item) in src_items.iter().enumerate() {
                    check_missing_block_field(
                        src_item,
                        &join_index_path(field_path, idx),
                        diagnostics,
                    );
                }
            }
        }
        _ => {}
    }
}

fn immutable_block_diag(
    field_path: &str,
    expected: String,
    actual: String,
    message: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: String::new(),
        field_path: Some(field_path.to_owned()),
        rule: "immutable_block_structure".to_owned(),
        expected,
        actual,
        message,
        fix_hint: "Preserve exact Replicator/Aesop block count, order, id, type, kind, and enabled values without modification.".to_owned(),
    }
}

/// Checks V2.4 readback limits (frontmatter size, total file size, YAML depth/item limits)
/// in memory before writing to disk so oversized/deeply-nested LLM translations can self-heal.
pub(super) fn check_candidate_readback(
    state: &AppState,
    input: &UpsertEntryInput,
) -> Vec<ValidationDiagnostic> {
    let transient = Entry {
        id: input
            .id
            .clone()
            .unwrap_or_else(|| "01TRANSIENTREADBACKCHECK00".to_owned()),
        collection: input.collection.clone(),
        blueprint: input.blueprint.clone().unwrap_or_default(),
        site: input.site.clone().unwrap_or_else(|| "default".to_owned()),
        origin_id: input.origin_id.clone(),
        slug: input.slug.clone(),
        uri: None,
        status: input.status,
        published_at: input.published_at,
        updated_at: Utc::now(),
        updated_by: input.updated_by.clone(),
        data: input.data.clone(),
        body_markdown: input.body_markdown.clone(),
        source_path: PathBuf::from(format!(
            "content/collections/{}/{}.md",
            input.collection, input.slug
        )),
        content_hash: String::new(),
    };

    let serialized = match state.content_store.serialize_entry_snapshot(&transient) {
        Ok(text) => text,
        Err(err) => {
            return vec![ValidationDiagnostic {
                severity: DiagnosticSeverity::Error,
                category: DiagnosticCategory::Validation,
                file: String::new(),
                field_path: Some("data".to_owned()),
                rule: "unstorable".to_owned(),
                expected: "Serializable entry YAML/Markdown".to_owned(),
                actual: String::new(),
                message: err.to_string(),
                fix_hint: "Simplify or shorten the translated fields so the entry serializes cleanly.".to_owned(),
            }];
        }
    };

    if serialized.len() > MAX_ENTRY_FILE_BYTES {
        return vec![ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file: String::new(),
            field_path: Some("body_markdown".to_owned()),
            rule: "unstorable".to_owned(),
            expected: format!("Entry size <= {MAX_ENTRY_FILE_BYTES} bytes"),
            actual: format!("{} bytes", serialized.len()),
            message: "Translated entry exceeds the maximum file size the loader can read back."
                .to_owned(),
            fix_hint: "Shorten the translated body or fields so the entry fits within file size limits."
                .to_owned(),
        }];
    }

    if let Err(err) = parse_entry_snapshot(&serialized) {
        return vec![ValidationDiagnostic {
            severity: DiagnosticSeverity::Error,
            category: DiagnosticCategory::Validation,
            file: String::new(),
            field_path: Some("data".to_owned()),
            rule: "unstorable".to_owned(),
            expected: format!(
                "Frontmatter <= {MAX_FRONTMATTER_BYTES} bytes and valid YAML depth"
            ),
            actual: format!("{} bytes", serialized.len()),
            message: format!("Translated entry failed V2.4 readback parse check: {err}"),
            fix_hint: "Shorten or flatten translated fields so the loader can read them back."
                .to_owned(),
        }];
    }

    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use stoke_core::schema::ReplicatorBlock;

    #[test]
    fn verifies_replicator_blocks_nested_inside_list_and_map() {
        let block = ReplicatorBlock {
            id: "01LISTBLK00000000000000001".to_owned(),
            block_type: "callout".to_owned(),
            enabled: true,
            values: IndexMap::from([("heading".to_owned(), FieldValue::String("Hi".to_owned()))]),
        };
        let row = FieldValue::Map(IndexMap::from([(
            "nested".to_owned(),
            FieldValue::Replicator(vec![block]),
        )]));
        let source = IndexMap::from([("rows".to_owned(), FieldValue::List(vec![row]))]);

        // 1. Mutated ID inside list row triggers `immutable_block_structure`.
        let mut diags = Vec::new();
        let mutated = BTreeMap::from([(
            "rows".to_owned(),
            json!([{ "nested": [{ "id": "BAD_ID", "type": "callout", "enabled": true, "heading": "Salut" }] }]),
        )]);
        verify_block_invariants_against_json(&source, &mutated, &mut diags);
        assert!(diags.iter().any(|d| d.rule == "immutable_block_structure"));

        // 2. Omitted list row triggers `immutable_block_structure`.
        let mut missing_diags = Vec::new();
        let omitted = BTreeMap::from([("rows".to_owned(), json!([]))]);
        verify_block_invariants_against_json(&source, &omitted, &mut missing_diags);
        assert!(missing_diags.iter().any(|d| d.rule == "immutable_block_structure"));

        // 3. Matching ID/type/enabled passes cleanly.
        let mut ok_diags = Vec::new();
        let valid = BTreeMap::from([(
            "rows".to_owned(),
            json!([{ "nested": [{ "id": "01LISTBLK00000000000000001", "type": "callout", "enabled": true, "heading": "Salut" }] }]),
        )]);
        verify_block_invariants_against_json(&source, &valid, &mut ok_diags);
        assert!(ok_diags.is_empty(), "unexpected diagnostics: {ok_diags:?}");
    }
}
