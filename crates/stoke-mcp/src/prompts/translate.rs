//! `translate_missing_locales` MCP prompt builder & `O(N)` multi-site [`LineageIndex`] (`T10.2`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{GetPromptResult, PromptMessage, Role};
use serde_json::{Map, Value, json};
use stoke_core::config::SiteConfig;
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::{EntryStatus, FieldValue};
use stoke_core::store::{ContentGraph, MAX_LINEAGE_HOPS};

use crate::prompts::PROMPT_INJECTION_GUARD;
use crate::prompts::helpers::{
    BlueprintFieldCache, arg_bool, arg_optional_str, bound_json_value, encoded_str_bytes,
    entry_status_str, pack_bounded_items_json, resolve_blueprint_fields_cached,
    truncate_encoded_bytes,
};
use crate::server::{StokeMcpServer, workspace_grounding};
use crate::tools::default_site_handle;

const MAX_TRANSLATE_SCAN_ENTRIES: usize = 15;
const MAX_TRANSLATE_BODY_BYTES: usize = 6_000;
const MAX_TRANSLATE_FIELD_STRING_BYTES: usize = 3_000;
const MAX_TRANSLATE_ENTRY_FIELD_BYTES: usize = 14_000;

pub(super) async fn build_translate_missing_locales_prompt(
    server: &StokeMcpServer,
    args: Option<&Map<String, Value>>,
) -> Result<GetPromptResult, ErrorData> {
    let entry_id_arg = arg_optional_str(args, "entry_id")?;
    let collection_arg = arg_optional_str(args, "collection")?;
    let source_site_arg = arg_optional_str(args, "source_site")?;
    let target_sites_arg = arg_optional_str(args, "target_sites")?;
    let include_outdated = arg_bool(args, "include_outdated", false)?;

    let graph = server.content_store().load();
    let cfg = &graph.config;
    let (brand_label, workspace_header) = workspace_grounding(cfg);

    if let Some(ref col) = collection_arg
        && !graph.collections.contains_key(col)
    {
        return Err(ErrorData::invalid_params(
            format!("Collection '{col}' does not exist."),
            None,
        ));
    }

    if let Some(ref src) = source_site_arg
        && cfg.site(src).is_none()
    {
        return Err(ErrorData::invalid_params(
            format!("Source site '{src}' is not configured."),
            None,
        ));
    }

    let requested_targets: Option<Vec<String>> = match target_sites_arg {
        None => None,
        Some(raw) => {
            let mut parsed: Vec<String> = Vec::new();
            for segment in raw.split(',') {
                let handle = segment.trim();
                if handle.is_empty() {
                    continue;
                }
                if cfg.site(handle).is_none() {
                    return Err(ErrorData::invalid_params(
                        format!("Target site '{handle}' is not configured."),
                        None,
                    ));
                }
                if !parsed.iter().any(|existing| existing == handle) {
                    parsed.push(handle.to_owned());
                }
            }
            if parsed.is_empty() {
                return Err(ErrorData::invalid_params(
                    "Prompt argument 'target_sites' must list at least one configured site handle.",
                    None,
                ));
            }
            Some(parsed)
        }
    };

    let default_source = default_site_handle(&graph);
    let effective_source_site: String;

    if let Some(ref explicit_id) = entry_id_arg {
        let Some(entry) = graph.entry(explicit_id) else {
            return Err(ErrorData::invalid_params(
                format!("Entry '{explicit_id}' was not found."),
                None,
            ));
        };
        if let Some(ref col) = collection_arg
            && entry.collection != *col
        {
            return Err(ErrorData::invalid_params(
                format!(
                    "Entry '{explicit_id}' belongs to collection '{}', not '{col}'.",
                    entry.collection
                ),
                None,
            ));
        }
        if let Some(ref src) = source_site_arg
            && entry.site != *src
        {
            return Err(ErrorData::invalid_params(
                format!(
                    "Entry '{explicit_id}' belongs to site '{}', not source_site '{src}'.",
                    entry.site
                ),
                None,
            ));
        }
        effective_source_site = entry.site.clone();
    } else {
        effective_source_site = source_site_arg.unwrap_or(default_source);
    }

    let configured_sites: Vec<Value> = cfg
        .sites
        .iter()
        .map(|s| {
            json!({
                "handle": s.handle,
                "name": s.name,
                "locale": s.locale,
                "url_prefix": s.url_prefix,
                "default": s.default,
            })
        })
        .collect();

    let graph_for_scan = Arc::clone(&graph);
    let entry_id_for_scan = entry_id_arg.clone();
    let collection_for_scan = collection_arg.clone();
    let source_site_for_scan = effective_source_site.clone();
    let targets_for_scan = requested_targets.clone();

    let (matched_payloads, total_matching, scan_truncated) = tokio::task::spawn_blocking(move || {
        let lineage = LineageIndex::build(&graph_for_scan);
        let mut bp_cache = BlueprintFieldCache::new();

        let source_entries: Vec<&Entry> = if let Some(ref explicit_id) = entry_id_for_scan {
            graph_for_scan
                .entry(explicit_id)
                .map(|e| vec![e.as_ref()])
                .unwrap_or_default()
        } else {
            let mut candidates: Vec<&Entry> = graph_for_scan
                .entries_by_id
                .values()
                .map(Arc::as_ref)
                .filter(|e| {
                    e.site == source_site_for_scan
                        && collection_for_scan
                            .as_deref()
                            .is_none_or(|col| e.collection == col)
                })
                .collect();
            candidates.sort_by(|a, b| {
                a.collection
                    .cmp(&b.collection)
                    .then_with(|| a.slug.cmp(&b.slug))
                    .then_with(|| a.id.cmp(&b.id))
            });
            candidates
        };

        let mut matched_payloads: Vec<Value> = Vec::new();
        let mut total_matching = 0usize;
        let mut scan_truncated = false;

        for entry in source_entries {
            let Some(col_cfg) = graph_for_scan.collections.get(&entry.collection) else {
                continue;
            };
            let target_specs = collect_entry_translation_targets(
                &graph_for_scan,
                &lineage,
                col_cfg,
                entry,
                targets_for_scan.as_deref(),
                include_outdated,
            );
            if target_specs.is_empty() {
                continue;
            }
            total_matching += 1;
            if entry_id_for_scan.is_none() && matched_payloads.len() >= MAX_TRANSLATE_SCAN_ENTRIES {
                scan_truncated = true;
                continue;
            }

            let item = build_translation_entry_payload(
                &graph_for_scan,
                &lineage,
                &mut bp_cache,
                col_cfg,
                entry,
                target_specs,
            );
            matched_payloads.push(item);
        }

        (matched_payloads, total_matching, scan_truncated)
    })
    .await
    .map_err(|err| {
        ErrorData::internal_error(
            format!("Translation scan task panicked: {err}"),
            None,
        )
    })?;

    let mut envelope = Map::new();
    envelope.insert("brand".to_owned(), json!(brand_label));
    envelope.insert("source_site".to_owned(), json!(effective_source_site));
    envelope.insert("include_outdated".to_owned(), json!(include_outdated));
    envelope.insert("configured_sites".to_owned(), Value::Array(configured_sites));
    envelope.insert("total_matching".to_owned(), json!(total_matching));
    if let Some(ref col) = collection_arg {
        envelope.insert("collection".to_owned(), json!(col));
    }
    if let Some(ref eid) = entry_id_arg {
        envelope.insert("entry_id".to_owned(), json!(eid));
    }
    if let Some(ref targets) = requested_targets {
        envelope.insert("requested_target_sites".to_owned(), json!(targets));
    }

    let data_json = pack_bounded_items_json(envelope, "entries", matched_payloads, scan_truncated)?;

    let text = format!(
        "{workspace_header}\n\n\
         Task: Translate the missing (or outdated non-published draft) site localizations listed \
         below into natural, idiomatic copy for each target site's BCP-47 locale.\n\n\
         {PROMPT_INJECTION_GUARD}\n\n\
         Workflow:\n\
         1. For each entry, inspect its exact Blueprint JSON Schema resource listed in `schema_resource` (`stoke://blueprints/.../schema.json` or via `get_blueprint_json_schema`) before writing.\n\
         2. Translate ONLY the fields in `localizable_fields` (and `body_markdown` when non-null). Leave every handle listed in `non_localizable_fields` untouched so Stoke inherits them automatically from `origin_id`.\n\
         3. Preserve Replicator/Aesop block `id`, `type`, `enabled`, and `kind` values verbatim, along with Markdown structure, code fences, URLs, asset paths, and entry/term references.\n\
         4. Call `upsert_entry` for each target site with `collection`, `site` (target site handle), `origin_id`, a clean lowercase ASCII `slug`, `data` containing strictly translated localizable fields, `body_markdown`, and `status: \"in_review\"`. When updating an `existing_draft` returned under `include_outdated: true`, pass `existing_entry_id` as `id`, `existing_etag` as `expected_etag`, and preserve `existing_origin_id` as `origin_id` (when present) to retain chained translation lineage. NEVER overwrite published or scheduled translations.\n\
         5. Run `validate_project` after authoring to verify Blueprint compliance and referential integrity.\n\n\
         <workspace_data>\n\
         {data_json}\n\
         </workspace_data>"
    );

    Ok(GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
        .with_description(
            "Translate missing multi-site localizations using strictly localizable Blueprint fields into in_review entries.",
        ))
}

#[derive(Debug, Clone)]
pub(super) struct TranslationTargetSpec {
    pub site: SiteConfig,
    pub reason: &'static str,
    pub existing_entry_id: Option<String>,
    pub existing_origin_id: Option<String>,
    pub existing_status: Option<&'static str>,
    pub existing_etag: Option<String>,
    pub existing_slug: Option<String>,
}

pub(super) fn collect_entry_translation_targets<'a>(
    graph: &'a ContentGraph,
    lineage: &LineageIndex<'a>,
    col_cfg: &'a CollectionConfig,
    source_entry: &'a Entry,
    requested_targets: Option<&[String]>,
    include_outdated: bool,
) -> Vec<TranslationTargetSpec> {
    let root_origin = lineage.root_origin(source_entry);
    let linked = lineage.linked_localizations(&col_cfg.handle, &root_origin.id);

    let allowed_sites: Vec<&SiteConfig> = graph
        .config
        .sites
        .iter()
        .filter(|site| {
            col_cfg.sites.is_empty() || col_cfg.sites.iter().any(|allowed| allowed == &site.handle)
        })
        .filter(|site| {
            requested_targets.is_none_or(|targets| targets.iter().any(|t| t == &site.handle))
        })
        .filter(|site| site.handle != source_entry.site && site.handle != root_origin.site)
        .collect();

    let mut targets = Vec::new();
    for site in allowed_sites {
        let existing = linked.iter().copied().find(|loc| loc.site == site.handle);
        match existing {
            None => {
                targets.push(TranslationTargetSpec {
                    site: site.clone(),
                    reason: "missing",
                    existing_entry_id: None,
                    existing_origin_id: None,
                    existing_status: None,
                    existing_etag: None,
                    existing_slug: None,
                });
            }
            Some(existing_loc) => {
                if include_outdated && !lineage.has_live_or_scheduled_impact(existing_loc) {
                    targets.push(TranslationTargetSpec {
                        site: site.clone(),
                        reason: "existing_draft",
                        existing_entry_id: Some(existing_loc.id.clone()),
                        existing_origin_id: existing_loc.origin_id.clone(),
                        existing_status: Some(entry_status_str(existing_loc.status)),
                        existing_etag: Some(existing_loc.content_hash.clone()),
                        existing_slug: Some(existing_loc.slug.clone()),
                    });
                }
            }
        }
    }
    targets
}

fn build_translation_entry_payload<'a>(
    graph: &'a ContentGraph,
    lineage: &LineageIndex<'a>,
    bp_cache: &mut BlueprintFieldCache,
    col_cfg: &'a CollectionConfig,
    source_entry: &'a Entry,
    target_specs: Vec<TranslationTargetSpec>,
) -> Value {
    let root_origin = lineage.root_origin(source_entry);
    let bp = graph.resolve_collection_blueprint(&root_origin.blueprint, &col_cfg.handle);
    let blueprint_key = bp
        .map(|b| b.key())
        .unwrap_or_else(|| root_origin.blueprint.clone());
    let schema_resource = format!("stoke://blueprints/{blueprint_key}/schema.json");

    let mut localizable_field_handles: Vec<String> = Vec::new();
    let mut non_localizable_fields: Vec<String> = Vec::new();
    let mut localizable_fields = Map::new();
    let mut byte_budget = MAX_TRANSLATE_ENTRY_FIELD_BYTES;
    let mut fields_truncated = false;

    if let Some(resolved) =
        resolve_blueprint_fields_cached(graph, &root_origin.blueprint, &col_cfg.handle, bp_cache)
    {
        for rf in resolved.iter() {
            let handle = &rf.field.handle;
            if handle == "slug" {
                continue;
            }
            if rf.field.localizable {
                localizable_field_handles.push(handle.clone());
                let resolved_val = graph.resolve_entry_field(source_entry, handle);
                if resolved_val != FieldValue::Null
                    && let Ok(raw_json) = resolved_val.to_json_value()
                {
                    let key_overhead = encoded_str_bytes(handle).saturating_add(6);
                    byte_budget = byte_budget.saturating_sub(key_overhead);
                    let (bounded, was_trunc) = bound_json_value(
                        raw_json,
                        MAX_TRANSLATE_FIELD_STRING_BYTES,
                        &mut byte_budget,
                    );
                    if was_trunc {
                        fields_truncated = true;
                    }
                    localizable_fields.insert(handle.clone(), bounded);
                }
            } else {
                non_localizable_fields.push(handle.clone());
            }
        }
    } else {
        let resolved_title = graph.resolve_entry_field(source_entry, "title");
        if resolved_title != FieldValue::Null
            && let Ok(raw_json) = resolved_title.to_json_value()
        {
            localizable_field_handles.push("title".to_owned());
            let (bounded, was_trunc) =
                bound_json_value(raw_json, MAX_TRANSLATE_FIELD_STRING_BYTES, &mut byte_budget);
            if was_trunc {
                fields_truncated = true;
            }
            localizable_fields.insert("title".to_owned(), bounded);
        }
        for key in source_entry.data.keys() {
            if key != "title" && key != "slug" {
                non_localizable_fields.push(key.clone());
            }
        }
    }

    let (body_markdown, body_truncated) = match graph.resolve_entry_body_markdown(source_entry) {
        Some(body) if !body.trim().is_empty() => {
            let (text, trunc) = truncate_encoded_bytes(body, MAX_TRANSLATE_BODY_BYTES);
            (Some(text), trunc)
        }
        _ => (None, false),
    };

    let source_site_meta = graph.config.site(&source_entry.site).map_or_else(
        || {
            json!({
                "handle": source_entry.site,
                "locale": "en",
            })
        },
        |s| {
            json!({
                "handle": s.handle,
                "name": s.name,
                "locale": s.locale,
            })
        },
    );

    let targets_json: Vec<Value> = target_specs
        .into_iter()
        .map(|spec| {
            let mut obj = Map::new();
            obj.insert("handle".to_owned(), json!(spec.site.handle));
            obj.insert("name".to_owned(), json!(spec.site.name));
            obj.insert("locale".to_owned(), json!(spec.site.locale));
            obj.insert("url_prefix".to_owned(), json!(spec.site.url_prefix));
            obj.insert("reason".to_owned(), json!(spec.reason));
            if let Some(existing_id) = spec.existing_entry_id {
                obj.insert("existing_entry_id".to_owned(), json!(existing_id));
            }
            if let Some(existing_origin_id) = spec.existing_origin_id {
                obj.insert("existing_origin_id".to_owned(), json!(existing_origin_id));
            }
            if let Some(existing_status) = spec.existing_status {
                obj.insert("existing_status".to_owned(), json!(existing_status));
            }
            if let Some(existing_etag) = spec.existing_etag {
                obj.insert("existing_etag".to_owned(), json!(existing_etag));
            }
            if let Some(existing_slug) = spec.existing_slug {
                obj.insert("existing_slug".to_owned(), json!(existing_slug));
            }
            Value::Object(obj)
        })
        .collect();

    json!({
        "entry_id": source_entry.id,
        "origin_id": root_origin.id,
        "collection": source_entry.collection,
        "blueprint": blueprint_key,
        "schema_resource": schema_resource,
        "source_site": source_site_meta,
        "slug": source_entry.slug,
        "status": entry_status_str(source_entry.status),
        "etag": source_entry.content_hash,
        "target_sites": targets_json,
        "localizable_field_handles": localizable_field_handles,
        "localizable_fields": Value::Object(localizable_fields),
        "non_localizable_fields": non_localizable_fields,
        "body_markdown": body_markdown,
        "content_truncated": fields_truncated || body_truncated,
    })
}

fn walk_to_root_origin<'a>(graph: &'a ContentGraph, entry: &'a Entry) -> &'a Entry {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut current = entry;
    visited.insert(current.id.as_str());

    for _ in 0..MAX_LINEAGE_HOPS {
        let Some(oid) = current.origin_id.as_deref() else {
            break;
        };
        if !visited.insert(oid) {
            break;
        }
        let Some(parent) = graph.entries_by_id.get(oid) else {
            break;
        };
        current = parent.as_ref();
    }
    current
}

/// Pre-indexed `O(N)` multi-site lineage table eliminating `O(N²)` scans across entries.
pub(super) struct LineageIndex<'a> {
    root_by_entry: HashMap<&'a str, &'a Entry>,
    by_root: HashMap<(&'a str, &'a str), Vec<&'a Entry>>,
    has_live_descendant: HashSet<&'a str>,
}

impl<'a> LineageIndex<'a> {
    pub(super) fn build(graph: &'a ContentGraph) -> Self {
        let mut root_by_entry: HashMap<&'a str, &'a Entry> =
            HashMap::with_capacity(graph.entries_by_id.len());
        let mut by_root: HashMap<(&'a str, &'a str), Vec<&'a Entry>> = HashMap::new();
        let mut has_live_descendant: HashSet<&'a str> = HashSet::new();

        for entry_arc in graph.entries_by_id.values() {
            let entry = entry_arc.as_ref();
            let root = walk_to_root_origin(graph, entry);
            root_by_entry.insert(entry.id.as_str(), root);
            if entry.id != root.id {
                by_root
                    .entry((entry.collection.as_str(), root.id.as_str()))
                    .or_default()
                    .push(entry);
            }
            if matches!(entry.status, EntryStatus::Published | EntryStatus::Scheduled) {
                let mut visited: HashSet<&str> = HashSet::new();
                visited.insert(entry.id.as_str());
                let mut cursor = entry.origin_id.as_deref();
                for _ in 0..MAX_LINEAGE_HOPS {
                    let Some(oid) = cursor else {
                        break;
                    };
                    if !visited.insert(oid) {
                        break;
                    }
                    has_live_descendant.insert(oid);
                    cursor = graph
                        .entries_by_id
                        .get(oid)
                        .and_then(|parent| parent.origin_id.as_deref());
                }
            }
        }

        for list in by_root.values_mut() {
            list.sort_by(|a, b| a.site.cmp(&b.site).then_with(|| a.id.cmp(&b.id)));
        }

        Self {
            root_by_entry,
            by_root,
            has_live_descendant,
        }
    }

    pub(super) fn root_origin(&self, entry: &'a Entry) -> &'a Entry {
        self.root_by_entry
            .get(entry.id.as_str())
            .copied()
            .unwrap_or(entry)
    }

    pub(super) fn linked_localizations(
        &self,
        collection: &'a str,
        root_origin_id: &'a str,
    ) -> &[&'a Entry] {
        self.by_root
            .get(&(collection, root_origin_id))
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub(super) fn has_live_or_scheduled_impact(&self, target: &Entry) -> bool {
        matches!(target.status, EntryStatus::Published | EntryStatus::Scheduled)
            || self.has_live_descendant.contains(target.id.as_str())
    }
}
