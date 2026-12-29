//! `ContentGraph` asset backlink scanner with Blueprint/Block memoization and recursive
//! `FieldType::Group` fieldset import expansion.

use std::collections::{BTreeSet, HashMap};
use std::ops::ControlFlow;
use std::path::{Component, Path};
use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;
use stoke_core::schema::{
    AesopNode, Blueprint, FieldDefinition, FieldType, FieldValue, MAX_NESTING_DEPTH,
    ResolvedField, expand_group_field_defs,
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

    let mut walker = BacklinkWalker::new(graph, disk_name);
    let mut refs = BTreeSet::new();

    walker.scan_graph(|ref_id, walker, resolved, data| {
        let matched = walker
            .walk_resolved_fields(resolved, data, 0, &mut |norm_path| {
                if norm_path == target_path {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            })
            .is_break();
        if matched {
            refs.insert(ref_id.to_owned());
        }
    });

    refs.into_iter().collect()
}

/// Scans `graph` ONCE in `O(E + T + G)` time and builds a map from every referenced normalized
/// asset path on `disk_name` to its deterministically sorted referencing entry/term/global IDs.
#[must_use]
pub fn find_all_asset_backlinks(
    graph: &ContentGraph,
    disk_name: &str,
) -> HashMap<String, Vec<String>> {
    let mut walker = BacklinkWalker::new(graph, disk_name);
    let mut refs_by_path: HashMap<String, BTreeSet<String>> = HashMap::new();

    walker.scan_graph(|ref_id, walker, resolved, data| {
        let _ = walker.walk_resolved_fields(resolved, data, 0, &mut |norm_path| {
            refs_by_path
                .entry(norm_path)
                .or_default()
                .insert(ref_id.to_owned());
            ControlFlow::Continue(())
        });
    });

    refs_by_path
        .into_iter()
        .map(|(path, refs)| (path, refs.into_iter().collect()))
        .collect()
}

struct BacklinkWalker<'a> {
    graph: &'a ContentGraph,
    target_disk: &'a str,
    resolved_cache: HashMap<String, Option<Arc<Vec<ResolvedField>>>>,
}

impl<'a> BacklinkWalker<'a> {
    fn new(graph: &'a ContentGraph, target_disk: &'a str) -> Self {
        Self {
            graph,
            target_disk,
            resolved_cache: HashMap::new(),
        }
    }

    fn scan_graph<F>(&mut self, mut visit_doc: F)
    where
        F: FnMut(&str, &mut Self, &[ResolvedField], &IndexMap<String, FieldValue>),
    {
        // 1. Entries
        for (entry_id, entry) in &self.graph.entries_by_id {
            let Some(bp) = self.graph.blueprint_for_entry(entry) else {
                continue;
            };
            if let Some(resolved) = self.resolve_blueprint_cached(bp) {
                visit_doc(entry_id, self, &resolved, &entry.data);
            }
        }

        // 2. Taxonomy terms
        for (term_id, term) in &self.graph.terms_by_id {
            let Some(bp) = self.graph.blueprint_for_term(term) else {
                continue;
            };
            if let Some(resolved) = self.resolve_blueprint_cached(bp) {
                visit_doc(term_id, self, &resolved, &term.data);
            }
        }

        // 3. Global sets
        for ((site, handle), global) in &self.graph.globals {
            let Some(bp) = self.graph.blueprint_for_global(global) else {
                continue;
            };
            if let Some(resolved) = self.resolve_blueprint_cached(bp) {
                let ref_id = format!("global:{site}:{handle}");
                visit_doc(&ref_id, self, &resolved, &global.data);
            }
        }
    }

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

    fn walk_resolved_fields<F>(
        &mut self,
        fields: &[ResolvedField],
        data: &IndexMap<String, FieldValue>,
        depth: usize,
        on_asset: &mut F,
    ) -> ControlFlow<()>
    where
        F: FnMut(String) -> ControlFlow<()>,
    {
        if depth > MAX_NESTING_DEPTH {
            return ControlFlow::Continue(());
        }
        for rf in fields {
            self.walk_field_def(&rf.field, data, depth, on_asset)?;
        }
        ControlFlow::Continue(())
    }

    fn walk_field_defs<F>(
        &mut self,
        fields: &[FieldDefinition],
        data: &IndexMap<String, FieldValue>,
        depth: usize,
        on_asset: &mut F,
    ) -> ControlFlow<()>
    where
        F: FnMut(String) -> ControlFlow<()>,
    {
        if depth > MAX_NESTING_DEPTH {
            return ControlFlow::Continue(());
        }
        for field in fields {
            self.walk_field_def(field, data, depth, on_asset)?;
        }
        ControlFlow::Continue(())
    }

    fn walk_field_def<F>(
        &mut self,
        field: &FieldDefinition,
        data: &IndexMap<String, FieldValue>,
        depth: usize,
        on_asset: &mut F,
    ) -> ControlFlow<()>
    where
        F: FnMut(String) -> ControlFlow<()>,
    {
        let Some(val) = data.get(&field.handle) else {
            return ControlFlow::Continue(());
        };

        match field.field_type {
            FieldType::Asset => {
                let field_disk = field
                    .config
                    .get("disk")
                    .and_then(Value::as_str)
                    .unwrap_or(&self.graph.config.storage.default_disk);
                if field_disk != self.target_disk {
                    return ControlFlow::Continue(());
                }
                walk_asset_paths_in_value(val, on_asset)
            }
            FieldType::Group => {
                if let FieldValue::Map(child_map) = val
                    && let Some(child_defs) =
                        expand_group_field_defs(field, &self.graph.fieldsets)
                {
                    return self.walk_field_defs(&child_defs, child_map, depth + 1, on_asset);
                }
                ControlFlow::Continue(())
            }
            FieldType::Replicator => {
                if let FieldValue::Replicator(blocks) = val {
                    for block in blocks {
                        if let Some(resolved) = self.resolve_block_cached(&block.block_type) {
                            self.walk_resolved_fields(
                                &resolved,
                                &block.values,
                                depth + 1,
                                on_asset,
                            )?;
                        }
                    }
                }
                ControlFlow::Continue(())
            }
            FieldType::Aesop => {
                if let FieldValue::Aesop(nodes) = val {
                    for node in nodes {
                        if let AesopNode::Set {
                            block_type, values, ..
                        } = node
                            && let Some(resolved) = self.resolve_block_cached(block_type)
                        {
                            self.walk_resolved_fields(&resolved, values, depth + 1, on_asset)?;
                        }
                    }
                }
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Continue(()),
        }
    }
}

fn walk_asset_paths_in_value<F>(val: &FieldValue, on_asset: &mut F) -> ControlFlow<()>
where
    F: FnMut(String) -> ControlFlow<()>,
{
    match val {
        FieldValue::String(raw) => {
            if let Some(norm) = normalize_ref_path(raw) {
                on_asset(norm)?;
            }
        }
        FieldValue::List(items) => {
            for item in items {
                if let FieldValue::String(raw) = item
                    && let Some(norm) = normalize_ref_path(raw)
                {
                    on_asset(norm)?;
                }
            }
        }
        _ => {}
    }
    ControlFlow::Continue(())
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
