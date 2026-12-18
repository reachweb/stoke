//! MCP `stoke://` Resource catalog, template declarations, and safe read handlers (`T3.5`).
//!
//! Serves all 6 canonical Stoke MCP resources with `mcp:read` enforcement and `SafePath`
//! sandboxing:
//!
//! 1. `stoke://site/map` (`application/json`)
//! 2. `stoke://blueprints/{namespace}/{handle}` (`application/yaml`)
//! 3. `stoke://blueprints/{namespace}/{handle}/schema.json` (`application/schema+json`)
//! 4. `stoke://content/{collection}/{slug}` (`text/markdown` or `application/yaml`)
//! 5. `stoke://templates/{path}` (`text/html`)
//! 6. `stoke://validation/report` (`application/json`)

use std::fs::File;
use std::io::Read as _;
use std::path::Path;
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{ReadResourceResult, Resource, ResourceContents, ResourceTemplate};
use stoke_core::codec::frontmatter_serializer_options;
use stoke_core::fs::SafePath;
use stoke_core::schema::compile_blueprint_to_json_schema;
use stoke_templates::validate_template_name;

use crate::server::StokeMcpServer;
use crate::tools::introspection::build_site_map_json;
use crate::tools::verification::{ValidateProjectScope, build_validation_report_json};
use crate::tools::{
    build_graph_schema_hints, posix_path, resolve_blueprint_for_schema, resolve_site_handle,
};

/// Maximum bytes read from disk for a single MCP resource (4 MiB).
const MAX_RESOURCE_BYTES: usize = 4 * 1024 * 1024;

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
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|err| ErrorData::internal_error(format!("JSON serialization failed: {err}"), None))?;
        return Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, trimmed).with_mime_type("application/json"),
        ]));
    }

    if trimmed == "stoke://validation/report" {
        let payload = read_or_compute_validation_report(server).await?;
        let text = serde_json::to_string_pretty(&payload)
            .map_err(|err| ErrorData::internal_error(format!("JSON serialization failed: {err}"), None))?;
        return Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, trimmed).with_mime_type("application/json"),
        ]));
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

    let text = serde_json::to_string_pretty(&schema)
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
        ErrorData::invalid_params(format!("Unsafe resource path '{rel_path}': {err}"), None)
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
}
