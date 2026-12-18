//! `ContentGraph` asset backlink scanner with Blueprint/Block memoization and recursive
//! `FieldType::Group` fieldset import expansion.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component, Path};
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;
use stoke_core::schema::{
    AesopNode, Blueprint, BlueprintFieldEntry, FieldDefinition, FieldType, FieldValue,
    MAX_NESTING_DEPTH, ResolvedField,
};
use stoke_core::store::ContentGraph;

/// Scans `graph` for all entries, terms, and global sets referencing `asset_path` on `disk_name`.
///
/// Walks Blueprint-resolved `FieldType::Asset`, `FieldType::Group` (including nested `import:`
/// fieldsets), `FieldType::Replicator` blocks, and `FieldType::Aesop` inline sets across entries,
/// taxonomy terms, and global sets, memoizing resolved Blueprints/Blocks for the duration of the
/// scan and returning deterministically sorted referencing IDs.
#[must_use]
pub fn find_asset_backlinks(
    graph: &ContentGraph,
    disk_name: &str,
    asset_path: &str,
) -> Vec<String> {
    let Some(target_path) = normalize_ref_path(asset_path) else {
        return Vec::new();
    };

    let mut scanner = BacklinkScanner {
        graph,
        target_disk: disk_name,
        target_path: &target_path,
        resolved_cache: HashMap::new(),
    };
    let mut refs = BTreeSet::new();

    // 1. Entries
    for (entry_id, entry) in &graph.entries_by_id {
        let Some(bp) = graph.blueprint_for_entry(entry) else {
            continue;
        };
        if let Some(resolved) = scanner.resolve_blueprint_cached(bp)
            && scanner.resolved_fields_reference_asset(&resolved, &entry.data, 0)
        {
            refs.insert(entry_id.clone());
        }
    }

    // 2. Taxonomy terms
    for (term_id, term) in &graph.terms_by_id {
        let Some(bp) = graph.blueprint_for_term(term) else {
            continue;
        };
        if let Some(resolved) = scanner.resolve_blueprint_cached(bp)
            && scanner.resolved_fields_reference_asset(&resolved, &term.data, 0)
        {
            refs.insert(term_id.clone());
        }
    }

    // 3. Global sets
    for ((site, handle), global) in &graph.globals {
        let Some(bp) = graph.blueprint_for_global(global) else {
            continue;
        };
        if let Some(resolved) = scanner.resolve_blueprint_cached(bp)
            && scanner.resolved_fields_reference_asset(&resolved, &global.data, 0)
        {
            refs.insert(format!("global:{site}:{handle}"));
        }
    }

    refs.into_iter().collect()
}

struct BacklinkScanner<'a> {
    graph: &'a ContentGraph,
    target_disk: &'a str,
    target_path: &'a str,
    resolved_cache: HashMap<String, Option<Arc<Vec<ResolvedField>>>>,
}

impl<'a> BacklinkScanner<'a> {
    fn resolve_blueprint_cached(&mut self, bp: &Blueprint) -> Option<Arc<Vec<ResolvedField>>> {
        let key = bp.key();
        if let Some(cached) = self.resolved_cache.get(&key) {
            return cached.clone();
        }
        let resolved = bp
            .resolve_fields(&self.graph.fieldsets, &self.graph.blocks)
            .ok()
            .map(Arc::new);
        self.resolved_cache.insert(key, resolved.clone());
        resolved
    }

    fn resolve_block_cached(&mut self, block_type: &str) -> Option<Arc<Vec<ResolvedField>>> {
        let bp = self.graph.blocks.get(block_type)?;
        self.resolve_blueprint_cached(bp)
    }

    fn resolved_fields_reference_asset(
        &mut self,
        fields: &[ResolvedField],
        data: &IndexMap<String, FieldValue>,
        depth: usize,
    ) -> bool {
        if depth > MAX_NESTING_DEPTH {
            return false;
        }
        fields
            .iter()
            .any(|rf| self.field_def_references_asset(&rf.field, data, depth))
    }

    fn field_defs_reference_asset(
        &mut self,
        fields: &[FieldDefinition],
        data: &IndexMap<String, FieldValue>,
        depth: usize,
    ) -> bool {
        if depth > MAX_NESTING_DEPTH {
            return false;
        }
        fields
            .iter()
            .any(|field| self.field_def_references_asset(field, data, depth))
    }

    fn field_def_references_asset(
        &mut self,
        field: &FieldDefinition,
        data: &IndexMap<String, FieldValue>,
        depth: usize,
    ) -> bool {
        let Some(val) = data.get(&field.handle) else {
            return false;
        };

        match field.field_type {
            FieldType::Asset => {
                let field_disk = field
                    .config
                    .get("disk")
                    .and_then(Value::as_str)
                    .unwrap_or(&self.graph.config.storage.default_disk);
                if field_disk != self.target_disk {
                    return false;
                }
                value_matches_asset_path(val, self.target_path)
            }
            FieldType::Group => {
                if let FieldValue::Map(child_map) = val
                    && let Some(child_defs) = extract_group_field_defs(self.graph, field)
                {
                    return self.field_defs_reference_asset(&child_defs, child_map, depth + 1);
                }
                false
            }
            FieldType::Replicator => {
                if let FieldValue::Replicator(blocks) = val {
                    for block in blocks {
                        if let Some(resolved) = self.resolve_block_cached(&block.block_type)
                            && self.resolved_fields_reference_asset(
                                &resolved,
                                &block.values,
                                depth + 1,
                            )
                        {
                            return true;
                        }
                    }
                }
                false
            }
            FieldType::Aesop => {
                if let FieldValue::Aesop(nodes) = val {
                    for node in nodes {
                        if let AesopNode::Set {
                            block_type, values, ..
                        } = node
                            && let Some(resolved) = self.resolve_block_cached(block_type)
                            && self.resolved_fields_reference_asset(&resolved, values, depth + 1)
                        {
                            return true;
                        }
                    }
                }
                false
            }
            _ => false,
        }
    }
}

fn value_matches_asset_path(val: &FieldValue, target_path: &str) -> bool {
    match val {
        FieldValue::String(raw) => normalize_ref_path(raw).is_some_and(|norm| norm == target_path),
        FieldValue::List(items) => items.iter().any(|item| match item {
            FieldValue::String(raw) => {
                normalize_ref_path(raw).is_some_and(|norm| norm == target_path)
            }
            _ => false,
        }),
        _ => false,
    }
}

/// Extracts child [`FieldDefinition`]s from a `FieldType::Group`, expanding nested
/// `BlueprintFieldEntry::Import` fieldset references with prefix composition and cycle guards.
fn extract_group_field_defs(
    graph: &ContentGraph,
    field: &FieldDefinition,
) -> Option<Vec<FieldDefinition>> {
    let raw = field.config.get("fields")?;
    let entries = serde_json::from_value::<Vec<BlueprintFieldEntry>>(raw.clone()).ok()?;
    let mut out = Vec::new();
    let mut visiting = Vec::new();
    expand_field_entries(graph, &entries, "", 0, &mut visiting, &mut out);
    Some(out)
}

fn expand_field_entries(
    graph: &ContentGraph,
    entries: &[BlueprintFieldEntry],
    active_prefix: &str,
    depth: usize,
    visiting: &mut Vec<String>,
    out: &mut Vec<FieldDefinition>,
) {
    if depth > MAX_NESTING_DEPTH {
        return;
    }

    for entry in entries {
        match entry {
            BlueprintFieldEntry::Inline(def) => {
                let mut cloned = def.clone();
                if !active_prefix.is_empty() {
                    cloned.handle = format!("{active_prefix}{}", cloned.handle);
                }
                out.push(cloned);
            }
            BlueprintFieldEntry::Import { import, prefix } => {
                if visiting.iter().any(|h| h == import) {
                    continue;
                }
                let Some(fieldset) = graph.fieldsets.get(import) else {
                    continue;
                };
                let next_prefix = match prefix.as_deref().filter(|p| !p.is_empty()) {
                    Some(seg) => format!("{active_prefix}{seg}"),
                    None => active_prefix.to_owned(),
                };
                visiting.push(import.clone());
                expand_field_entries(
                    graph,
                    &fieldset.fields,
                    &next_prefix,
                    depth + 1,
                    visiting,
                    out,
                );
                visiting.pop();
            }
        }
    }
}

fn normalize_ref_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(seg) => parts.push(seg.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}
