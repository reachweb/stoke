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

use std::sync::Arc;

use laravel::auth::Authenticated;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::http::header::{CACHE_CONTROL, RETRY_AFTER, X_CONTENT_TYPE_OPTIONS};
use laravel::http::{Json, Request, Response, StatusCode};
use laravel::rate_limit::TooManyAttempts;
use laravel::routing::Params;
use laravel::workflow::Started;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use stoke_core::models::Entry;

use crate::ai::agents::{extract_localizable_source, generate_seo_meta_for_entry};
use crate::ai::classify::{
    ClassifyEntryOptions, DEFAULT_TAXONOMY_THRESHOLD, classify_entry, verify_asset_alt_text,
};
use crate::ai::ensure_daily_budget_available;
use crate::ai::media::{
    GenerateImageOptions, NarrateEntryOptions, TranscribeAudioOptions, generate_asset_alt_text,
    generate_image_asset, narrate_entry_audio, transcribe_audio_asset,
};
use crate::compat::ai::{
    AiCapability, check_ai_user_rate_limit, ensure_ai_alt_text_enabled, ensure_ai_capability,
};
use crate::http::errors::{cp_json_error, cp_json_error_with};
use crate::http::handlers::cp::entries::{
    load_user_roles, record_cp_audit, roles_allow_any, roles_allow_permission,
};
use crate::models::User;
use crate::state::AppState;
use crate::workflows::AiTranslateEntryWorkflow;

// ============================================================================
// Request Payloads
// ============================================================================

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
) -> laravel::Result<Response> {
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    let entry = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.edit",
        "Generating SEO metadata requires the `entries.edit` permission.",
        None,
        ai_cfg,
        AiCapability::Text,
        "entries.seo",
    )
    .await
    {
        Ok(entry) => entry,
        Err(resp) => return Ok(resp),
    };

    match generate_seo_meta_for_entry(&state, &entry, ai_cfg).await {
        Ok(result) => Ok(ai_json_response(
            StatusCode::OK,
            json!({
                "ok": true,
                "entryId": entry.id,
                "collection": entry.collection,
                "site": entry.site,
                "meta": result.meta,
                "provider": result.provider,
                "model": result.model,
                "usage": result.usage,
            }),
        )),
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
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    let entry = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.edit",
        "Translating entries requires the `entries.edit` permission.",
        None,
        ai_cfg,
        AiCapability::Text,
        "entries.translate",
    )
    .await
    {
        Ok(entry) => entry,
        Err(resp) => return Ok(resp),
    };

    if let Err(err) = ensure_daily_budget_available(&state.config.ai).await {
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
        state.config.ai.draft_only_policy,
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
            "draftOnlyPolicy": state.config.ai.draft_only_policy,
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
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    let entry = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.view",
        "Classifying entries requires the `entries.view` permission.",
        None,
        ai_cfg,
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

    match classify_entry(&state, &entry, opts, ai_cfg).await {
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
    let app_cfg = laravel::config();
    let ai_cfg = app_cfg.section::<Ai>();
    let entry = match authorize_and_load_entry(
        &state,
        &user,
        &collection,
        &id,
        "entries.view",
        "Narrating entries requires the `entries.view` permission.",
        Some((
            "assets.upload",
            &["assets.upload", "assets.manage"],
            "Saving audio narrations requires the `assets.upload` permission.",
        )),
        ai_cfg,
        AiCapability::Audio,
        "entries.narrate",
    )
    .await
    {
        Ok(entry) => entry,
        Err(resp) => return Ok(resp),
    };

    let payload: NarrateRequestPayload = match read_optional_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    let opts = NarrateEntryOptions {
        voice: payload.voice,
        instructions: payload.instructions,
    };

    match narrate_entry_audio(&state, &entry, opts, ai_cfg).await {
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
    let ai_cfg = app_cfg.section::<Ai>();
    if !state.config.ai.enabled {
        // Fail closed with 503 ai_not_configured immediately when AI is disabled globally,
        // before parsing request body details.
        if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Text) {
            return Ok(err.into_cp_response());
        }
    }

    let payload: AltTextRequestPayload = match read_required_json(&mut request).await {
        Ok(p) => p,
        Err(resp) => return Ok(resp),
    };

    if payload.verify_only {
        if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Classification)
        {
            return Ok(err.into_cp_response());
        }
    } else {
        if let Err(err) = ensure_ai_alt_text_enabled(&state.config, ai_cfg) {
            return Ok(err.into_cp_response());
        }
        if payload.verify
            && let Err(err) =
                ensure_ai_capability(&state.config, ai_cfg, AiCapability::Classification)
        {
            return Ok(err.into_cp_response());
        }
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "assets.alt_text", state.config.ai.rate_limit_rpm).await
    {
        return Ok(resp);
    }

    if payload.verify_only {
        return match verify_asset_alt_text(
            &state,
            &payload.path,
            payload.candidate_alt.as_deref(),
            payload.threshold,
            ai_cfg,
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

    let generated = match generate_asset_alt_text(&state, &payload.path, payload.apply, ai_cfg).await
    {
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
    }

    let verification = if payload.verify {
        match verify_asset_alt_text(
            &state,
            &generated.path,
            Some(&generated.alt),
            payload.threshold,
            ai_cfg,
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
    let ai_cfg = app_cfg.section::<Ai>();
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Transcription) {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "assets.transcribe", state.config.ai.rate_limit_rpm).await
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

    match transcribe_audio_asset(&state, &payload.path, opts, ai_cfg).await {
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
    let ai_cfg = app_cfg.section::<Ai>();
    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, AiCapability::Images) {
        return Ok(err.into_cp_response());
    }

    if let Err(resp) =
        enforce_ai_rate_limit(user.id, "assets.generate", state.config.ai.rate_limit_rpm).await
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

    match generate_image_asset(&state, opts, ai_cfg).await {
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

            Ok(ai_json_response(
                StatusCode::CREATED,
                json!({
                    "ok": true,
                    "path": result.path,
                    "url": result.url,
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

fn ai_json_response(status: StatusCode, payload: Value) -> Response {
    Response::new((status, Json(payload)))
        .with_header(CACHE_CONTROL, "private, no-store")
        .with_header(X_CONTENT_TYPE_OPTIONS, "nosniff")
}

fn ai_forbidden(permission: &str, scope: Option<&str>, message: &str) -> Response {
    let mut extra = Map::new();
    extra.insert("permission".to_owned(), Value::String(permission.to_owned()));
    if let Some(s) = scope {
        extra.insert("scope".to_owned(), Value::String(s.to_owned()));
    }
    cp_json_error_with(StatusCode::FORBIDDEN, "forbidden", message, extra)
}

async fn enforce_ai_rate_limit(user_id: i64, action: &str, rpm: u32) -> Result<(), Response> {
    match check_ai_user_rate_limit(user_id, action, rpm).await {
        Ok(_) => Ok(()),
        Err(err) => {
            if let Some(too_many) = err.downcast_ref::<TooManyAttempts>() {
                let retry_after_secs = too_many.retry_after().as_secs().max(1);
                let resp = cp_json_error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_requests",
                    format!(
                        "AI rate limit exceeded for '{action}'. Retry after {retry_after_secs}s."
                    ),
                )
                .with_header(RETRY_AFTER, retry_after_secs.to_string());
                Err(resp)
            } else {
                tracing::error!(
                    target: "stoke::ai::rate_limit",
                    user_id,
                    action,
                    error = %err,
                    "AI rate-limit store error"
                );
                Err(cp_json_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "rate_limit_error",
                    "Unable to verify AI rate limits.",
                ))
            }
        }
    }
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
    entry_permission: &str,
    entry_denied_msg: &str,
    extra_permission: Option<(&str, &[&str], &str)>,
    ai_cfg: &Ai,
    capability: AiCapability,
    rate_limit_action: &str,
) -> Result<Arc<Entry>, Response> {
    let roles = load_user_roles(user).await;
    if !roles_allow_permission(user, &roles, entry_permission, Some(collection)) {
        return Err(ai_forbidden(entry_permission, Some(collection), entry_denied_msg));
    }
    if let Some((perm_label, allowed_perms, denied_msg)) = extra_permission
        && !roles_allow_any(user, &roles, allowed_perms, None)
    {
        return Err(ai_forbidden(perm_label, None, denied_msg));
    }

    if let Err(err) = ensure_ai_capability(&state.config, ai_cfg, capability) {
        return Err(err.into_cp_response());
    }

    enforce_ai_rate_limit(user.id, rate_limit_action, state.config.ai.rate_limit_rpm).await?;

    let graph = state.content_store.load();
    if !graph.collections.contains_key(collection) {
        return Err(cp_json_error(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("Collection '{collection}' not found."),
        ));
    }
    graph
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
        })
}

async fn load_request_body_or_error(request: &mut Request) -> Result<(), Response> {
    if let Err(err) = request.load_input().await {
        let status = err.status();
        let (code, message) = if status == StatusCode::PAYLOAD_TOO_LARGE {
            (
                "payload_too_large",
                "Request body exceeds the maximum allowed size.",
            )
        } else {
            ("invalid_payload", "Failed to read request body.")
        };
        return Err(cp_json_error(status, code, message));
    }
    Ok(())
}

async fn read_optional_json<T: DeserializeOwned + Default>(
    request: &mut Request,
) -> Result<T, Response> {
    load_request_body_or_error(request).await?;
    let Some(bytes) = request.content() else {
        return Ok(T::default());
    };
    if bytes.is_empty() || bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(bytes).map_err(|err| {
        cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_payload",
            format!("Invalid JSON payload: {err}"),
        )
    })
}

async fn read_required_json<T: DeserializeOwned>(request: &mut Request) -> Result<T, Response> {
    load_request_body_or_error(request).await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if bytes.is_empty() {
        return Err(cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_payload",
            "Request body must be a JSON object.",
        ));
    }
    serde_json::from_slice(bytes).map_err(|err| {
        cp_json_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "invalid_payload",
            format!("Invalid JSON payload: {err}"),
        )
    })
}
