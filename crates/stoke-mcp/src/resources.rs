//! MCP `stoke://` Resource catalog, template declarations, and safe read handlers (`T3.5`, `T10.1`, `T11.9`).
//!
//! Serves all 10 canonical Stoke MCP resources with `mcp:read` enforcement and `SafePath`
//! sandboxing:
//!
//! 1. `stoke://site/map` (`application/json`)
//! 2. `stoke://blueprints/{namespace}/{handle}` (`application/yaml`)
//! 3. `stoke://blueprints/{namespace}/{handle}/schema.json` (`application/schema+json`)
//! 4. `stoke://content/{collection}/{slug}` (`text/markdown` or `application/yaml`)
//! 5. `stoke://templates/{path}` (`text/html`)
//! 6. `stoke://validation/report` (`application/json`)
//! 7. `stoke://assets/missing-alt` (`application/json`)
//! 8. `stoke://assets/{path}/meta` (`application/yaml`)
//! 9. `stoke://forms/{handle}` (`application/yaml`)
//! 10. `stoke://forms/{handle}/schema.json` (`application/schema+json`)

use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{ReadResourceResult, Resource, ResourceContents, ResourceTemplate};
use serde_json::{Value, json};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::fs::SafePath;
use stoke_core::schema::{FieldValue, compile_blueprint_to_json_schema};
use stoke_core::store::ContentGraph;
use stoke_media::{
    AssetMeta, MediaError, asset_meta_etag, find_all_asset_backlinks, normalize_asset_rel_path,
    serialize_sidecar_yaml,
};
use stoke_templates::validate_template_name;

use crate::server::StokeMcpServer;
use crate::tools::introspection::build_site_map_json;
use crate::tools::verification::{ValidateProjectScope, build_validation_report_json};
use crate::tools::{
    build_graph_schema_hints, posix_path, resolve_blueprint_for_schema, resolve_site_handle,
};

/// Maximum bytes read from disk for a single MCP resource (4 MiB).
const MAX_RESOURCE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of missing-alt raster assets returned in `stoke://assets/missing-alt`.
const MAX_MISSING_ALT_ITEMS: usize = 200;

/// Static `stoke://` resources advertised by `resources/list`.
#[must_use]
pub fn static_resources() -> Vec<Resource> {
    vec![
        Resource::new("stoke://site/map", "site-map")
            .with_title("Site Topology Map")
            .with_description(
                "Live JSON snapshot of configured sites, collections, taxonomies, globals, navigations, templates, blocks, and fieldsets.",
            )
            .with_mime_type("application/json"),
        Resource::new("stoke://validation/report", "validation-report")
            .with_title("Project Validation Report")
            .with_description(
                "Latest cached Stoke CMS project validation report across blueprints, content, references, templates, and links.",
            )
            .with_mime_type("application/json"),
        Resource::new("stoke://assets/missing-alt", "assets-missing-alt")
            .with_title("Assets Missing Alt Text")
            .with_description(
                "Raster image assets missing sidecar alt text (up to 200), with dimensions and content backlinks.",
            )
            .with_mime_type("application/json"),
    ]
}

/// Templated `stoke://` resources advertised by `resources/templates/list`.
#[must_use]
pub fn resource_templates() -> Vec<ResourceTemplate> {
    vec![
        ResourceTemplate::new("stoke://blueprints/{namespace}/{handle}", "blueprint-yaml")
            .with_title("Blueprint YAML Definition")
            .with_description("Raw canonical Blueprint, Fieldset, or Global Block YAML source.")
            .with_mime_type("application/yaml"),
        ResourceTemplate::new(
            "stoke://blueprints/{namespace}/{handle}/schema.json",
            "blueprint-json-schema",
        )
        .with_title("Blueprint JSON Schema")
        .with_description("Compiled JSON Schema Draft 2020-12 for a Blueprint, Block, or Fieldset.")
        .with_mime_type("application/schema+json"),
        ResourceTemplate::new("stoke://content/{collection}/{slug}", "content-entry")
            .with_title("Collection Content Entry")
            .with_description(
                "Raw flat-file entry source (YAML frontmatter + Markdown body). Supports optional ?site=<handle>.",
            )
            .with_mime_type("text/markdown"),
        ResourceTemplate::new("stoke://templates/{path}", "minijinja-template")
            .with_title("MiniJinja Template Source")
            .with_description("MiniJinja template source file under templates/.")
            .with_mime_type("text/html"),
        ResourceTemplate::new("stoke://assets/{path}/meta", "asset-meta")
            .with_title("Asset Sidecar Metadata")
            .with_description(
                "Canonical YAML 1.2 sidecar metadata (.meta/*.yaml) for an asset on the active media disk.",
            )
            .with_mime_type("application/yaml"),
        ResourceTemplate::new("stoke://forms/{handle}", "form-config")
            .with_title("Form Configuration YAML")
            .with_description(
                "Canonical YAML 1.2 flat-file form definition (content/forms/{handle}.yaml).",
            )
            .with_mime_type("application/yaml"),
        ResourceTemplate::new("stoke://forms/{handle}/schema.json", "form-json-schema")
            .with_title("Form Submission JSON Schema")
            .with_description(
                "Compiled Draft 2020-12 JSON Schema for a form's validated submission payload.",
            )
            .with_mime_type("application/schema+json"),
    ]
}

/// Resolves and reads any canonical `stoke://` resource URI.
pub async fn read_resource(
    server: &StokeMcpServer,
    uri: &str,
) -> Result<ReadResourceResult, ErrorData> {
    let trimmed = uri.trim();
    if trimmed == "stoke://site/map" {
        let store = Arc::clone(server.content_store());
        let templates = Arc::clone(server.templates());
        let payload = tokio::task::spawn_blocking(move || {
            build_site_map_json(&store, &templates, true)
        })
        .await
        .map_err(|err| ErrorData::internal_error(format!("Site map task panicked: {err}"), None))?;
        let text = serde_json::to_string(&payload)
            .map_err(|err| ErrorData::internal_error(format!("JSON serialization failed: {err}"), None))?;
        return Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, trimmed).with_mime_type("application/json"),
        ]));
    }

    if trimmed == "stoke://validation/report" {
        let payload = read_or_compute_validation_report(server).await?;
        let text = serde_json::to_string(&payload)
            .map_err(|err| ErrorData::internal_error(format!("JSON serialization failed: {err}"), None))?;
        return Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, trimmed).with_mime_type("application/json"),
        ]));
    }

    if trimmed == "stoke://assets/missing-alt" {
        return read_assets_missing_alt_resource(server, trimmed).await;
    }

    if let Some(asset_rest) = trimmed.strip_prefix("stoke://assets/") {
        if let Some(raw_path) = asset_rest.strip_suffix("/meta") {
            return read_asset_meta_resource(server, trimmed, raw_path).await;
        }
        return Err(ErrorData::resource_not_found(
            format!("Unknown Stoke resource URI '{trimmed}'."),
            None,
        ));
    }

    if let Some(form_rest) = trimmed.strip_prefix("stoke://forms/") {
        if let Some(handle) = form_rest.strip_suffix("/schema.json") {
            return read_form_json_schema_resource(server, trimmed, handle);
        }
        return read_form_yaml_resource(server, trimmed, form_rest).await;
    }

    if let Some(bp_rest) = trimmed.strip_prefix("stoke://blueprints/") {
        if let Some(schema_key) = bp_rest.strip_suffix("/schema.json") {
            return read_blueprint_json_schema_resource(server, trimmed, schema_key);
        }
        return read_blueprint_yaml_resource(server, trimmed, bp_rest).await;
    }

    if let Some(content_rest) = trimmed.strip_prefix("stoke://content/") {
        return read_content_entry_resource(server, trimmed, content_rest).await;
    }

    if let Some(tpl_path) = trimmed.strip_prefix("stoke://templates/") {
        return read_template_resource(server, trimmed, tpl_path).await;
    }

    Err(ErrorData::resource_not_found(
        format!("Unknown Stoke resource URI '{trimmed}'."),
        None,
    ))
}

async fn read_or_compute_validation_report(
    server: &StokeMcpServer,
) -> Result<serde_json::Value, ErrorData> {
    let graph_gen = server.content_store().load().generation;
    let tpl_epoch = server.template_epoch();

    if let Some(cached) = server.cached_validation_report(graph_gen, tpl_epoch) {
        return Ok(cached);
    }

    let store = Arc::clone(server.content_store());
    let templates = Arc::clone(server.templates());
    let report = tokio::task::spawn_blocking(move || {
        build_validation_report_json(&store, &templates, ValidateProjectScope::All)
    })
    .await
    .map_err(|err| {
        ErrorData::internal_error(format!("Validation report task panicked: {err}"), None)
    })?;

    server.store_validation_report_cache(graph_gen, tpl_epoch, report.clone());
    Ok(report)
}

fn read_form_json_schema_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    raw_handle: &str,
) -> Result<ReadResourceResult, ErrorData> {
    reject_unsafe_uri_path(raw_handle, full_uri)?;
    let handle = raw_handle.trim().trim_matches('/');
    let graph = server.content_store().load();
    let form = graph.forms.get(handle).ok_or_else(|| {
        ErrorData::resource_not_found(format!("Form '{handle}' not found."), None)
    })?;
    let bp_key = form.resolved_blueprint_key();
    let blueprint = graph.blueprints.get(&bp_key).ok_or_else(|| {
        ErrorData::resource_not_found(
            format!("Blueprint '{bp_key}' for form '{handle}' not found."),
            None,
        )
    })?;
    let hints = build_graph_schema_hints(&graph);
    let schema = compile_blueprint_to_json_schema(
        blueprint,
        &graph.fieldsets,
        &graph.blocks,
        &hints,
    )
    .map_err(|err| {
        ErrorData::internal_error(
            format!("Failed to compile Form JSON Schema for '{handle}': {err}"),
            None,
        )
    })?;
    let text = serde_json::to_string(&schema)
        .map_err(|err| ErrorData::internal_error(format!("JSON serialization failed: {err}"), None))?;

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(text, full_uri).with_mime_type("application/schema+json"),
    ]))
}

async fn read_form_yaml_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    raw_handle: &str,
) -> Result<ReadResourceResult, ErrorData> {
    reject_unsafe_uri_path(raw_handle, full_uri)?;
    let handle = raw_handle.trim().trim_matches('/');
    if handle.is_empty() || handle.contains('/') {
        return Err(ErrorData::invalid_params(
            format!("Invalid form resource URI '{full_uri}': expected 'stoke://forms/{{handle}}'."),
            None,
        ));
    }
    let graph = server.content_store().load();
    let form = graph.forms.get(handle).ok_or_else(|| {
        ErrorData::resource_not_found(format!("Form '{handle}' not found."), None)
    })?;
    let fallback_yaml = form.to_yaml_string().ok();
    let disk_rel = format!("content/forms/{handle}.yaml");
    let yaml_text = match read_capped_safe_utf8(server.content_store().root(), &disk_rel).await {
        Ok(Some(raw)) => raw,
        Ok(None) => fallback_yaml.ok_or_else(|| {
            ErrorData::resource_not_found(format!("Form config file '{disk_rel}' not found."), None)
        })?,
        Err(err) => return Err(err),
    };

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(yaml_text, full_uri).with_mime_type("application/yaml"),
    ]))
}

fn read_blueprint_json_schema_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    raw_key: &str,
) -> Result<ReadResourceResult, ErrorData> {
    reject_unsafe_uri_path(raw_key, full_uri)?;
    let graph = server.content_store().load();
    let (_, blueprint) = resolve_blueprint_for_schema(&graph, raw_key).map_err(|err| {
        ErrorData::resource_not_found(err.body().message.clone(), None)
    })?;
    let hints = build_graph_schema_hints(&graph);
    let schema = compile_blueprint_to_json_schema(
        &blueprint,
        &graph.fieldsets,
        &graph.blocks,
        &hints,
    )
    .map_err(|err| {
        ErrorData::internal_error(
            format!("Failed to compile Blueprint JSON Schema for '{raw_key}': {err}"),
            None,
        )
    })?;

    let text = serde_json::to_string(&schema)
        .map_err(|err| ErrorData::internal_error(format!("JSON serialization failed: {err}"), None))?;

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(text, full_uri).with_mime_type("application/schema+json"),
    ]))
}

async fn read_blueprint_yaml_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    raw_key: &str,
) -> Result<ReadResourceResult, ErrorData> {
    reject_unsafe_uri_path(raw_key, full_uri)?;
    let key = raw_key.trim().trim_matches('/');
    let graph = server.content_store().load();

    // Determine disk relative path + in-memory fallback serialization.
    let (disk_rel, fallback_yaml): (String, Option<String>) = if let Some(handle) =
        key.strip_prefix("blocks/")
    {
        let blk = graph.blocks.get(handle).ok_or_else(|| {
            ErrorData::resource_not_found(format!("Block schema '{key}' not found."), None)
        })?;
        let yaml = serde_saphyr::to_string_with_options(blk.as_ref(), frontmatter_serializer_options())
            .ok();
        (format!("blocks/{handle}.yaml"), yaml)
    } else if let Some(handle) = key.strip_prefix("fieldsets/") {
        let fs = graph.fieldsets.get(handle).ok_or_else(|| {
            ErrorData::resource_not_found(format!("Fieldset '{key}' not found."), None)
        })?;
        let yaml = serde_saphyr::to_string_with_options(fs.as_ref(), frontmatter_serializer_options())
            .ok();
        (format!("fieldsets/{handle}.yaml"), yaml)
    } else {
        let bp = graph.blueprints.get(key).ok_or_else(|| {
            ErrorData::resource_not_found(format!("Blueprint '{key}' not found."), None)
        })?;
        let yaml = serde_saphyr::to_string_with_options(bp.as_ref(), frontmatter_serializer_options())
            .ok();
        (format!("blueprints/{key}.yaml"), yaml)
    };

    let yaml_text = match read_capped_safe_utf8(server.content_store().root(), &disk_rel).await {
        Ok(Some(raw)) => raw,
        Ok(None) => fallback_yaml.ok_or_else(|| {
            ErrorData::resource_not_found(format!("Blueprint file '{disk_rel}' not found."), None)
        })?,
        Err(err) => return Err(err),
    };

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(yaml_text, full_uri).with_mime_type("application/yaml"),
    ]))
}

async fn read_content_entry_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    rest: &str,
) -> Result<ReadResourceResult, ErrorData> {
    let (path_part, query_part) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    reject_unsafe_uri_path(path_part, full_uri)?;

    let parts: Vec<&str> = path_part.split('/').collect();
    if parts.len() != 2 || parts[0].is_empty() || parts[1].is_empty() {
        return Err(ErrorData::invalid_params(
            format!(
                "Invalid content resource URI '{full_uri}': expected 'stoke://content/{{collection}}/{{slug}}'."
            ),
            None,
        ));
    }
    let collection = parts[0];
    let slug = parts[1];

    let requested_site = query_part.and_then(|q| {
        q.split('&')
            .filter_map(|pair| pair.split_once('='))
            .find_map(|(k, v)| (k == "site" && !v.is_empty()).then_some(v))
    });

    let graph = server.content_store().load();
    let site = resolve_site_handle(&graph, requested_site)
        .map_err(|err| ErrorData::resource_not_found(err.body().message.clone(), None))?;

    let entry = graph
        .entry_by_slug(collection, &site, slug)
        .ok_or_else(|| {
            ErrorData::resource_not_found(
                format!("Entry '{collection}/{slug}' (site '{site}') not found."),
                None,
            )
        })?;

    let rel_path = posix_path(&entry.source_path);
    let raw = read_capped_safe_utf8(server.content_store().root(), &rel_path)
        .await?
        .ok_or_else(|| {
            ErrorData::resource_not_found(
                format!("Entry source file '{rel_path}' could not be read."),
                None,
            )
        })?;

    let mime = if rel_path.ends_with(".yaml") || rel_path.ends_with(".yml") {
        "application/yaml"
    } else {
        "text/markdown"
    };

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(raw, full_uri).with_mime_type(mime),
    ]))
}

async fn read_template_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    rel_path: &str,
) -> Result<ReadResourceResult, ErrorData> {
    if let Err(reason) = validate_template_name(rel_path) {
        return Err(ErrorData::invalid_params(
            format!("Unsafe template resource URI '{full_uri}': {reason}"),
            None,
        ));
    }

    let raw = read_capped_safe_utf8(server.templates().templates_root(), rel_path)
        .await?
        .ok_or_else(|| {
            ErrorData::resource_not_found(
                format!("Template 'templates/{rel_path}' not found."),
                None,
            )
        })?;

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(raw, full_uri).with_mime_type("text/html"),
    ]))
}

pub(crate) fn is_raster_image_mime(mime: &str) -> bool {
    matches!(
        mime.trim().to_ascii_lowercase().as_str(),
        "image/jpeg" | "image/png" | "image/webp" | "image/gif" | "image/avif"
    )
}

pub(crate) fn resolve_raster_mime(path: &str, meta: Option<&AssetMeta>) -> Option<String> {
    if let Some(m) = meta {
        return is_raster_image_mime(&m.mime).then(|| m.mime.clone());
    }
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())?
        .to_ascii_lowercase();
    let inferred = match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        _ => return None,
    };
    Some(inferred.to_owned())
}

const MAX_BACKLINK_TITLE_CHARS: usize = 160;

fn clamp_backlink_title(raw: &str) -> String {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    let mut out = String::new();
    for _ in 0..MAX_BACKLINK_TITLE_CHARS {
        match chars.next() {
            Some(ch) => out.push(ch),
            None => return out,
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

pub(crate) fn format_asset_backlink_refs_json(
    graph: &ContentGraph,
    ref_ids: &[String],
) -> Vec<Value> {
    ref_ids
        .iter()
        .map(|ref_id| {
            if let Some(entry) = graph.entries_by_id.get(ref_id) {
                let title = match graph.resolve_entry_field(entry, "title") {
                    FieldValue::String(s) if !s.trim().is_empty() => s,
                    _ => entry.slug.clone(),
                };
                json!({
                    "kind": "entry",
                    "id": entry.id,
                    "collection": entry.collection,
                    "title": clamp_backlink_title(&title),
                })
            } else if let Some(term) = graph.terms_by_id.get(ref_id) {
                let title = if !term.title.trim().is_empty() {
                    term.title.clone()
                } else {
                    term.slug.clone()
                };
                json!({
                    "kind": "term",
                    "id": term.id,
                    "taxonomy": term.taxonomy,
                    "title": clamp_backlink_title(&title),
                })
            } else if let Some(rest) = ref_id.strip_prefix("global:") {
                let title = rest
                    .split_once(':')
                    .and_then(|(site, handle)| {
                        graph
                            .globals
                            .get(&(site.to_owned(), handle.to_owned()))
                            .and_then(|g| g.title.clone())
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| Some(handle.to_owned()))
                    })
                    .unwrap_or_else(|| rest.to_owned());
                json!({
                    "kind": "global",
                    "id": ref_id,
                    "title": clamp_backlink_title(&title),
                })
            } else {
                json!({
                    "kind": "unknown",
                    "id": ref_id,
                    "title": clamp_backlink_title(ref_id),
                })
            }
        })
        .collect()
}

async fn read_assets_missing_alt_resource(
    server: &StokeMcpServer,
    full_uri: &str,
) -> Result<ReadResourceResult, ErrorData> {
    let mut all_assets = server
        .media_service()
        .list_folder("", true)
        .await
        .map_err(|err| {
            tracing::warn!(
                target: "stoke::mcp::resources",
                error = %err,
                "failed to list media assets for stoke://assets/missing-alt"
            );
            ErrorData::internal_error("Failed to list media assets.", None)
        })?;
    all_assets.sort_by(|a, b| a.path.cmp(&b.path));

    struct MissingAltItem {
        path: String,
        mime_type: String,
        width: Option<u32>,
        height: Option<u32>,
        etag: Option<String>,
    }

    let missing: Vec<MissingAltItem> = all_assets
        .into_iter()
        .filter_map(|item| {
            let has_alt = item
                .meta
                .as_ref()
                .and_then(|m| m.alt.as_deref())
                .is_some_and(|a| !a.trim().is_empty());
            if has_alt {
                return None;
            }
            let mime_type = resolve_raster_mime(&item.path, item.meta.as_ref())?;
            let (width, height) = item
                .meta
                .as_ref()
                .map_or((None, None), |m| (m.width, m.height));
            let etag = item.meta.as_ref().and_then(asset_meta_etag);
            Some(MissingAltItem {
                path: item.path,
                mime_type,
                width,
                height,
                etag,
            })
        })
        .collect();

    let total_missing = missing.len();
    let truncated = total_missing > MAX_MISSING_ALT_ITEMS;
    let capped: Vec<MissingAltItem> = missing.into_iter().take(MAX_MISSING_ALT_ITEMS).collect();

    let graph = server.content_store().load();
    let disk_name = server.media_service().disk_name().to_owned();

    let items = tokio::task::spawn_blocking(move || {
        let all_backlinks = (!capped.is_empty())
            .then(|| find_all_asset_backlinks(&graph, &disk_name));
        capped
            .into_iter()
            .map(|entry| {
                let (folder, filename) = match entry.path.rsplit_once('/') {
                    Some((dir, file)) => (dir.to_owned(), file.to_owned()),
                    None => (String::new(), entry.path.clone()),
                };
                let backlinks = all_backlinks
                    .as_ref()
                    .and_then(|map| map.get(&entry.path))
                    .map(|refs| format_asset_backlink_refs_json(&graph, refs))
                    .unwrap_or_default();

                json!({
                    "path": entry.path,
                    "filename": filename,
                    "folder": folder,
                    "mime_type": entry.mime_type,
                    "width": entry.width,
                    "height": entry.height,
                    "etag": entry.etag,
                    "backlinks": backlinks,
                })
            })
            .collect::<Vec<Value>>()
    })
    .await
    .map_err(|err| {
        ErrorData::internal_error(format!("Missing-alt scan task panicked: {err}"), None)
    })?;

    let payload = json!({
        "total_missing": total_missing,
        "truncated": truncated,
        "items": items,
    });
    let text = serde_json::to_string(&payload).map_err(|err| {
        ErrorData::internal_error(format!("JSON serialization failed: {err}"), None)
    })?;

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(text, full_uri).with_mime_type("application/json"),
    ]))
}

async fn read_asset_meta_resource(
    server: &StokeMcpServer,
    full_uri: &str,
    raw_path: &str,
) -> Result<ReadResourceResult, ErrorData> {
    let norm_path = normalize_asset_rel_path(raw_path).map_err(|err| {
        tracing::warn!(
            target: "stoke::mcp::resources",
            uri = %full_uri,
            error = %err,
            "blocked unsafe asset resource URI"
        );
        ErrorData::invalid_params(
            "Unsafe asset resource path: must be a clean relative path without traversal or reserved '.meta' segments.",
            None,
        )
    })?;

    let exists = server
        .media_service()
        .disk()
        .exists(&norm_path)
        .await
        .map_err(|err| match err {
            MediaError::InvalidPath(msg) => {
                tracing::warn!(
                    target: "stoke::mcp::resources",
                    uri = %full_uri,
                    path = %norm_path,
                    error = %msg,
                    "blocked unsafe asset resource path during exists check"
                );
                ErrorData::invalid_params("Unsafe asset resource path.", None)
            }
            other => {
                tracing::warn!(
                    target: "stoke::mcp::resources",
                    path = %norm_path,
                    error = %other,
                    "failed to inspect asset existence for resource read"
                );
                ErrorData::internal_error("Failed to inspect asset metadata.", None)
            }
        })?;
    if !exists {
        return Err(ErrorData::resource_not_found(
            format!("Asset '{norm_path}' not found."),
            None,
        ));
    }

    let meta = server
        .media_service()
        .get_meta(&norm_path)
        .await
        .map_err(|err| match err {
            MediaError::InvalidPath(msg) => {
                tracing::warn!(
                    target: "stoke::mcp::resources",
                    uri = %full_uri,
                    path = %norm_path,
                    error = %msg,
                    "blocked unsafe asset resource path during get_meta"
                );
                ErrorData::invalid_params("Unsafe asset resource path.", None)
            }
            other => {
                tracing::warn!(
                    target: "stoke::mcp::resources",
                    path = %norm_path,
                    error = %other,
                    "failed to read asset metadata for resource"
                );
                ErrorData::internal_error("Failed to read asset metadata.", None)
            }
        })?
        .ok_or_else(|| {
            ErrorData::resource_not_found(
                format!("Metadata sidecar for asset '{norm_path}' not found."),
                None,
            )
        })?;

    let yaml = serialize_sidecar_yaml(&meta).map_err(|err| {
        tracing::warn!(
            target: "stoke::mcp::resources",
            path = %norm_path,
            error = %err,
            "failed to serialize asset metadata for resource"
        );
        ErrorData::internal_error("Failed to serialize asset metadata.", None)
    })?;

    Ok(ReadResourceResult::new(vec![
        ResourceContents::text(yaml, full_uri).with_mime_type("application/yaml"),
    ]))
}

fn reject_unsafe_uri_path(segment_path: &str, full_uri: &str) -> Result<(), ErrorData> {
    if segment_path.is_empty()
        || segment_path.starts_with('/')
        || segment_path.ends_with('/')
        || segment_path.contains('\\')
        || segment_path.contains("..")
        || segment_path.contains('\0')
        || segment_path.contains(':')
        || segment_path.chars().any(char::is_control)
        || segment_path.split('/').any(|s| s.is_empty() || s == "." || s.starts_with('.'))
    {
        return Err(ErrorData::invalid_params(
            format!("Unsafe resource URI path in '{full_uri}'."),
            None,
        ));
    }
    Ok(())
}

async fn read_capped_safe_utf8(root: &Path, rel_path: &str) -> Result<Option<String>, ErrorData> {
    let root_owned = root.to_path_buf();
    let rel_owned = rel_path.to_owned();
    tokio::task::spawn_blocking(move || read_capped_safe_utf8_sync(&root_owned, &rel_owned))
        .await
        .map_err(|err| {
            ErrorData::internal_error(format!("Resource read task panicked: {err}"), None)
        })?
}

fn read_capped_safe_utf8_sync(root: &Path, rel_path: &str) -> Result<Option<String>, ErrorData> {
    let safe = SafePath::resolve(root, rel_path).map_err(|err| {
        tracing::warn!(
            target: "stoke::mcp::resources",
            rel_path = %rel_path,
            error = %err,
            "blocked unsafe resource file path"
        );
        ErrorData::invalid_params("Unsafe resource path.", None)
    })?;
    let file = match File::open(safe.as_path()) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ErrorData::internal_error(
                format!("Failed to open resource '{rel_path}': {err}"),
                None,
            ));
        }
    };
    let meta = file.metadata().map_err(|err| {
        ErrorData::internal_error(format!("Failed to stat resource '{rel_path}': {err}"), None)
    })?;
    if !meta.is_file() {
        return Ok(None);
    }
    if meta.len() > MAX_RESOURCE_BYTES as u64 {
        return Err(ErrorData::invalid_params(
            format!("Resource '{rel_path}' exceeds maximum size of {MAX_RESOURCE_BYTES} bytes."),
            None,
        ));
    }

    let mut buf = Vec::with_capacity(usize::try_from(meta.len()).unwrap_or(0));
    file.take((MAX_RESOURCE_BYTES + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|err| {
            ErrorData::internal_error(format!("Failed to read resource '{rel_path}': {err}"), None)
        })?;
    if buf.len() > MAX_RESOURCE_BYTES {
        return Err(ErrorData::invalid_params(
            format!("Resource '{rel_path}' exceeds maximum size of {MAX_RESOURCE_BYTES} bytes."),
            None,
        ));
    }

    let text = String::from_utf8(buf).map_err(|err| {
        ErrorData::internal_error(
            format!("Resource '{rel_path}' is not valid UTF-8: {err}"),
            None,
        )
    })?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use crate::auth::{McpCallerContext, McpPolicy};
    use crate::server::StokeMcpServer;
    use crate::tools::test_support::build_rich_fixture;

    async fn read_resource_via_mcp(server: StokeMcpServer, uri: &str) -> Value {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        let server_task = tokio::spawn(async move {
            server
                .serve_transport(server_io)
                .await
                .expect("serve duplex transport");
        });

        let (client_read, mut client_write) = tokio::io::split(client_io);
        let mut reader = BufReader::new(client_read);

        let init = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": { "name": "stoke-resource-test", "version": "0.1.0" }
            }
        });
        client_write
            .write_all(format!("{init}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();

        client_write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        let req = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/read",
            "params": { "uri": uri }
        });
        client_write
            .write_all(format!("{req}\n").as_bytes())
            .await
            .unwrap();
        client_write.flush().await.unwrap();

        line.clear();
        reader.read_line(&mut line).await.unwrap();
        let resp: Value = serde_json::from_str(line.trim()).expect("valid jsonrpc");

        drop(client_write);
        drop(reader);
        server_task.await.unwrap();
        resp
    }

    #[tokio::test]
    async fn reads_all_six_canonical_stoke_resources_with_exact_mime_types() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // 1. stoke://site/map
        let map_resp = read_resource_via_mcp(fx.server.clone(), "stoke://site/map").await;
        let map_item = &map_resp["result"]["contents"][0];
        assert_eq!(map_item["mimeType"], "application/json");
        let map_json: Value = serde_json::from_str(map_item["text"].as_str().unwrap()).unwrap();
        assert_eq!(map_json["brand"], "Stoke Test Studio");

        // 2. stoke://blueprints/{namespace}/{handle}
        let bp_resp = read_resource_via_mcp(
            fx.server.clone(),
            "stoke://blueprints/collections/articles/article",
        )
        .await;
        let bp_item = &bp_resp["result"]["contents"][0];
        assert_eq!(bp_item["mimeType"], "application/yaml");
        assert!(bp_item["text"].as_str().unwrap().contains("handle: article"));

        // Also blocks and fieldsets via blueprints resource template.
        let blk_resp =
            read_resource_via_mcp(fx.server.clone(), "stoke://blueprints/blocks/callout").await;
        assert_eq!(blk_resp["result"]["contents"][0]["mimeType"], "application/yaml");
        assert!(
            blk_resp["result"]["contents"][0]["text"]
                .as_str()
                .unwrap()
                .contains("handle: callout")
        );

        // 3. stoke://blueprints/{namespace}/{handle}/schema.json
        let schema_resp = read_resource_via_mcp(
            fx.server.clone(),
            "stoke://blueprints/collections/articles/article/schema.json",
        )
        .await;
        let schema_item = &schema_resp["result"]["contents"][0];
        assert_eq!(schema_item["mimeType"], "application/schema+json");
        let schema_json: Value =
            serde_json::from_str(schema_item["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            schema_json["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );

        // 4. stoke://content/{collection}/{slug}
        let entry_resp = read_resource_via_mcp(
            fx.server.clone(),
            "stoke://content/articles/hello-stoke",
        )
        .await;
        let entry_item = &entry_resp["result"]["contents"][0];
        assert_eq!(entry_item["mimeType"], "text/markdown");
        assert!(
            entry_item["text"]
                .as_str()
                .unwrap()
                .contains("title: Hello Stoke")
        );

        // 5. stoke://templates/{path}
        let tpl_resp =
            read_resource_via_mcp(fx.server.clone(), "stoke://templates/articles/show.html").await;
        let tpl_item = &tpl_resp["result"]["contents"][0];
        assert_eq!(tpl_item["mimeType"], "text/html");
        assert!(
            tpl_item["text"]
                .as_str()
                .unwrap()
                .contains("{% extends \"layouts/base.html\" %}")
        );

        // 6. stoke://validation/report
        let val_resp =
            read_resource_via_mcp(fx.server.clone(), "stoke://validation/report").await;
        let val_item = &val_resp["result"]["contents"][0];
        assert_eq!(val_item["mimeType"], "application/json");
        let val_json: Value = serde_json::from_str(val_item["text"].as_str().unwrap()).unwrap();
        assert_eq!(val_json["valid"], true);
        assert_eq!(val_json["error_count"], 0);
    }

    #[tokio::test]
    async fn resources_enforce_traversal_guards_and_mcp_read_scope() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Path traversal on templates, blueprints, and content must return protocol error.
        for bad_uri in [
            "stoke://templates/../../etc/passwd",
            "stoke://blueprints/../../secret",
            "stoke://content/../pages/about",
            "stoke://unknown/resource",
        ] {
            let resp = read_resource_via_mcp(fx.server.clone(), bad_uri).await;
            assert!(
                resp.get("error").is_some(),
                "expected error for URI '{bad_uri}', got: {resp}"
            );
        }

        // Caller lacking `mcp:read` is blocked from reading resources.
        let zero_scope = McpCallerContext::unauthenticated_http();
        let locked_server = fx.server.clone().with_default_caller(zero_scope);
        let denied = read_resource_via_mcp(locked_server, "stoke://site/map").await;
        assert!(denied.get("error").is_some());
    }

    #[tokio::test]
    async fn asset_resources_list_missing_alt_and_read_sidecar_yaml_safely() {
        let fx = build_rich_fixture(McpPolicy::default()).await;

        // Valid 1x1 transparent PNG
        let png_bytes: Vec<u8> = vec![
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        // Upload two raster images without alt text and one PDF (non-raster, must be ignored).
        fx.server
            .media_service()
            .upload("gallery/no-alt.png", png_bytes.clone(), Some("image/png"))
            .await
            .expect("upload missing-alt png");
        fx.server
            .media_service()
            .upload("root-photo.png", png_bytes, Some("image/png"))
            .await
            .expect("upload root missing-alt png");
        fx.server
            .media_service()
            .upload(
                "docs/handbook.pdf",
                b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n%%EOF\n".to_vec(),
                Some("application/pdf"),
            )
            .await
            .expect("upload pdf");

        // Add an asset field to the `page` blueprint and reference `gallery/no-alt.png` from an entry
        // so `stoke://assets/missing-alt` proves backlink resolution end-to-end.
        let mut page_bp = (*fx
            .server
            .content_store()
            .load()
            .blueprints
            .get("collections/pages/page")
            .expect("page blueprint")
            .clone())
        .clone();
        page_bp
            .sections
            .get_mut("main")
            .expect("main section")
            .fields
            .push(stoke_core::schema::BlueprintFieldEntry::Inline(
                stoke_core::schema::FieldDefinition {
                    handle: "hero_image".to_owned(),
                    display: "Hero Image".to_owned(),
                    field_type: stoke_core::schema::FieldType::Asset,
                    instructions: None,
                    required: false,
                    localizable: false,
                    width: 100,
                    default: None,
                    validate: Vec::new(),
                    show_when: None,
                    hide_when: None,
                    config: indexmap::IndexMap::new(),
                },
            ));
        fx.server
            .content_store()
            .save_blueprint(page_bp, None)
            .await
            .expect("save updated page blueprint");
        let about = fx
            .server
            .content_store()
            .load()
            .entry("page_about")
            .expect("about entry")
            .clone();
        let mut next_data = about.data.clone();
        next_data.insert(
            "hero_image".to_owned(),
            stoke_core::schema::FieldValue::String("gallery/no-alt.png".to_owned()),
        );
        fx.server
            .content_store()
            .upsert_entry(stoke_core::store::UpsertEntryInput {
                id: Some(about.id.clone()),
                collection: about.collection.clone(),
                blueprint: Some(about.blueprint.clone()),
                site: Some(about.site.clone()),
                origin_id: about.origin_id.clone(),
                slug: about.slug.clone(),
                status: about.status,
                published_at: about.published_at,
                updated_at: None,
                updated_by: None,
                data: next_data,
                body_markdown: about.body_markdown.clone(),
                expected_etag: None,
                coercion_options: stoke_core::schema::CoercionOptions::default(),
            })
            .await
            .expect("attach hero_image to about page");

        // 1. stoke://assets/missing-alt returns only raster images missing alt, sorted by path.
        let missing_resp =
            read_resource_via_mcp(fx.server.clone(), "stoke://assets/missing-alt").await;
        let missing_item = &missing_resp["result"]["contents"][0];
        assert_eq!(missing_item["mimeType"], "application/json");
        let missing_json: Value =
            serde_json::from_str(missing_item["text"].as_str().unwrap()).unwrap();
        assert_eq!(missing_json["total_missing"], 2);
        assert_eq!(missing_json["truncated"], false);
        let items = missing_json["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["path"], "gallery/no-alt.png");
        assert_eq!(items[0]["filename"], "no-alt.png");
        assert_eq!(items[0]["folder"], "gallery");
        assert_eq!(items[0]["mime_type"], "image/png");
        assert_eq!(items[0]["width"], 1);
        assert_eq!(items[0]["height"], 1);
        let expected_no_alt_etag = stoke_media::asset_meta_etag(
            &fx.server
                .media_service()
                .get_meta("gallery/no-alt.png")
                .await
                .unwrap()
                .unwrap(),
        );
        assert_eq!(
            items[0]["etag"].as_str(),
            expected_no_alt_etag.as_deref(),
            "missing-alt resource item must include accurate sidecar etag"
        );
        assert_eq!(
            items[0]["backlinks"],
            json!([{
                "kind": "entry",
                "id": "page_about",
                "collection": "pages",
                "title": "About Stoke",
            }])
        );
        assert_eq!(items[1]["path"], "root-photo.png");
        assert_eq!(items[1]["filename"], "root-photo.png");
        assert_eq!(items[1]["folder"], "");
        assert_eq!(items[1]["backlinks"], json!([]));

        // 2. stoke://assets/{path}/meta returns canonical YAML for existing asset.
        let meta_resp = read_resource_via_mcp(
            fx.server.clone(),
            "stoke://assets/heroes/banner.png/meta",
        )
        .await;
        let meta_item = &meta_resp["result"]["contents"][0];
        assert_eq!(meta_item["mimeType"], "application/yaml");
        let yaml_text = meta_item["text"].as_str().unwrap();
        assert!(yaml_text.contains("alt: Studio hero banner"));
        assert!(yaml_text.contains("mime_type: image/png"));

        // 3. Missing asset returns RESOURCE_NOT_FOUND (-32002).
        let not_found_resp = read_resource_via_mcp(
            fx.server.clone(),
            "stoke://assets/heroes/missing.png/meta",
        )
        .await;
        assert_eq!(not_found_resp["error"]["code"], -32002);

        // 4. Traversal and .meta paths return INVALID_PARAMS (-32602).
        for bad_uri in [
            "stoke://assets/../secret.png/meta",
            "stoke://assets/heroes/.meta/banner.png.yaml/meta",
            "stoke://assets//meta",
        ] {
            let bad_resp = read_resource_via_mcp(fx.server.clone(), bad_uri).await;
            assert_eq!(
                bad_resp["error"]["code"], -32602,
                "expected INVALID_PARAMS for '{bad_uri}', got: {bad_resp}"
            );
        }

        // 5. Caller lacking `mcp:read` is blocked from asset resources.
        let locked_server = fx
            .server
            .clone()
            .with_default_caller(McpCallerContext::unauthenticated_http());
        let denied_missing =
            read_resource_via_mcp(locked_server.clone(), "stoke://assets/missing-alt").await;
        assert!(denied_missing.get("error").is_some());
        let denied_meta = read_resource_via_mcp(
            locked_server,
            "stoke://assets/heroes/banner.png/meta",
        )
        .await;
        assert!(denied_meta.get("error").is_some());
    }

    #[tokio::test]
    async fn reads_form_yaml_and_json_schema_resources() {
        let fx = build_rich_fixture(McpPolicy::default()).await;
        let (form, bp) =
            stoke_core::models::FormStarterPreset::Contact.scaffold("contact", "Contact", true);
        fx.server
            .content_store()
            .save_form_with_blueprint(form, Some(bp), None)
            .await
            .expect("save contact form");

        // 1. stoke://forms/contact returns canonical YAML.
        let yaml_resp = read_resource_via_mcp(fx.server.clone(), "stoke://forms/contact").await;
        let yaml_item = &yaml_resp["result"]["contents"][0];
        assert_eq!(yaml_item["mimeType"], "application/yaml");
        let yaml_text = yaml_item["text"].as_str().unwrap();
        assert!(yaml_text.contains("handle: contact"));
        assert!(yaml_text.contains("title: Contact"));

        // 2. stoke://forms/contact/schema.json returns compiled Draft 2020-12 JSON Schema.
        let schema_resp =
            read_resource_via_mcp(fx.server.clone(), "stoke://forms/contact/schema.json").await;
        let schema_item = &schema_resp["result"]["contents"][0];
        assert_eq!(schema_item["mimeType"], "application/schema+json");
        let schema: Value = serde_json::from_str(schema_item["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            schema["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        assert!(schema["properties"]["email"].is_object());

        // 3. Traversal rejected with INVALID_PARAMS (-32602).
        let bad = read_resource_via_mcp(fx.server.clone(), "stoke://forms/../secret").await;
        assert_eq!(bad["error"]["code"], -32602);
    }
}
