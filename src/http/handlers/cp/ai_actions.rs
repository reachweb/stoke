//! RBAC + CSRF + rate-limited Control Panel AI action JSON endpoints (`R8.1` Wave 3).
//!
//! All endpoints are mounted inside `cp_routes` under `routing.web(...)` + `CpAuthenticate`
//! (enforcing authenticated CP sessions and `PreventRequestForgery` CSRF verification), enforce
//! fail-closed per-action RBAC BEFORE checking AI configuration or rate limits, return
//! `503 ai_not_configured` when disabled (or `403 ai_capability_disabled` when a workspace
//! capability toggle is off), enforce multi-node shared-store per-user RPM rate limits via
//! [`check_ai_user_rate_limit`], and set `Cache-Control: private, no-store` +
//! `X-Content-Type-Options: nosniff` on every response:
//!
//! - `POST /cp/api/ai/entries/{collection}/{id}/seo` (`entries.edit`)
//! - `POST /cp/api/ai/entries/{collection}/seo/bulk` (`entries.edit`)
//! - `POST /cp/api/ai/entries/{collection}/{id}/translate/{target_site}` (`entries.edit`)
//! - `POST /cp/api/ai/entries/{collection}/translate/bulk` (`entries.edit`)
//! - `POST /cp/api/ai/entries/{collection}/{id}/classify` (`entries.view`)
//! - `POST /cp/api/ai/entries/{collection}/{id}/narrate` (`entries.view` + `assets.upload`)
//! - `POST /cp/api/ai/assets/alt-text` (`assets.edit`)
//! - `POST /cp/api/ai/assets/alt-text/bulk` (`assets.edit`)
//! - `POST /cp/api/ai/assets/transcribe` (`assets.edit`)
//! - `POST /cp/api/ai/assets/generate` (`assets.upload`)

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::http::{Request, Response, StatusCode};
use laravel::routing::Params;
use laravel::workflow::Started;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use stoke_core::models::Entry;
use stoke_core::schema::EntryStatus;
use stoke_media::normalize_asset_rel_path;

use crate::ai::agents::{extract_localizable_source, generate_seo_meta_for_entry};
use crate::ai::classify::{
    ClassifyEntryOptions, DEFAULT_TAXONOMY_THRESHOLD, classify_entry, verify_asset_alt_text,
};
use crate::ai::media::{
    GenerateImageOptions, NarrateEntryOptions, TranscribeAudioOptions, generate_asset_alt_text,
    generate_image_asset, is_alt_text_raster_mime, narrate_entry_audio, narration_asset_stem,
    transcribe_audio_asset,
};
use crate::ai::{AiServiceError, ensure_daily_budget_available};
use crate::compat::ai::{
    AiCapability, ensure_ai_alt_text_enabled, ensure_ai_capability, resolve_live_ai_config,
};
use crate::events::McpActionLogged;
use crate::http::errors::{cp_json_error, cp_json_error_with};
use crate::http::handlers::cp::ai_proposals::{
    entry_is_missing_seo, resolve_entry_seo_field_handles, stage_ai_proposal,
};
use crate::http::handlers::cp::ai_shared::{
    AI_BULK_RATE_LIMIT_ACTION, ai_json_response, bulk_ai_rate_limit_rpm, enforce_ai_rate_limit,
    read_optional_json, read_required_json,
};
use crate::http::handlers::cp::assets::{
    encode_url_path, guess_mime_from_filename, sanitize_folder_rel_path,
};
use crate::http::handlers::cp::entries::{load_user_roles, record_cp_audit, roles_allow_any};
use crate::http::handlers::cp::sites::{find_linked_localizations, walk_to_root_origin};
use crate::models::{Role, User};
use crate::state::AppState;
use crate::workflows::{
    AiBulkAltTextWorkflow, AiBulkSeoMetaWorkflow, AiTranslateEntryWorkflow,
    MAX_BULK_ALT_TEXT_BATCH, MAX_BULK_SEO_BATCH, WORKFLOW_ATTR_MAX_CHARS, truncate_workflow_attr,
};

// ============================================================================
// Request Payloads
// ============================================================================

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct SeoRequestPayload {
    #[serde(default, alias = "stage_proposal")]
    stage_proposal: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BulkAltTextRequestPayload {
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    recursive: Option<bool>,
}

/// Maximum selected source entries accepted per bulk translation dispatch call.
const MAX_BULK_TRANSLATE_ENTRIES: usize = 25;

/// Maximum total `AiTranslateEntryWorkflow` runs dispatched per bulk translation call.
const MAX_BULK_TRANSLATE_DISPATCHES: usize = 50;

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BulkSeoRequestPayload {
    #[serde(default, alias = "entry_ids")]
    entry_ids: Option<Vec<String>>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default, alias = "only_missing")]
    only_missing: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct BulkTranslateRequestPayload {
    #[serde(default, alias = "entry_ids")]
    entry_ids: Vec<String>,
    #[serde(default, alias = "target_sites")]
    target_sites: Option<Vec<String>>,
    #[serde(default, alias = "overwrite_existing")]
    overwrite: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct TranslateRequestPayload {
    #[serde(default, alias = "overwrite_existing")]
    overwrite: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClassifyRequestPayload {
    #[serde(default = "default_true", alias = "include_readiness")]
    include_readiness: bool,
    #[serde(default = "default_true", alias = "include_taxonomies")]
    include_taxonomies: bool,
    #[serde(default = "default_taxonomy_threshold")]
    threshold: f64,
    #[serde(default, alias = "multi_tag")]
    multi_tag: bool,
}

impl Default for ClassifyRequestPayload {
    fn default() -> Self {
        Self {
            include_readiness: true,
            include_taxonomies: true,
            threshold: DEFAULT_TAXONOMY_THRESHOLD,
            multi_tag: false,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct NarrateRequestPayload {
    #[serde(default)]
    voice: Option<String>,
    #[serde(default)]
    instructions: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AltTextRequestPayload {
    path: String,
    #[serde(default)]
    apply: bool,
    #[serde(default)]
    verify: bool,
    #[serde(default, alias = "verify_only")]
    verify_only: bool,
    #[serde(default, alias = "candidate_alt", alias = "alt")]
    candidate_alt: Option<String>,
    #[serde(default)]
    threshold: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TranscribeRequestPayload {
    path: String,
    #[serde(default)]
    language: Option<String>,
    #[serde(default = "default_true")]
    diarize: bool,
    #[serde(default, alias = "save_to_meta")]
    save_to_meta: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenerateImageRequestPayload {
    prompt: String,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default, alias = "reference_path")]
    reference_path: Option<String>,
    #[serde(default)]
    folder: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    alt: Option<String>,
    #[serde(default)]
    caption: Option<String>,
}

const fn default_true() -> bool {
    true
}

const fn default_taxonomy_threshold() -> f64 {
    DEFAULT_TAXONOMY_THRESHOLD
}

// ============================================================================
// Entry AI Action Handlers
// ============================================================================

/// `POST /cp/api/ai/entries/{collection}/{id}/seo` — Generate validated SEO metadata & excerpt (`entries.edit`).
pub async fn entry_seo(
    Params((collection, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let (entry, _roles, effective_ai) = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.edit",
        &["entries.edit"],
        "Generating SEO metadata requires the `entries.edit` permission.",
        None,
        AiCapability::Text,
        "entries.seo",
    )
    .await
    {
        Ok(entry) => entry,
        Err(resp) => return Ok(resp),
    };

    let payload: SeoRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    match generate_seo_meta_for_entry(&state, &entry, &effective_ai).await {
        Ok(result) => {
            let mut proposal_id: Option<i64> = None;
            if payload.stage_proposal {
                let proposal_payload = json!({
                    "expectedEtag": entry.content_hash,
                    "seoTitle": result.meta.seo_title,
                    "seoDescription": result.meta.seo_description,
                    "excerpt": result.meta.excerpt,
                    "suggestedKeywords": result.meta.suggested_keywords,
                    "provider": result.provider,
                    "model": result.model,
                    "totalTokens": result.usage.total_tokens(),
                });
                let payload_str =
                    serde_json::to_string(&proposal_payload).unwrap_or_else(|_| "{}".to_owned());
                let created = stage_ai_proposal(
                    "seo_metadata",
                    entry.id.clone(),
                    Some(entry.collection.clone()),
                    Some(entry.site.clone()),
                    payload_str,
                    Some(user.id),
                )
                .await?;
                proposal_id = Some(created.id);
                let _ = laravel::event::dispatch(McpActionLogged {
                    actor_type: "ai_sdk".to_owned(),
                    actor_id: Some(user.name.clone()),
                    transport: Some("laravel_ai".to_owned()),
                    action: "ai.seo.proposed".to_owned(),
                    target_path: Some(entry.source_path.to_string_lossy().replace('\\', "/")),
                    outcome: "awaiting_approval".to_owned(),
                    duration_ms: None,
                    created_at: chrono::Utc::now().to_rfc3339(),
                })
                .await;
            }

            Ok(ai_json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "entryId": entry.id,
                    "collection": entry.collection,
                    "site": entry.site,
                    "meta": result.meta,
                    "proposalId": proposal_id,
                    "provider": result.provider,
                    "model": result.model,
                    "usage": result.usage,
                }),
            ))
        }
        Err(err) => Ok(err.into_cp_response()),
    }
}

/// `POST /cp/api/ai/entries/{collection}/{id}/translate/{target_site}` — Dispatch durable
/// [`AiTranslateEntryWorkflow`] translating strictly `localizable: true` fields (`entries.edit`).
pub async fn entry_translate(
    Params((collection, id, target_site)): Params<(String, String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let (entry, _roles, _effective_ai) = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.edit",
        &["entries.edit"],
        "Translating entries requires the `entries.edit` permission.",
        None,
        AiCapability::Text,
        "entries.translate",
    )
    .await
    {
        Ok(entry) => entry,
        Err(resp) => return Ok(resp),
    };

    let live_config = state.content_store.config();
    if let Err(err) = ensure_daily_budget_available(&live_config.ai).await {
        return Ok(err.into_cp_response());
    }

    let payload: TranslateRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let graph = state.content_store.load();
    let source = match extract_localizable_source(
        &graph,
        &entry,
        &target_site,
        payload.overwrite,
        live_config.ai.draft_only_policy,
    ) {
        Ok(src) => src,
        Err(err) => return Ok(err.into_cp_response()),
    };
    drop(graph);

    let trimmed_target = target_site.trim().to_owned();
    let unique_key = format!(
        "stoke.ai_translate.{}.{}",
        source.origin_entry_id, trimmed_target
    );

    let started = AiTranslateEntryWorkflow {
        entry_id: entry.id.clone(),
        collection: collection.clone(),
        target_site: trimmed_target.clone(),
        requested_by_user_id: Some(user.id),
        requested_by_name: Some(user.name.clone()),
        overwrite_existing: payload.overwrite,
    }
    .start()
    .unique(unique_key)
    .attribute("entry_id", &source.origin_entry_id)
    .attribute(
        "collection",
        truncate_workflow_attr(&collection, WORKFLOW_ATTR_MAX_CHARS),
    )
    .attribute(
        "target_site",
        truncate_workflow_attr(&trimmed_target, WORKFLOW_ATTR_MAX_CHARS),
    )
    .attribute("owner_user_id", user.id.to_string())
    .await?;

    let (run_id, already_running) = match started {
        Started::Existing(id) => (id, true),
        Started::New(id) | Started::Pending(id) => (id, false),
        other => (other.id(), false),
    };

    record_cp_audit(
        &user,
        "cp.ai.entries.translate",
        Some(entry.source_path.to_string_lossy().replace('\\', "/")),
        Some(format!(
            "Queued AI translation for '{}' ({} -> {}, run={})",
            entry.id, source.source_site, trimmed_target, run_id
        )),
        Some(entry.content_hash.clone()),
        None,
    )
    .await;

    let status_code = if already_running {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };

    Ok(ai_json_response(
        status_code,
        json!({
            "ok": true,
            "workflowRunId": run_id.to_string(),
            "alreadyRunning": already_running,
            "entryId": entry.id,
            "originEntryId": source.origin_entry_id,
            "collection": collection,
            "originSite": source.origin_site,
            "sourceSite": source.source_site,
            "targetSite": trimmed_target,
            "draftOnlyPolicy": live_config.ai.draft_only_policy,
            "status": "queued",
        }),
    ))
}

/// `POST /cp/api/ai/entries/{collection}/seo/bulk` — Dispatch durable [`AiBulkSeoMetaWorkflow`]
/// generating staged `seo_metadata` proposals for selected or missing-SEO entries in `collection`
/// (`entries.edit`, `T10.4`).
pub async fn entry_seo_bulk(
    Params(collection): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["entries.edit"], Some(&collection)) {
        return Ok(ai_forbidden(
            "entries.edit",
            Some(&collection),
            "Generating bulk SEO metadata requires the `entries.edit` permission.",
        ));
    }

    let live_cfg = state.content_store.config();
    let app_cfg = laravel::config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_cfg, &effective_ai, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }
    if let Err(err) = ensure_daily_budget_available(&live_cfg.ai).await {
        return Ok(err.into_cp_response());
    }

    let payload: BulkSeoRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let clean_site = payload
        .site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref site_handle) = clean_site
        && live_cfg.site(site_handle).is_none()
    {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_site",
            format!("Unknown site handle '{site_handle}'."),
        ));
    }

    let cp_prefix = live_cfg.brand.cp_prefix.trim_end_matches('/').to_owned();
    let inbox_url = format!("{cp_prefix}/ai-inbox?tab=seo");

    let target_ids: Vec<String> = {
        let graph = state.content_store.load();
        let Some(collection_cfg) = graph.collections.get(&collection) else {
            return Ok(cp_json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("Collection '{collection}' not found."),
            ));
        };
        if let Some(ref site_handle) = clean_site
            && !collection_cfg.sites.is_empty()
            && !collection_cfg
                .sites
                .iter()
                .any(|allowed| allowed == site_handle)
        {
            return Ok(cp_json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_site",
                format!("Site '{site_handle}' is not enabled for collection '{collection}'."),
            ));
        }

        match payload.entry_ids.as_deref() {
            Some([]) => {
                return Ok(cp_json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_input",
                    "Select at least one entry to generate SEO metadata.",
                ));
            }
            Some(raw_ids) => {
                if raw_ids.len() > MAX_BULK_SEO_BATCH {
                    return Ok(cp_json_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "batch_too_large",
                        format!(
                            "Select at most {MAX_BULK_SEO_BATCH} entries per bulk SEO run (received {}).",
                            raw_ids.len()
                        ),
                    ));
                }
                let only_missing = payload.only_missing.unwrap_or(false);
                let mut seen = HashSet::new();
                let mut ids = Vec::with_capacity(raw_ids.len());
                let mut any_declares_seo_fields = false;
                for raw_id in raw_ids {
                    let id = raw_id.trim();
                    if id.is_empty() {
                        return Ok(cp_json_error(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "invalid_entry",
                            "Entry IDs must not be empty.",
                        ));
                    }
                    let Some(entry) = graph
                        .entries_by_id
                        .get(id)
                        .filter(|e| e.collection == collection)
                    else {
                        return Ok(cp_json_error(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "invalid_entry",
                            format!("Entry '{id}' does not belong to collection '{collection}'."),
                        ));
                    };
                    if let Some(ref site_handle) = clean_site
                        && entry.site != *site_handle
                    {
                        return Ok(cp_json_error(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "invalid_entry",
                            format!("Entry '{id}' does not belong to site '{site_handle}'."),
                        ));
                    }
                    let (title_slot, desc_slot) = resolve_entry_seo_field_handles(&graph, entry);
                    if title_slot.is_none() && desc_slot.is_none() {
                        continue;
                    }
                    any_declares_seo_fields = true;
                    if only_missing && !entry_is_missing_seo(&graph, entry) {
                        continue;
                    }
                    if seen.insert(entry.id.clone()) {
                        ids.push(entry.id.clone());
                    }
                }
                if ids.is_empty() && !any_declares_seo_fields {
                    return Ok(cp_json_error(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "no_seo_fields",
                        "Selected entries' blueprints declare no SEO fields.",
                    ));
                }
                ids
            }
            None => {
                let only_missing = payload.only_missing.unwrap_or(true);
                let mut candidates: Vec<&Arc<Entry>> = graph
                    .entries_by_id
                    .values()
                    .filter(|entry| {
                        if entry.collection != collection
                            || !clean_site.as_deref().is_none_or(|s| entry.site == s)
                        {
                            return false;
                        }
                        let (title_slot, desc_slot) =
                            resolve_entry_seo_field_handles(&graph, entry);
                        if title_slot.is_none() && desc_slot.is_none() {
                            return false;
                        }
                        !only_missing || entry_is_missing_seo(&graph, entry)
                    })
                    .collect();
                candidates.sort_by(|a, b| {
                    a.site
                        .cmp(&b.site)
                        .then_with(|| a.slug.cmp(&b.slug))
                        .then_with(|| a.id.cmp(&b.id))
                });
                candidates
                    .into_iter()
                    .take(MAX_BULK_SEO_BATCH)
                    .map(|entry| entry.id.clone())
                    .collect()
            }
        }
    };

    if target_ids.is_empty() {
        return Ok(ai_json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "totalCount": 0,
                "collection": collection,
                "site": clean_site,
                "status": "empty",
                "inboxUrl": inbox_url,
                "message": "No entries missing SEO metadata found in this scope.",
            }),
        ));
    }

    let bulk_rpm = bulk_ai_rate_limit_rpm(live_cfg.ai.rate_limit_rpm);
    if let Err(resp) = enforce_ai_rate_limit(user.id, AI_BULK_RATE_LIMIT_ACTION, bulk_rpm).await {
        return Ok(resp);
    }

    let total_count = target_ids.len();
    let unique_key = compute_bulk_seo_unique_key(&collection, &target_ids);

    let mut pending = AiBulkSeoMetaWorkflow {
        collection: collection.clone(),
        site: clean_site.clone(),
        entry_ids: target_ids,
        requested_by_user_id: user.id,
        requested_by_name: user.name.clone(),
    }
    .start()
    .unique(unique_key)
    .attribute("owner_user_id", user.id.to_string())
    .attribute(
        "collection",
        truncate_workflow_attr(&collection, WORKFLOW_ATTR_MAX_CHARS),
    )
    .attribute("total_items", total_count.to_string())
    .attribute("processed_items", "0")
    .attribute("succeeded_items", "0")
    .attribute("failed_items", "0")
    .attribute("total_tokens", "0")
    .attribute("status", "queued");
    if let Some(ref site_handle) = clean_site {
        pending = pending.attribute(
            "site",
            truncate_workflow_attr(site_handle, WORKFLOW_ATTR_MAX_CHARS),
        );
    }

    let started = pending.await?;
    let (run_id, already_running) = match started {
        Started::Existing(id) => (id, true),
        Started::New(id) | Started::Pending(id) => (id, false),
        other => (other.id(), false),
    };

    let audit_summary = json!({
        "collection": collection,
        "site": clean_site,
        "total_items": total_count,
        "workflow_run_id": run_id.to_string(),
        "already_running": already_running,
        "requested_by": user.name,
    });
    record_cp_audit(
        &user,
        "cp.ai.entries.seo_bulk",
        Some(format!("content/collections/{collection}")),
        Some(audit_summary.to_string()),
        None,
        None,
    )
    .await;

    if !already_running {
        let _ = laravel::event::dispatch(McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id: Some(user.name.clone()),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.seo.queued".to_owned(),
            target_path: Some(format!("content/collections/{collection}")),
            outcome: "ok".to_owned(),
            duration_ms: None,
            created_at: Utc::now().to_rfc3339(),
        })
        .await;
    }

    let status_code = if already_running {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    let noun = if total_count == 1 { "entry" } else { "entries" };
    let message = if already_running {
        format!("A bulk SEO metadata batch for these {total_count} {noun} is already running.")
    } else {
        format!(
            "Queued SEO metadata generation for {total_count} {noun}. Review and approve proposals in AI / MCP Inbox."
        )
    };

    Ok(ai_json_response(
        status_code,
        json!({
            "ok": true,
            "workflowRunId": run_id.to_string(),
            "alreadyRunning": already_running,
            "totalCount": total_count,
            "collection": collection,
            "site": clean_site,
            "status": "queued",
            "inboxUrl": inbox_url,
            "message": message,
        }),
    ))
}

/// `POST /cp/api/ai/entries/{collection}/translate/bulk` — Dispatch deduplicated durable
/// [`AiTranslateEntryWorkflow`] runs for missing configured locales across selected entries
/// (`entries.edit`, `T10.4`).
pub async fn entry_translate_bulk(
    Params(collection): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["entries.edit"], Some(&collection)) {
        return Ok(ai_forbidden(
            "entries.edit",
            Some(&collection),
            "Translating entries requires the `entries.edit` permission.",
        ));
    }

    let live_cfg = state.content_store.config();
    let app_cfg = laravel::config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_cfg, &effective_ai, AiCapability::Text) {
        return Ok(err.into_cp_response());
    }
    if let Err(err) = ensure_daily_budget_available(&live_cfg.ai).await {
        return Ok(err.into_cp_response());
    }

    let payload: BulkTranslateRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    if payload.entry_ids.is_empty() {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
            "Select at least one entry to translate.",
        ));
    }
    if payload.entry_ids.len() > MAX_BULK_TRANSLATE_ENTRIES {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "batch_too_large",
            format!(
                "Select at most {MAX_BULK_TRANSLATE_ENTRIES} entries per bulk translation request (received {}).",
                payload.entry_ids.len()
            ),
        ));
    }

    struct PlannedTranslation {
        entry_id: String,
        origin_entry_id: String,
        target_site: String,
    }

    let mut planned: Vec<PlannedTranslation> = Vec::new();
    let mut skipped_count: usize = 0;
    let mut failed_count: usize = 0;

    {
        let graph = state.content_store.load();
        let Some(collection_cfg) = graph.collections.get(&collection) else {
            return Ok(cp_json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("Collection '{collection}' not found."),
            ));
        };

        let allowed_sites: Vec<String> = live_cfg
            .sites
            .iter()
            .map(|s| s.handle.clone())
            .filter(|handle| {
                collection_cfg.sites.is_empty()
                    || collection_cfg.sites.iter().any(|allowed| allowed == handle)
            })
            .collect();

        let candidate_sites: Vec<String> = match payload.target_sites.as_deref() {
            Some(requested) if !requested.is_empty() => {
                let mut seen_sites = HashSet::new();
                let mut validated = Vec::with_capacity(requested.len());
                for raw in requested {
                    let handle = raw.trim();
                    if handle.is_empty() || !allowed_sites.iter().any(|a| a == handle) {
                        return Ok(cp_json_error(
                            StatusCode::UNPROCESSABLE_ENTITY,
                            "invalid_site",
                            format!(
                                "Site '{handle}' is not enabled for collection '{collection}'."
                            ),
                        ));
                    }
                    if seen_sites.insert(handle.to_owned()) {
                        validated.push(handle.to_owned());
                    }
                }
                validated
            }
            _ => allowed_sites,
        };

        let mut seen_entries = HashSet::new();
        let mut selected_entries: Vec<Arc<Entry>> = Vec::with_capacity(payload.entry_ids.len());
        for raw_id in &payload.entry_ids {
            let id = raw_id.trim();
            if id.is_empty() {
                return Ok(cp_json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_entry",
                    "Entry IDs must not be empty.",
                ));
            }
            let Some(entry) = graph
                .entries_by_id
                .get(id)
                .filter(|e| e.collection == collection)
                .cloned()
            else {
                return Ok(cp_json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_entry",
                    format!("Entry '{id}' does not belong to collection '{collection}'."),
                ));
            };
            if seen_entries.insert(entry.id.clone()) {
                selected_entries.push(entry);
            }
        }

        let mut seen_pairs: HashSet<(String, String)> = HashSet::new();

        for entry in selected_entries {
            let root_origin = walk_to_root_origin(&graph, &entry);
            let linked = find_linked_localizations(&graph, &collection, &root_origin.id);

            for target_site in &candidate_sites {
                if *target_site == entry.site {
                    continue;
                }
                if let Some(existing_loc) = linked.iter().find(|loc| loc.site == *target_site) {
                    let is_live = matches!(
                        existing_loc.status,
                        EntryStatus::Published | EntryStatus::Scheduled
                    );
                    if !payload.overwrite || is_live {
                        skipped_count += 1;
                        continue;
                    }
                }

                if planned.len() >= MAX_BULK_TRANSLATE_DISPATCHES {
                    skipped_count += 1;
                    continue;
                }

                match extract_localizable_source(
                    &graph,
                    &entry,
                    target_site,
                    payload.overwrite,
                    live_cfg.ai.draft_only_policy,
                ) {
                    Ok(source) => {
                        if !seen_pairs.insert((source.origin_entry_id.clone(), target_site.clone()))
                        {
                            skipped_count += 1;
                            continue;
                        }
                        planned.push(PlannedTranslation {
                            entry_id: entry.id.clone(),
                            origin_entry_id: source.origin_entry_id,
                            target_site: target_site.clone(),
                        });
                    }
                    Err(AiServiceError::Conflict { .. }) => {
                        skipped_count += 1;
                    }
                    Err(_) => {
                        failed_count += 1;
                    }
                }
            }
        }
    }

    if !planned.is_empty() {
        let bulk_rpm = bulk_ai_rate_limit_rpm(live_cfg.ai.rate_limit_rpm);
        if let Err(resp) =
            enforce_ai_rate_limit(user.id, AI_BULK_RATE_LIMIT_ACTION, bulk_rpm).await
        {
            return Ok(resp);
        }
    }

    let mut queued_count: usize = 0;
    let mut already_running_count: usize = 0;
    let mut runs: Vec<Value> = Vec::with_capacity(planned.len());

    for plan in planned {
        let unique_key = format!(
            "stoke.ai_translate.{}.{}",
            plan.origin_entry_id, plan.target_site
        );
        let start_res = AiTranslateEntryWorkflow {
            entry_id: plan.entry_id.clone(),
            collection: collection.clone(),
            target_site: plan.target_site.clone(),
            requested_by_user_id: Some(user.id),
            requested_by_name: Some(user.name.clone()),
            overwrite_existing: payload.overwrite,
        }
        .start()
        .unique(unique_key)
        .attribute("entry_id", &plan.origin_entry_id)
        .attribute(
            "collection",
            truncate_workflow_attr(&collection, WORKFLOW_ATTR_MAX_CHARS),
        )
        .attribute(
            "target_site",
            truncate_workflow_attr(&plan.target_site, WORKFLOW_ATTR_MAX_CHARS),
        )
        .attribute("owner_user_id", user.id.to_string())
        .await;
        match start_res {
            Ok(started) => {
                let (run_id, already_running) = match started {
                    Started::Existing(id) => (id, true),
                    Started::New(id) | Started::Pending(id) => (id, false),
                    other => (other.id(), false),
                };
                if already_running {
                    already_running_count += 1;
                } else {
                    queued_count += 1;
                }
                runs.push(json!({
                    "entryId": plan.entry_id,
                    "targetSite": plan.target_site,
                    "workflowRunId": run_id.to_string(),
                    "alreadyRunning": already_running,
                }));
            }
            Err(err) => {
                tracing::warn!(
                    target: "stoke::ai::translate_bulk",
                    entry_id = %plan.entry_id,
                    target_site = %plan.target_site,
                    error = %err,
                    "failed to dispatch bulk translation workflow"
                );
                failed_count += 1;
            }
        }
    }

    let audit_summary = json!({
        "collection": collection,
        "queued": queued_count,
        "already_running": already_running_count,
        "skipped": skipped_count,
        "failed": failed_count,
        "requested_by": user.name,
    });
    record_cp_audit(
        &user,
        "cp.ai.entries.translate_bulk",
        Some(format!("content/collections/{collection}")),
        Some(audit_summary.to_string()),
        None,
        None,
    )
    .await;

    if queued_count > 0 {
        let _ = laravel::event::dispatch(McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id: Some(user.name.clone()),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.translate.queued".to_owned(),
            target_path: Some(format!("content/collections/{collection}")),
            outcome: "ok".to_owned(),
            duration_ms: None,
            created_at: Utc::now().to_rfc3339(),
        })
        .await;
    }

    let cp_prefix = live_cfg.brand.cp_prefix.trim_end_matches('/');
    let status_code = if queued_count > 0 {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };

    Ok(ai_json_response(
        status_code,
        json!({
            "ok": true,
            "queuedCount": queued_count,
            "alreadyRunningCount": already_running_count,
            "skippedCount": skipped_count,
            "failedCount": failed_count,
            "runs": runs,
            "inboxUrl": format!("{cp_prefix}/ai-inbox?tab=drafts"),
        }),
    ))
}

/// `POST /cp/api/ai/entries/{collection}/{id}/classify` — Evaluate [`EditorialReadiness`] and
/// confidence-thresholded auto-taxonomy suggestions (`entries.view`).
pub async fn entry_classify(
    Params((collection, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let (entry, _roles, effective_ai) = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.view",
        &["entries.view", "entries.edit", "entries.publish"],
        "Classifying entries requires the `entries.view` permission.",
        None,
        AiCapability::Classification,
        "entries.classify",
    )
    .await
    {
        Ok(entry) => entry,
        Err(resp) => return Ok(resp),
    };

    let payload: ClassifyRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    if !payload.include_readiness && !payload.include_taxonomies {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_input",
            "Enable at least one of `includeReadiness` or `includeTaxonomies`.",
        ));
    }

    let opts = ClassifyEntryOptions {
        include_readiness: payload.include_readiness,
        include_taxonomies: payload.include_taxonomies,
        threshold: payload.threshold,
        multi_tag: payload.multi_tag,
    };

    match classify_entry(&state, &entry, opts, &effective_ai).await {
        Ok(report) => Ok(ai_json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "entryId": report.entry_id,
                "collection": report.collection,
                "site": report.site,
                "readiness": report.readiness,
                "taxonomies": report.taxonomies,
                "provider": report.provider,
                "model": report.model,
                "usage": report.usage,
            }),
        )),
        Err(err) => Ok(err.into_cp_response()),
    }
}

/// `POST /cp/api/ai/entries/{collection}/{id}/narrate` — Synthesize article audio narration and
/// store via `MediaService` (`entries.view` + `assets.upload`).
pub async fn entry_narrate(
    Params((collection, id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let (entry, roles, effective_ai) = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.view",
        &["entries.view", "entries.edit", "entries.publish"],
        "Narrating entries requires the `entries.view` permission.",
        Some((
            "assets.upload",
            &["assets.upload", "assets.manage"],
            "Saving audio narrations requires the `assets.upload` permission.",
        )),
        AiCapability::Audio,
        "entries.narrate",
    )
    .await
    {
        Ok(res) => res,
        Err(resp) => return Ok(resp),
    };

    // Overwriting an existing deterministic narration asset requires `assets.edit` or
    // `assets.manage`, matching `POST /cp/assets/upload` (`replacePath`).
    if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None)
        && narration_target_exists(&state, &entry).await
    {
        return Ok(ai_forbidden(
            "assets.edit",
            None,
            "Overwriting an existing audio narration asset requires the `assets.edit` permission.",
        ));
    }

    let payload: NarrateRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let opts = NarrateEntryOptions {
        voice: payload.voice,
        instructions: payload.instructions,
    };

    match narrate_entry_audio(&state, &entry, opts, &effective_ai).await {
        Ok(result) => {
            record_cp_audit(
                &user,
                "cp.ai.entries.narrate",
                Some(result.path.clone()),
                Some(format!(
                    "Generated audio narration for '{}' -> '{}' ({} bytes)",
                    entry.id, result.path, result.bytes
                )),
                None,
                None,
            )
            .await;

            state
                .auto_commit_media_if_enabled(
                    &[result.path.as_str()],
                    "upload",
                    &result.path,
                    &stoke_git::GitAuthor::new(&user.name, &user.email),
                )
                .await;

            Ok(ai_json_response(
                StatusCode::CREATED,
                json!({
                    "ok": true,
                    "entryId": result.entry_id,
                    "collection": result.collection,
                    "site": result.site,
                    "path": result.path,
                    "url": result.url,
                    "mimeType": result.mime_type,
                    "bytes": result.bytes,
                    "provider": result.provider,
                    "model": result.model,
                    "usage": result.usage,
                }),
            ))
        }
        Err(err) => Ok(err.into_cp_response()),
    }
}

// ============================================================================
// Asset AI Action Handlers
// ============================================================================

/// `POST /cp/api/ai/assets/alt-text` — Generate (and/or verify) raster asset alt text & caption
/// (`assets.edit`).
pub async fn asset_alt_text(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
        return Ok(ai_forbidden(
            "assets.edit",
            None,
            "Generating or verifying asset alt text requires the `assets.edit` permission.",
        ));
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if !live_config.ai.enabled {
        // Fail closed with 503 ai_not_configured immediately when AI is disabled globally,
        // before parsing request body details.
        if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, AiCapability::Text) {
            return Ok(err.into_cp_response());
        }
    }

    let payload: AltTextRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    if payload.verify_only {
        if let Err(err) =
            ensure_ai_capability(&live_config, &effective_ai, AiCapability::Classification)
        {
            return Ok(err.into_cp_response());
        }
    } else {
        if let Err(err) = ensure_ai_alt_text_enabled(&live_config, &effective_ai) {
            return Ok(err.into_cp_response());
        }
        if payload.verify
            && let Err(err) =
                ensure_ai_capability(&live_config, &effective_ai, AiCapability::Classification)
        {
            return Ok(err.into_cp_response());
        }
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "assets.alt_text", live_config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    if payload.verify_only {
        return match verify_asset_alt_text(
            &state,
            &payload.path,
            payload.candidate_alt.as_deref(),
            payload.threshold,
            &effective_ai,
        )
        .await
        {
            Ok(verification) => Ok(ai_json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "path": verification.path,
                    "verification": verification,
                }),
            )),
            Err(err) => Ok(err.into_cp_response()),
        };
    }

    let generated =
        match generate_asset_alt_text(&state, &payload.path, payload.apply, &effective_ai).await {
            Ok(res) => res,
            Err(err) => return Ok(err.into_cp_response()),
        };

    if generated.applied {
        record_cp_audit(
            &user,
            "cp.ai.assets.alt_text",
            Some(generated.path.clone()),
            Some(format!("Updated AI alt text on '{}'", generated.path)),
            None,
            generated
                .meta
                .as_ref()
                .and_then(|m| m.content_hash.clone()),
        )
        .await;

        state
            .auto_commit_media_if_enabled(
                &[generated.path.as_str()],
                "update",
                &generated.path,
                &stoke_git::GitAuthor::new(&user.name, &user.email),
            )
            .await;
    }

    let verification = if payload.verify {
        match verify_asset_alt_text(
            &state,
            &generated.path,
            Some(&generated.alt),
            payload.threshold,
            &effective_ai,
        )
        .await
        {
            Ok(v) => Some(v),
            Err(err) => return Ok(err.into_cp_response()),
        }
    } else {
        None
    };

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "path": generated.path,
            "alt": generated.alt,
            "caption": generated.caption,
            "applied": generated.applied,
            "verification": verification,
            "provider": generated.provider,
            "model": generated.model,
            "usage": generated.usage,
        }),
    ))
}

/// `POST /cp/api/ai/assets/alt-text/bulk` — Dispatches a durable [`AiBulkAltTextWorkflow`]
/// generating alt-text proposals for up to 50 missing-alt or selected raster assets and staging
/// them in `ai_proposals` for human approval in AI / MCP Inbox without mutating `.meta/*.yaml`
/// sidecar files (`assets.edit`, `frame:dcogwqss4l`, `T10.3`).
pub async fn asset_alt_text_bulk(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
        return Ok(ai_forbidden(
            "assets.edit",
            None,
            "Generating asset alt text requires the `assets.edit` permission.",
        ));
    }

    let live_cfg = state.content_store.config();
    let app_cfg = laravel::config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_alt_text_enabled(&live_cfg, &effective_ai) {
        return Ok(err.into_cp_response());
    }

    if let Err(err) = ensure_daily_budget_available(&live_cfg.ai).await {
        return Ok(err.into_cp_response());
    }

    let payload: BulkAltTextRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    if payload.paths.len() > MAX_BULK_ALT_TEXT_BATCH {
        return Ok(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "batch_too_large",
            format!(
                "Select at most {MAX_BULK_ALT_TEXT_BATCH} images per bulk alt-text run (received {}).",
                payload.paths.len()
            ),
        ));
    }

    let clean_language = match payload
        .language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(lang) => {
            if lang.len() > 16
                || !lang
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Ok(cp_json_error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_language",
                    "Language must be a valid BCP-47 / ISO-639 code (e.g. 'en', 'fr-FR').",
                ));
            }
            Some(lang.to_owned())
        }
        None => None,
    };

    let folder = match sanitize_folder_rel_path(payload.folder.as_deref().unwrap_or("")) {
        Ok(f) => f,
        Err(msg) => {
            return Ok(cp_json_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid_folder",
                msg,
            ));
        }
    };

    let mut targets: Vec<String> = Vec::new();
    let mut seen_targets: HashSet<String> = HashSet::new();
    let use_selected = payload
        .scope
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case("selected"))
        || !payload.paths.is_empty();

    if use_selected {
        for raw in &payload.paths {
            let Ok(norm) = normalize_asset_rel_path(raw) else {
                continue;
            };
            if seen_targets.insert(norm.clone()) {
                targets.push(norm);
            }
            if targets.len() >= MAX_BULK_ALT_TEXT_BATCH {
                break;
            }
        }
    } else {
        let recursive = payload.recursive.unwrap_or(true);
        let items = match state.media_service.list_folder(&folder, recursive).await {
            Ok(items) => items,
            Err(err) => {
                tracing::error!(error = %err, folder = %folder, "failed listing assets for bulk alt text");
                return Ok(cp_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "storage_list_failed",
                    "Could not scan asset folder for missing alt text.",
                ));
            }
        };
        for item in items {
            let filename = item.path.rsplit('/').next().unwrap_or(&item.path);
            let mime = item
                .meta
                .as_ref()
                .map(|m| m.mime.as_str())
                .unwrap_or_else(|| guess_mime_from_filename(filename));
            let has_alt = item
                .meta
                .as_ref()
                .and_then(|m| m.alt.as_deref())
                .is_some_and(|s| !s.trim().is_empty());
            if is_alt_text_raster_mime(mime) && !has_alt && seen_targets.insert(item.path.clone()) {
                targets.push(item.path);
                if targets.len() >= MAX_BULK_ALT_TEXT_BATCH {
                    break;
                }
            }
        }
    }

    let cp_prefix = live_cfg.brand.cp_prefix.trim_end_matches('/');
    let inbox_url = format!("{cp_prefix}/ai-inbox?tab=alt-text");

    if targets.is_empty() {
        return Ok(ai_json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "totalCount": 0,
                "stagedCount": 0,
                "failedCount": 0,
                "status": "empty",
                "inboxUrl": inbox_url,
                "message": "No raster images without alt text found in this scope.",
            }),
        ));
    }

    // Scale bulk dispatch RPM down strictly by 50 using the shared per-user bulk bucket so bulk
    // dispatches cannot amplify `ai.rate_limit_rpm` (only consumed once targets are non-empty).
    let bulk_rpm = bulk_ai_rate_limit_rpm(live_cfg.ai.rate_limit_rpm);
    if let Err(resp) = enforce_ai_rate_limit(user.id, AI_BULK_RATE_LIMIT_ACTION, bulk_rpm).await {
        return Ok(resp);
    }

    let folder_label = if use_selected {
        derive_common_asset_folder(&targets).unwrap_or_else(|| "selected".to_owned())
    } else if folder.is_empty() {
        "assets".to_owned()
    } else {
        folder
    };
    let total_count = targets.len();
    let unique_key = compute_bulk_alt_unique_key(clean_language.as_deref(), &targets);

    let started = AiBulkAltTextWorkflow {
        paths: targets,
        folder: folder_label.clone(),
        language: clean_language,
        requested_by_user_id: user.id,
        requested_by_name: user.name.clone(),
    }
    .start()
    .unique(unique_key)
    .attribute("owner_user_id", user.id.to_string())
    .attribute(
        "folder",
        truncate_workflow_attr(&folder_label, WORKFLOW_ATTR_MAX_CHARS),
    )
    .attribute("total_items", total_count.to_string())
    .attribute("processed_items", "0")
    .attribute("succeeded_items", "0")
    .attribute("failed_items", "0")
    .attribute("total_tokens", "0")
    .attribute("status", "queued")
    .await?;

    let (run_id, already_running) = match started {
        Started::Existing(id) => (id, true),
        Started::New(id) | Started::Pending(id) => (id, false),
        other => (other.id(), false),
    };

    let summary_json = json!({
        "folder": folder_label,
        "total_items": total_count,
        "workflow_run_id": run_id.to_string(),
        "already_running": already_running,
        "requested_by": user.name,
    });
    record_cp_audit(
        &user,
        "cp.ai.assets.alt_text_bulk",
        Some(folder_label.clone()),
        Some(summary_json.to_string()),
        None,
        None,
    )
    .await;

    if !already_running {
        let _ = laravel::event::dispatch(McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id: Some(user.name.clone()),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.alt_text.queued".to_owned(),
            target_path: Some(folder_label.clone()),
            outcome: "ok".to_owned(),
            duration_ms: None,
            created_at: Utc::now().to_rfc3339(),
        })
        .await;
    }

    let status_code = if already_running {
        StatusCode::OK
    } else {
        StatusCode::ACCEPTED
    };
    let noun = if total_count == 1 { "image" } else { "images" };
    let message = if already_running {
        format!("A bulk alt-text batch for these {total_count} {noun} is already running.")
    } else {
        format!(
            "Queued alt-text generation for {total_count} {noun}. Track progress and approve in AI / MCP Inbox."
        )
    };

    Ok(ai_json_response(
        status_code,
        json!({
            "ok": true,
            "workflowRunId": run_id.to_string(),
            "alreadyRunning": already_running,
            "totalCount": total_count,
            "folder": folder_label,
            "status": "queued",
            "inboxUrl": inbox_url,
            "message": message,
        }),
    ))
}

/// `POST /cp/api/ai/assets/transcribe` — Transcribe stored audio asset with optional speaker
/// diarization and `.meta/*.yaml` persistence (`assets.edit`).
pub async fn asset_transcribe(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
        return Ok(ai_forbidden(
            "assets.edit",
            None,
            "Transcribing audio assets requires the `assets.edit` permission.",
        ));
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) =
        ensure_ai_capability(&live_config, &effective_ai, AiCapability::Transcription)
    {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "assets.transcribe", live_config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let payload: TranscribeRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let opts = TranscribeAudioOptions {
        language: payload.language,
        diarize: payload.diarize,
        save_to_meta: payload.save_to_meta,
    };

    match transcribe_audio_asset(&state, &payload.path, opts, &effective_ai).await {
        Ok(result) => {
            if result.saved_to_meta {
                record_cp_audit(
                    &user,
                    "cp.ai.assets.transcribe",
                    Some(result.path.clone()),
                    Some(format!(
                        "Saved AI transcript to sidecar for '{}' ({} segment(s))",
                        result.path,
                        result.segments.len()
                    )),
                    None,
                    None,
                )
                .await;

                state
                    .auto_commit_media_if_enabled(
                        &[result.path.as_str()],
                        "update",
                        &result.path,
                        &stoke_git::GitAuthor::new(&user.name, &user.email),
                    )
                    .await;
            }

            Ok(ai_json_response(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "path": result.path,
                    "text": result.text,
                    "segments": result.segments,
                    "savedToMeta": result.saved_to_meta,
                    "provider": result.provider,
                    "model": result.model,
                    "usage": result.usage,
                }),
            ))
        }
        Err(err) => Ok(err.into_cp_response()),
    }
}

/// `POST /cp/api/ai/assets/generate` — Generate an AI image, validate via `stoke-media` sniff +
/// pixel-count caps, and save with `.meta/*.yaml` (`assets.upload`).
pub async fn asset_generate(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["assets.upload", "assets.manage"], None) {
        return Ok(ai_forbidden(
            "assets.upload",
            None,
            "Generating AI image assets requires the `assets.upload` permission.",
        ));
    }

    let app_cfg = laravel::config();
    let live_config = state.content_store.config();
    let effective_ai = match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config) {
        Ok(ai) => ai,
        Err(err) => return Ok(err.into_cp_response()),
    };
    if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, AiCapability::Images) {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "assets.generate", live_config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    let payload: GenerateImageRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let opts = GenerateImageOptions {
        prompt: payload.prompt,
        size: payload.size,
        quality: payload.quality,
        reference_path: payload.reference_path,
        folder: payload.folder,
        filename: payload.filename,
        alt: payload.alt,
        caption: payload.caption,
    };

    match generate_image_asset(&state, opts, &effective_ai).await {
        Ok(result) => {
            record_cp_audit(
                &user,
                "cp.ai.assets.generate",
                Some(result.path.clone()),
                Some(format!(
                    "Generated AI image '{}' ({} bytes)",
                    result.path, result.bytes
                )),
                None,
                None,
            )
            .await;

            state
                .auto_commit_media_if_enabled(
                    &[result.path.as_str()],
                    "upload",
                    &result.path,
                    &stoke_git::GitAuthor::new(&user.name, &user.email),
                )
                .await;

            let cp_prefix = live_config.brand.cp_prefix.trim_end_matches('/');
            let cp_preview_url = format!("{cp_prefix}/assets/file/{}", encode_url_path(&result.path));

            Ok(ai_json_response(
                StatusCode::CREATED,
                json!({
                    "ok": true,
                    "path": result.path,
                    "url": cp_preview_url,
                    "publicUrl": result.url,
                    "mimeType": result.mime_type,
                    "width": result.width,
                    "height": result.height,
                    "bytes": result.bytes,
                    "alt": result.alt,
                    "caption": result.caption,
                    "credit": result.credit,
                    "provider": result.provider,
                    "model": result.model,
                    "usage": result.usage,
                }),
            ))
        }
        Err(err) => Ok(err.into_cp_response()),
    }
}

// ============================================================================
// Shared HTTP Helpers
// ============================================================================

fn derive_common_asset_folder(targets: &[String]) -> Option<String> {
    let mut common: Option<Vec<&str>> = None;
    for target in targets {
        let parent = target.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        if parent.is_empty() {
            return None;
        }
        let segments: Vec<&str> = parent.split('/').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            return None;
        }
        match &mut common {
            None => common = Some(segments),
            Some(prefix) => {
                let matched = prefix
                    .iter()
                    .zip(segments.iter())
                    .take_while(|(a, b)| a == b)
                    .count();
                prefix.truncate(matched);
                if prefix.is_empty() {
                    return None;
                }
            }
        }
    }
    common
        .filter(|parts| !parts.is_empty())
        .map(|parts| parts.join("/"))
}

fn compute_bulk_alt_unique_key(language: Option<&str>, targets: &[String]) -> String {
    let mut sorted = targets.to_vec();
    sorted.sort();
    let mut hasher = blake3::Hasher::new();
    hasher.update(language.unwrap_or("").as_bytes());
    for target in sorted {
        hasher.update(b"\0");
        hasher.update(target.as_bytes());
    }
    let digest = hasher.finalize().to_hex();
    format!("stoke.ai_bulk_alt_text.{}", &digest[..32])
}

fn compute_bulk_seo_unique_key(collection: &str, entry_ids: &[String]) -> String {
    let mut sorted = entry_ids.to_vec();
    sorted.sort();
    let mut hasher = blake3::Hasher::new();
    hasher.update(collection.as_bytes());
    for id in sorted {
        hasher.update(b"\0");
        hasher.update(id.as_bytes());
    }
    let digest = hasher.finalize().to_hex();
    format!("stoke.ai_bulk_seo.{}", &digest[..32])
}

fn ai_forbidden(permission: &str, scope: Option<&str>, message: &str) -> Response {
    let mut extra = Map::new();
    extra.insert("permission".to_owned(), Value::String(permission.to_owned()));
    if let Some(s) = scope {
        extra.insert("scope".to_owned(), Value::String(s.to_owned()));
    }
    cp_json_error_with(StatusCode::FORBIDDEN, "forbidden", message, extra)
}

/// Checks whether any deterministic audio narration file for `entry` already exists on disk.
async fn narration_target_exists(state: &AppState, entry: &Entry) -> bool {
    let live_config = state.content_store.config();
    let stem = narration_asset_stem(&live_config, entry);

    for ext in ["mp3", "wav", "ogg", "flac", "m4a", "weba"] {
        let candidate = format!("{stem}.{ext}");
        if state
            .media_service
            .disk()
            .exists(&candidate)
            .await
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

/// Shared fail-closed preamble for `/cp/api/ai/entries/*` handlers enforcing strict ordering:
/// 1. Collection-scoped entry RBAC (+ optional secondary permission, e.g. `assets.upload`)
/// 2. AI capability availability (`503 ai_not_configured` / `403 ai_capability_disabled`)
/// 3. Multi-node per-user rate limiting (`429 too_many_requests`)
/// 4. Collection + entry resolution (`404 not_found`)
#[allow(clippy::too_many_arguments)]
async fn authorize_and_load_entry(
    state: &AppState,
    user: &User,
    collection: &str,
    id: &str,
    entry_permission_label: &str,
    allowed_entry_permissions: &[&str],
    entry_denied_msg: &str,
    extra_permission: Option<(&str, &[&str], &str)>,
    capability: AiCapability,
    rate_limit_action: &str,
) -> Result<(Arc<Entry>, Vec<Role>, Ai), Response> {
    let roles = load_user_roles(user).await;
    if !roles_allow_any(user, &roles, allowed_entry_permissions, Some(collection)) {
        return Err(ai_forbidden(
            entry_permission_label,
            Some(collection),
            entry_denied_msg,
        ));
    }
    if let Some((perm_label, allowed_perms, denied_msg)) = extra_permission
        && !roles_allow_any(user, &roles, allowed_perms, None)
    {
        return Err(ai_forbidden(perm_label, None, denied_msg));
    }

    let live_config = state.content_store.config();
    let app_cfg = laravel::config();
    let effective_ai = resolve_live_ai_config(app_cfg.section::<Ai>(), &live_config)
        .map_err(|err| err.into_cp_response())?;
    if let Err(err) = ensure_ai_capability(&live_config, &effective_ai, capability) {
        return Err(err.into_cp_response());
    }

    enforce_ai_rate_limit(user.id, rate_limit_action, live_config.ai.rate_limit_rpm).await?;

    let graph = state.content_store.load();
    if !graph.collections.contains_key(collection) {
        return Err(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("Collection '{collection}' not found."),
        ));
    }
    let entry = graph
        .entries_by_id
        .get(id)
        .filter(|e| e.collection == collection)
        .cloned()
        .ok_or_else(|| {
            cp_json_error(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("Entry '{id}' not found in collection '{collection}'."),
            )
        })?;
    Ok((entry, roles, effective_ai))
}
