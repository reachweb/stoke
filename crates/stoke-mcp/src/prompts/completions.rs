//! MCP argument & `stoke://` resource template completion (`completion/complete`, `T10.2`).

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{
    CompleteRequestParams, CompleteResult, CompletionContext, CompletionInfo, Reference,
};
use stoke_media::{is_reserved_private_path, is_sidecar_path};

use crate::prompts::{
    PROMPT_EDITORIAL_AUDIT, PROMPT_FILL_SEO_METADATA, PROMPT_GENERATE_ALT_TEXT,
    PROMPT_TRANSLATE_MISSING_LOCALES,
};
use crate::server::StokeMcpServer;

const MAX_COMPLETION_CSV_CHARS: usize = 256;

pub(super) async fn complete_argument(
    server: &StokeMcpServer,
    request: &CompleteRequestParams,
) -> Result<CompleteResult, ErrorData> {
    let arg_name = request.argument.name.as_str();
    let arg_value = request.argument.value.as_str();
    let ctx = request.context.as_ref();

    match &request.r#ref {
        Reference::Prompt(prompt_ref) => {
            complete_prompt_argument(server, &prompt_ref.name, arg_name, arg_value, ctx).await
        }
        Reference::Resource(resource_ref) => {
            complete_resource_template_argument(server, &resource_ref.uri, arg_name, arg_value, ctx)
                .await
        }
        _ => paginate_completions(Vec::new()),
    }
}

async fn complete_prompt_argument(
    server: &StokeMcpServer,
    prompt_name: &str,
    arg_name: &str,
    arg_value: &str,
    ctx: Option<&CompletionContext>,
) -> Result<CompleteResult, ErrorData> {
    match prompt_name {
        PROMPT_GENERATE_ALT_TEXT => match arg_name {
            "folder" => {
                let folders = collect_asset_folders(server).await?;
                paginate_completions(filter_prefix(folders, arg_value.trim().trim_start_matches('/')))
            }
            "locale" => {
                let graph = server.content_store().load();
                let locales: Vec<String> = graph
                    .config
                    .sites
                    .iter()
                    .map(|s| s.locale.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                paginate_completions(filter_prefix(locales, arg_value.trim()))
            }
            "style" => {
                let styles = vec![
                    "concise".to_owned(),
                    "descriptive".to_owned(),
                    "editorial".to_owned(),
                ];
                paginate_completions(filter_prefix(styles, arg_value.trim()))
            }
            _ => paginate_completions(Vec::new()),
        },
        PROMPT_TRANSLATE_MISSING_LOCALES => match arg_name {
            "collection" => complete_collections(server, arg_value),
            "source_site" => complete_sites(server, arg_value),
            "target_sites" => complete_target_sites_csv(server, arg_value, ctx),
            "entry_id" => complete_entry_ids(server, arg_value, ctx),
            "include_outdated" => complete_bool_strings(arg_value),
            _ => paginate_completions(Vec::new()),
        },
        PROMPT_FILL_SEO_METADATA => match arg_name {
            "collection" => complete_collections(server, arg_value),
            "site" => complete_sites(server, arg_value),
            "entry_id" => complete_entry_ids(server, arg_value, ctx),
            "overwrite" => complete_bool_strings(arg_value),
            _ => paginate_completions(Vec::new()),
        },
        PROMPT_EDITORIAL_AUDIT => match arg_name {
            "collection" => complete_collections(server, arg_value),
            "site" => complete_sites(server, arg_value),
            _ => paginate_completions(Vec::new()),
        },
        other => Err(ErrorData::invalid_params(
            format!("Unknown prompt '{other}'."),
            None,
        )),
    }
}

async fn complete_resource_template_argument(
    server: &StokeMcpServer,
    uri: &str,
    arg_name: &str,
    arg_value: &str,
    ctx: Option<&CompletionContext>,
) -> Result<CompleteResult, ErrorData> {
    match uri.trim() {
        "stoke://content/{collection}/{slug}" => match arg_name {
            "collection" => complete_collections(server, arg_value),
            "slug" => {
                let graph = server.content_store().load();
                let ctx_col = ctx_arg(ctx, "collection");
                let ctx_site = ctx_arg(ctx, "site");
                let slugs: Vec<String> = graph
                    .entries_by_id
                    .values()
                    .filter(|e| {
                        ctx_col.is_none_or(|col| e.collection == col)
                            && ctx_site.is_none_or(|site| e.site == site)
                    })
                    .map(|e| e.slug.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                paginate_completions(filter_prefix(slugs, arg_value.trim()))
            }
            _ => paginate_completions(Vec::new()),
        },
        "stoke://assets/{path}/meta" => match arg_name {
            "path" => {
                let mut paths = server
                    .media_service()
                    .disk()
                    .list_files("", true)
                    .await
                    .map_err(|err| {
                        tracing::warn!(
                            target: "stoke::mcp::prompts",
                            error = %err,
                            "failed to list media files for asset meta completion"
                        );
                        ErrorData::internal_error(
                            "Failed to list media assets for completion.",
                            None,
                        )
                    })?;
                paths.retain(|p| {
                    !p.is_empty()
                        && !p.ends_with('/')
                        && !is_sidecar_path(p)
                        && !is_reserved_private_path(p)
                        && !p.split('/').any(|seg| seg.starts_with('.'))
                });
                paths.sort();
                paginate_completions(filter_prefix(paths, arg_value.trim().trim_start_matches('/')))
            }
            _ => paginate_completions(Vec::new()),
        },
        "stoke://blueprints/{namespace}/{handle}"
        | "stoke://blueprints/{namespace}/{handle}/schema.json" => match arg_name {
            "namespace" => {
                let graph = server.content_store().load();
                let mut namespaces: BTreeSet<String> = graph
                    .blueprints
                    .values()
                    .filter(|bp| !bp.namespace.is_empty())
                    .map(|bp| bp.namespace.clone())
                    .collect();
                if !graph.blocks.is_empty() {
                    namespaces.insert("blocks".to_owned());
                }
                if !graph.fieldsets.is_empty() {
                    namespaces.insert("fieldsets".to_owned());
                }
                let list: Vec<String> = namespaces.into_iter().collect();
                paginate_completions(filter_prefix(list, arg_value.trim().trim_matches('/')))
            }
            "handle" => {
                let graph = server.content_store().load();
                let ctx_ns = ctx_arg(ctx, "namespace").map(|ns| ns.trim_matches('/'));
                let mut handles = BTreeSet::new();
                match ctx_ns {
                    Some("blocks") => {
                        handles.extend(graph.blocks.keys().cloned());
                    }
                    Some("fieldsets") => {
                        handles.extend(graph.fieldsets.keys().cloned());
                    }
                    Some(ns) => {
                        for bp in graph.blueprints.values() {
                            if bp.namespace == ns {
                                handles.insert(bp.handle.clone());
                            }
                        }
                    }
                    None => {
                        handles.extend(graph.blueprints.values().map(|bp| bp.handle.clone()));
                        handles.extend(graph.blocks.keys().cloned());
                        handles.extend(graph.fieldsets.keys().cloned());
                    }
                }
                let list: Vec<String> = handles.into_iter().collect();
                paginate_completions(filter_prefix(list, arg_value.trim()))
            }
            _ => paginate_completions(Vec::new()),
        },
        "stoke://forms/{handle}" | "stoke://forms/{handle}/schema.json" => match arg_name {
            "handle" => {
                let graph = server.content_store().load();
                let mut handles: Vec<String> = graph.forms.keys().cloned().collect();
                handles.sort();
                paginate_completions(filter_prefix(handles, arg_value.trim()))
            }
            _ => paginate_completions(Vec::new()),
        },
        "stoke://templates/{path}" => match arg_name {
            "path" => {
                let templates_engine = Arc::clone(server.templates());
                let mut templates = tokio::task::spawn_blocking(move || {
                    templates_engine.list_templates().unwrap_or_default()
                })
                .await
                .map_err(|err| {
                    ErrorData::internal_error(
                        format!("Template completion task panicked: {err}"),
                        None,
                    )
                })?;
                templates.sort();
                paginate_completions(filter_prefix(
                    templates,
                    arg_value.trim().trim_start_matches('/'),
                ))
            }
            _ => paginate_completions(Vec::new()),
        },
        _ => paginate_completions(Vec::new()),
    }
}

fn complete_collections(server: &StokeMcpServer, prefix: &str) -> Result<CompleteResult, ErrorData> {
    let graph = server.content_store().load();
    let mut handles: Vec<String> = graph.collections.keys().cloned().collect();
    handles.sort();
    paginate_completions(filter_prefix(handles, prefix.trim()))
}

fn complete_sites(server: &StokeMcpServer, prefix: &str) -> Result<CompleteResult, ErrorData> {
    let graph = server.content_store().load();
    let mut handles: Vec<String> = graph
        .config
        .sites
        .iter()
        .map(|s| s.handle.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    handles.sort();
    paginate_completions(filter_prefix(handles, prefix.trim()))
}

fn complete_target_sites_csv(
    server: &StokeMcpServer,
    raw_value: &str,
    ctx: Option<&CompletionContext>,
) -> Result<CompleteResult, ErrorData> {
    if raw_value.chars().count() > MAX_COMPLETION_CSV_CHARS {
        return paginate_completions(Vec::new());
    }

    let graph = server.content_store().load();
    let ctx_source = ctx_arg(ctx, "source_site");
    let ctx_col = ctx_arg(ctx, "collection");

    let configured_lower: HashSet<String> = graph
        .config
        .sites
        .iter()
        .map(|s| s.handle.to_ascii_lowercase())
        .collect();

    let (earlier_segments, current_prefix): (Vec<String>, &str) = match raw_value.rsplit_once(',') {
        Some((before, after)) => {
            let mut earlier = Vec::new();
            for raw_seg in before.split(',') {
                let seg = raw_seg.trim();
                if seg.is_empty() || !configured_lower.contains(&seg.to_ascii_lowercase()) {
                    return paginate_completions(Vec::new());
                }
                earlier.push(seg.to_owned());
            }
            (earlier, after.trim())
        }
        None => (Vec::new(), raw_value.trim()),
    };

    let already_selected_lower: HashSet<String> = earlier_segments
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let col_allowed: Option<&[String]> = ctx_col
        .and_then(|col| graph.collections.get(col))
        .filter(|cfg| !cfg.sites.is_empty())
        .map(|cfg| cfg.sites.as_slice());

    let candidates: Vec<String> = graph
        .config
        .sites
        .iter()
        .map(|s| s.handle.clone())
        .filter(|handle| {
            !already_selected_lower.contains(&handle.to_ascii_lowercase())
                && ctx_source.is_none_or(|src| !src.eq_ignore_ascii_case(handle))
                && col_allowed.is_none_or(|allowed| allowed.iter().any(|a| a == handle))
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let matched = filter_prefix(candidates, current_prefix);
    let prefix_str = if earlier_segments.is_empty() {
        String::new()
    } else {
        format!("{},", earlier_segments.join(","))
    };
    let values: Vec<String> = matched
        .into_iter()
        .map(|site| format!("{prefix_str}{site}"))
        .collect();
    paginate_completions(values)
}

fn complete_entry_ids(
    server: &StokeMcpServer,
    prefix: &str,
    ctx: Option<&CompletionContext>,
) -> Result<CompleteResult, ErrorData> {
    let graph = server.content_store().load();
    let ctx_col = ctx_arg(ctx, "collection");
    let ctx_site = ctx_arg(ctx, "site").or_else(|| ctx_arg(ctx, "source_site"));

    let mut ids: Vec<String> = graph
        .entries_by_id
        .values()
        .filter(|e| {
            ctx_col.is_none_or(|col| e.collection == col)
                && ctx_site.is_none_or(|site| e.site == site)
        })
        .map(|e| e.id.clone())
        .collect();
    ids.sort();
    paginate_completions(filter_prefix(ids, prefix.trim()))
}

fn complete_bool_strings(prefix: &str) -> Result<CompleteResult, ErrorData> {
    let values = vec!["false".to_owned(), "true".to_owned()];
    paginate_completions(filter_prefix(values, prefix.trim()))
}

async fn collect_asset_folders(server: &StokeMcpServer) -> Result<Vec<String>, ErrorData> {
    let disk = server.media_service().disk();
    let dirs = disk.list_directories("", true).await.map_err(|err| {
        tracing::warn!(
            target: "stoke::mcp::prompts",
            error = %err,
            "failed to list media directories for folder completion"
        );
        ErrorData::internal_error("Failed to list media folders for completion.", None)
    })?;

    let mut folders = BTreeSet::new();
    for dir in dirs {
        let trimmed = dir.trim_matches('/');
        if !trimmed.is_empty()
            && !is_sidecar_path(trimmed)
            && !is_reserved_private_path(trimmed)
            && !trimmed.split('/').any(|seg| seg.starts_with('.'))
        {
            folders.insert(trimmed.to_owned());
        }
    }

    // Fallback for remote/custom disks that do not override `list_directories` (still sidecar-free).
    if folders.is_empty() {
        let files = disk.list_files("", true).await.map_err(|err| {
            tracing::warn!(
                target: "stoke::mcp::prompts",
                error = %err,
                "failed to list media files for folder completion"
            );
            ErrorData::internal_error("Failed to list media folders for completion.", None)
        })?;
        for path in files {
            if path.is_empty()
                || path.ends_with('/')
                || is_sidecar_path(&path)
                || is_reserved_private_path(&path)
                || path.split('/').any(|seg| seg.starts_with('.'))
            {
                continue;
            }
            let mut cursor = path.as_str();
            while let Some((dir, _)) = cursor.rsplit_once('/') {
                if !dir.is_empty()
                    && !is_sidecar_path(dir)
                    && !is_reserved_private_path(dir)
                    && !dir.split('/').any(|seg| seg.starts_with('.'))
                {
                    folders.insert(dir.to_owned());
                }
                cursor = dir;
            }
        }
    }

    Ok(folders.into_iter().collect())
}

fn ctx_arg<'a>(ctx: Option<&'a CompletionContext>, name: &str) -> Option<&'a str> {
    ctx.and_then(|c| c.get_argument(name))
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn filter_prefix(candidates: Vec<String>, prefix: &str) -> Vec<String> {
    if prefix.is_empty() {
        return candidates;
    }
    let lower_prefix = prefix.to_ascii_lowercase();
    candidates
        .into_iter()
        .filter(|item| item.to_ascii_lowercase().starts_with(&lower_prefix))
        .collect()
}

pub(super) fn paginate_completions(matches: Vec<String>) -> Result<CompleteResult, ErrorData> {
    let total = u32::try_from(matches.len()).unwrap_or(u32::MAX);
    let has_more = matches.len() > CompletionInfo::MAX_VALUES;
    let page: Vec<String> = matches
        .into_iter()
        .take(CompletionInfo::MAX_VALUES)
        .collect();
    let info = CompletionInfo::with_pagination(page, Some(total), has_more)
        .map_err(|err| ErrorData::internal_error(err, None))?;
    Ok(CompleteResult::new(info))
}
