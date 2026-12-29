//! `fill_seo_metadata` MCP prompt builder & shared Blueprint SEO inspection (`T10.2`).

use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{GetPromptResult, PromptMessage, Role};
use serde_json::{Map, Value, json};
use stoke_core::models::Entry;
use stoke_core::schema::{
    FieldValue, GROUP_SEO_DESC_KEYS, GROUP_SEO_IMAGE_KEYS, GROUP_SEO_TITLE_KEYS, SeoFieldLocation,
    TOP_SEO_DESC_KEYS, TOP_SEO_IMAGE_KEYS, TOP_SEO_TITLE_KEYS, resolve_entry_seo_schema,
};
use stoke_core::search::extract_searchable_entry_fields_in_graph;
use stoke_core::store::ContentGraph;

use crate::prompts::helpers::{
    BlueprintFieldCache, arg_bool, arg_optional_str, arg_usize, entry_status_str,
    pack_bounded_items_json, resolve_blueprint_fields_cached, truncate_encoded_bytes,
};
use crate::prompts::{MAX_ITEM_LIMIT, PROMPT_INJECTION_GUARD};
use crate::server::{StokeMcpServer, workspace_grounding};

const DEFAULT_SEO_LIMIT: usize = 15;
const MAX_SEO_TITLE_BYTES: usize = 400;
const MAX_SEO_DESC_BYTES: usize = 1_200;
const MAX_SEO_EXCERPT_BYTES: usize = 800;
const MAX_SEO_BODY_PREVIEW_BYTES: usize = 2_400;

pub(super) async fn build_fill_seo_metadata_prompt(
    server: &StokeMcpServer,
    args: Option<&Map<String, Value>>,
) -> Result<GetPromptResult, ErrorData> {
    let collection_arg = arg_optional_str(args, "collection")?;
    let entry_id_arg = arg_optional_str(args, "entry_id")?;
    let site_arg = arg_optional_str(args, "site")?;
    let limit = arg_usize(args, "limit", DEFAULT_SEO_LIMIT, MAX_ITEM_LIMIT)?;
    let overwrite = arg_bool(args, "overwrite", false)?;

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
    if let Some(ref site) = site_arg
        && cfg.site(site).is_none()
    {
        return Err(ErrorData::invalid_params(
            format!("Site '{site}' is not configured."),
            None,
        ));
    }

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
        if let Some(ref site) = site_arg
            && entry.site != *site
        {
            return Err(ErrorData::invalid_params(
                format!(
                    "Entry '{explicit_id}' belongs to site '{}', not '{site}'.",
                    entry.site
                ),
                None,
            ));
        }
    }

    let graph_for_scan = Arc::clone(&graph);
    let col_for_scan = collection_arg.clone();
    let entry_id_for_scan = entry_id_arg.clone();
    let site_for_scan = site_arg.clone();

    let (matched, total_matching, limit_truncated) = tokio::task::spawn_blocking(move || {
        let candidates: Vec<&Entry> = if let Some(ref explicit_id) = entry_id_for_scan {
            graph_for_scan
                .entry(explicit_id)
                .map(|e| vec![e.as_ref()])
                .unwrap_or_default()
        } else {
            let mut entries: Vec<&Entry> = graph_for_scan
                .entries_by_id
                .values()
                .map(Arc::as_ref)
                .filter(|e| {
                    col_for_scan
                        .as_deref()
                        .is_none_or(|col| e.collection == col)
                        && site_for_scan.as_deref().is_none_or(|site| e.site == site)
                })
                .collect();
            entries.sort_by(|a, b| {
                a.collection
                    .cmp(&b.collection)
                    .then_with(|| a.site.cmp(&b.site))
                    .then_with(|| a.slug.cmp(&b.slug))
                    .then_with(|| a.id.cmp(&b.id))
            });
            entries
        };

        let mut bp_cache = BlueprintFieldCache::new();
        let mut matched: Vec<Value> = Vec::new();
        let mut total_matching = 0usize;
        let mut limit_truncated = false;

        for entry in candidates {
            let inspection = inspect_entry_seo(&graph_for_scan, entry, &mut bp_cache);
            let needs_seo = inspection.missing_title || inspection.missing_description;
            if !overwrite && !needs_seo {
                continue;
            }
            total_matching += 1;
            if matched.len() >= limit {
                limit_truncated = true;
                continue;
            }

            let (title, body_text) =
                extract_searchable_entry_fields_in_graph(entry, &graph_for_scan);
            let raw_display_title = if !title.trim().is_empty() {
                title
            } else {
                entry.slug.clone()
            };
            let display_title = truncate_encoded_bytes(&raw_display_title, MAX_SEO_TITLE_BYTES).0;
            let excerpt = extract_entry_excerpt(&graph_for_scan, entry)
                .map(|raw| truncate_encoded_bytes(&raw, MAX_SEO_EXCERPT_BYTES).0);
            let (body_preview, preview_truncated) =
                truncate_encoded_bytes(&body_text, MAX_SEO_BODY_PREVIEW_BYTES);
            let current_title = inspection
                .current_title
                .as_deref()
                .map(|s| truncate_encoded_bytes(s, MAX_SEO_TITLE_BYTES).0);
            let current_description = inspection
                .current_description
                .as_deref()
                .map(|s| truncate_encoded_bytes(s, MAX_SEO_DESC_BYTES).0);

            let locale = graph_for_scan
                .config
                .site(&entry.site)
                .map(|s| s.locale.as_str())
                .unwrap_or("en");
            let bp_key = graph_for_scan
                .resolve_collection_blueprint(&entry.blueprint, &entry.collection)
                .map(|bp| bp.key())
                .unwrap_or_else(|| entry.blueprint.clone());

            let mut missing_fields: Vec<&str> = Vec::new();
            if inspection.missing_title {
                missing_fields.push("seo_title");
            }
            if inspection.missing_description {
                missing_fields.push("seo_description");
            }

            matched.push(json!({
                "id": entry.id,
                "collection": entry.collection,
                "site": entry.site,
                "locale": locale,
                "slug": entry.slug,
                "status": entry_status_str(entry.status),
                "etag": entry.content_hash,
                "blueprint": bp_key,
                "schema_resource": format!("stoke://blueprints/{bp_key}/schema.json"),
                "title": display_title,
                "excerpt": excerpt,
                "body_preview": body_preview,
                "body_preview_truncated": preview_truncated,
                "seo_fields": inspection.schema_target_json(),
                "current_seo_title": current_title,
                "current_seo_description": current_description,
                "has_seo_image": inspection.has_image,
                "missing_fields": missing_fields,
            }));
        }

        (matched, total_matching, limit_truncated)
    })
    .await
    .map_err(|err| {
        ErrorData::internal_error(format!("SEO metadata scan task panicked: {err}"), None)
    })?;

    let mut envelope = Map::new();
    envelope.insert("brand".to_owned(), json!(brand_label));
    envelope.insert("overwrite".to_owned(), json!(overwrite));
    envelope.insert("limit".to_owned(), json!(limit));
    envelope.insert("total_matching".to_owned(), json!(total_matching));
    if let Some(ref col) = collection_arg {
        envelope.insert("collection".to_owned(), json!(col));
    }
    if let Some(ref site) = site_arg {
        envelope.insert("site".to_owned(), json!(site));
    }
    if let Some(ref eid) = entry_id_arg {
        envelope.insert("entry_id".to_owned(), json!(eid));
    }

    let data_json = pack_bounded_items_json(envelope, "entries", matched, limit_truncated)?;

    let text = format!(
        "{workspace_header}\n\n\
         Task: Author accurate, search-friendly SEO metadata for the entries listed below, \
         grounded strictly in each entry's content and locale.\n\n\
         {PROMPT_INJECTION_GUARD}\n\n\
         Constraints & Workflow:\n\
         1. Keep SEO title `<= 60` characters (clear, natural, matching the entry's `locale` and `{brand_label}` voice without clickbait) and meta description `<= 160` characters.\n\
         2. Respect each entry's exact Blueprint SEO field layout reported in `seo_fields` (top-level handles such as `seo_title`/`seo_description` or a nested `seo` group object `{{\"title\": ..., \"description\": ...}}`). Inspect `schema_resource` if `schema_has_seo_fields` is false before mutating.\n\
         3. Fetch each entry's full current `data` and `body_markdown` via `get_entry` before saving so existing fields are preserved verbatim.\n\
         4. Call `upsert_entry` with `id`, `collection`, `site`, `slug`, `expected_etag` (from `etag`), the entry's existing `status` (preserve `status` — do not publish drafts or unpublish live entries), and updated `data`.\n\
         5. Finish with `validate_project` to confirm zero validation regressions.\n\n\
         <workspace_data>\n\
         {data_json}\n\
         </workspace_data>"
    );

    Ok(GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
        .with_description(format!(
            "Fill missing SEO titles (<= 60 chars) and meta descriptions (<= 160 chars) for up to {limit} entries."
        )))
}

pub(super) struct EntrySeoInspection {
    pub schema_has_seo_fields: bool,
    pub has_any_seo_layout: bool,
    pub title_target: SeoFieldLocation,
    pub description_target: SeoFieldLocation,
    pub image_target: Option<SeoFieldLocation>,
    pub current_title: Option<String>,
    pub current_description: Option<String>,
    pub has_image: bool,
    pub missing_title: bool,
    pub missing_description: bool,
}

impl EntrySeoInspection {
    pub(super) fn schema_target_json(&self) -> Value {
        let storage = if !self.schema_has_seo_fields && !self.has_any_seo_layout {
            "unconfigured"
        } else {
            match (&self.title_target, &self.description_target) {
                (
                    SeoFieldLocation::NestedGroup { .. },
                    SeoFieldLocation::NestedGroup { .. },
                ) => "nested_group",
                (SeoFieldLocation::TopLevel(_), SeoFieldLocation::TopLevel(_)) => "top_level",
                _ => "mixed",
            }
        };
        json!({
            "storage": storage,
            "schema_has_seo_fields": self.schema_has_seo_fields,
            "title_field": self.title_target.display_path(),
            "description_field": self.description_target.display_path(),
            "image_field": self.image_target.as_ref().map(SeoFieldLocation::display_path),
        })
    }
}

pub(super) fn inspect_entry_seo(
    graph: &ContentGraph,
    entry: &Entry,
    bp_cache: &mut BlueprintFieldCache,
) -> EntrySeoInspection {
    let resolved_fields =
        resolve_blueprint_fields_cached(graph, &entry.blueprint, &entry.collection, bp_cache);
    let schema = resolve_entry_seo_schema(
        resolved_fields.as_deref().map(Vec::as_slice),
        &graph.fieldsets,
        &entry.data,
        true,
    );

    let schema_has_seo_fields = schema.schema_has_seo_fields();
    let title_localizable = schema.title.as_ref().is_none_or(|s| s.localizable);
    let desc_localizable = schema.description.as_ref().is_none_or(|s| s.localizable);
    let image_localizable = schema.image.as_ref().is_some_and(|s| s.localizable);

    let detected_title = schema.title.map(|s| s.location);
    let detected_desc = schema.description.map(|s| s.location);
    let image_target = schema.image.map(|s| s.location);

    let has_seo_group_layout = schema.has_seo_group_in_blueprint
        || matches!(detected_title, Some(SeoFieldLocation::NestedGroup { .. }))
        || matches!(detected_desc, Some(SeoFieldLocation::NestedGroup { .. }))
        || matches!(image_target, Some(SeoFieldLocation::NestedGroup { .. }))
        || matches!(entry.data.get("seo"), Some(FieldValue::Map(_)));

    let has_any_seo_layout = detected_title.is_some()
        || detected_desc.is_some()
        || image_target.is_some()
        || has_seo_group_layout;

    let title_target = detected_title.unwrap_or_else(|| {
        if has_seo_group_layout {
            SeoFieldLocation::NestedGroup {
                group: "seo".to_owned(),
                subfield: "title".to_owned(),
            }
        } else {
            SeoFieldLocation::TopLevel("seo_title".to_owned())
        }
    });
    let description_target = detected_desc.unwrap_or_else(|| {
        if has_seo_group_layout {
            SeoFieldLocation::NestedGroup {
                group: "seo".to_owned(),
                subfield: "description".to_owned(),
            }
        } else {
            SeoFieldLocation::TopLevel("seo_description".to_owned())
        }
    });

    // For `localizable: true` SEO title/description fields, inspect `entry.data` directly
    // (without `origin_id` inheritance) so missing localized SEO is never masked by its origin.
    let inherit_title = !title_localizable;
    let inherit_desc = !desc_localizable;
    let inherit_image = !image_localizable;

    let current_title = read_seo_string_from_location(graph, entry, &title_target, inherit_title)
        .or_else(|| {
            read_seo_string_any(
                graph,
                entry,
                TOP_SEO_TITLE_KEYS,
                GROUP_SEO_TITLE_KEYS,
                inherit_title,
            )
        });
    let current_description =
        read_seo_string_from_location(graph, entry, &description_target, inherit_desc).or_else(
            || {
                read_seo_string_any(
                    graph,
                    entry,
                    TOP_SEO_DESC_KEYS,
                    GROUP_SEO_DESC_KEYS,
                    inherit_desc,
                )
            },
        );

    let has_image = image_target
        .as_ref()
        .is_some_and(|loc| has_non_empty_field_at_location(graph, entry, loc, inherit_image))
        || has_seo_image_any(graph, entry, inherit_image);

    let missing_title = current_title.is_none();
    let missing_description = current_description.is_none();

    EntrySeoInspection {
        schema_has_seo_fields,
        has_any_seo_layout,
        title_target,
        description_target,
        image_target,
        current_title,
        current_description,
        has_image,
        missing_title,
        missing_description,
    }
}

fn read_entry_field_value(
    graph: &ContentGraph,
    entry: &Entry,
    key: &str,
    inherit_from_origin: bool,
) -> FieldValue {
    if inherit_from_origin {
        graph.resolve_entry_field(entry, key)
    } else {
        entry.data.get(key).cloned().unwrap_or(FieldValue::Null)
    }
}

fn read_seo_string_from_location(
    graph: &ContentGraph,
    entry: &Entry,
    loc: &SeoFieldLocation,
    inherit_from_origin: bool,
) -> Option<String> {
    match loc {
        SeoFieldLocation::TopLevel(key) => {
            if let FieldValue::String(s) =
                read_entry_field_value(graph, entry, key, inherit_from_origin)
            {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
            None
        }
        SeoFieldLocation::NestedGroup { group, subfield } => {
            if let FieldValue::Map(map) =
                read_entry_field_value(graph, entry, group, inherit_from_origin)
                && let Some(FieldValue::String(s)) = map.get(subfield)
            {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
            None
        }
    }
}

fn read_seo_string_any(
    graph: &ContentGraph,
    entry: &Entry,
    top_keys: &[&str],
    group_keys: &[&str],
    inherit_from_origin: bool,
) -> Option<String> {
    for &key in top_keys {
        if let FieldValue::String(s) =
            read_entry_field_value(graph, entry, key, inherit_from_origin)
        {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    if let FieldValue::Map(seo_map) =
        read_entry_field_value(graph, entry, "seo", inherit_from_origin)
    {
        for &key in group_keys {
            if let Some(FieldValue::String(s)) = seo_map.get(key) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_owned());
                }
            }
        }
    }
    None
}

fn field_value_has_asset(val: &FieldValue) -> bool {
    match val {
        FieldValue::String(s) => !s.trim().is_empty(),
        FieldValue::List(items) => items.iter().any(field_value_has_asset),
        _ => false,
    }
}

fn has_non_empty_field_at_location(
    graph: &ContentGraph,
    entry: &Entry,
    loc: &SeoFieldLocation,
    inherit_from_origin: bool,
) -> bool {
    match loc {
        SeoFieldLocation::TopLevel(key) => {
            field_value_has_asset(&read_entry_field_value(graph, entry, key, inherit_from_origin))
        }
        SeoFieldLocation::NestedGroup { group, subfield } => {
            if let FieldValue::Map(map) =
                read_entry_field_value(graph, entry, group, inherit_from_origin)
                && let Some(val) = map.get(subfield)
            {
                field_value_has_asset(val)
            } else {
                false
            }
        }
    }
}

fn has_seo_image_any(graph: &ContentGraph, entry: &Entry, inherit_from_origin: bool) -> bool {
    for &key in TOP_SEO_IMAGE_KEYS {
        if field_value_has_asset(&read_entry_field_value(
            graph,
            entry,
            key,
            inherit_from_origin,
        )) {
            return true;
        }
    }
    if let FieldValue::Map(seo_map) =
        read_entry_field_value(graph, entry, "seo", inherit_from_origin)
    {
        for &key in GROUP_SEO_IMAGE_KEYS {
            if let Some(val) = seo_map.get(key)
                && field_value_has_asset(val)
            {
                return true;
            }
        }
    }
    false
}

fn extract_entry_excerpt(graph: &ContentGraph, entry: &Entry) -> Option<String> {
    for key in ["excerpt", "summary", "lead", "subtitle"] {
        let plain = graph.resolve_entry_field(entry, key).as_plain_text();
        let trimmed = plain.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    None
}
