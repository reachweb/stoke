//! Taxonomy reference queries on [`ContentGraph`]: which entries use a term, which Blueprint fields
//! target a taxonomy, and removing term references from an entry without touching other fields.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use indexmap::IndexMap;
use serde::Serialize;

use super::{
    ContentGraph, MAX_LINEAGE_HOPS, extract_reference_strings, extract_resolved_group_fields,
    extract_string_array_config, normalize_uri,
};
use crate::models::{CollectionConfig, Entry, TaxonomyConfig, Term};
use crate::schema::{
    AesopNode, Blueprint, BlueprintFieldEntry, FieldDefinition, FieldType, FieldValue,
    MAX_NESTING_DEPTH,
};

/// A Blueprint, block, or fieldset field whose `taxonomies` config names a taxonomy.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxonomyFieldRef {
    /// Schema key (`collections/articles/article`, `blocks/hero`, `fieldsets/meta`).
    pub blueprint_key: String,
    /// Field handle, dot-joined for fields nested in groups.
    pub field_handle: String,
}

/// What kind of content holds a [`GlobalTermRef`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TermHolderKind {
    /// A global set.
    Global,
    /// Another taxonomy term.
    Term,
    /// The default value of a Blueprint, block, or fieldset field.
    Default,
}

/// Something other than an entry that uses taxonomy terms: a global set, another term, or a field's
/// default value. Only editing it can remove the reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalTermRef {
    /// What holds the reference.
    pub kind: TermHolderKind,
    /// Global set handle, term slug, or field handle (dot-joined inside groups).
    pub handle: String,
    /// Taxonomy of a term, or schema key of a field (`collections/articles/article`).
    pub container: Option<String>,
    /// Site handle; empty for a field, which applies to every site.
    pub site: String,
    /// Display title.
    pub title: String,
    /// Slugs of the terms it uses.
    pub term_slugs: Vec<String>,
}

/// What still uses a taxonomy and prevents [`crate::store::ContentStore::delete_taxonomy`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaxonomyDeleteBlockers {
    /// Entries on any site that use one of its terms.
    pub entry_ids: BTreeSet<String>,
    /// Global sets, terms of other taxonomies, and field defaults that use one of its terms.
    pub globals: Vec<GlobalTermRef>,
    /// Schema fields that target it.
    pub fields: Vec<TaxonomyFieldRef>,
}

impl TaxonomyDeleteBlockers {
    /// Returns `true` when nothing blocks the delete.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entry_ids.is_empty() && self.globals.is_empty() && self.fields.is_empty()
    }
}

impl ContentGraph {
    /// Returns the public URI a term is served at, including the term's site `url_prefix` and the
    /// `/{taxonomy}/{slug}` default the router applies to taxonomies without an explicit `route`
    /// (where [`Term::uri`] is `None`).
    #[must_use]
    pub fn public_term_uri(&self, term: &Term) -> String {
        self.public_term_uri_for_site(&term.site, term)
    }

    /// Returns the public URI for `term` rendered under `site_handle` (used when a secondary site
    /// serves a fallback-site term under its own `url_prefix`).
    #[must_use]
    pub fn public_term_uri_for_site(&self, site_handle: &str, term: &Term) -> String {
        let local = match term.uri.as_deref() {
            Some(uri) => normalize_uri(uri),
            None => normalize_uri(&format!(
                "/{}/{}",
                term.taxonomy,
                term.slug.trim_matches('/')
            )),
        };
        self.public_uri_for_site(site_handle, &local)
    }

    /// Maps every used term ID in `taxonomy` to the IDs of the entries that use it.
    ///
    /// Covers `terms` fields at any depth (groups, Replicator blocks, Aesop sets), values a localized
    /// entry inherits through `origin_id`, and the conventional top-level key named after the taxonomy
    /// when no Blueprint declares that key.
    #[must_use]
    pub fn term_usage(&self, taxonomy: &str) -> HashMap<String, BTreeSet<String>> {
        let mut usage: HashMap<String, BTreeSet<String>> = HashMap::new();
        // `backlinks` already holds what entries without an origin reference through their Blueprint.
        for term in self.terms_by_id.values().filter(|t| t.taxonomy == taxonomy) {
            let own: BTreeSet<String> = self
                .backlinks
                .get(&term.id)
                .into_iter()
                .flatten()
                .filter(|id| self.entry(id).is_some_and(|e| e.origin_id.is_none()))
                .cloned()
                .collect();
            if !own.is_empty() {
                usage.insert(term.id.clone(), own);
            }
        }
        for entry in self.entries_by_id.values() {
            if entry.origin_id.is_some() || entry.data.contains_key(taxonomy) {
                self.visit_term_references(entry, &mut |term_id, _| {
                    if self.term(term_id).is_some_and(|t| t.taxonomy == taxonomy) {
                        usage
                            .entry(term_id.to_owned())
                            .or_default()
                            .insert(entry.id.clone());
                    }
                });
            }
        }
        usage
    }

    /// Returns the ID of the entry `entry` inherits one of `term_ids` from, if it does.
    ///
    /// The reference has to be taken out there, because `entry` has no value of its own to change.
    #[must_use]
    pub fn inherited_term_source(
        &self,
        entry: &Entry,
        term_ids: &HashSet<String>,
    ) -> Option<String> {
        let mut source = None;
        self.visit_term_references(entry, &mut |term_id, from| {
            if from.id != entry.id && term_ids.contains(term_id) {
                source.get_or_insert_with(|| from.id.clone());
            }
        });
        source
    }

    /// Calls `visit` with each term `entry` uses and the entry that value is stored on.
    fn visit_term_references<'a>(&'a self, entry: &'a Entry, visit: &mut dyn FnMut(&str, &'a Entry)) {
        let resolved = self
            .blueprint_for_entry(entry)
            .and_then(|bp| self.resolved_fields_for_blueprint(bp));
        for field in resolved.iter().flat_map(|fields| fields.iter()).map(|rf| &rf.field) {
            if !field.localizable
                && entry.origin_id.is_some()
                && self.field_has_nested_localizable(field)
            {
                let chain = self.collect_lineage_chain(entry);
                if let Some((&root, local_chain)) = chain.split_last() {
                    let root_val = root.data.get(&field.handle);
                    let local_vals: Vec<(&Entry, Option<&FieldValue>)> = local_chain
                        .iter()
                        .map(|e| (*e, e.data.get(&field.handle)))
                        .collect();
                    self.visit_partially_localizable_field_terms(
                        field,
                        root,
                        root_val,
                        &local_vals,
                        &entry.site,
                        0,
                        visit,
                    );
                }
            } else if let Some((source, value)) =
                self.stored_value(entry, &field.handle, field.localizable)
            {
                self.visit_field_terms(field, value, &entry.site, 0, &mut |id| visit(id, source));
            }
        }
        for taxonomy in self.taxonomies.keys() {
            if !self.entry_declares_field(entry, taxonomy)
                && let Some((source, value)) = self.stored_value(entry, taxonomy, false)
            {
                self.visit_terms(value, std::slice::from_ref(taxonomy), &entry.site, &mut |id| {
                    visit(id, source);
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_partially_localizable_field_terms<'a>(
        &'a self,
        field: &FieldDefinition,
        root_entry: &'a Entry,
        root_val: Option<&'a FieldValue>,
        local_vals: &[(&'a Entry, Option<&'a FieldValue>)],
        site: &str,
        depth: usize,
        visit: &mut dyn FnMut(&str, &'a Entry),
    ) {
        if depth > MAX_NESTING_DEPTH {
            return;
        }
        if field.localizable {
            if let Some((source, val)) = local_vals
                .iter()
                .find_map(|(e, opt)| opt.map(|v| (*e, v)))
            {
                self.visit_field_terms(field, val, site, depth, &mut |id| visit(id, source));
            } else if let Some(val) = root_val {
                self.visit_field_terms(field, val, site, depth, &mut |id| visit(id, root_entry));
            }
            return;
        }
        if !self.field_has_nested_localizable(field) {
            if let Some(val) = root_val {
                self.visit_field_terms(field, val, site, depth, &mut |id| visit(id, root_entry));
            }
            return;
        }

        match field.field_type {
            FieldType::Group => {
                let root_map = match root_val {
                    Some(FieldValue::Map(m)) => Some(m),
                    _ => None,
                };
                let local_maps: Vec<(&'a Entry, Option<&'a IndexMap<String, FieldValue>>)> =
                    local_vals
                        .iter()
                        .map(|(e, opt)| {
                            let m = match opt {
                                Some(FieldValue::Map(m)) => Some(m),
                                _ => None,
                            };
                            (*e, m)
                        })
                        .collect();
                for child in field.resolve_group_children(&self.fieldsets, &self.blocks) {
                    let child_root = root_map.and_then(|m| m.get(&child.handle));
                    let child_locals: Vec<(&'a Entry, Option<&'a FieldValue>)> = local_maps
                        .iter()
                        .map(|(e, m)| (*e, m.and_then(|map| map.get(&child.handle))))
                        .collect();
                    self.visit_partially_localizable_field_terms(
                        &child,
                        root_entry,
                        child_root,
                        &child_locals,
                        site,
                        depth + 1,
                        visit,
                    );
                }
            }
            FieldType::Replicator => {
                let Some(FieldValue::Replicator(root_blocks)) = root_val else {
                    return;
                };
                for rb in root_blocks {
                    let matching: Vec<(&'a Entry, Option<&'a IndexMap<String, FieldValue>>)> =
                        local_vals
                            .iter()
                            .map(|(e, opt)| {
                                let found = match opt {
                                    Some(FieldValue::Replicator(blocks)) => blocks
                                        .iter()
                                        .find(|b| b.id == rb.id && b.block_type == rb.block_type)
                                        .map(|b| &b.values),
                                    _ => None,
                                };
                                (*e, found)
                            })
                            .collect();
                    self.visit_partially_localizable_block_terms(
                        &rb.block_type,
                        root_entry,
                        &rb.values,
                        &matching,
                        site,
                        depth + 1,
                        visit,
                    );
                }
            }
            FieldType::Aesop => {
                let Some(FieldValue::Aesop(root_nodes)) = root_val else {
                    return;
                };
                for rn in root_nodes {
                    if let AesopNode::Set {
                        id: r_id,
                        block_type: r_bt,
                        values: r_vals,
                        ..
                    } = rn
                    {
                        let matching: Vec<(&'a Entry, Option<&'a IndexMap<String, FieldValue>>)> =
                            local_vals
                                .iter()
                                .map(|(e, opt)| {
                                    let found = match opt {
                                        Some(FieldValue::Aesop(nodes)) => {
                                            nodes.iter().find_map(|n| match n {
                                                AesopNode::Set {
                                                    id,
                                                    block_type,
                                                    values,
                                                    ..
                                                } if id == r_id && block_type == r_bt => {
                                                    Some(values)
                                                }
                                                _ => None,
                                            })
                                        }
                                        _ => None,
                                    };
                                    (*e, found)
                                })
                                .collect();
                        self.visit_partially_localizable_block_terms(
                            r_bt,
                            root_entry,
                            r_vals,
                            &matching,
                            site,
                            depth + 1,
                            visit,
                        );
                    }
                }
            }
            _ => {
                if let Some(val) = root_val {
                    self.visit_field_terms(field, val, site, depth, &mut |id| {
                        visit(id, root_entry)
                    });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn visit_partially_localizable_block_terms<'a>(
        &'a self,
        block_type: &str,
        root_entry: &'a Entry,
        root_values: &'a IndexMap<String, FieldValue>,
        local_block_values: &[(&'a Entry, Option<&'a IndexMap<String, FieldValue>>)],
        site: &str,
        depth: usize,
        visit: &mut dyn FnMut(&str, &'a Entry),
    ) {
        let Some(resolved) = self
            .blocks
            .get(block_type)
            .and_then(|block| self.resolved_fields_for_blueprint(block))
        else {
            return;
        };
        for rf in resolved.iter() {
            let child_root = root_values.get(&rf.field.handle);
            let child_locals: Vec<(&'a Entry, Option<&'a FieldValue>)> = local_block_values
                .iter()
                .map(|(e, m)| (*e, m.and_then(|map| map.get(&rf.field.handle))))
                .collect();
            self.visit_partially_localizable_field_terms(
                &rf.field,
                root_entry,
                child_root,
                &child_locals,
                site,
                depth,
                visit,
            );
        }
    }

    /// Finds the value `entry` really has for a top-level field and the entry it is stored on, with
    /// the same precedence as [`Self::resolve_entry_field`].
    fn stored_value<'a>(
        &'a self,
        entry: &'a Entry,
        handle: &str,
        localizable: bool,
    ) -> Option<(&'a Entry, &'a FieldValue)> {
        if !localizable {
            let root = self.walk_to_root_origin(entry);
            return root.data.get(handle).map(|value| (root, value));
        }
        let mut visited = HashSet::new();
        let mut current = entry;
        for _ in 0..=MAX_LINEAGE_HOPS {
            if let Some(value) = current.data.get(handle) {
                return Some((current, value));
            }
            if !visited.insert(current.id.as_str()) {
                return None;
            }
            current = self.entries_by_id.get(current.origin_id.as_deref()?)?;
        }
        None
    }

    fn visit_field_terms(
        &self,
        field: &FieldDefinition,
        value: &FieldValue,
        site: &str,
        depth: usize,
        visit: &mut dyn FnMut(&str),
    ) {
        if depth > MAX_NESTING_DEPTH {
            return;
        }
        match (field.field_type, value) {
            (FieldType::Terms, _) => {
                let allowed = extract_string_array_config(&field.config, "taxonomies");
                self.visit_terms(value, &allowed, site, visit);
            }
            (FieldType::Group, FieldValue::Map(children)) => {
                for child in extract_resolved_group_fields(field).iter().flatten() {
                    if let Some(value) = children.get(&child.handle) {
                        self.visit_field_terms(child, value, site, depth + 1, visit);
                    }
                }
            }
            (FieldType::Replicator, FieldValue::Replicator(blocks)) => {
                for block in blocks {
                    self.visit_block_terms(&block.block_type, &block.values, site, depth, visit);
                }
            }
            (FieldType::Aesop, FieldValue::Aesop(nodes)) => {
                for node in nodes {
                    if let AesopNode::Set {
                        block_type, values, ..
                    } = node
                    {
                        self.visit_block_terms(block_type, values, site, depth, visit);
                    }
                }
            }
            _ => {}
        }
    }

    fn visit_block_terms(
        &self,
        block_type: &str,
        values: &IndexMap<String, FieldValue>,
        site: &str,
        depth: usize,
        visit: &mut dyn FnMut(&str),
    ) {
        let resolved = self
            .blocks
            .get(block_type)
            .and_then(|block| self.resolved_fields_for_blueprint(block));
        for field in resolved.iter().flat_map(|fields| fields.iter()).map(|rf| &rf.field) {
            if let Some(value) = values.get(&field.handle) {
                self.visit_field_terms(field, value, site, depth + 1, visit);
            }
        }
    }

    fn visit_terms(
        &self,
        value: &FieldValue,
        allowed: &[String],
        site: &str,
        visit: &mut dyn FnMut(&str),
    ) {
        for reference in extract_reference_strings(value) {
            if let Some(id) = self.resolve_term_reference(reference, allowed, site) {
                visit(&id);
            }
        }
    }

    /// Lists the global sets, other terms, and field defaults that use one of `term_ids`.
    ///
    /// A term in `term_ids` isn't listed as a holder, because it goes together with the others.
    #[must_use]
    pub fn globals_using_terms(&self, term_ids: &[String]) -> Vec<GlobalTermRef> {
        let mut out = Vec::new();
        for global in self.globals.values() {
            let slugs = self.referenced_slugs(
                self.blueprint_for_global(global),
                &global.data,
                &global.site,
                term_ids,
            );
            if !slugs.is_empty() {
                out.push(GlobalTermRef {
                    kind: TermHolderKind::Global,
                    handle: global.handle.clone(),
                    container: None,
                    site: global.site.clone(),
                    title: global.title.clone().unwrap_or_else(|| global.handle.clone()),
                    term_slugs: slugs,
                });
            }
        }
        for term in self.terms_by_id.values().filter(|term| !term_ids.contains(&term.id)) {
            let slugs = self.referenced_slugs(
                self.blueprint_for_term(term),
                &term.data,
                &term.site,
                term_ids,
            );
            if !slugs.is_empty() {
                out.push(GlobalTermRef {
                    kind: TermHolderKind::Term,
                    handle: term.slug.clone(),
                    container: Some(term.taxonomy.clone()),
                    site: term.site.clone(),
                    title: term.title.clone(),
                    term_slugs: slugs,
                });
            }
        }

        let schemas = self
            .blueprints
            .iter()
            .map(|(key, bp)| (key.clone(), &bp.title, bp.sections.values()))
            .chain(self.blocks.iter().map(|(handle, block)| {
                (format!("blocks/{handle}"), &block.title, block.sections.values())
            }))
            .map(|(key, title, sections)| {
                (key, title, sections.flat_map(|section| &section.fields).collect::<Vec<_>>())
            })
            .chain(self.fieldsets.iter().map(|(handle, fieldset)| {
                let fields = fieldset.fields.iter().collect();
                (format!("fieldsets/{handle}"), &fieldset.title, fields)
            }));
        for (key, title, entries) in schemas {
            for entry in entries {
                if let BlueprintFieldEntry::Inline(field) = entry {
                    self.collect_default_refs(field, "", 0, term_ids, &mut |handle, display, slugs| {
                        out.push(GlobalTermRef {
                            kind: TermHolderKind::Default,
                            handle,
                            container: Some(key.clone()),
                            site: String::new(),
                            title: format!("{display} in {title}"),
                            term_slugs: slugs,
                        });
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            (a.kind, &a.container, &a.handle, &a.site)
                .cmp(&(b.kind, &b.container, &b.handle, &b.site))
        });
        out
    }

    /// Slugs of the `term_ids` that `data` uses, following `blueprint`.
    fn referenced_slugs(
        &self,
        blueprint: Option<&Arc<Blueprint>>,
        data: &IndexMap<String, FieldValue>,
        site: &str,
        term_ids: &[String],
    ) -> Vec<String> {
        let resolved = blueprint.and_then(|bp| self.resolved_fields_for_blueprint(bp));
        let mut slugs = BTreeSet::new();
        for field in resolved.iter().flat_map(|fields| fields.iter()).map(|rf| &rf.field) {
            if let Some(value) = data.get(&field.handle) {
                self.visit_field_terms(field, value, site, 0, &mut |id| {
                    if term_ids.iter().any(|wanted| wanted == id)
                        && let Some(term) = self.term(id)
                    {
                        slugs.insert(term.slug.clone());
                    }
                });
            }
        }
        slugs.into_iter().collect()
    }

    /// Reports the `terms` fields in `field` whose default value is one of `term_ids`.
    fn collect_default_refs(
        &self,
        field: &FieldDefinition,
        prefix: &str,
        depth: usize,
        term_ids: &[String],
        report: &mut dyn FnMut(String, &str, Vec<String>),
    ) {
        let handle = format!("{prefix}{}", field.handle);
        if let Some(default) = &field.default {
            // A default has no site of its own: it stands for the term each site resolves it to.
            let mut slugs = BTreeSet::new();
            for term in term_ids.iter().filter_map(|id| self.term(id)) {
                self.visit_field_terms(field, default, &term.site, 0, &mut |id| {
                    if id == term.id {
                        slugs.insert(term.slug.clone());
                    }
                });
            }
            if !slugs.is_empty() {
                report(handle.clone(), &field.display, slugs.into_iter().collect());
            }
        }
        if field.field_type == FieldType::Group && depth < MAX_NESTING_DEPTH {
            for child in extract_resolved_group_fields(field).iter().flatten() {
                self.collect_default_refs(child, &format!("{handle}."), depth + 1, term_ids, report);
            }
        }
    }

    /// Maps each entry that uses one of `term_ids` to the slugs it uses, sorted.
    #[must_use]
    pub fn term_backlinks(
        &self,
        taxonomy: &str,
        term_ids: &[String],
    ) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (term_id, entry_ids) in self.term_usage(taxonomy) {
            if let Some(term) = self.term(&term_id)
                && term_ids.contains(&term_id)
            {
                for entry_id in entry_ids {
                    out.entry(entry_id).or_default().push(term.slug.clone());
                }
            }
        }
        out.values_mut().for_each(|slugs| slugs.sort());
        out
    }

    /// Lists what prevents deleting `taxonomy`.
    #[must_use]
    pub fn taxonomy_delete_blockers(&self, taxonomy: &str) -> TaxonomyDeleteBlockers {
        let term_ids: Vec<String> = self
            .terms_by_id
            .values()
            .filter(|term| term.taxonomy == taxonomy)
            .map(|term| term.id.clone())
            .collect();
        // Defaults in the taxonomy's own term Blueprints stop mattering together with its terms.
        let own_prefix = format!("taxonomies/{taxonomy}/");
        let mut globals = self.globals_using_terms(&term_ids);
        globals.retain(|holder| {
            holder.kind != TermHolderKind::Default
                || !holder.container.as_ref().is_some_and(|key| key.starts_with(&own_prefix))
        });
        TaxonomyDeleteBlockers {
            globals,
            entry_ids: self.term_usage(taxonomy).into_values().flatten().collect(),
            fields: self.fields_targeting_taxonomy(taxonomy),
        }
    }

    /// Resolves the Blueprint new terms of `taxonomy` use, when it exists.
    #[must_use]
    pub fn default_blueprint_for_taxonomy(
        &self,
        taxonomy: &TaxonomyConfig,
    ) -> Option<&Arc<Blueprint>> {
        let key = taxonomy.default_blueprint.as_deref().unwrap_or("term");
        self.blueprints.get(key).or_else(|| {
            self.blueprints
                .get(&format!("taxonomies/{}/{key}", taxonomy.handle))
        })
    }

    /// Lists every schema field that explicitly targets `taxonomy`, sorted by key and handle.
    ///
    /// Fields without a `taxonomies` list accept any taxonomy and are not included, and neither are
    /// the taxonomy's own term Blueprints.
    #[must_use]
    pub fn fields_targeting_taxonomy(&self, taxonomy: &str) -> Vec<TaxonomyFieldRef> {
        let own_prefix = format!("taxonomies/{taxonomy}/");
        let mut out = BTreeSet::new();
        for (key, bp) in &self.blueprints {
            if !key.starts_with(&own_prefix) {
                for section in bp.sections.values() {
                    collect_targeting_fields(&section.fields, taxonomy, key, "", 0, &mut out);
                }
            }
        }
        for (handle, block) in &self.blocks {
            let key = format!("blocks/{handle}");
            for section in block.sections.values() {
                collect_targeting_fields(&section.fields, taxonomy, &key, "", 0, &mut out);
            }
        }
        for (handle, fieldset) in &self.fieldsets {
            let key = format!("fieldsets/{handle}");
            collect_targeting_fields(&fieldset.fields, taxonomy, &key, "", 0, &mut out);
        }
        out.into_iter().collect()
    }

    /// Returns `true` when editors can already assign terms of `taxonomy` through a `terms` field on
    /// `blueprint` (top level, imported, or inside a group).
    #[must_use]
    pub fn blueprint_accepts_taxonomy(&self, blueprint: &Blueprint, taxonomy: &str) -> bool {
        fn accepts(field: &FieldDefinition, taxonomy: &str, depth: usize) -> bool {
            match field.field_type {
                FieldType::Terms => {
                    let allowed = extract_string_array_config(&field.config, "taxonomies");
                    allowed.is_empty() || allowed.iter().any(|t| t == taxonomy)
                }
                FieldType::Group if depth < MAX_NESTING_DEPTH => {
                    extract_resolved_group_fields(field).is_some_and(|children| {
                        children
                            .iter()
                            .any(|child| accepts(child, taxonomy, depth + 1))
                    })
                }
                _ => false,
            }
        }
        self.resolved_fields_for_blueprint(blueprint)
            .is_some_and(|fields| fields.iter().any(|rf| accepts(&rf.field, taxonomy, 0)))
    }

    /// Resolves the Blueprint new entries in `collection` use, falling back to the first one in the
    /// collection's namespace when `default_blueprint` is unset or dangling.
    #[must_use]
    pub fn default_blueprint_for_collection(
        &self,
        collection: &CollectionConfig,
    ) -> Option<&Arc<Blueprint>> {
        if let Some(key) = collection.default_blueprint.as_deref()
            && let Some(bp) = self.resolve_collection_blueprint(key, &collection.handle)
        {
            return Some(bp);
        }
        let namespace = format!("collections/{}", collection.handle);
        self.blueprints
            .iter()
            .filter(|(_, bp)| bp.namespace == namespace)
            .min_by(|(a, _), (b, _)| a.cmp(b))
            .map(|(_, bp)| bp)
    }

    /// Returns `entry.data` without references to `term_ids`, or `None` when it has none.
    ///
    /// Only references stored on `entry` itself are removed; see [`Self::inherited_term_source`]. A
    /// value has to be a reference to go, so a text field that happens to
    /// contain a term's slug is left alone.
    #[must_use]
    pub fn strip_term_references(
        &self,
        entry: &Entry,
        term_ids: &HashSet<String>,
    ) -> Option<IndexMap<String, FieldValue>> {
        let mut data = entry.data.clone();
        let mut changed = false;

        if let Some(resolved) = self
            .blueprint_for_entry(entry)
            .and_then(|bp| self.resolved_fields_for_blueprint(bp))
        {
            changed |= self.strip_from_fields(
                &entry.site,
                entry.origin_id.is_some(),
                resolved.iter().map(|rf| &rf.field),
                &mut data,
                term_ids,
                0,
            );
        }

        let taxonomies: BTreeSet<&str> = term_ids
            .iter()
            .filter_map(|id| self.terms_by_id.get(id))
            .map(|term| term.taxonomy.as_str())
            .collect();
        for taxonomy in taxonomies {
            if !self.entry_declares_field(entry, taxonomy) {
                changed |= self.strip_references_at(
                    &entry.site,
                    taxonomy,
                    &[taxonomy.to_owned()],
                    &mut data,
                    term_ids,
                );
            }
        }

        changed.then_some(data)
    }

    fn entry_declares_field(&self, entry: &Entry, handle: &str) -> bool {
        self.blueprint_for_entry(entry)
            .is_some_and(|bp| self.blueprint_declares_field(bp, handle))
    }

    fn strip_from_fields<'a>(
        &self,
        site: &str,
        has_origin: bool,
        fields: impl Iterator<Item = &'a FieldDefinition>,
        data: &mut IndexMap<String, FieldValue>,
        term_ids: &HashSet<String>,
        depth: usize,
    ) -> bool {
        if depth > MAX_NESTING_DEPTH {
            return false;
        }
        let mut changed = false;
        for field in fields {
            match field.field_type {
                FieldType::Terms => {
                    let allowed = extract_string_array_config(&field.config, "taxonomies");
                    let had_key = data.contains_key(&field.handle);
                    let field_changed =
                        self.strip_references_at(site, &field.handle, &allowed, data, term_ids);
                    if field_changed {
                        changed = true;
                        let falls_back = field.default.is_some() || (has_origin && field.localizable);
                        if falls_back && had_key && !data.contains_key(&field.handle) {
                            data.insert(field.handle.clone(), FieldValue::Null);
                        }
                    }
                }
                FieldType::Group => {
                    if let Some(FieldValue::Map(children)) = data.get_mut(&field.handle)
                        && let Some(defs) = extract_resolved_group_fields(field)
                    {
                        changed |= self.strip_from_fields(
                            site,
                            has_origin,
                            defs.iter(),
                            children,
                            term_ids,
                            depth + 1,
                        );
                    }
                }
                FieldType::Replicator => {
                    if let Some(FieldValue::Replicator(blocks)) = data.get_mut(&field.handle) {
                        for block in blocks {
                            changed |= self.strip_from_block(
                                site,
                                has_origin,
                                &block.block_type,
                                &mut block.values,
                                term_ids,
                                depth,
                            );
                        }
                    }
                }
                FieldType::Aesop => {
                    if let Some(FieldValue::Aesop(nodes)) = data.get_mut(&field.handle) {
                        for node in nodes {
                            if let AesopNode::Set {
                                block_type, values, ..
                            } = node
                            {
                                changed |= self.strip_from_block(
                                    site,
                                    has_origin,
                                    block_type,
                                    values,
                                    term_ids,
                                    depth,
                                );
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        changed
    }

    fn strip_from_block(
        &self,
        site: &str,
        has_origin: bool,
        block_type: &str,
        values: &mut IndexMap<String, FieldValue>,
        term_ids: &HashSet<String>,
        depth: usize,
    ) -> bool {
        self.blocks
            .get(block_type)
            .and_then(|block| self.resolved_fields_for_blueprint(block))
            .is_some_and(|resolved| {
                self.strip_from_fields(
                    site,
                    has_origin,
                    resolved.iter().map(|rf| &rf.field),
                    values,
                    term_ids,
                    depth + 1,
                )
            })
    }

    fn strip_references_at(
        &self,
        site: &str,
        key: &str,
        allowed: &[String],
        data: &mut IndexMap<String, FieldValue>,
        term_ids: &HashSet<String>,
    ) -> bool {
        let is_target = |value: &FieldValue| {
            matches!(value, FieldValue::String(reference)
                if self
                    .resolve_term_reference(reference, allowed, site)
                    .is_some_and(|id| term_ids.contains(&id)))
        };
        match data.get_mut(key) {
            Some(FieldValue::List(items)) => {
                let before = items.len();
                items.retain(|item| !is_target(item));
                items.len() != before
            }
            Some(value) if is_target(value) => {
                data.shift_remove(key);
                true
            }
            _ => false,
        }
    }
}

fn collect_targeting_fields(
    entries: &[BlueprintFieldEntry],
    taxonomy: &str,
    schema_key: &str,
    prefix: &str,
    depth: usize,
    out: &mut BTreeSet<TaxonomyFieldRef>,
) {
    if depth > MAX_NESTING_DEPTH {
        return;
    }
    for entry in entries {
        let BlueprintFieldEntry::Inline(field) = entry else {
            continue;
        };
        let handle = format!("{prefix}{}", field.handle);
        match field.field_type {
            FieldType::Terms => {
                if extract_string_array_config(&field.config, "taxonomies")
                    .iter()
                    .any(|t| t == taxonomy)
                {
                    out.insert(TaxonomyFieldRef {
                        blueprint_key: schema_key.to_owned(),
                        field_handle: handle,
                    });
                }
            }
            FieldType::Group => {
                if let Some(children) = extract_resolved_group_fields(field) {
                    let children: Vec<BlueprintFieldEntry> = children
                        .into_iter()
                        .map(BlueprintFieldEntry::Inline)
                        .collect();
                    collect_targeting_fields(
                        &children,
                        taxonomy,
                        schema_key,
                        &format!("{handle}."),
                        depth + 1,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}
