//! `editorial_audit` MCP prompt builder (`T10.2`).

use std::collections::HashMap;
use std::sync::Arc;

use rmcp::ErrorData;
use rmcp::model::{GetPromptResult, PromptMessage, Role};
use serde_json::{Map, Value, json};
use stoke_core::models::Entry;
use stoke_media::find_all_asset_backlinks;

use crate::prompts::helpers::{
    BlueprintFieldCache, arg_optional_str, encode_safe_workspace_json, entry_status_str,
    truncate_encoded_bytes,
};
use crate::prompts::seo::inspect_entry_seo;
use crate::prompts::translate::{LineageIndex, collect_entry_translation_targets};
use crate::prompts::{MAX_WORKSPACE_DATA_BYTES, PROMPT_INJECTION_GUARD};
use crate::resources::{format_asset_backlink_refs_json, resolve_raster_mime};
use crate::server::{StokeMcpServer, workspace_grounding};
use crate::tools::verification::{ValidateProjectScope, build_validation_report_json};
use crate::tools::{default_site_handle, posix_path};

const MAX_AUDIT_DIAGNOSTICS: usize = 25;
const MAX_AUDIT_SAMPLES: usize = 10;

pub(super) async fn build_editorial_audit_prompt(
    server: &StokeMcpServer,
    args: Option<&Map<String, Value>>,
) -> Result<GetPromptResult, ErrorData> {
    let collection_arg = arg_optional_str(args, "collection")?;
    let site_arg = arg_optional_str(args, "site")?;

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

    // 1. Reuse cached full validation report when fresh, or compute off the async runtime
    //    and populate the shared cache.
    let graph_gen = graph.generation;
    let tpl_epoch = server.template_epoch();
    let full_validation_json = if let Some(cached) =
        server.cached_validation_report(graph_gen, tpl_epoch)
    {
        cached
    } else {
        let store_clone = Arc::clone(server.content_store());
        let templates_clone = Arc::clone(server.templates());
        let computed = tokio::task::spawn_blocking(move || {
            build_validation_report_json(&store_clone, &templates_clone, ValidateProjectScope::All)
        })
        .await
        .map_err(|err| {
            ErrorData::internal_error(
                format!("Editorial audit validation task panicked: {err}"),
                None,
            )
        })?;
        server.store_validation_report_cache(graph_gen, tpl_epoch, computed.clone());
        computed
    };

    // 2. Scan missing alt text across raster images (async media disk listing).
    let mut listed_assets = server
        .media_service()
        .list_folder("", true)
        .await
        .map_err(|err| {
            tracing::warn!(
                target: "stoke::mcp::prompts",
                error = %err,
                "failed to list media assets for editorial_audit"
            );
            ErrorData::internal_error("Failed to list media assets for audit.", None)
        })?;
    listed_assets.sort_by(|a, b| a.path.cmp(&b.path));

    let missing_alt_candidates: Vec<(String, String)> = listed_assets
        .into_iter()
        .filter_map(|item| {
            let has_alt = match site_arg.as_deref() {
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
            let mime = resolve_raster_mime(&item.path, item.meta.as_ref())?;
            Some((item.path, mime))
        })
        .collect();

    // 3. Execute all CPU-bound graph/backlink/localization/SEO scans off the Tokio runtime.
    let workspace_missing_alt_total = missing_alt_candidates.len();
    let has_scope_filter = collection_arg.is_some() || site_arg.is_some();
    let multisite_enabled = cfg.sites.len() > 1;
    let loc_source_site = site_arg
        .clone()
        .unwrap_or_else(|| default_site_handle(&graph));
    let graph_for_audit = Arc::clone(&graph);
    let disk_name = server.media_service().disk_name().to_owned();
    let col_filter_owned = collection_arg.clone();
    let site_filter_owned = site_arg.clone();
    let loc_source_for_audit = loc_source_site.clone();

    struct AuditScanOutput {
        val_valid: bool,
        val_error_count: usize,
        val_warning_count: usize,
        total_diagnostics: usize,
        diag_samples: Vec<Value>,
        missing_alt_count: usize,
        missing_alt_samples: Vec<Value>,
        missing_loc_count: usize,
        missing_loc_samples: Vec<Value>,
        missing_seo_count: usize,
        missing_seo_title_count: usize,
        missing_seo_desc_count: usize,
        missing_seo_image_count: usize,
        missing_seo_samples: Vec<Value>,
    }

    let scan = tokio::task::spawn_blocking(move || {
        // 3a. Filter cached/fresh validation diagnostics to requested scope.
        let entry_path_meta: HashMap<String, (&str, &str)> = graph_for_audit
            .entries_by_id
            .values()
            .map(|e| {
                (
                    posix_path(&e.source_path),
                    (e.collection.as_str(), e.site.as_str()),
                )
            })
            .collect();

        let raw_diags = full_validation_json
            .get("diagnostics")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        let mut val_error_count = 0usize;
        let mut val_warning_count = 0usize;
        let mut total_diagnostics = 0usize;
        let mut diag_samples: Vec<Value> = Vec::new();
        for diag in raw_diags {
            let file = diag.get("file").and_then(Value::as_str).unwrap_or("");
            if !diagnostic_matches_scope(
                file,
                col_filter_owned.as_deref(),
                site_filter_owned.as_deref(),
                &entry_path_meta,
            ) {
                continue;
            }
            total_diagnostics += 1;
            let severity = diag.get("severity").and_then(Value::as_str).unwrap_or("");
            if severity == "error" {
                val_error_count += 1;
            } else if severity == "warning" {
                val_warning_count += 1;
            }
            if diag_samples.len() < MAX_AUDIT_DIAGNOSTICS {
                let message = diag.get("message").and_then(Value::as_str).unwrap_or("");
                let fix_hint = diag.get("fix_hint").and_then(Value::as_str).unwrap_or("");
                diag_samples.push(json!({
                    "severity": diag.get("severity").cloned().unwrap_or(Value::Null),
                    "category": diag.get("category").cloned().unwrap_or(Value::Null),
                    "file": file,
                    "field_path": diag.get("field_path").cloned().unwrap_or(Value::Null),
                    "rule": diag.get("rule").cloned().unwrap_or(Value::Null),
                    "message": truncate_encoded_bytes(message, 480).0,
                    "fix_hint": truncate_encoded_bytes(fix_hint, 480).0,
                }));
            }
        }
        let val_valid = val_error_count == 0;

        // 3b. Missing alt-text backlinks via single-pass O(E+T+G) index when any candidate exists.
        let all_backlinks = (!missing_alt_candidates.is_empty())
            .then(|| find_all_asset_backlinks(&graph_for_audit, &disk_name));
        let (missing_alt_count, missing_alt_samples) = if !has_scope_filter {
            let count = missing_alt_candidates.len();
            let samples = missing_alt_candidates
                .into_iter()
                .take(MAX_AUDIT_SAMPLES)
                .map(|(path, mime_type)| {
                    let backlinks = all_backlinks
                        .as_ref()
                        .and_then(|map| map.get(&path))
                        .map(|refs| format_asset_backlink_refs_json(&graph_for_audit, refs))
                        .unwrap_or_default();
                    json!({
                        "path": path,
                        "mime_type": mime_type,
                        "backlink_count": backlinks.len(),
                        "backlinks": backlinks.into_iter().take(5).collect::<Vec<_>>(),
                    })
                })
                .collect();
            (count, samples)
        } else {
            let mut count = 0usize;
            let mut samples = Vec::new();
            for (path, mime_type) in missing_alt_candidates {
                let Some(raw_refs) = all_backlinks.as_ref().and_then(|map| map.get(&path)) else {
                    continue;
                };
                let in_scope = raw_refs.iter().any(|ref_id| {
                    graph_for_audit.entries_by_id.get(ref_id).is_some_and(|e| {
                        col_filter_owned
                            .as_deref()
                            .is_none_or(|c| e.collection == c)
                            && site_filter_owned.as_deref().is_none_or(|s| e.site == s)
                    })
                });
                if !in_scope {
                    continue;
                }
                count += 1;
                if samples.len() < MAX_AUDIT_SAMPLES {
                    let backlinks = format_asset_backlink_refs_json(&graph_for_audit, raw_refs);
                    samples.push(json!({
                        "path": path,
                        "mime_type": mime_type,
                        "backlink_count": backlinks.len(),
                        "backlinks": backlinks.into_iter().take(5).collect::<Vec<_>>(),
                    }));
                }
            }
            (count, samples)
        };

        // 3c. Scan missing localizations in O(N) using pre-indexed LineageIndex.
        let mut missing_loc_count = 0usize;
        let mut missing_loc_samples: Vec<Value> = Vec::new();
        if multisite_enabled {
            let lineage = LineageIndex::build(&graph_for_audit);
            let mut loc_entries: Vec<&Entry> = graph_for_audit
                .entries_by_id
                .values()
                .map(Arc::as_ref)
                .filter(|e| {
                    e.site == loc_source_for_audit
                        && col_filter_owned
                            .as_deref()
                            .is_none_or(|col| e.collection == col)
                })
                .collect();
            loc_entries.sort_by(|a, b| {
                a.collection
                    .cmp(&b.collection)
                    .then_with(|| a.slug.cmp(&b.slug))
                    .then_with(|| a.id.cmp(&b.id))
            });

            for entry in loc_entries {
                let Some(col_cfg) = graph_for_audit.collections.get(&entry.collection) else {
                    continue;
                };
                let targets = collect_entry_translation_targets(
                    &graph_for_audit,
                    &lineage,
                    col_cfg,
                    entry,
                    None,
                    false,
                );
                if targets.is_empty() {
                    continue;
                }
                missing_loc_count += 1;
                if missing_loc_samples.len() < MAX_AUDIT_SAMPLES {
                    let missing_sites: Vec<String> =
                        targets.into_iter().map(|t| t.site.handle).collect();
                    missing_loc_samples.push(json!({
                        "entry_id": entry.id,
                        "collection": entry.collection,
                        "source_site": entry.site,
                        "slug": entry.slug,
                        "missing_sites": missing_sites,
                    }));
                }
            }
        }

        // 3d. Scan missing SEO metadata using cached resolved blueprints.
        let mut seo_entries: Vec<&Entry> = graph_for_audit
            .entries_by_id
            .values()
            .map(Arc::as_ref)
            .filter(|e| {
                col_filter_owned
                    .as_deref()
                    .is_none_or(|col| e.collection == col)
                    && site_filter_owned.as_deref().is_none_or(|s| e.site == s)
            })
            .collect();
        seo_entries.sort_by(|a, b| {
            a.collection
                .cmp(&b.collection)
                .then_with(|| a.site.cmp(&b.site))
                .then_with(|| a.slug.cmp(&b.slug))
                .then_with(|| a.id.cmp(&b.id))
        });

        let mut bp_cache = BlueprintFieldCache::new();
        let mut missing_seo_count = 0usize;
        let mut missing_seo_title_count = 0usize;
        let mut missing_seo_desc_count = 0usize;
        let mut missing_seo_image_count = 0usize;
        let mut missing_seo_samples: Vec<Value> = Vec::new();
        for entry in seo_entries {
            let info = inspect_entry_seo(&graph_for_audit, entry, &mut bp_cache);
            if info.missing_title {
                missing_seo_title_count += 1;
            }
            if info.missing_description {
                missing_seo_desc_count += 1;
            }
            if !info.has_image {
                missing_seo_image_count += 1;
            }
            if info.missing_title || info.missing_description {
                missing_seo_count += 1;
                if missing_seo_samples.len() < MAX_AUDIT_SAMPLES {
                    let mut missing = Vec::new();
                    if info.missing_title {
                        missing.push("seo_title");
                    }
                    if info.missing_description {
                        missing.push("seo_description");
                    }
                    missing_seo_samples.push(json!({
                        "entry_id": entry.id,
                        "collection": entry.collection,
                        "site": entry.site,
                        "slug": entry.slug,
                        "status": entry_status_str(entry.status),
                        "missing_fields": missing,
                        "has_seo_image": info.has_image,
                    }));
                }
            }
        }

        AuditScanOutput {
            val_valid,
            val_error_count,
            val_warning_count,
            total_diagnostics,
            diag_samples,
            missing_alt_count,
            missing_alt_samples,
            missing_loc_count,
            missing_loc_samples,
            missing_seo_count,
            missing_seo_title_count,
            missing_seo_desc_count,
            missing_seo_image_count,
            missing_seo_samples,
        }
    })
    .await
    .map_err(|err| {
        ErrorData::internal_error(format!("Editorial audit scan task panicked: {err}"), None)
    })?;

    let mut diag_samples = scan.diag_samples;
    let mut missing_alt_samples = scan.missing_alt_samples;
    let mut missing_loc_samples = scan.missing_loc_samples;
    let mut missing_seo_samples = scan.missing_seo_samples;

    let mut diag_truncated = scan.total_diagnostics > diag_samples.len();
    let mut alt_truncated = scan.missing_alt_count > missing_alt_samples.len();
    let mut loc_truncated = scan.missing_loc_count > missing_loc_samples.len();
    let mut seo_truncated = scan.missing_seo_count > missing_seo_samples.len();

    // Assemble and enforce strict 48 KiB JSON budget by trimming longest sample lists if needed.
    let data_json = loop {
        let payload = json!({
            "brand": brand_label,
            "scope": {
                "collection": collection_arg,
                "site": site_arg,
            },
            "validation": {
                "valid": scan.val_valid,
                "error_count": scan.val_error_count,
                "warning_count": scan.val_warning_count,
                "total_diagnostics": scan.total_diagnostics,
                "truncated": diag_truncated,
                "diagnostics": diag_samples,
            },
            "missing_alt": {
                "count": scan.missing_alt_count,
                "workspace_total": workspace_missing_alt_total,
                "truncated": alt_truncated,
                "samples": missing_alt_samples,
            },
            "missing_localizations": {
                "multisite_enabled": multisite_enabled,
                "source_site": loc_source_site,
                "count": scan.missing_loc_count,
                "truncated": loc_truncated,
                "samples": missing_loc_samples,
            },
            "missing_seo": {
                "count": scan.missing_seo_count,
                "missing_title_count": scan.missing_seo_title_count,
                "missing_description_count": scan.missing_seo_desc_count,
                "missing_image_count": scan.missing_seo_image_count,
                "truncated": seo_truncated,
                "samples": missing_seo_samples,
            },
        });

        let encoded = encode_safe_workspace_json(&payload)?;
        if encoded.len() <= MAX_WORKSPACE_DATA_BYTES {
            break encoded;
        }

        let max_len = [
            diag_samples.len(),
            missing_alt_samples.len(),
            missing_loc_samples.len(),
            missing_seo_samples.len(),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        if max_len == 0 {
            break encoded;
        }
        if diag_samples.len() == max_len {
            diag_samples.pop();
            diag_truncated = true;
        } else if missing_alt_samples.len() == max_len {
            missing_alt_samples.pop();
            alt_truncated = true;
        } else if missing_loc_samples.len() == max_len {
            missing_loc_samples.pop();
            loc_truncated = true;
        } else {
            missing_seo_samples.pop();
            seo_truncated = true;
        }
    };

    let text = format!(
        "{workspace_header}\n\n\
         Task: Synthesize the editorial & technical health snapshot below into a concise, \
         prioritized remediation plan (Critical, High, Medium, Low).\n\n\
         {PROMPT_INJECTION_GUARD}\n\n\
         Instructions:\n\
         1. Group findings by severity and impact (validation errors & broken references first, followed by accessibility/alt-text gaps, SEO metadata gaps, and missing multi-site localizations).\n\
         2. For each remediation step, reference the exact Stoke MCP tools (`validate_project`, `check_broken_links`, `update_asset_meta`, `upsert_entry`) and parameterized MCP prompts (`generate_alt_text`, `fill_seo_metadata`, `translate_missing_locales`) with concrete arguments to execute next.\n\
         3. Call `check_broken_links` if you need live rendered link/image verification in addition to static `ProjectValidator` diagnostics.\n\
         4. Highlight any truncated categories so the editor knows the exact total backlog.\n\n\
         <workspace_data>\n\
         {data_json}\n\
         </workspace_data>"
    );

    Ok(GetPromptResult::new(vec![PromptMessage::new_text(Role::User, text)])
        .with_description(
            "Audit project validation, missing alt text, missing localizations, and SEO gaps into a prioritized remediation plan.",
        ))
}

fn diagnostic_matches_scope(
    file: &str,
    collection: Option<&str>,
    site: Option<&str>,
    entry_path_meta: &HashMap<String, (&str, &str)>,
) -> bool {
    if collection.is_none() && site.is_none() {
        return true;
    }
    let norm_file = file.replace('\\', "/");
    if let Some(&(entry_col, entry_site)) = entry_path_meta.get(&norm_file) {
        return collection.is_none_or(|c| c == entry_col) && site.is_none_or(|s| s == entry_site);
    }

    if let Some(col) = collection {
        if let Some(rest) = norm_file.strip_prefix("content/collections/") {
            let file_col = rest.split('/').next().unwrap_or("");
            return file_col == col;
        }
        if let Some(rest) = norm_file.strip_prefix("blueprints/collections/") {
            let file_col = rest.split('/').next().unwrap_or("");
            return file_col == col;
        }
        if let Some(rest) = norm_file.strip_prefix("content/trees/collections/") {
            let file_stem = rest
                .rsplit('/')
                .next()
                .unwrap_or("")
                .strip_suffix(".yaml")
                .unwrap_or("");
            return file_stem == col;
        }
        // Keep shared config/template diagnostics visible if they don't belong to another collection.
        return norm_file == "config/stoke.yaml"
            || norm_file.starts_with(&format!("templates/{col}/"))
            || norm_file.starts_with("templates/layouts/");
    }

    // Site-only filter: keep non-entry diagnostics unless scoped to another site subdirectory.
    true
}
