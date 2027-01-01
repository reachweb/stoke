//! `generate_alt_text` MCP prompt builder (`T10.2`).

use rmcp::ErrorData;
use rmcp::model::{GetPromptResult, PromptMessage, Role};
use serde_json::{Map, Value, json};
use stoke_media::{asset_meta_etag, find_all_asset_backlinks};

use crate::prompts::helpers::{
    arg_optional_str, arg_usize, normalize_folder_filter, pack_bounded_items_json,
    validate_bcp47_locale,
};
use crate::prompts::{MAX_ITEM_LIMIT, PROMPT_INJECTION_GUARD};
use crate::resources::{format_asset_backlink_refs_json, resolve_raster_mime};
use crate::server::{StokeMcpServer, workspace_grounding};

const DEFAULT_ALT_TEXT_LIMIT: usize = 20;
const MAX_ALT_TEXT_BACKLINKS: usize = 10;

pub(super) async fn build_generate_alt_text_prompt(
    server: &StokeMcpServer,
    args: Option<&Map<String, Value>>,
) -> Result<GetPromptResult, ErrorData> {
    let raw_folder = arg_optional_str(args, "folder")?;
    let norm_folder = match raw_folder.as_deref() {
        Some(folder) => normalize_folder_filter(folder)?,
        None => String::new(),
    };
    let limit = arg_usize(args, "limit", DEFAULT_ALT_TEXT_LIMIT, MAX_ITEM_LIMIT)?;
    let raw_locale = arg_optional_str(args, "locale")?;
    let style = match arg_optional_str(args, "style")?.as_deref() {
        None => "concise",
        Some("concise") => "concise",
        Some("descriptive") => "descriptive",
        Some("editorial") => "editorial",
        Some(other) => {
            return Err(ErrorData::invalid_params(
                format!(
                    "Invalid 'style' argument '{other}': expected one of 'concise', 'descriptive', 'editorial'."
                ),
                None,
            ));
        }
    };

    let cfg = server.content_store().config();
    let (brand_label, workspace_header) = workspace_grounding(&cfg);
    let effective_locale = match raw_locale {
        Some(loc) => validate_bcp47_locale(&loc, "argument 'locale'")?,
        None => {
            let fallback = cfg
                .default_site()
                .or_else(|| cfg.sites.first())
                .map(|s| s.locale.as_str())
                .unwrap_or("en");
            validate_bcp47_locale(fallback, "configured site locale")?
        }
    };

    let mut listed = server
        .media_service()
        .list_folder(&norm_folder, true)
        .await
        .map_err(|err| match err {
            stoke_media::MediaError::InvalidPath(msg) => {
                tracing::warn!(
                    target: "stoke::mcp::prompts",
                    folder = %norm_folder,
                    error = %msg,
                    "blocked unsafe folder path in generate_alt_text"
                );
                ErrorData::invalid_params(
                    "Invalid 'folder' argument: must be a clean relative asset folder path.",
                    None,
                )
            }
            other => {
                tracing::warn!(
                    target: "stoke::mcp::prompts",
                    folder = %norm_folder,
                    error = %other,
                    "failed to list media assets for generate_alt_text"
                );
                ErrorData::internal_error(
                    "Failed to list media assets for alt-text scan.",
                    None,
                )
            }
        })?;
    listed.sort_by(|a, b| a.path.cmp(&b.path));

    struct MissingAltCandidate {
        path: String,
        mime_type: String,
        width: Option<u32>,
        height: Option<u32>,
        etag: Option<String>,
    }

    let matched_site_handle: Option<String> = (cfg.sites.len() > 1).then(|| {
        let target_norm = effective_locale.to_ascii_lowercase().replace('_', "-");
        cfg.sites
            .iter()
            .find(|s| s.locale.to_ascii_lowercase().replace('_', "-") == target_norm)
            .or_else(|| {
                let target_lang = target_norm.split('-').next().unwrap_or("");
                cfg.sites.iter().find(|s| {
                    s.locale
                        .to_ascii_lowercase()
                        .replace('_', "-")
                        .split('-')
                        .next()
                        .is_some_and(|l| !l.is_empty() && l == target_lang)
                })
            })
            .map(|s| s.handle.clone())
    }).flatten();

    let folder_prefix = (!norm_folder.is_empty()).then(|| format!("{norm_folder}/"));
    let missing_raw: Vec<MissingAltCandidate> = listed
        .into_iter()
        .filter_map(|item| {
            if let Some(ref prefix) = folder_prefix
                && !item.path.starts_with(prefix)
            {
                return None;
            }
            let has_alt = match matched_site_handle.as_deref() {
                Some(site_handle) => item
                    .meta
                    .as_ref()
                    .and_then(|m| m.alt_for_exact_site(site_handle))
                    .is_some(),
                None => item.meta.as_ref().is_some_and(stoke_media::AssetMeta::has_alt),
            };
            if has_alt {
                return None;
            }
            let mime_type = resolve_raster_mime(&item.path, item.meta.as_ref())?;
            let (width, height) = item
                .meta
                .as_ref()
                .map_or((None, None), |m| (m.width, m.height));
            let etag = item.meta.as_ref().and_then(asset_meta_etag);
            Some(MissingAltCandidate {
                path: item.path,
                mime_type,
                width,
                height,
                etag,
            })
        })
        .collect();

    let total_missing = missing_raw.len();
    let limit_truncated = total_missing > limit;
    let capped: Vec<MissingAltCandidate> = missing_raw.into_iter().take(limit).collect();

    let graph = server.content_store().load();
    let disk_name = server.media_service().disk_name().to_owned();
    let items = tokio::task::spawn_blocking(move || {
        let all_backlinks = (!capped.is_empty())
            .then(|| find_all_asset_backlinks(&graph, &disk_name));
        capped
            .into_iter()
            .map(|cand| {
                let (folder, filename) = match cand.path.rsplit_once('/') {
                    Some((dir, file)) => (dir.to_owned(), file.to_owned()),
                    None => (String::new(), cand.path.clone()),
                };
                let all_refs = all_backlinks
                    .as_ref()
                    .and_then(|map| map.get(&cand.path))
                    .map(|refs| format_asset_backlink_refs_json(&graph, refs))
                    .unwrap_or_default();
                let backlink_count = all_refs.len();
                let backlinks: Vec<Value> = all_refs
                    .into_iter()
                    .take(MAX_ALT_TEXT_BACKLINKS)
                    .collect();
                json!({
                    "path": cand.path,
                    "filename": filename,
                    "folder": folder,
                    "mime_type": cand.mime_type,
                    "width": cand.width,
                    "height": cand.height,
                    "etag": cand.etag,
                    "backlink_count": backlink_count,
                    "backlinks": backlinks,
                })
            })
            .collect::<Vec<Value>>()
    })
    .await
    .map_err(|err| {
        ErrorData::internal_error(format!("Alt-text prompt scan task panicked: {err}"), None)
    })?;

    let mut envelope = Map::new();
    envelope.insert("brand".to_owned(), json!(brand_label));
    envelope.insert("disk".to_owned(), json!(server.media_service().disk_name()));
    envelope.insert(
        "folder".to_owned(),
        if norm_folder.is_empty() {
            Value::Null
        } else {
            json!(norm_folder)
        },
    );
    envelope.insert("locale".to_owned(), json!(effective_locale));
    envelope.insert("style".to_owned(), json!(style));
    envelope.insert("total_missing".to_owned(), json!(total_missing));
    envelope.insert("limit".to_owned(), json!(limit));

    let data_json = pack_bounded_items_json(envelope, "assets", items, limit_truncated)?;

    let style_guidance = match style {
        "descriptive" => {
            "Write rich, concrete descriptive alt text (up to ~180 characters) capturing subject, action, setting, and relevant editorial details."
        }
        "editorial" => {
            "Write clear, publication-grade editorial alt text matching the workspace voice while staying factual and accessible."
        }
        _ => {
            "Write concise, factual alt text (target <= 125 characters) focusing on the essential visual information."
        }
    };

    let update_example = match matched_site_handle.as_deref() {
        Some(site_handle) => format!(
            "{{\"path\": \"<path>\", \"site\": \"{site_handle}\", \"alt\": \"<alt text>\", \"expected_etag\": \"<etag>\"}}"
        ),
        None => "{\"path\": \"<path>\", \"alt\": \"<alt text>\", \"expected_etag\": \"<etag>\"}"
            .to_owned(),
    };

    let text = format!(
        "{workspace_header}\n\n\
         Task: Author accessible alt text in locale `{effective_locale}` for the raster images \
         listed below that are currently missing sidecar `alt` metadata.\n\
         Style (`{style}`): {style_guidance}\n\n\
         {PROMPT_INJECTION_GUARD}\n\n\
         Workflow:\n\
         1. Review each asset's `path`, `filename`, `folder`, dimensions (`width`/`height`), `mime_type`, and referencing `backlinks` (fetch referencing entries via `get_entry` or inspect `stoke://assets/{{path}}/meta` if additional context is needed).\n\
         2. Draft accurate, natural alt text in `{effective_locale}`. Avoid redundant prefixes such as \"Image of\" or \"Photo of\" and never fabricate unseen details.\n\
         3. For each asset, call `update_asset_meta` with `{update_example}` (omit `expected_etag` only when `etag` is null).\n\
         4. Note: When draft-only policy is active or `mcp:publish` is not granted, `update_asset_meta` stages proposals in the Control Panel AI Inbox for editorial approval.\n\
         5. Summarize updated or staged assets and note any remaining items if `truncated` is true.\n\n\
         <workspace_data>\n\
         {data_json}\n\
         </workspace_data>"
    );

    Ok(GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
        .with_description(format!(
            "Generate {style} alt text ({effective_locale}) for up to {limit} raster assets missing alt metadata."
        )))
}
