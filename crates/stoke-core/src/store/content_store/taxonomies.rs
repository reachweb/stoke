//! Serialized write APIs for taxonomies (`taxonomy.yaml`) and their terms.
//!
//! One operation can touch several files (a taxonomy, the collections that link it, and their
//! Blueprints). Every change is planned and validated in memory first, then written under
//! `write_lock`, and rolled back if a later write fails.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use indexmap::IndexMap;
use serde_json::{Value, json};

use super::{
    ContentStore, ENTRY_ENVELOPE_KEYS, StoreError, StoreEvent, default_site_handle,
    ensure_case_rename_on_disk, hash_file_bounded, run_blocking_io, serialize_entry_document,
    validate_site_handle_input,
};
use crate::fs::{SafePath, atomic_write_bytes, atomic_write_string};
use crate::loader::{MAX_ENTRY_FILE_BYTES, parse_entry_bytes};
use crate::models::{
    CollectionConfig, Entry, MAX_MODEL_YAML_BYTES, MAX_TAXONOMY_TITLE_CHARS, MAX_TERM_TITLE_CHARS,
    TaxonomyConfig, Term, parse_yaml_mapping, read_capped_utf8_with_hash,
    validate_new_taxonomy_handle, validate_new_term_slug, validate_term_route,
};
use crate::schema::{
    Blueprint, CoercionOptions, FieldDefinition, FieldType, FieldValue, coerce_data_for_blueprint,
};
use crate::store::graph::{
    ContentGraph, field_map_to_json_map, load_taxonomy_terms_from_disk, posix_path,
};
use crate::store::yaml_patch::{append_blueprint_field, patch_yaml_mapping, unstorable};
use crate::validation::{
    DiagnosticCategory, DiagnosticSeverity, ValidationContext, ValidationDiagnostic,
    truncate_actual,
};

/// Input for [`ContentStore::save_taxonomy`].
#[derive(Debug, Clone)]
pub struct SaveTaxonomyInput {
    /// Taxonomy handle (`^[a-z0-9_]+$`).
    pub handle: String,
    /// Display title. `None` keeps the current one and is refused when creating.
    pub title: Option<String>,
    /// Route pattern for term pages. `None` keeps the current one; `Some(None)` clears it, so terms
    /// are served at `/{handle}/{slug}`.
    pub route: Option<Option<String>>,
    /// Fail with [`StoreError::AlreadyExists`] instead of updating an existing taxonomy.
    pub create: bool,
    /// Collections that list this taxonomy after the save; `None` leaves every link alone.
    pub collections: Option<Vec<String>>,
    /// Also add a missing `terms` field to collections in `collections` that were linked before.
    /// Newly linked ones always get it. Leave this off when a form resubmits its current links, so a
    /// field someone removed on purpose stays removed.
    pub ensure_fields: bool,
    /// Whether the caller may edit `collection.yaml` files and the Blueprints of collections.
    pub may_edit_collections: bool,
    /// [`ContentStore::taxonomy_etag`] value the caller last saw.
    pub expected_etag: Option<String>,
}

/// Result of [`ContentStore::save_taxonomy`].
#[derive(Debug, Clone)]
pub struct SavedTaxonomy {
    /// Saved configuration.
    pub config: Arc<TaxonomyConfig>,
    /// [`ContentStore::taxonomy_etag`] after the save.
    pub etag: String,
    /// Collections whose Blueprint got a new `terms` field.
    pub fields_added: Vec<String>,
    /// Workspace-relative paths that changed on disk; empty when nothing had to change.
    pub changed_files: Vec<String>,
}

/// Input for [`ContentStore::create_term`].
#[derive(Debug, Clone)]
pub struct CreateTermInput {
    /// Owning taxonomy handle.
    pub taxonomy: String,
    /// Site handle.
    pub site: String,
    /// Slug; see [`crate::models::slugify_term`] to derive one from the title.
    pub slug: String,
    /// Display title.
    pub title: String,
    /// Other fields, validated against the term Blueprint. `None` creates the term with only a title
    /// and leaves required fields for later.
    pub data: Option<IndexMap<String, FieldValue>>,
    /// Coercion applied to `data` before validation.
    pub coercion_options: CoercionOptions,
}

/// Result of [`ContentStore::create_term`] and [`ContentStore::update_term`].
#[derive(Debug, Clone)]
pub struct SavedTerm {
    /// The term as saved.
    pub term: Arc<Term>,
    /// Workspace-relative paths that changed on disk, with the old one after a rename. Empty when
    /// nothing had to change.
    pub changed_files: Vec<String>,
}

/// Input for [`ContentStore::delete_terms`].
#[derive(Debug, Clone, Default)]
pub struct DeleteTermsInput {
    /// Owning taxonomy handle.
    pub taxonomy: String,
    /// IDs of the terms to delete.
    pub term_ids: Vec<String>,
    /// Delete even when entries use the terms.
    pub force: bool,
    /// With `force`, first take the terms out of the entries that use them.
    pub remove_links: bool,
    /// With `force`, the entry count per term slug the user confirmed. The call fails with
    /// [`StoreError::UsageChanged`] when a term has more now. A missing slug counts as 0.
    pub expected_usage: Option<HashMap<String, usize>>,
    /// Editor or agent recorded on entries changed by `remove_links`.
    pub updated_by: Option<String>,
}

/// Result of [`ContentStore::delete_terms`].
#[derive(Debug, Clone, Default)]
pub struct DeletedTerms {
    /// Deleted terms as they were.
    pub terms: Vec<Arc<Term>>,
    /// Entries saved without the terms.
    pub unlinked_entries: Vec<Arc<Entry>>,
    /// Workspace-relative paths that changed or were removed.
    pub changed_files: Vec<String>,
}

/// Input for [`ContentStore::update_term`].
#[derive(Debug, Clone)]
pub struct UpdateTermInput {
    /// Owning taxonomy handle.
    pub taxonomy: String,
    /// Site handle.
    pub site: String,
    /// Slug the term has now.
    pub current_slug: String,
    /// Slug the term should have; it can only differ while no entry uses the term.
    pub slug: String,
    /// Term fields. `Null` removes a key, and keys the Blueprint doesn't declare survive when left out.
    pub data: IndexMap<String, FieldValue>,
    /// `true` keeps declared fields that `data` leaves out; `false` clears them.
    pub partial: bool,
    /// Coercion applied to `data` before validation.
    pub coercion_options: CoercionOptions,
    /// BLAKE3 hash the caller last saw for the term file.
    pub expected_etag: Option<String>,
}

/// A planned write (`Some`) or delete (`None`).
struct FileChange {
    path: SafePath,
    content: Option<String>,
}

impl FileChange {
    fn rel(&self) -> String {
        posix_path(self.path.relative())
    }
}

impl ContentStore {
    /// Reports every problem [`Self::save_taxonomy`] would refuse, without writing anything.
    ///
    /// Field paths are `title`, `handle`, `route`, and `collections`.
    #[must_use]
    pub fn validate_taxonomy_input(&self, input: &SaveTaxonomyInput) -> Vec<ValidationDiagnostic> {
        let current = self.graph.load();
        let mut problems = taxonomy_problems(&current, input);
        if input.create && current.taxonomies.contains_key(&input.handle) {
            let message = format!("Taxonomy '{}' already exists.", input.handle);
            problems.push(input_error("handle", "unique", &input.handle, message));
        }
        problems
    }

    /// Reports every problem [`Self::create_term`] would refuse, without writing anything.
    ///
    /// Field paths are `title`, `slug`, and `site`.
    #[must_use]
    pub fn validate_new_term(&self, input: &CreateTermInput) -> Vec<ValidationDiagnostic> {
        let current = self.graph.load();
        let mut problems = new_term_problems(input);
        let Some(config) = current.taxonomies.get(&input.taxonomy) else {
            return problems;
        };
        if let Err(err) = term_site_folder(&current, config, &input.site) {
            problems.push(input_error("site", "site", &input.site, err.to_string()));
        }
        if current
            .term_by_slug(&input.taxonomy, &input.site, &input.slug)
            .is_some()
        {
            let message = format!("Term '{}' already exists in {}.", input.slug, config.title);
            problems.push(input_error("slug", "unique", &input.slug, message));
        }
        problems
    }

    /// Version of a taxonomy's settings: its `taxonomy.yaml` and the collections that link it.
    #[must_use]
    pub fn taxonomy_etag(&self, handle: &str) -> Option<String> {
        let graph = self.graph.load();
        graph.taxonomies.get(handle)?;
        let path = self.taxonomy_path(handle).ok()?;
        let raw = read_file(&path).ok()?;
        Some(taxonomy_etag(&raw, &graph, handle))
    }

    fn taxonomy_path(&self, handle: &str) -> Result<SafePath, StoreError> {
        let rel = format!("content/taxonomies/{handle}/taxonomy.yaml");
        Ok(SafePath::resolve(&self.root, &rel)?)
    }

    /// Creates or updates a taxonomy and the collections that link to it.
    ///
    /// Linking a collection adds the handle to its `collection.yaml`. When the collection's default
    /// Blueprint has no `terms` field that accepts the taxonomy, one is appended so editors can assign
    /// terms. Unlinking only removes the handle.
    pub async fn save_taxonomy(
        &self,
        input: SaveTaxonomyInput,
    ) -> Result<SavedTaxonomy, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();
        fail_on(taxonomy_problems(&current, &input))?;
        let handle = input.handle;

        let path = self.taxonomy_path(&handle)?;
        let on_disk = path.as_path().is_file();
        let raw = if input.create {
            if on_disk || current.taxonomies.contains_key(&handle) {
                return Err(StoreError::AlreadyExists {
                    kind: "taxonomy",
                    id: handle,
                });
            }
            String::new()
        } else {
            if !on_disk || !current.taxonomies.contains_key(&handle) {
                return Err(StoreError::NotFound {
                    kind: "taxonomy",
                    id: handle,
                });
            }
            let raw = read_file(&path)?;
            check_etag(
                input.expected_etag.as_deref(),
                taxonomy_etag(&raw, &current, &handle),
            )?;
            raw
        };

        let previous = (!input.create)
            .then(|| TaxonomyConfig::from_yaml_str(&raw))
            .transpose()?;
        let mut changes = Vec::new();
        if let Some(title) = input.title
            && previous.as_ref().is_none_or(|cfg| cfg.title != title)
        {
            changes.push(("title".to_owned(), Some(Value::String(title))));
        }
        if let Some(route) = input.route
            && previous.as_ref().and_then(|cfg| cfg.route.as_ref()) != route.as_ref()
        {
            changes.push(("route".to_owned(), route.map(Value::String)));
        }
        let yaml = patch_yaml_mapping(&raw, &changes)?;
        let mut config = TaxonomyConfig::from_yaml_str(&yaml)?;
        config.handle.clone_from(&handle);

        let mut next = (*current).clone();
        let mut files = Vec::new();
        if input.create || yaml != raw {
            files.push(FileChange {
                path,
                content: Some(yaml.clone()),
            });
        }

        let fields_added = match input.collections {
            Some(wanted) => self.plan_collection_links(
                &current,
                &mut next,
                &config,
                &wanted,
                input.create || input.ensure_fields,
                input.may_edit_collections,
                &mut files,
            )?,
            None => Vec::new(),
        };

        let etag = taxonomy_etag(&yaml, &next, &handle);
        let config = Arc::new(config);
        let changed_files: Vec<String> = files.iter().map(FileChange::rel).collect();
        if changed_files.is_empty() {
            return Ok(SavedTaxonomy {
                config,
                etag,
                fields_added,
                changed_files,
            });
        }

        // A folder left from an earlier taxonomy may still hold term files, which become live again.
        // Load them before writing: a broken one would stop the whole site from loading later.
        if input.create {
            load_taxonomy_terms_from_disk(
                &self.root,
                &current.config,
                &config,
                &format!("content/taxonomies/{handle}"),
                &mut next.terms_by_id,
            )?;
        }
        self.commit_files(files).await?;
        next.taxonomies.insert(handle.clone(), Arc::clone(&config));
        next.rebuild_indexes_and_validation();
        let generation = current.generation + 1;
        next.generation = generation;
        self.publish_graph_and_emit(next, StoreEvent::TaxonomySaved { handle, generation });

        Ok(SavedTaxonomy {
            config,
            etag,
            fields_added,
            changed_files,
        })
    }

    /// Deletes a taxonomy with its terms and removes its handle from every collection.
    ///
    /// Fails with [`StoreError::InUse`] while an entry uses one of its terms or a Blueprint, block, or
    /// fieldset field targets it. Returns the workspace-relative paths that changed.
    pub async fn delete_taxonomy(
        &self,
        handle: &str,
        expected_etag: Option<&str>,
        may_edit_collections: bool,
    ) -> Result<Vec<String>, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();
        let Some(config) = current.taxonomies.get(handle) else {
            return Err(StoreError::NotFound {
                kind: "taxonomy",
                id: handle.to_owned(),
            });
        };
        if !current.taxonomy_delete_blockers(handle).is_empty() {
            return Err(StoreError::InUse {
                kind: "taxonomy",
                id: handle.to_owned(),
            });
        }

        let path = self.taxonomy_path(handle)?;
        check_etag(
            expected_etag,
            taxonomy_etag(&read_file(&path)?, &current, handle),
        )?;

        let mut next = (*current).clone();
        let mut files = Vec::new();
        self.plan_collection_links(
            &current,
            &mut next,
            config,
            &[],
            false,
            may_edit_collections,
            &mut files,
        )?;
        let mut folders = HashSet::new();
        for term in current.terms_by_id.values().filter(|t| t.taxonomy == handle) {
            next.terms_by_id.remove(&term.id);
            let term_path = SafePath::resolve(&self.root, &posix_path(&term.source_path))?;
            folders.extend(term_path.as_path().parent().map(PathBuf::from));
            files.push(FileChange {
                path: term_path,
                content: None,
            });
        }
        folders.extend(path.as_path().parent().map(PathBuf::from));
        files.push(FileChange {
            path,
            content: None,
        });

        let changed_files = files.iter().map(FileChange::rel).collect();
        self.commit_files(files).await?;
        run_blocking_io(move || {
            // Deepest first. `remove_dir` refuses folders that still hold other files, which stay.
            let mut folders: Vec<PathBuf> = folders.into_iter().collect();
            folders.sort_by_key(|folder| std::cmp::Reverse(folder.components().count()));
            for folder in folders {
                let _ = std::fs::remove_dir(folder);
            }
            Ok(())
        })
        .await?;

        next.taxonomies.remove(handle);
        next.rebuild_indexes_and_validation();
        let generation = current.generation + 1;
        next.generation = generation;
        self.publish_graph_and_emit(
            next,
            StoreEvent::TaxonomyDeleted {
                handle: handle.to_owned(),
                generation,
            },
        );
        Ok(changed_files)
    }

    /// Creates a term.
    pub async fn create_term(&self, input: CreateTermInput) -> Result<SavedTerm, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();
        let CreateTermInput {
            taxonomy,
            site,
            slug,
            title,
            data,
            coercion_options,
        } = &input;
        let config = taxonomy_config(&current, taxonomy)?;
        fail_on(new_term_problems(&input))?;

        let id = format!("{taxonomy}:{site}:{slug}");
        let path = self.term_path(&current, config, site, slug)?;
        if current.term_by_slug(taxonomy, site, slug).is_some()
            || current.terms_by_id.contains_key(&id)
            || path.as_path().exists()
        {
            return Err(StoreError::AlreadyExists { kind: "term", id });
        }

        let mut fields = vec![
            ("id".to_owned(), Some(Value::String(id))),
            ("title".to_owned(), Some(Value::String(title.clone()))),
        ];
        if let Some(blueprint) = &config.default_blueprint {
            fields.push(("blueprint".to_owned(), Some(Value::String(blueprint.clone()))));
        }
        if let Some(data) = data {
            let mut data = data.clone();
            data.insert("title".to_owned(), FieldValue::String(title.clone()));
            let blank = blank_term(config, site, slug, title);
            for (key, value) in merge_term_data(&current, &blank, slug, data, false, *coercion_options)? {
                if key != "title" {
                    fields.push((key.clone(), Some(field_json(&key, &value)?)));
                }
            }
        }
        let yaml = patch_yaml_mapping("", &fields)?;
        self.write_term(&current, config, site, slug, None, path, yaml)
            .await
    }

    /// Updates a term's fields and, while no entry uses it, its slug.
    ///
    /// Only changed keys are rewritten, so saving a term unchanged leaves its file untouched.
    pub async fn update_term(&self, input: UpdateTermInput) -> Result<SavedTerm, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();
        let config = taxonomy_config(&current, &input.taxonomy)?;
        let Some(existing) =
            current.term_by_slug(&input.taxonomy, &input.site, &input.current_slug)
        else {
            return Err(StoreError::NotFound {
                kind: "term",
                id: format!("{}:{}:{}", input.taxonomy, input.site, input.current_slug),
            });
        };

        let old_path = SafePath::resolve(&self.root, &posix_path(&existing.source_path))?;
        // The merge below starts from the graph, so also refuse a file it hasn't caught up with.
        let raw = read_file(&old_path)?;
        let disk_hash = blake3::hash(raw.as_bytes()).to_hex().to_string();
        check_etag(input.expected_etag.as_deref(), disk_hash.clone())?;
        check_etag(Some(&existing.content_hash), disk_hash)?;

        let renamed = input.slug != existing.slug;
        let path = if renamed {
            if let Err(message) = validate_new_term_slug(&input.slug) {
                return Err(StoreError::ValidationFailed {
                    diagnostics: vec![input_error("slug", "slug", &input.slug, message)],
                });
            }
            let ids = std::slice::from_ref(&existing.id);
            if current.term_usage(&input.taxonomy).contains_key(&existing.id)
                || !current.globals_using_terms(ids).is_empty()
            {
                return Err(StoreError::ValidationFailed {
                    diagnostics: vec![input_error(
                        "slug",
                        "slug_locked",
                        &input.slug,
                        "This slug can't change while other content uses the term.".to_owned(),
                    )],
                });
            }
            let path = self.term_path(&current, config, &input.site, &input.slug)?;
            let new_id = format!("{}:{}:{}", input.taxonomy, input.site, input.slug);
            let case_only = input.slug.eq_ignore_ascii_case(&existing.slug);
            if current
                .term_by_slug(&input.taxonomy, &input.site, &input.slug)
                .is_some()
                || current.terms_by_id.contains_key(&new_id)
                || (path.as_path().exists() && !case_only)
            {
                return Err(StoreError::AlreadyExists {
                    kind: "term",
                    id: new_id,
                });
            }
            path
        } else {
            old_path.clone()
        };

        let data = merge_term_data(
            &current,
            existing,
            &input.slug,
            input.data,
            input.partial,
            input.coercion_options,
        )?;
        let raw_map = parse_yaml_mapping(&raw, None, "term YAML root must be a mapping")?;
        let mut changes = Vec::new();
        for (key, value) in &data {
            // A title derived from the slug isn't written until someone changes it.
            let is_derived_title = key == "title"
                && !raw_map.contains_key("title")
                && matches!(value, FieldValue::String(title) if *title == existing.title)
                && !renamed;
            if existing.data.get(key) != Some(value) && !is_derived_title {
                changes.push((key.clone(), Some(field_json(key, value)?)));
            }
        }
        for key in existing.data.keys().filter(|key| !data.contains_key(*key)) {
            changes.push((key.clone(), None));
        }
        let derived_id = format!("{}:{}:{}", input.taxonomy, input.site, existing.slug);
        if renamed && raw_map.get("id").and_then(Value::as_str) == Some(derived_id.as_str()) {
            // Otherwise a later term with the old slug would get the same ID.
            changes.push((
                "id".to_owned(),
                Some(Value::String(format!(
                    "{}:{}:{}",
                    input.taxonomy, input.site, input.slug
                ))),
            ));
        }
        if changes.is_empty() && !renamed {
            return Ok(SavedTerm {
                term: Arc::clone(existing),
                changed_files: Vec::new(),
            });
        }
        if raw_map.contains_key("updated_at") {
            let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
            changes.push(("updated_at".to_owned(), Some(Value::String(now))));
        }

        let yaml = patch_yaml_mapping(&raw, &changes)?;
        self.write_term(
            &current,
            config,
            &input.site,
            &input.slug,
            Some(existing),
            path,
            yaml,
        )
        .await
    }

    /// Deletes terms of one taxonomy by ID, in one commit that either applies or leaves no trace.
    ///
    /// - A term that a global set, another term, or a field's default uses is never deleted
    ///   ([`StoreError::UsedByGlobals`]).
    /// - A term that entries use needs `force` ([`StoreError::InUse`]), and `may_edit` has to accept
    ///   every one of those entries ([`StoreError::EntryNotEditable`]), because they become invalid
    ///   or change.
    /// - `remove_links` takes the terms out of those entries. It fails when that would give an entry
    ///   a problem it doesn't have today ([`StoreError::LinksNotRemovable`]), or when the value comes
    ///   from an origin entry that keeps it ([`StoreError::TermInherited`]).
    pub async fn delete_terms(
        &self,
        input: DeleteTermsInput,
        may_edit: impl Fn(&Entry) -> bool,
    ) -> Result<DeletedTerms, StoreError> {
        let _guard = self.write_lock.lock().await;
        let current = self.graph.load_full();

        let targets: HashSet<String> = input.term_ids.iter().cloned().collect();
        let mut terms = Vec::with_capacity(targets.len());
        for id in &input.term_ids {
            let term = term_in(&current, &input.taxonomy, id)?;
            if !terms.iter().any(|known: &Arc<Term>| known.id == *id) {
                terms.push(Arc::clone(term));
            }
        }
        if terms.is_empty() {
            return Ok(DeletedTerms::default());
        }
        let globals = current.globals_using_terms(&input.term_ids);
        if !globals.is_empty() {
            return Err(StoreError::UsedByGlobals { globals });
        }

        let usage = current.term_usage(&input.taxonomy);
        let count = |term: &Arc<Term>| usage.get(&term.id).map_or(0, BTreeSet::len);
        if !input.force
            && let Some(used) = terms.iter().find(|term| count(term) > 0)
        {
            return Err(StoreError::InUse {
                kind: "term",
                id: used.id.clone(),
            });
        }
        if let Some(expected) = &input.expected_usage
            && terms
                .iter()
                .any(|term| count(term) > expected.get(&term.slug).copied().unwrap_or(0))
        {
            return Err(StoreError::UsageChanged {
                usage: terms.iter().map(|t| (t.slug.clone(), count(t))).collect(),
            });
        }
        let affected: BTreeSet<&String> =
            terms.iter().filter_map(|term| usage.get(&term.id)).flatten().collect();
        let affected: Vec<&Arc<Entry>> =
            affected.into_iter().filter_map(|id| current.entry(id)).collect();
        if let Some(entry) = affected.iter().find(|entry| !may_edit(entry)) {
            return Err(StoreError::EntryNotEditable {
                entry_id: entry.id.clone(),
            });
        }

        let mut next = (*current).clone();
        let mut files = Vec::new();
        let mut unlinked = Vec::new();
        if input.remove_links {
            for &entry in &affected {
                if let Some(data) = current.strip_term_references(entry, &targets) {
                    let (file, updated) =
                        self.plan_entry_data(&current, entry, data, input.updated_by.as_deref())?;
                    files.push(file);
                    unlinked.push(updated.id.clone());
                    next.entries_by_id.insert(updated.id.clone(), Arc::new(updated));
                }
            }
            for entry in &affected {
                let now = &next.entries_by_id[&entry.id];
                if let Some(origin_id) = next.inherited_term_source(now, &targets) {
                    return Err(StoreError::TermInherited {
                        entry_id: entry.id.clone(),
                        origin_id,
                    });
                }
            }
        }
        for term in &terms {
            next.terms_by_id.remove(&term.id);
            files.push(FileChange {
                path: SafePath::resolve(&self.root, &posix_path(&term.source_path))?,
                content: None,
            });
        }
        next.rebuild_indexes_and_validation();
        if input.remove_links
            && let Some((entry_id, diagnostics)) = new_entry_problems(&current, &next)
        {
            return Err(StoreError::LinksNotRemovable {
                entry_id,
                diagnostics,
            });
        }

        let changed_files = files.iter().map(FileChange::rel).collect();
        self.commit_files(files).await?;
        let generation = current.generation + 1;
        next.generation = generation;
        let unlinked_entries: Vec<Arc<Entry>> = unlinked
            .iter()
            .map(|id| Arc::clone(&next.entries_by_id[id]))
            .collect();
        let mut events: Vec<StoreEvent> = unlinked_entries
            .iter()
            .map(|entry| StoreEvent::EntryUpserted {
                entry_id: entry.id.clone(),
                collection: entry.collection.clone(),
                site: entry.site.clone(),
                generation,
            })
            .collect();
        events.push(StoreEvent::TermsDeleted {
            taxonomy: input.taxonomy,
            term_ids: terms.iter().map(|term| term.id.clone()).collect(),
            generation,
        });
        self.publish_graph_and_emit_all(next, events);
        Ok(DeletedTerms {
            terms,
            unlinked_entries,
            changed_files,
        })
    }

    /// Plans rewriting `entry` in place with new data, refusing a file the graph hasn't caught up
    /// with or one that wouldn't load again.
    fn plan_entry_data(
        &self,
        graph: &ContentGraph,
        entry: &Entry,
        data: IndexMap<String, FieldValue>,
        updated_by: Option<&str>,
    ) -> Result<(FileChange, Entry), StoreError> {
        let rel = posix_path(&entry.source_path);
        let path = SafePath::resolve(&self.root, &rel)?;
        let on_disk = hash_file_bounded(path.as_path(), MAX_ENTRY_FILE_BYTES as u64)?;
        if on_disk.as_ref() != Some(&entry.content_hash) {
            return Err(StoreError::EtagMismatch {
                expected: entry.content_hash.clone(),
                actual: on_disk,
            });
        }

        let mut updated = entry.clone();
        updated.data = data;
        updated.updated_at = Utc::now();
        if let Some(name) = updated_by {
            updated.updated_by = Some(name.to_owned());
        }
        let text = serialize_entry_document(
            &updated,
            None,
            graph.blueprint_for_entry(entry).map(AsRef::as_ref),
            graph,
            rel.ends_with(".yaml"),
        )?;
        parse_entry_bytes(
            &entry.source_path,
            text.clone().into_bytes(),
            None,
            &entry.collection,
            &entry.site,
            None,
        )?;
        updated.content_hash = blake3::hash(text.as_bytes()).to_hex().to_string();
        Ok((
            FileChange {
                path,
                content: Some(text),
            },
            updated,
        ))
    }

    /// Plans `collection.yaml` and Blueprint edits so exactly `wanted` collections list `taxonomy`.
    #[allow(clippy::too_many_arguments)]
    fn plan_collection_links(
        &self,
        current: &ContentGraph,
        next: &mut ContentGraph,
        taxonomy: &TaxonomyConfig,
        wanted: &[String],
        ensure_fields: bool,
        may_edit: bool,
        files: &mut Vec<FileChange>,
    ) -> Result<Vec<String>, StoreError> {
        let mut fields_added = Vec::new();
        let refuse_edit = |handle: &String| StoreError::CollectionNotEditable {
            collection: handle.clone(),
        };
        let mut handles: Vec<&String> = current.collections.keys().collect();
        handles.sort();
        for handle in handles {
            let linked = current.collections[handle]
                .taxonomies
                .contains(&taxonomy.handle);
            let want = wanted.contains(handle);

            if linked != want {
                if !may_edit {
                    return Err(refuse_edit(handle));
                }
                let path = SafePath::resolve(
                    &self.root,
                    &format!("content/collections/{handle}/collection.yaml"),
                )?;
                let raw = read_file(&path)?;
                let mut taxonomies = CollectionConfig::from_yaml_str(&raw)?.taxonomies;
                taxonomies.retain(|t| *t != taxonomy.handle);
                if want {
                    taxonomies.push(taxonomy.handle.clone());
                }
                let value = (!taxonomies.is_empty()).then(|| json!(taxonomies));
                let yaml = patch_yaml_mapping(&raw, &[("taxonomies".to_owned(), value)])?;
                let mut config = CollectionConfig::from_yaml_str(&yaml)?;
                config.handle.clone_from(handle);
                next.collections.insert(handle.clone(), Arc::new(config));
                if yaml != raw {
                    files.push(FileChange {
                        path,
                        content: Some(yaml),
                    });
                }
            }

            if want && (!linked || ensure_fields) {
                // Read from `next`: two collections can share one Blueprint.
                let Some(blueprint) = next
                    .default_blueprint_for_collection(&next.collections[handle])
                    .cloned()
                else {
                    continue;
                };
                if next.blueprint_accepts_taxonomy(&blueprint, &taxonomy.handle) {
                    continue;
                }
                if !may_edit {
                    return Err(refuse_edit(handle));
                }
                let (change, updated) = self.plan_terms_field(next, &blueprint, taxonomy)?;
                next.resolved_blueprints.remove(&blueprint.key());
                next.blueprints.insert(blueprint.key(), Arc::new(updated));
                files.push(change);
                fields_added.push(handle.clone());
            }
        }
        Ok(fields_added)
    }

    fn plan_terms_field(
        &self,
        graph: &ContentGraph,
        blueprint: &Blueprint,
        taxonomy: &TaxonomyConfig,
    ) -> Result<(FileChange, Blueprint), StoreError> {
        let key = blueprint.key();
        let path = SafePath::resolve(&self.root, &format!("blueprints/{key}.yaml"))?;
        let raw = read_file(&path)?;

        let mut taken: HashSet<String> = blueprint
            .resolve_fields(&graph.fieldsets, &graph.blocks)?
            .into_iter()
            .map(|rf| rf.field.handle)
            .collect();
        taken.extend(ENTRY_ENVELOPE_KEYS.iter().map(|k| (*k).to_owned()));
        taken.extend(["title", "body"].map(str::to_owned));
        let base = &taxonomy.handle;
        let handle = std::iter::once(base.clone())
            .chain(std::iter::once(format!("{base}_terms")))
            .chain((2..).map(|n| format!("{base}_terms_{n}")))
            .find(|candidate| !taken.contains(candidate))
            .expect("the candidate list is infinite");

        let config = json!({ "taxonomies": [taxonomy.handle], "multiple": true });
        let field = FieldDefinition {
            handle: handle.clone(),
            display: taxonomy.title.clone(),
            field_type: FieldType::Terms,
            instructions: None,
            required: false,
            localizable: false,
            width: 100,
            default: None,
            validate: Vec::new(),
            show_when: None,
            hide_when: None,
            config: config
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        };
        let item = json!({
            "handle": handle,
            "display": taxonomy.title,
            "type": "terms",
            "config": config,
        });

        let (yaml, mut updated) = append_blueprint_field(&raw, &field, &item)?;
        updated.namespace.clone_from(&blueprint.namespace);
        updated.resolve_fields(&graph.fieldsets, &graph.blocks)?;
        Ok((
            FileChange {
                path,
                content: Some(yaml),
            },
            updated,
        ))
    }

    /// Resolves the file for a term, matching where the loader looks for the site's terms.
    fn term_path(
        &self,
        graph: &ContentGraph,
        taxonomy: &TaxonomyConfig,
        site: &str,
        slug: &str,
    ) -> Result<SafePath, StoreError> {
        let rel = format!("{}/{slug}.yaml", term_site_folder(graph, taxonomy, site)?);
        Ok(SafePath::resolve(&self.root, &rel)?)
    }

    #[allow(clippy::too_many_arguments)]
    /// Writes a term file (moving it when `existing` lives elsewhere) and publishes the new graph.
    async fn write_term(
        &self,
        current: &ContentGraph,
        taxonomy: &TaxonomyConfig,
        site: &str,
        slug: &str,
        existing: Option<&Arc<Term>>,
        path: SafePath,
        yaml: String,
    ) -> Result<SavedTerm, StoreError> {
        // `SafePath` reports the casing already on disk, so take the file name from `slug` instead.
        let rel_path = path.relative().with_file_name(format!("{slug}.yaml"));
        let rel = posix_path(&rel_path);
        // Parse what will be on disk before writing it: a file the loader refuses would keep the
        // whole site from loading.
        let term = Term::from_yaml_str(
            &yaml,
            &rel_path,
            &taxonomy.handle,
            site,
            Some(taxonomy),
            Utc::now(),
        )
        .map_err(|_| unstorable(yaml.len()))?;
        let old_rel = existing.map(|term| posix_path(&term.source_path));
        let moved_from = old_rel.filter(|old| *old != rel);
        let mut changed_files = vec![rel];
        changed_files.extend(moved_from.clone());

        match moved_from {
            // On case-insensitive filesystems both names are one file: write it, then rename it.
            Some(old) if old.eq_ignore_ascii_case(&changed_files[0]) => {
                let old_path = SafePath::resolve(&self.root, &old)?;
                let from = old_path.as_path().to_path_buf();
                let to = from.with_file_name(format!("{slug}.yaml"));
                self.commit_files(vec![FileChange {
                    path: old_path,
                    content: Some(yaml),
                }])
                .await?;
                run_blocking_io(move || ensure_case_rename_on_disk(&from, &to)).await?;
            }
            moved_from => {
                let mut files = vec![FileChange {
                    path,
                    content: Some(yaml),
                }];
                if let Some(old) = moved_from {
                    files.push(FileChange {
                        path: SafePath::resolve(&self.root, &old)?,
                        content: None,
                    });
                }
                self.commit_files(files).await?;
            }
        }

        let id = term.id.clone();
        let mut next = current.clone();
        if let Some(existing) = existing {
            next.terms_by_id.remove(&existing.id);
        }
        next.terms_by_id.insert(id.clone(), Arc::new(term));
        next.rebuild_indexes_and_validation();
        let generation = current.generation + 1;
        next.generation = generation;
        let saved = Arc::clone(&next.terms_by_id[&id]);
        self.publish_graph_and_emit(
            next,
            StoreEvent::TermSaved {
                taxonomy: taxonomy.handle.clone(),
                term_id: id,
                site: site.to_owned(),
                generation,
            },
        );
        Ok(SavedTerm {
            term: saved,
            changed_files,
        })
    }

    /// Applies planned changes in order and restores the previous files if one of them fails.
    async fn commit_files(&self, files: Vec<FileChange>) -> Result<(), StoreError> {
        let relative: Vec<PathBuf> = files
            .iter()
            .map(|file| file.path.relative().to_path_buf())
            .collect();
        for (file, rel) in files.iter().zip(&relative) {
            match &file.content {
                Some(text) => {
                    self.record_self_write(rel, blake3::hash(text.as_bytes()).to_hex().as_ref());
                }
                None => self.record_self_delete(rel),
            }
        }

        let result = run_blocking_io(move || {
            let mut undo: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
            for file in &files {
                let abs = file.path.as_path();
                let applied = read_optional(abs).and_then(|previous| {
                    undo.push((abs.to_path_buf(), previous));
                    match &file.content {
                        Some(text) => atomic_write_string(abs, text)
                            .map(|_| ())
                            .map_err(StoreError::from),
                        None => super::remove_file_if_exists(abs),
                    }
                });
                if let Err(err) = applied {
                    for (abs, previous) in undo.into_iter().rev() {
                        let restored = match previous {
                            Some(bytes) => atomic_write_bytes(&abs, &bytes)
                                .map(|_| ())
                                .map_err(StoreError::from),
                            None => super::remove_file_if_exists(&abs),
                        };
                        if let Err(undo_err) = restored {
                            tracing::error!(
                                path = %abs.display(),
                                error = %undo_err,
                                "failed to restore file after an aborted taxonomy write"
                            );
                        }
                    }
                    return Err(err);
                }
            }
            Ok(())
        })
        .await;

        if result.is_err() {
            for rel in &relative {
                self.clear_self_echo(rel);
            }
        }
        result
    }
}

fn taxonomy_config<'a>(
    graph: &'a ContentGraph,
    handle: &str,
) -> Result<&'a Arc<TaxonomyConfig>, StoreError> {
    graph
        .taxonomies
        .get(handle)
        .ok_or_else(|| StoreError::NotFound {
            kind: "taxonomy",
            id: handle.to_owned(),
        })
}

fn term_in<'a>(
    graph: &'a ContentGraph,
    taxonomy: &str,
    id: &str,
) -> Result<&'a Arc<Term>, StoreError> {
    graph
        .terms_by_id
        .get(id)
        .filter(|term| term.taxonomy == taxonomy)
        .ok_or_else(|| StoreError::NotFound {
            kind: "term",
            id: id.to_owned(),
        })
}

/// Resolves the folder where the loader looks for a site's terms.
fn term_site_folder(
    graph: &ContentGraph,
    taxonomy: &TaxonomyConfig,
    site: &str,
) -> Result<String, StoreError> {
    validate_site_handle_input(site)?;
    let enabled = taxonomy.sites.is_empty() || taxonomy.sites.iter().any(|s| s == site);
    if graph.config.site(site).is_none() || !enabled {
        return Err(StoreError::InvalidInput {
            message: format!(
                "site '{site}' is not enabled for taxonomy '{}'",
                taxonomy.handle
            ),
        });
    }
    let default_site = default_site_handle(&graph.config);
    let root_site = if taxonomy.sites.is_empty() || taxonomy.sites.contains(&default_site) {
        &default_site
    } else {
        &taxonomy.sites[0]
    };
    let folder = format!("content/taxonomies/{}", taxonomy.handle);
    Ok(if site == root_site {
        folder
    } else {
        format!("{folder}/{site}")
    })
}

fn taxonomy_problems(graph: &ContentGraph, input: &SaveTaxonomyInput) -> Vec<ValidationDiagnostic> {
    let mut problems = Vec::new();
    match input.title.as_deref() {
        None if !input.create => {}
        Some(title) if title.chars().count() > MAX_TAXONOMY_TITLE_CHARS => {
            let message = format!("Title must be {MAX_TAXONOMY_TITLE_CHARS} characters or fewer.");
            problems.push(input_error("title", "max_length", title, message));
        }
        Some(title) if !title.trim().is_empty() => {}
        _ => {
            let message = "Title is required.".to_owned();
            problems.push(input_error("title", "required", "", message));
        }
    }
    if input.create
        && let Err(message) = validate_new_taxonomy_handle(&input.handle)
    {
        problems.push(input_error("handle", "handle", &input.handle, message));
    }
    // A route already on disk may predate these rules, so check it only when it changes.
    let unchanged_route = !input.create
        && graph
            .taxonomies
            .get(&input.handle)
            .is_some_and(|config| Some(&config.route) == input.route.as_ref());
    if let Some(Some(route)) = &input.route
        && !unchanged_route
        && let Err(message) = validate_term_route(route)
    {
        problems.push(input_error("route", "route", route, message));
    }
    for unknown in input
        .collections
        .iter()
        .flatten()
        .filter(|handle| !graph.collections.contains_key(*handle))
    {
        let message = format!("Collection '{unknown}' doesn't exist.");
        problems.push(input_error(
            "collections",
            "reference_not_found",
            unknown,
            message,
        ));
    }
    problems
}

fn new_term_problems(input: &CreateTermInput) -> Vec<ValidationDiagnostic> {
    let mut problems = Vec::new();
    let title_len = input.title.trim().chars().count();
    if title_len == 0 || title_len > MAX_TERM_TITLE_CHARS {
        let message =
            format!("Term title must be between 1 and {MAX_TERM_TITLE_CHARS} characters.");
        problems.push(input_error("title", "length", &input.title, message));
    }
    if let Err(message) = validate_new_term_slug(&input.slug) {
        problems.push(input_error("slug", "slug", &input.slug, message));
    }
    problems
}

fn fail_on(diagnostics: Vec<ValidationDiagnostic>) -> Result<(), StoreError> {
    if diagnostics.is_empty() {
        Ok(())
    } else {
        Err(StoreError::ValidationFailed { diagnostics })
    }
}

fn read_file(path: &SafePath) -> Result<String, StoreError> {
    let (raw, _, _) = read_capped_utf8_with_hash(path.as_path(), MAX_MODEL_YAML_BYTES)?;
    Ok(raw)
}

fn check_etag(expected: Option<&str>, actual: String) -> Result<(), StoreError> {
    match expected {
        Some(expected) if expected != actual => Err(StoreError::EtagMismatch {
            expected: expected.to_owned(),
            actual: Some(actual),
        }),
        _ => Ok(()),
    }
}

/// Hashes everything the settings form edits: the config file and the linked collections.
fn taxonomy_etag(raw: &str, graph: &ContentGraph, handle: &str) -> String {
    let linked: BTreeSet<&String> = graph
        .collections
        .values()
        .filter(|col| col.taxonomies.iter().any(|t| t == handle))
        .map(|col| &col.handle)
        .collect();
    let mut hasher = blake3::Hasher::new();
    hasher.update(raw.as_bytes());
    for collection in linked {
        hasher.update(b"\0");
        hasher.update(collection.as_bytes());
    }
    hasher.finalize().to_hex().to_string()
}

/// Finds an entry with more validation errors in `next` than it has in `current`.
///
/// Counts errors per field and rule. Taking a term out of a list moves the ones after it, so a
/// position in a list doesn't identify a problem.
fn new_entry_problems(
    current: &ContentGraph,
    next: &ContentGraph,
) -> Option<(String, Vec<ValidationDiagnostic>)> {
    type Problems<'a> = BTreeMap<(&'a str, String, &'a str), Vec<&'a ValidationDiagnostic>>;
    fn group(graph: &ContentGraph) -> Problems<'_> {
        let mut problems = Problems::new();
        for issue in &graph.validation_issues {
            if issue.severity == DiagnosticSeverity::Error {
                let path = issue.field_path.as_deref().unwrap_or_default();
                let field = path
                    .split('[')
                    .map(|part| part.split_once(']').map_or(part, |(_, rest)| rest))
                    .collect();
                problems.entry((&issue.file, field, &issue.rule)).or_default().push(issue);
            }
        }
        problems
    }
    let known = group(current);
    let mut by_file: BTreeMap<&str, Vec<ValidationDiagnostic>> = BTreeMap::new();
    for (key, issues) in group(next) {
        if issues.len() > known.get(&key).map_or(0, Vec::len) {
            by_file.entry(key.0).or_default().extend(issues.into_iter().cloned());
        }
    }
    by_file.into_iter().find_map(|(file, diagnostics)| {
        next.entries_by_id
            .values()
            .find(|entry| posix_path(&entry.source_path) == file)
            .map(|entry| (entry.id.clone(), diagnostics))
    })
}

fn read_optional(path: &std::path::Path) -> Result<Option<Vec<u8>>, StoreError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(StoreError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn field_json(key: &str, value: &FieldValue) -> Result<Value, StoreError> {
    value.to_json_value().map_err(|err| StoreError::InvalidInput {
        message: format!("field '{key}': {err}"),
    })
}

/// A term that isn't on disk yet, to validate new data against.
fn blank_term(taxonomy: &TaxonomyConfig, site: &str, slug: &str, title: &str) -> Term {
    Term {
        id: String::new(),
        taxonomy: taxonomy.handle.clone(),
        site: site.to_owned(),
        slug: slug.to_owned(),
        title: title.to_owned(),
        blueprint: taxonomy
            .default_blueprint
            .clone()
            .unwrap_or_else(|| format!("taxonomies/{}/term", taxonomy.handle)),
        uri: None,
        updated_at: Utc::now(),
        data: IndexMap::new(),
        source_path: PathBuf::from(format!("content/taxonomies/{}/{slug}.yaml", taxonomy.handle)),
        content_hash: String::new(),
    }
}

/// Coerces and validates submitted term fields and adds back keys the Blueprint doesn't know about.
fn merge_term_data(
    graph: &ContentGraph,
    existing: &Term,
    slug: &str,
    submitted: IndexMap<String, FieldValue>,
    partial: bool,
    coercion_options: CoercionOptions,
) -> Result<IndexMap<String, FieldValue>, StoreError> {
    let removed: HashSet<String> = submitted
        .iter()
        .filter(|(_, value)| matches!(value, FieldValue::Null))
        .map(|(key, _)| key.clone())
        .collect();
    let mut data: IndexMap<String, FieldValue> = submitted
        .into_iter()
        .filter(|(key, value)| {
            !matches!(value, FieldValue::Null)
                && !["id", "blueprint", "updated_at", "slug"].contains(&key.as_str())
        })
        .collect();

    let blueprint = graph.blueprint_for_term(existing).cloned();
    let file = posix_path(&existing.source_path);
    if let Some(bp) = &blueprint {
        let raw = field_map_to_json_map(&data)
            .map_err(|message| StoreError::InvalidInput { message })?;
        let (coerced, errors) = coerce_data_for_blueprint(
            raw,
            bp,
            &graph.fieldsets,
            &graph.blocks,
            coercion_options,
        );
        if !errors.is_empty() {
            return Err(StoreError::ValidationFailed {
                diagnostics: errors
                    .iter()
                    .map(|err| ValidationDiagnostic::from_coercion_error(&file, err))
                    .collect(),
            });
        }
        data = coerced;
    }

    for (key, value) in &existing.data {
        let declared = key == "title"
            || blueprint
                .as_ref()
                .is_some_and(|bp| graph.blueprint_declares_field(bp, key));
        if (partial || !declared) && !removed.contains(key) && !data.contains_key(key) {
            data.insert(key.clone(), value.clone());
        }
    }
    if existing.data.contains_key("slug") {
        data.insert("slug".to_owned(), FieldValue::String(slug.to_owned()));
    }

    if partial && !data.contains_key("title") && !removed.contains("title") {
        data.insert("title".to_owned(), FieldValue::String(existing.title.clone()));
    }

    let mut diagnostics = Vec::new();
    if blueprint.is_none() {
        for key in data.keys() {
            if key != "title" && !existing.data.contains_key(key) {
                let message = format!(
                    "'{key}' isn't a field of this taxonomy. Add it to the taxonomies/{}/term Blueprint first.",
                    existing.taxonomy
                );
                let path = format!("data.{key}");
                diagnostics.push(input_error(&path, "unknown_field", key, message));
            }
        }
    }
    if let Some(FieldValue::String(title)) = data.get("title")
        && title.chars().count() > MAX_TERM_TITLE_CHARS
    {
        let message = format!("Title must be {MAX_TERM_TITLE_CHARS} characters or fewer.");
        diagnostics.push(input_error("data.title", "max_length", title, message));
    }
    if !matches!(data.get("title"), Some(FieldValue::String(title)) if !title.trim().is_empty()) {
        let message = "Title is required.".to_owned();
        diagnostics.push(input_error("data.title", "required", "", message));
    }
    if let Some(bp) = &blueprint {
        // Undeclared keys already in the file are reported by project validation. They shouldn't stop
        // someone from saving the fields they can see.
        let mut checked = data.clone();
        checked.retain(|key, _| {
            graph.blueprint_declares_field(bp, key) || !existing.data.contains_key(key)
        });
        if graph.blueprint_declares_field(bp, "slug") {
            checked.insert("slug".to_owned(), FieldValue::String(slug.to_owned()));
        }
        let ctx = ValidationContext::new(&graph.fieldsets, &graph.blocks)
            .with_file(&file)
            .with_site(&existing.site)
            .with_referential(graph);
        let title_reported = diagnostics
            .iter()
            .any(|d| d.field_path.as_deref() == Some("data.title"));
        diagnostics.extend(
            graph
                .validate_data_for_blueprint(bp, &checked, &ctx)
                .into_iter()
                .filter(|d| d.severity == DiagnosticSeverity::Error)
                .filter(|d| !(title_reported && d.field_path.as_deref() == Some("data.title"))),
        );
    }
    fail_on(diagnostics)?;
    Ok(data)
}

fn input_error(
    field_path: &str,
    rule: &str,
    actual: &str,
    message: String,
) -> ValidationDiagnostic {
    ValidationDiagnostic {
        severity: DiagnosticSeverity::Error,
        category: DiagnosticCategory::Validation,
        file: String::new(),
        field_path: Some(field_path.to_owned()),
        rule: rule.to_owned(),
        expected: message.clone(),
        actual: truncate_actual(actual),
        fix_hint: format!("Change `{field_path}` and try again."),
        message,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::*;
    use crate::store::TermHolderKind;

    const COLLECTION: &str = "# Journal\ntitle: Articles\nroute: /blog/{slug}\ndefault_blueprint: collections/articles/article\n";
    const BLUEPRINT: &str = "handle: article\nnamespace: collections/articles\ntitle: Article\nsections:\n  main:\n    display: Content\n    fields:\n      # Shown in lists\n      - handle: title\n        display: Title\n        type: text\n        required: true\n  meta:\n    display: Meta\n    placement: sidebar\n    fields:\n      - handle: summary\n        display: Summary\n        type: text # plain\n\n# end\n";
    const TERM: &str = "# Language\nid: tags:default:rust\ntitle: Rust\nlegacy: keep\nblurb: Fast\n";

    fn write(root: &Path, rel: &str, contents: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn read(dir: &TempDir, rel: &str) -> String {
        fs::read_to_string(dir.path().join(rel)).unwrap()
    }

    async fn store() -> (TempDir, ContentStore) {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        write(root, "content/collections/articles/collection.yaml", COLLECTION);
        write(root, "blueprints/collections/articles/article.yaml", BLUEPRINT);
        write(root, "content/taxonomies/tags/taxonomy.yaml", "title: Tags\n");
        write(root, "content/taxonomies/tags/rust.yaml", TERM);
        write(
            root,
            "blueprints/taxonomies/tags/term.yaml",
            "handle: term\nnamespace: taxonomies/tags\ntitle: Tag\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n        required: true\n      - handle: blurb\n        display: Blurb\n        type: text\n        validate:\n          - rule: max_length\n            value: 10\n",
        );
        let store = ContentStore::open_from_disk(root).await.unwrap();
        (dir, store)
    }

    fn create(handle: &str, title: &str, collections: &[&str]) -> SaveTaxonomyInput {
        SaveTaxonomyInput {
            handle: handle.to_owned(),
            title: Some(title.to_owned()),
            route: None,
            create: true,
            ensure_fields: false,
            may_edit_collections: true,
            collections: Some(collections.iter().map(|c| (*c).to_owned()).collect()),
            expected_etag: None,
        }
    }

    fn new_term(site: &str, slug: &str) -> CreateTermInput {
        CreateTermInput {
            taxonomy: "tags".to_owned(),
            site: site.to_owned(),
            slug: slug.to_owned(),
            title: "Go".to_owned(),
            data: None,
            coercion_options: CoercionOptions::default(),
        }
    }

    fn update(slug: &str, data: &[(&str, &str)]) -> UpdateTermInput {
        UpdateTermInput {
            taxonomy: "tags".to_owned(),
            site: "default".to_owned(),
            current_slug: "rust".to_owned(),
            slug: slug.to_owned(),
            data: data
                .iter()
                .map(|(k, v)| ((*k).to_owned(), FieldValue::String((*v).to_owned())))
                .collect(),
            partial: false,
            coercion_options: CoercionOptions::default(),
            expected_etag: None,
        }
    }

    fn error_paths(result: Result<SavedTerm, StoreError>) -> Vec<String> {
        match result {
            Err(StoreError::ValidationFailed { diagnostics }) => {
                diagnostics.into_iter().filter_map(|d| d.field_path).collect()
            }
            other => panic!("expected a validation error, got {other:?}"),
        }
    }

    /// The in-memory graph after a write must equal what a cold load of the same files gives.
    async fn assert_matches_disk(dir: &TempDir, store: &ContentStore) {
        let live = store.load();
        let cold = ContentStore::open_from_disk(dir.path()).await.unwrap().load();
        assert_eq!(live.taxonomies, cold.taxonomies);
        assert_eq!(live.collections, cold.collections);
        assert_eq!(live.blueprints, cold.blueprints);
        // A cold load takes `updated_at` from the file's own timestamp, a moment later.
        let terms = |graph: &ContentGraph| -> HashMap<String, Term> {
            let blank = |term: &Arc<Term>| Term {
                updated_at: chrono::DateTime::UNIX_EPOCH,
                ..(**term).clone()
            };
            graph.terms_by_id.iter().map(|(id, term)| (id.clone(), blank(term))).collect()
        };
        assert_eq!(terms(&live), terms(&cold));
        assert_eq!(live.validation_issues, cold.validation_issues);
    }

    #[tokio::test]
    async fn creating_a_taxonomy_links_collections_with_a_minimal_diff() {
        let (dir, store) = store().await;
        let mut events = store.subscribe();
        let saved = store
            .save_taxonomy(create("topics", "Topics", &["articles"]))
            .await
            .unwrap();

        assert_eq!(saved.fields_added, ["articles"]);
        assert_eq!(read(&dir, "content/taxonomies/topics/taxonomy.yaml"), "title: Topics\n");
        assert_eq!(
            read(&dir, "content/collections/articles/collection.yaml"),
            format!("{COLLECTION}taxonomies:\n  - topics\n")
        );
        let added = "      - handle: topics\n        display: Topics\n        type: terms\n        config:\n          taxonomies:\n            - topics\n          multiple: true\n";
        assert_eq!(
            read(&dir, "blueprints/collections/articles/article.yaml"),
            BLUEPRINT.replace("\n\n# end\n", &format!("\n{added}\n# end\n"))
        );
        assert!(matches!(
            events.recv().await.unwrap(),
            StoreEvent::TaxonomySaved { handle, .. } if handle == "topics"
        ));
        assert_matches_disk(&dir, &store).await;

        assert!(matches!(
            store.save_taxonomy(create("topics", "Again", &[])).await,
            Err(StoreError::AlreadyExists { .. })
        ));
        assert!(matches!(
            store.save_taxonomy(create("../evil", "Evil", &[])).await,
            Err(StoreError::ValidationFailed { .. })
        ));
        assert!(matches!(
            store.save_taxonomy(create("series", "Series", &["nope"])).await,
            Err(StoreError::ValidationFailed { .. })
        ));
        assert!(!dir.path().join("content/taxonomies/series").exists());
    }

    #[tokio::test]
    async fn creating_over_leftover_terms_adopts_them_or_writes_nothing() {
        let (dir, store) = store().await;
        write(dir.path(), "content/taxonomies/topics/ui.yaml", "title: UI\n");
        write(dir.path(), "content/taxonomies/series/bad.yaml", "title: [broken\n");

        store.save_taxonomy(create("topics", "Topics", &[])).await.unwrap();
        assert!(store.load().term_by_slug("topics", "default", "ui").is_some());

        let result = store.save_taxonomy(create("series", "Series", &["articles"])).await;
        assert!(matches!(result, Err(StoreError::Model(_))));
        assert!(!dir.path().join("content/taxonomies/series/taxonomy.yaml").exists());
        assert_eq!(read(&dir, "content/collections/articles/collection.yaml"), COLLECTION);
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn unlinking_restores_the_collection_and_keeps_the_field() {
        let (dir, store) = store().await;
        store
            .save_taxonomy(create("topics", "Topics", &["articles"]))
            .await
            .unwrap();
        let blueprint = read(&dir, "blueprints/collections/articles/article.yaml");
        let etag = store.taxonomy_etag("topics").unwrap();

        let mut input = create("topics", "Topics", &[]);
        input.create = false;
        input.expected_etag = Some("stale".to_owned());
        assert!(matches!(
            store.save_taxonomy(input.clone()).await,
            Err(StoreError::EtagMismatch { .. })
        ));
        input.expected_etag = Some(etag);
        let saved = store.save_taxonomy(input.clone()).await.unwrap();
        assert_eq!(
            saved.changed_files,
            ["content/collections/articles/collection.yaml"]
        );
        assert_eq!(read(&dir, "content/collections/articles/collection.yaml"), COLLECTION);
        assert_eq!(read(&dir, "blueprints/collections/articles/article.yaml"), blueprint);

        // Nothing left to change: no write and no new graph generation.
        let generation = store.load().generation;
        input.expected_etag = store.taxonomy_etag("topics");
        assert!(store.save_taxonomy(input).await.unwrap().changed_files.is_empty());
        assert_eq!(store.load().generation, generation);

        // The field still targets the taxonomy, so it can't be deleted yet.
        assert!(matches!(
            store.delete_taxonomy("topics", None, true).await,
            Err(StoreError::InUse { .. })
        ));
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn deleting_a_taxonomy_removes_terms_links_and_empty_folders() {
        let (dir, store) = store().await;
        write(
            dir.path(),
            "content/collections/articles/collection.yaml",
            &format!("{COLLECTION}taxonomies:\n  - tags\n"),
        );
        store.reload_full().await.unwrap();
        store.delete_taxonomy("tags", None, true).await.unwrap();
        assert!(!dir.path().join("content/taxonomies/tags").exists());
        assert_eq!(read(&dir, "content/collections/articles/collection.yaml"), COLLECTION);
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn a_failed_write_restores_the_files_already_written() {
        let (dir, store) = store().await;
        // A folder where the second file should go makes that write fail.
        fs::create_dir_all(dir.path().join("blocked.yaml/child")).unwrap();
        let change = |rel: &str| FileChange {
            path: SafePath::resolve(&store.root, rel).unwrap(),
            content: Some("title: Broken\n".to_owned()),
        };
        let result = store
            .commit_files(vec![
                change("content/taxonomies/tags/taxonomy.yaml"),
                change("content/taxonomies/new/taxonomy.yaml"),
                change("blocked.yaml"),
            ])
            .await;
        assert!(result.is_err());
        assert_eq!(read(&dir, "content/taxonomies/tags/taxonomy.yaml"), "title: Tags\n");
        assert!(!dir.path().join("content/taxonomies/new/taxonomy.yaml").exists());
    }

    #[tokio::test]
    async fn updating_a_term_rewrites_only_changed_keys() {
        let (dir, store) = store().await;
        let rel = "content/taxonomies/tags/rust.yaml";

        store
            .update_term(update("rust", &[("title", "Rust"), ("blurb", "Fast")]))
            .await
            .unwrap();
        assert_eq!(read(&dir, rel), TERM, "an unchanged save must not touch the file");

        store
            .update_term(update("rust", &[("title", "Rust lang"), ("blurb", "Fast")]))
            .await
            .unwrap();
        assert_eq!(read(&dir, rel), TERM.replace("title: Rust", "title: Rust lang"));

        assert_eq!(
            error_paths(store.update_term(update("rust", &[("title", " ")])).await),
            ["data.title"]
        );
        assert_eq!(
            error_paths(
                store
                    .update_term(update("rust", &[("title", "R"), ("blurb", "far too long for it")]))
                    .await
            ),
            ["data.blurb"]
        );
        let mut stale = update("rust", &[("title", "R")]);
        stale.expected_etag = Some("stale".to_owned());
        assert!(matches!(
            store.update_term(stale).await,
            Err(StoreError::EtagMismatch { .. })
        ));

        // Renaming moves the file and the derived ID; leaving `blurb` out clears it.
        let renamed = store
            .update_term(update("rust-lang", &[("title", "Rust lang")]))
            .await
            .unwrap();
        assert_eq!(
            renamed.changed_files,
            ["content/taxonomies/tags/rust-lang.yaml", rel]
        );
        assert_eq!(renamed.term.id, "tags:default:rust-lang");
        assert!(!dir.path().join(rel).exists());
        assert_eq!(
            read(&dir, "content/taxonomies/tags/rust-lang.yaml"),
            "# Language\nid: tags:default:rust-lang\ntitle: Rust lang\nlegacy: keep\n"
        );
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn partial_updates_keep_what_the_caller_leaves_out() {
        let (dir, store) = store().await;
        let mut input = update("rust", &[("title", "Rust lang")]);
        input.partial = true;
        store.update_term(input).await.unwrap();
        assert_eq!(
            read(&dir, "content/taxonomies/tags/rust.yaml"),
            TERM.replace("title: Rust", "title: Rust lang")
        );

        let patch = |title: Option<&str>, route: Option<Option<&str>>| SaveTaxonomyInput {
            handle: "tags".to_owned(),
            title: title.map(str::to_owned),
            route: route.map(|r| r.map(str::to_owned)),
            create: false,
            ensure_fields: false,
            may_edit_collections: true,
            collections: None,
            expected_etag: None,
        };
        let file = "content/taxonomies/tags/taxonomy.yaml";
        store.save_taxonomy(patch(None, Some(Some("/t/{slug}")))).await.unwrap();
        assert_eq!(read(&dir, file), "title: Tags\nroute: /t/{slug}\n");
        let saved = store.save_taxonomy(patch(Some("Labels"), None)).await.unwrap();
        assert_eq!(read(&dir, file), "title: Labels\nroute: /t/{slug}\n");
        assert_eq!(Some(saved.etag), store.taxonomy_etag("tags"));
        store.save_taxonomy(patch(None, Some(None))).await.unwrap();
        assert_eq!(read(&dir, file), "title: Labels\n");
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn new_terms_with_data_are_validated() {
        let (dir, store) = store().await;
        let with_blurb = |slug: &str, blurb: &str| CreateTermInput {
            data: Some(IndexMap::from([(
                "blurb".to_owned(),
                FieldValue::String(blurb.to_owned()),
            )])),
            ..new_term("default", slug)
        };
        assert_eq!(
            error_paths(store.create_term(with_blurb("go", "far too long for it")).await),
            ["data.blurb"]
        );
        store.create_term(with_blurb("go", "Simple")).await.unwrap();
        assert_eq!(
            read(&dir, "content/taxonomies/tags/go.yaml"),
            "id: tags:default:go\ntitle: Go\nblurb: Simple\n"
        );
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn coercion_options_apply_to_term_data() {
        let (dir, store) = store().await;
        write(
            dir.path(),
            "blueprints/taxonomies/tags/term.yaml",
            "handle: term\nnamespace: taxonomies/tags\ntitle: Tag\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n      - handle: intro\n        display: Intro\n        type: aesop\n",
        );
        store.reload_full().await.unwrap();
        let intro = |markdown: bool| {
            let mut input = update("rust", &[("title", "Rust"), ("intro", "Hello **there**")]);
            input.coercion_options.parse_markdown_aesop = markdown;
            input
        };
        assert_eq!(error_paths(store.update_term(intro(false)).await), ["data.intro"]);
        let term = store.update_term(intro(true)).await.unwrap().term;
        assert!(matches!(term.data["intro"], FieldValue::Aesop(_)));

        let created = store
            .create_term(CreateTermInput {
                data: Some(intro(true).data),
                coercion_options: intro(true).coercion_options,
                ..new_term("default", "go")
            })
            .await
            .unwrap()
            .term;
        assert!(matches!(created.data["intro"], FieldValue::Aesop(_)));
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn renaming_only_the_case_keeps_the_term() {
        let (dir, store) = store().await;
        write(dir.path(), "content/taxonomies/tags/SQL.yaml", "title: SQL\n");
        store.reload_full().await.unwrap();
        let mut input = update("sql", &[("title", "SQL")]);
        input.current_slug = "SQL".to_owned();
        assert_eq!(store.update_term(input).await.unwrap().term.slug, "sql");
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn terms_in_use_keep_their_slug_and_need_force_to_delete() {
        let (dir, store) = store().await;
        write(
            dir.path(),
            "blueprints/collections/articles/article.yaml",
            &BLUEPRINT.replace(
                "      - handle: summary\n",
                "      - handle: info\n        display: Info\n        type: group\n        config:\n          fields:\n            - handle: topics\n              display: Topics\n              type: terms\n              config:\n                taxonomies: [tags]\n      - handle: summary\n",
            ),
        );
        write(
            dir.path(),
            "content/collections/articles/one.md",
            "---\nid: a1\ntitle: rust\nslug: one\nstatus: draft\nsummary: rust\ninfo:\n  topics:\n    - rust\n---\n",
        );
        store.reload_full().await.unwrap();

        let graph = store.load();
        let id = "tags:default:rust".to_owned();
        assert_eq!(graph.term_usage("tags")[&id].iter().collect::<Vec<_>>(), ["a1"]);
        assert_eq!(graph.fields_targeting_taxonomy("tags")[0].field_handle, "info.topics");

        // Text that happens to equal the slug stays; the nested reference goes.
        let stripped = graph
            .strip_term_references(&graph.entries_by_id["a1"], &HashSet::from([id.clone()]))
            .unwrap();
        assert_eq!(stripped["title"], FieldValue::String("rust".to_owned()));
        assert_eq!(stripped["summary"], FieldValue::String("rust".to_owned()));
        assert!(matches!(&stripped["info"], FieldValue::Map(info)
            if info["topics"] == FieldValue::List(Vec::new())));

        assert_eq!(
            error_paths(store.update_term(update("rs", &[("title", "Rust")])).await),
            ["slug"]
        );
        let delete = |force| DeleteTermsInput {
            taxonomy: "tags".to_owned(),
            term_ids: vec![id.clone()],
            force,
            ..DeleteTermsInput::default()
        };
        assert!(matches!(
            store.delete_terms(delete(false), |_| true).await,
            Err(StoreError::InUse { .. })
        ));
        assert_eq!(store.delete_terms(delete(true), |_| true).await.unwrap().terms.len(), 1);
        assert!(!dir.path().join("content/taxonomies/tags/rust.yaml").exists());
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn removing_links_is_refused_when_an_entry_requires_the_term() {
        let (dir, store) = store().await;
        let blueprint = BLUEPRINT.replace(
            "      - handle: summary\n",
            "      - handle: tags\n        display: Tags\n        type: terms\n        config:\n          taxonomies: [tags]\n        validate:\n          - rule: min_items\n            value: 1\n      - handle: summary\n",
        );
        let entry = "---\nid: a1\ntitle: One\nslug: one\nstatus: draft\ntags:\n  - rust\n---\n";
        write(dir.path(), "blueprints/collections/articles/article.yaml", &blueprint);
        write(dir.path(), "content/collections/articles/one.md", entry);
        store.reload_full().await.unwrap();
        let input = DeleteTermsInput {
            taxonomy: "tags".to_owned(),
            term_ids: vec!["tags:default:rust".to_owned()],
            force: true,
            remove_links: true,
            expected_usage: None,
            updated_by: None,
        };
        assert!(matches!(
            store.delete_terms(input.clone(), |entry| entry.id != "a1").await,
            Err(StoreError::EntryNotEditable { entry_id }) if entry_id == "a1"
        ));
        assert!(matches!(
            store.delete_terms(input.clone(), |_| true).await,
            Err(StoreError::LinksNotRemovable { entry_id, .. }) if entry_id == "a1"
        ));
        assert_eq!(read(&dir, "content/collections/articles/one.md"), entry);

        let relaxed = blueprint.replace("        validate:\n          - rule: min_items\n            value: 1\n", "");
        write(dir.path(), "blueprints/collections/articles/article.yaml", &relaxed);
        store.reload_full().await.unwrap();
        let deleted = store.delete_terms(input, |_| true).await.unwrap();
        assert_eq!((deleted.terms.len(), deleted.unlinked_entries.len()), (1, 1));
        assert!(!read(&dir, "content/collections/articles/one.md").contains("rust"));
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn terms_live_in_site_folders_and_collisions_are_refused() {
        let (dir, store) = store().await;
        write(
            dir.path(),
            "config/stoke.yaml",
            "sites:\n  - handle: en\n    name: English\n    url: https://example.com\n    locale: en_US\n    default: true\n  - handle: fr\n    name: French\n    url: https://example.com/fr\n    locale: fr_FR\n",
        );
        store.reload_full().await.unwrap();
        for (site, rel) in [("en", "go.yaml"), ("fr", "fr/go.yaml")] {
            let term = store.create_term(new_term(site, "go")).await.unwrap().term;
            assert_eq!(posix_path(&term.source_path), format!("content/taxonomies/tags/{rel}"));
            assert_eq!(
                store.load().public_term_uri(&term),
                "/tags/go",
                "no route means the router's default"
            );
        }
        assert!(matches!(
            store.create_term(new_term("fr", "go")).await,
            Err(StoreError::AlreadyExists { .. })
        ));
        for (site, slug, field) in [("de", "x", "site"), ("../x", "x", "site"), ("en", "../x", "slug")] {
            let input = new_term(site, slug);
            assert_eq!(
                store.validate_new_term(&input)[0].field_path.as_deref(),
                Some(field)
            );
            assert!(store.create_term(input).await.is_err());
        }
        assert_matches_disk(&dir, &store).await;
    }

    const SITES: &str = "sites:\n  - handle: en\n    name: English\n    url: https://example.com\n    locale: en_US\n    default: true\n  - handle: fr\n    name: French\n    url: https://example.com/fr\n    locale: fr_FR\n";
    const TAGS_FIELD: &str = "      - handle: tags\n        display: Tags\n        type: terms\n        config:\n          taxonomies: [tags]\n";

    fn article(extra: &str) -> String {
        BLUEPRINT.replace("      - handle: summary\n", &format!("{extra}      - handle: summary\n"))
    }

    fn entry(id: &str, extra: &str) -> String {
        format!("---\nid: {id}\ntitle: {id}\nslug: {id}\nstatus: draft\n{extra}---\n")
    }

    fn delete_rust(remove_links: bool) -> DeleteTermsInput {
        DeleteTermsInput {
            taxonomy: "tags".to_owned(),
            term_ids: vec!["tags:default:rust".to_owned()],
            force: true,
            remove_links,
            ..DeleteTermsInput::default()
        }
    }

    /// Three articles that use the `rust` tag.
    async fn store_with_tagged_articles() -> (TempDir, ContentStore) {
        let (dir, store) = store().await;
        write(dir.path(), "blueprints/collections/articles/article.yaml", &article(TAGS_FIELD));
        for id in ["a1", "a2", "a3"] {
            let rel = format!("content/collections/articles/{id}.md");
            write(dir.path(), &rel, &entry(id, "tags:\n  - rust\n"));
        }
        store.reload_full().await.unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn a_term_that_would_not_load_again_is_refused_before_writing() {
        let deep = (0..40).fold(json!("x"), |inner, _| json!({ "a": inner }));
        let cases = [
            ("deep", deep),
            ("long", json!("a".repeat(1_100_000))),
            ("many", json!(vec![1; 30_000])),
        ];
        let (dir, store) = store().await;
        // `blurb` is declared as text, so use a field that is already in the file.
        for (name, value) in cases {
            let mut input = update("rust", &[("title", "Rust")]);
            input.data.insert("legacy".to_owned(), FieldValue::from_json_value(&value).unwrap());
            assert_eq!(error_paths(store.update_term(input).await), ["data"], "{name}");
            assert_eq!(read(&dir, "content/taxonomies/tags/rust.yaml"), TERM);
            store.reload_full().await.unwrap();
        }
    }

    #[tokio::test]
    async fn terms_without_a_blueprint_refuse_new_keys_and_keep_old_ones() {
        let (dir, store) = store().await;
        fs::remove_file(dir.path().join("blueprints/taxonomies/tags/term.yaml")).unwrap();
        store.reload_full().await.unwrap();
        assert_eq!(
            error_paths(store.update_term(update("rust", &[("title", "Rust"), ("nope", "x")])).await),
            ["data.nope"]
        );
        store
            .update_term(update("rust", &[("title", "Rust"), ("legacy", "changed")]))
            .await
            .unwrap();
        assert!(read(&dir, "content/taxonomies/tags/rust.yaml").contains("legacy: changed"));
    }

    #[tokio::test]
    async fn localized_entries_that_inherit_a_term_count_as_using_it() {
        for localizable in [false, true] {
            let (dir, store) = store().await;
            let root = dir.path();
            write(root, "config/stoke.yaml", SITES);
            let field = TAGS_FIELD.replace("        config", &format!("        localizable: {localizable}\n        config"));
            write(root, "blueprints/collections/articles/article.yaml", &article(&field));
            write(root, "content/taxonomies/tags/rust.yaml", "title: Rust\n");
            write(root, "content/taxonomies/tags/fr/rust.yaml", "title: Rouille\n");
            write(root, "content/collections/articles/en/one.md", &entry("a1", "tags:\n  - rust\n"));
            write(root, "content/collections/articles/fr/un.md", &entry("a2", "origin_id: a1\n"));
            store.reload_full().await.unwrap();

            let french = "tags:fr:rust".to_owned();
            assert!(store.load().term_usage("tags")[&french].contains("a2"));
            let mut rename = update("rouille", &[("title", "Rouille")]);
            rename.site = "fr".to_owned();
            assert_eq!(error_paths(store.update_term(rename).await), ["slug"]);

            let delete = |id: &str, force| DeleteTermsInput {
                term_ids: vec![id.to_owned()],
                force,
                ..delete_rust(true)
            };
            assert!(matches!(
                store.delete_terms(delete(&french, false), |_| true).await,
                Err(StoreError::InUse { .. })
            ));
            // The French entry has nothing of its own to change, and the English one keeps its term.
            assert!(matches!(
                store.delete_terms(delete(&french, true), |_| true).await,
                Err(StoreError::TermInherited { entry_id, origin_id })
                    if entry_id == "a2" && origin_id == "a1"
            ));
            assert!(root.join("content/taxonomies/tags/fr/rust.yaml").exists());

            // Referenced by ID, both use the same term, so taking it out of the origin fixes both.
            write(
                root,
                "content/collections/articles/en/one.md",
                &entry("a1", "tags:\n  - tags:en:rust\n"),
            );
            store.reload_full().await.unwrap();
            assert_eq!(store.load().term_usage("tags")["tags:en:rust"].len(), 2);
            let deleted = store.delete_terms(delete("tags:en:rust", true), |_| true).await.unwrap();
            assert_eq!(deleted.unlinked_entries.len(), 1);
            assert_matches_disk(&dir, &store).await;
        }
    }

    #[tokio::test]
    async fn a_stale_settings_form_cannot_undo_someone_elses_link() {
        let (dir, store) = store().await;
        write(dir.path(), "content/collections/pages/collection.yaml", "title: Pages\n");
        store.reload_full().await.unwrap();
        let settings = |collections: &[&str], etag: Option<String>| SaveTaxonomyInput {
            create: false,
            expected_etag: etag,
            ..create("tags", "Tags", collections)
        };
        let opened = store.taxonomy_etag("tags");
        store.save_taxonomy(settings(&["pages"], opened.clone())).await.unwrap();
        assert_ne!(store.taxonomy_etag("tags"), opened);
        assert!(matches!(
            store.save_taxonomy(settings(&[], opened)).await,
            Err(StoreError::EtagMismatch { .. })
        ));
        assert_eq!(store.load().collections["pages"].taxonomies, ["tags"]);

        // Swapping one collection for another keeps the count but is still a different version.
        let with_pages = store.taxonomy_etag("tags");
        store.save_taxonomy(settings(&["articles"], with_pages.clone())).await.unwrap();
        assert_ne!(store.taxonomy_etag("tags"), with_pages);
    }

    #[tokio::test]
    async fn collections_only_change_when_the_caller_may_edit_them() {
        let (dir, store) = store().await;
        let rel = "content/collections/articles/collection.yaml";
        // The collection already lists a taxonomy that doesn't exist yet.
        write(dir.path(), rel, &format!("{COLLECTION}taxonomies:\n  - topics\n"));
        store.reload_full().await.unwrap();
        let before = read(&dir, rel);
        for collections in [&[][..], &["articles"]] {
            let mut input = create("topics", "Topics", collections);
            input.may_edit_collections = false;
            assert!(matches!(
                store.save_taxonomy(input).await,
                Err(StoreError::CollectionNotEditable { collection }) if collection == "articles"
            ));
            assert!(!dir.path().join("content/taxonomies/topics").exists());
        }
        assert_eq!(read(&dir, rel), before);

        let mut input = create("topics", "Topics", &[]);
        input.collections = None;
        input.may_edit_collections = false;
        store.save_taxonomy(input).await.unwrap();
        assert!(matches!(
            store.delete_taxonomy("topics", None, false).await,
            Err(StoreError::CollectionNotEditable { .. })
        ));
        store.delete_taxonomy("topics", None, true).await.unwrap();
        assert_eq!(read(&dir, rel), COLLECTION);
    }

    #[tokio::test]
    async fn missing_fields_come_back_only_when_asked_for() {
        let (dir, store) = store().await;
        store.save_taxonomy(create("topics", "Topics", &["articles"])).await.unwrap();
        // An editor takes the field out again.
        let blueprint = "blueprints/collections/articles/article.yaml";
        write(dir.path(), blueprint, BLUEPRINT);
        store.reload_full().await.unwrap();

        let resave = |title: &str, ensure_fields| SaveTaxonomyInput {
            create: false,
            ensure_fields,
            ..create("topics", title, &["articles"])
        };
        let saved = store.save_taxonomy(resave("Subjects", false)).await.unwrap();
        assert!(saved.fields_added.is_empty());
        assert_eq!(read(&dir, blueprint), BLUEPRINT);
        let saved = store.save_taxonomy(resave("Subjects", true)).await.unwrap();
        assert_eq!(saved.fields_added, ["articles"]);
        assert!(read(&dir, blueprint).contains("- handle: topics"));
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn deleting_terms_changes_everything_or_nothing() {
        let (dir, store) = store_with_tagged_articles().await;
        // The graph hasn't caught up with this edit, so the last of three entries is refused.
        let third = "content/collections/articles/a3.md";
        write(dir.path(), third, &entry("a3", "summary: Edited\ntags:\n  - rust\n"));
        assert!(matches!(
            store.delete_terms(delete_rust(true), |_| true).await,
            Err(StoreError::EtagMismatch { .. })
        ));
        for id in ["a1", "a2", "a3"] {
            assert!(read(&dir, &format!("content/collections/articles/{id}.md")).contains("- rust"));
        }
        assert!(dir.path().join("content/taxonomies/tags/rust.yaml").exists());

        store.reload_full().await.unwrap();
        let mut events = store.subscribe();
        let deleted = store.delete_terms(delete_rust(true), |_| true).await.unwrap();
        assert_eq!(deleted.unlinked_entries.len(), 3);
        assert_eq!(deleted.changed_files.len(), 4);
        for _ in 0..3 {
            assert!(matches!(events.recv().await.unwrap(), StoreEvent::EntryUpserted { .. }));
        }
        assert!(matches!(events.recv().await.unwrap(), StoreEvent::TermsDeleted { .. }));
        assert_matches_disk(&dir, &store).await;
    }

    #[tokio::test]
    async fn force_needs_edit_rights_and_the_usage_the_user_confirmed() {
        let (dir, store) = store_with_tagged_articles().await;
        for remove_links in [false, true] {
            assert!(matches!(
                store.delete_terms(delete_rust(remove_links), |e| e.id != "a2").await,
                Err(StoreError::EntryNotEditable { entry_id }) if entry_id == "a2"
            ));
        }
        let expecting = |usage: &[(&str, usize)]| DeleteTermsInput {
            expected_usage: Some(usage.iter().map(|(s, n)| ((*s).to_owned(), *n)).collect()),
            ..delete_rust(false)
        };
        for too_low in [&[("rust", 2)][..], &[]] {
            assert!(matches!(
                store.delete_terms(expecting(too_low), |_| true).await,
                Err(StoreError::UsageChanged { usage }) if usage["rust"] == 3
            ));
        }
        assert!(dir.path().join("content/taxonomies/tags/rust.yaml").exists());
        store.delete_terms(expecting(&[("rust", 4)]), |_| true).await.unwrap();
    }

    #[tokio::test]
    async fn problems_an_entry_already_has_do_not_block_removing_links() {
        let (dir, store) = store_with_tagged_articles().await;
        write(
            dir.path(),
            "content/collections/articles/a1.md",
            &entry("a1", "unknown: key\ntags:\n  - rust\n"),
        );
        store.reload_full().await.unwrap();
        assert!(!store.load().validation_issues.is_empty());
        store.delete_terms(delete_rust(true), |_| true).await.unwrap();
        assert!(read(&dir, "content/collections/articles/a1.md").contains("unknown: key"));
    }

    #[tokio::test]
    async fn terms_used_by_a_global_stay() {
        let (dir, store) = store().await;
        let root = dir.path();
        // Without a `taxonomies` list the field accepts any taxonomy, so only the value is a blocker.
        write(
            root,
            "blueprints/globals/site.yaml",
            "handle: site\nnamespace: globals\ntitle: Site\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n      - handle: featured\n        display: Featured\n        type: terms\n",
        );
        write(root, "content/globals/site.yaml", "title: Site settings\nfeatured:\n  - rust\n");
        store.reload_full().await.unwrap();
        assert!(matches!(
            store.delete_terms(delete_rust(true), |_| true).await,
            Err(StoreError::UsedByGlobals { globals })
                if globals[0].title == "Site settings" && globals[0].term_slugs == ["rust"]
        ));
        assert_eq!(
            error_paths(store.update_term(update("rs", &[("title", "Rust")])).await),
            ["slug"]
        );
        let blockers = store.load().taxonomy_delete_blockers("tags");
        assert_eq!((blockers.globals.len(), blockers.fields.len()), (1, 0));
        assert!(matches!(
            store.delete_taxonomy("tags", None, true).await,
            Err(StoreError::InUse { .. })
        ));
    }

    #[tokio::test]
    async fn old_problems_later_in_a_list_do_not_look_new() {
        let (dir, store) = store_with_tagged_articles().await;
        let rel = "content/collections/articles/a1.md";
        write(dir.path(), rel, &entry("a1", "tags:\n  - rust\n  - ghost\n"));
        store.reload_full().await.unwrap();
        assert!(store.load().validation_issues.iter().any(|issue| issue.file == rel));
        store.delete_terms(delete_rust(true), |_| true).await.unwrap();
        let text = read(&dir, rel);
        assert!(text.contains("- ghost") && !text.contains("- rust"), "{text}");
    }

    #[tokio::test]
    async fn removing_a_single_term_does_not_let_a_fallback_take_its_place() {
        let field = "      - handle: tags\n        display: Tags\n        type: terms\n        localizable: true\n        config:\n          taxonomies: [tags]\n          multiple: false\n";
        // The origin has another term, then the same one.
        for origin in ["go", "rust"] {
            let (dir, store) = store().await;
            let root = dir.path();
            write(root, "config/stoke.yaml", SITES);
            write(root, "blueprints/collections/articles/article.yaml", &article(field));
            for rel in ["rust", "go", "fr/rust", "fr/go"] {
                write(root, &format!("content/taxonomies/tags/{rel}.yaml"), "title: T\n");
            }
            let french = "content/collections/articles/fr/un.md";
            write(root, "content/collections/articles/en/one.md", &entry("a1", &format!("tags: {origin}\n")));
            write(root, french, &entry("a2", "origin_id: a1\ntags: rust\n"));
            store.reload_full().await.unwrap();

            let delete = DeleteTermsInput {
                term_ids: vec!["tags:fr:rust".to_owned()],
                ..delete_rust(true)
            };
            store.delete_terms(delete, |_| true).await.unwrap();
            let graph = store.load();
            assert_eq!(graph.resolve_entry_field(&graph.entries_by_id["a2"], "tags"), FieldValue::Null);
            assert!(!graph.validation_issues.iter().any(|d| d.severity == DiagnosticSeverity::Error));
            let saved = read(&dir, french);
            assert_matches_disk(&dir, &store).await;
            store.reload_full().await.unwrap();
            let graph = store.load();
            assert_eq!(
                graph.resolve_entry_field(&graph.entries_by_id["a2"], "tags"),
                FieldValue::Null,
                "{saved}"
            );
        }
    }

    #[tokio::test]
    async fn terms_used_by_other_terms_or_defaults_stay() {
        let (dir, store) = store().await;
        let root = dir.path();
        write(
            root,
            "blueprints/taxonomies/topics/term.yaml",
            "handle: term\nnamespace: taxonomies/topics\ntitle: Topic\nsections:\n  main:\n    display: Main\n    fields:\n      - handle: title\n        display: Title\n        type: text\n      - handle: related\n        display: Related\n        type: terms\n",
        );
        write(root, "content/taxonomies/topics/taxonomy.yaml", "title: Topics\n");
        write(root, "content/taxonomies/topics/web.yaml", "title: Web\nrelated:\n  - rust\n");
        let blueprint = article("      - handle: main_tag\n        display: Main tag\n        type: terms\n        default: rust\n        config:\n          multiple: false\n");
        write(root, "blueprints/collections/articles/article.yaml", &blueprint);
        store.reload_full().await.unwrap();

        let Err(StoreError::UsedByGlobals { globals }) =
            store.delete_terms(delete_rust(true), |_| true).await
        else {
            panic!("the term is still used");
        };
        let holders: Vec<_> = globals.iter().map(|g| (g.kind, g.title.as_str())).collect();
        assert_eq!(
            holders,
            [(TermHolderKind::Term, "Web"), (TermHolderKind::Default, "Main tag in Article")]
        );
        assert_eq!(
            error_paths(store.update_term(update("rs", &[("title", "Rust")])).await),
            ["slug"]
        );
        assert_eq!(store.load().taxonomy_delete_blockers("tags").globals.len(), 2);
        assert!(matches!(
            store.delete_taxonomy("tags", None, true).await,
            Err(StoreError::InUse { .. })
        ));

        // References inside the taxonomy go away with it.
        write(root, "content/taxonomies/topics/js.yaml", "title: JS\nrelated:\n  - web\n");
        store.reload_full().await.unwrap();
        assert!(store.load().taxonomy_delete_blockers("topics").is_empty());
        store.delete_taxonomy("topics", None, true).await.unwrap();
        assert_matches_disk(&dir, &store).await;
    }
}
