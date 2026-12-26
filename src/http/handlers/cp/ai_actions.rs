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
//! - `POST /cp/api/ai/entries/{collection}/{id}/translate/{target_site}` (`entries.edit`)
//! - `POST /cp/api/ai/entries/{collection}/{id}/classify` (`entries.view`)
//! - `POST /cp/api/ai/entries/{collection}/{id}/narrate` (`entries.view` + `assets.upload`)
//! - `POST /cp/api/ai/assets/alt-text` (`assets.edit`)
//! - `POST /cp/api/ai/assets/transcribe` (`assets.edit`)
//! - `POST /cp/api/ai/assets/generate` (`assets.upload`)

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::cache;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{Request, Response, StatusCode};
use laravel::model::create;
use laravel::routing::Params;
use laravel::time::ToSpan;
use laravel::workflow::Started;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use stoke_core::models::Entry;
use stoke_media::normalize_asset_rel_path;

use crate::ai::agents::{extract_localizable_source, generate_seo_meta_for_entry};
use crate::ai::classify::{
    ClassifyEntryOptions, DEFAULT_TAXONOMY_THRESHOLD, classify_entry, verify_asset_alt_text,
};
use crate::ai::media::{
    GenerateImageOptions, NarrateEntryOptions, TranscribeAudioOptions, generate_asset_alt_text,
    generate_asset_alt_text_in_locale, generate_image_asset, is_alt_text_raster_mime,
    narrate_entry_audio, narration_asset_stem, transcribe_audio_asset,
};
use crate::ai::{AiServiceError, ensure_daily_budget_available};
use crate::compat::ai::{
    AiCapability, ensure_ai_alt_text_enabled, ensure_ai_capability, resolve_live_ai_config,
};
use crate::compat::workflow::chrono_to_jiff;
use crate::events::McpActionLogged;
use crate::http::errors::{cp_json_error, cp_json_error_with};
use crate::http::handlers::cp::ai_shared::{
    ai_json_response, enforce_ai_rate_limit, read_optional_json, read_required_json,
};
use crate::http::handlers::cp::assets::{
    encode_url_path, guess_mime_from_filename, sanitize_folder_rel_path,
};
use crate::http::handlers::cp::entries::{load_user_roles, record_cp_audit, roles_allow_any};
use crate::models::{AiProposal, Role, User};
use crate::state::AppState;
use crate::workflows::AiTranslateEntryWorkflow;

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

/// Maximum raster images processed synchronously per bulk alt-text request so a single HTTP
/// call cannot amplify `ai.rate_limit_rpm` or tie up web workers across reverse-proxy timeouts.
const MAX_BULK_ALT_TEXT_BATCH: usize = 10;

/// Atomically supersedes prior pending proposals for `(kind, target_key)` and inserts a new
/// pending [`AiProposal`] inside a single database transaction (`v0.5.0` retry-safe).
async fn stage_ai_proposal(
    kind: &'static str,
    target_key: String,
    collection: Option<String>,
    site: Option<String>,
    payload_str: String,
    requested_by_user_id: i64,
) -> laravel::Result<AiProposal> {
    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    db::transaction(async move |_tx| {
        db::table("ai_proposals")
            .filter(db::col("kind").eq(kind))
            .filter(db::col("status").eq("pending"))
            .filter(db::col("target_key").eq(target_key.as_str()))
            .update(db::values! {
                status: "rejected",
                decided_at: now_ts,
                updated_at: now_ts,
            })
            .await?;
        create!(AiProposal {
            kind,
            status: "pending",
            target_key,
            collection,
            site,
            payload_json: payload_str,
            requested_by_user_id: Some(requested_by_user_id),
            decided_by_user_id: None,
            decided_at: None,
        })
        .await
    })
    .await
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
                    user.id,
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
    .attribute("collection", &collection)
    .attribute("target_site", &trimmed_target)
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

/// `POST /cp/api/ai/assets/alt-text/bulk` — Generates alt-text proposals for missing-alt or
/// selected raster assets and stages them in `ai_proposals` for human approval in AI / MCP Inbox
/// without mutating `.meta/*.yaml` sidecar files (`assets.edit`, `frame:dcogwqss4l`).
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

    // Scale bulk RPM down by batch size so one user cannot amplify `ai.rate_limit_rpm` 10×.
    let bulk_rpm = (live_cfg.ai.rate_limit_rpm / u32::try_from(MAX_BULK_ALT_TEXT_BATCH).unwrap_or(10))
        .max(1);
    if let Err(resp) = enforce_ai_rate_limit(user.id, "assets.alt_text_bulk", bulk_rpm).await {
        return Ok(resp);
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

    if targets.is_empty() {
        return Ok(ai_json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "stagedCount": 0,
                "failedCount": 0,
                "proposals": [],
                "message": "No raster images without alt text found in this scope.",
            }),
        ));
    }

    // Prevent concurrent bulk runs per workspace from stacking vision API calls.
    let lock = cache::lock("stoke:ai:assets:alt_text_bulk", 5.minutes())?;
    let state_arc = state.clone();
    let user_id = user.id;
    let language_clone = clean_language.clone();
    let targets_for_lock = targets.clone();
    let ai_cfg_owned = effective_ai;

    let locked_result = lock
        .get(|| async move {
            let mut staged: Vec<Value> = Vec::new();
            let mut failed_count: usize = 0;
            let mut total_tokens: u64 = 0;
            let mut last_model = String::new();
            let mut stopped_reason: Option<String> = None;
            let mut stopped_kind: Option<&'static str> = None;

            for (idx, path) in targets_for_lock.iter().enumerate() {
                match generate_asset_alt_text_in_locale(
                    &state_arc,
                    path,
                    false,
                    language_clone.as_deref(),
                    &ai_cfg_owned,
                )
                .await
                {
                    Ok(generated) => {
                        total_tokens = total_tokens.saturating_add(generated.usage.total_tokens());
                        last_model = generated.model.clone();
                        let payload_val = json!({
                            "alt": generated.alt,
                            "caption": generated.caption,
                            "provider": generated.provider,
                            "model": generated.model,
                            "totalTokens": generated.usage.total_tokens(),
                            "language": language_clone,
                        });
                        let payload_str =
                            serde_json::to_string(&payload_val).unwrap_or_else(|_| "{}".to_owned());
                        match stage_ai_proposal(
                            "alt_text",
                            generated.path.clone(),
                            None,
                            None,
                            payload_str,
                            user_id,
                        )
                        .await
                        {
                            Ok(created) => {
                                staged.push(json!({
                                    "id": created.id,
                                    "path": generated.path,
                                    "alt": generated.alt,
                                    "caption": generated.caption,
                                }));
                            }
                            Err(err) => {
                                tracing::warn!(
                                    error = %err,
                                    path = %generated.path,
                                    "failed staging bulk alt-text proposal"
                                );
                                failed_count += 1;
                            }
                        }
                    }
                    Err(AiServiceError::BudgetExhausted) => {
                        failed_count += targets_for_lock.len().saturating_sub(idx);
                        stopped_reason =
                            Some("Daily AI token budget exhausted; stopped remaining items.".to_owned());
                        stopped_kind = Some("ai_budget_exhausted");
                        break;
                    }
                    Err(AiServiceError::Unavailable(err)) => {
                        failed_count += targets_for_lock.len().saturating_sub(idx);
                        stopped_reason = Some(err.message().to_owned());
                        stopped_kind = Some("ai_unavailable");
                        break;
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, path = %path, "bulk alt-text item failed");
                        failed_count += 1;
                    }
                }
            }

            Ok::<_, laravel::Error>((
                staged,
                failed_count,
                total_tokens,
                last_model,
                stopped_reason,
                stopped_kind,
            ))
        })
        .await?;

    let Some((staged, failed_count, total_tokens, last_model, stopped_reason, stopped_kind)) =
        locked_result
    else {
        return Ok(cp_json_error(
            StatusCode::CONFLICT,
            "bulk_alt_text_in_progress",
            "A bulk alt-text generation run is already in progress.",
        ));
    };

    let cp_prefix = live_cfg.brand.cp_prefix.trim_end_matches('/');
    let folder_label = if folder.is_empty() {
        "assets".to_owned()
    } else {
        folder.clone()
    };
    let summary_json = json!({
        "folder": folder_label,
        "staged": staged.len(),
        "failed": failed_count,
        "model": last_model,
        "total_tokens": total_tokens,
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

    if !staged.is_empty() {
        let _ = laravel::event::dispatch(McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id: Some(user.name.clone()),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.alt_text.staged".to_owned(),
            target_path: Some(folder_label),
            outcome: "awaiting_approval".to_owned(),
            duration_ms: None,
            created_at: chrono::Utc::now().to_rfc3339(),
        })
        .await;
    }

    if staged.is_empty() && failed_count > 0 {
        let (status, error_code, err_msg) = match stopped_kind {
            Some("ai_budget_exhausted") => (
                StatusCode::TOO_MANY_REQUESTS,
                "ai_budget_exhausted",
                stopped_reason.clone().unwrap_or_else(|| {
                    "The workspace daily AI token budget has been exhausted.".to_owned()
                }),
            ),
            Some("ai_unavailable") => (
                StatusCode::SERVICE_UNAVAILABLE,
                "ai_not_configured",
                stopped_reason.clone().unwrap_or_else(|| {
                    "AI alt-text generation is currently unavailable.".to_owned()
                }),
            ),
            _ => (
                StatusCode::BAD_GATEWAY,
                "ai_bulk_alt_text_failed",
                stopped_reason.clone().unwrap_or_else(|| {
                    format!(
                        "Failed to generate alt text for all {failed_count} target {}.",
                        if failed_count == 1 { "image" } else { "images" }
                    )
                }),
            ),
        };
        return Ok(ai_json_response(
            status,
            json!({
                "ok": false,
                "error": error_code,
                "stagedCount": 0,
                "failedCount": failed_count,
                "stoppedReason": stopped_reason,
                "proposals": [],
                "inboxUrl": format!("{cp_prefix}/ai-inbox?tab=alt-text"),
                "message": err_msg,
            }),
        ));
    }

    let message = match (&stopped_reason, staged.len(), failed_count) {
        (Some(reason), 0, _) => reason.clone(),
        (Some(reason), n, _) => format!(
            "Staged {n} alt-text {} before stopping: {reason}",
            if n == 1 { "proposal" } else { "proposals" }
        ),
        (None, n, 0) => format!(
            "Staged {n} alt-text {} in AI / MCP Inbox for review.",
            if n == 1 { "proposal" } else { "proposals" }
        ),
        (None, n, f) => format!(
            "Staged {n} alt-text {} ({f} failed) in AI / MCP Inbox for review.",
            if n == 1 { "proposal" } else { "proposals" }
        ),
    };

    Ok(ai_json_response(
        StatusCode::OK,
        json!({
            "ok": true,
            "stagedCount": staged.len(),
            "failedCount": failed_count,
            "stoppedReason": stopped_reason,
            "proposals": staged,
            "inboxUrl": format!("{cp_prefix}/ai-inbox?tab=alt-text"),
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
