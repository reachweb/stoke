//! Control Panel Split-Screen Live Preview Handlers (`T5.2`).
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + session + CSRF):
//! - `POST   /cp/preview/session`  — Mint a session- & user-bound preview token (`token_id`) and
//!   perform the initial transient in-memory render.
//! - `POST   /cp/preview/{token}`  — Overlay unsaved draft form JSON onto a targeted cloned
//!   [`ContentGraph`] in memory (zero disk writes, zero mutation of `ArcSwap<ContentGraph>`),
//!   validate against the Blueprint (non-blocking warnings), render MiniJinja, cache the snapshot
//!   in [`PreviewStore`], and broadcast immediate [`PreviewUpdated`] over `private-cp.preview.{token}`.
//! - `GET    /cp/preview/{token}`  — Serve the cached rendered HTML (with strict `frame-ancestors 'self'`,
//!   `Cache-Control: private, no-store`, `X-Content-Type-Options: nosniff`, `X-Frame-Options: SAMEORIGIN`)
//!   or JSON metadata (`?format=json` / `Accept: application/json`) for polling fallback.
//! - `DELETE /cp/preview/{token}`  — Release an editor's preview session from memory.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::config::app::Environment;
use laravel::container::Inject;
use laravel::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HeaderName, HeaderValue,
    REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS, X_FRAME_OPTIONS,
};
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::routing::Params;
use laravel::session::Session;
use minijinja::Value as MiniJinjaValue;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::augment::Augmenter;
use stoke_core::config::SiteConfig;
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::{
    Blueprint, CoercionOptions, EntryStatus, FieldValue, coerce_data_for_blueprint,
};
use stoke_core::store::{ContentGraph, normalize_uri};
use stoke_core::validation::ValidationContext;
use stoke_templates::{
    CascadeRequest, DataCascade, LazyCascadeContext, LazyEntry, PreviewEntryCollector, RenderScope,
    RouteMatch, TemplateError, entry_template_candidates_in_graph,
};

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::events::PreviewUpdated;
use crate::http::handlers::cp::entries::{
    json_map_to_field_values, json_no_store, load_user_roles, not_found_response, parse_query_map,
    resolve_site, roles_allow_any, roles_allow_permission, wants_json_api,
};
use crate::http::handlers::cp::shared::extract_site_domain;
use crate::http::middleware::security_headers::read_vite_hmr_origins;
use crate::models::{Role, User};
use crate::services::preview_store::{
    DEFAULT_PREVIEW_TTL, PreviewReferencedEntry, PreviewRenderError, PreviewSnapshot,
    PreviewWarning, RecordPreviewError, RecordPreviewSuccess, compute_layout_signature,
};
use crate::state::{AppState, hash_preview_session_id, is_valid_preview_channel_token};

/// Maximum JSON request body accepted on Live Preview endpoints (2 MiB).
const MAX_PREVIEW_REQUEST_BYTES: usize = 2 * 1024 * 1024;

/// Collection permissions granting read/authoring access to Live Preview for a collection.
const PREVIEW_ACCESS_PERMISSIONS: &[&str] = &[
    "entries.view",
    "entries.edit",
    "entries.create",
    "entries.publish",
];

/// Collection permissions matching `entries::edit` (`GET /cp/collections/{handle}/entries/{id}`),
/// used to authorize click-through entry metadata in Live Preview `referencedEntries`.
const REFERENCED_ENTRY_READ_PERMISSIONS: &[&str] =
    &["entries.view", "entries.edit", "entries.publish"];

/// Strict CSP applied to `GET /cp/preview/{token}` HTML responses (`R5.1 §1.5`).
///
/// Allows same-origin framing (`frame-ancestors 'self'`) so the CP split-screen iframe can
/// inspect `contentDocument` for `Idiomorph` DOM morphing, while forbidding inline script
/// execution, plugins, external frames, and form submissions (`form-action 'none'`).
const PREVIEW_CSP_HEADER: &str = "default-src 'self'; img-src 'self' data: https:; style-src 'self' 'unsafe-inline'; font-src 'self' data:; script-src 'self'; object-src 'none'; base-uri 'self'; form-action 'none'; frame-ancestors 'self'";

/// Builds the Live Preview iframe CSP, extending it with the validated local site Vite HMR origin
/// (`public/hot`) strictly when `is_local_env == true` so split-screen previews load live
/// Tailwind/Vite styles during local development while staying locked down in production.
fn build_preview_csp(is_local_env: bool, site_hot_file: &std::path::Path) -> String {
    let Some((http_origin, ws_origin)) =
        is_local_env.then(|| read_vite_hmr_origins(site_hot_file)).flatten()
    else {
        return PREVIEW_CSP_HEADER.to_owned();
    };

    format!(
        "default-src 'self'; \
         img-src 'self' data: https: {http_origin}; \
         style-src 'self' 'unsafe-inline' {http_origin}; \
         font-src 'self' data: {http_origin}; \
         script-src 'self' {http_origin}; \
         connect-src 'self' {http_origin} {ws_origin}; \
         object-src 'none'; \
         base-uri 'self'; \
         form-action 'none'; \
         frame-ancestors 'self'"
    )
}

const HEADER_X_ROBOTS_TAG: HeaderName = HeaderName::from_static("x-robots-tag");
const HEADER_PREVIEW_VERSION: HeaderName = HeaderName::from_static("x-stoke-preview-version");
const HEADER_PREVIEW_RENDER_US: HeaderName = HeaderName::from_static("x-stoke-preview-render-us");
const HEADER_PREVIEW_STALE: HeaderName = HeaderName::from_static("x-stoke-preview-stale");

/// Minimal safe placeholder HTML served when a session's very first render fails and no prior
/// working snapshot exists yet. The React error card (`frame:7fnm3b0owy`) renders above the iframe.
const EMPTY_ERROR_PREVIEW_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <meta name="robots" content="noindex, nofollow">
  <title>Preview unavailable</title>
</head>
<body style="margin:0;padding:2.5rem;font-family:system-ui,-apple-system,sans-serif;color:#57534E;background:#FAFAF9;">
  <main style="max-width:42rem;margin:0 auto;">
    <p style="margin:0;font-size:0.9375rem;line-height:1.6;">Waiting for a valid template render.</p>
  </main>
</body>
</html>
"#;

// ============================================================================
// Request & Response DTOs
// ============================================================================

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CreatePreviewSessionPayload {
    collection: String,
    #[serde(default, alias = "entry_id")]
    entry_id: Option<String>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    blueprint: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "published_at")]
    published_at: Option<String>,
    #[serde(default, alias = "origin_id")]
    origin_id: Option<String>,
    #[serde(default)]
    data: Option<Map<String, Value>>,
    #[serde(default, alias = "body_markdown")]
    body_markdown: Option<String>,
    #[serde(default, alias = "is_dirty")]
    is_dirty: bool,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RenderDraftPreviewPayload {
    #[serde(default)]
    collection: Option<String>,
    #[serde(default, alias = "entry_id")]
    entry_id: Option<String>,
    #[serde(default)]
    site: Option<String>,
    #[serde(default)]
    blueprint: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "published_at")]
    published_at: Option<String>,
    #[serde(default, alias = "origin_id")]
    origin_id: Option<String>,
    #[serde(default)]
    data: Option<Map<String, Value>>,
    #[serde(default, alias = "body_markdown")]
    body_markdown: Option<String>,
    #[serde(default, alias = "is_dirty")]
    is_dirty: Option<bool>,
    /// When `true` (e.g. clicking "Try again" in `frame:7fnm3b0owy`), reloads templates from disk
    /// before re-rendering so recent template fixes take effect immediately.
    #[serde(default)]
    retry: bool,
}

/// JSON metadata returned by session minting, draft pushes, and polling fallback (`?format=json`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSessionResponseDto {
    pub token: String,
    pub preview_url: String,
    pub channel: String,
    pub collection: String,
    pub entry_id: Option<String>,
    pub site: String,
    pub uri: Option<String>,
    pub version: u64,
    pub last_good_version: u64,
    pub render_us: u64,
    pub has_errors: bool,
    pub has_render_error: bool,
    pub has_last_good_html: bool,
    pub layout_signature: String,
    pub warnings: Vec<PreviewWarning>,
    pub render_error: Option<PreviewRenderError>,
    pub is_unsaved_overlay: bool,
    pub referenced_entries: Vec<PreviewReferencedEntry>,
    pub updated_at: String,
    pub last_good_at: Option<String>,
}

impl PreviewSessionResponseDto {
    fn from_snapshot(snap: &PreviewSnapshot, cp_prefix: &str) -> Self {
        Self {
            token: snap.token_id.clone(),
            preview_url: format!("{cp_prefix}/preview/{}", snap.token_id),
            channel: format!("cp.preview.{}", snap.token_id),
            collection: snap.collection.clone(),
            entry_id: snap.entry_id.clone(),
            site: snap.site.clone(),
            uri: snap.uri.clone(),
            version: snap.version,
            last_good_version: snap.last_good_version,
            render_us: snap.render_us,
            has_errors: snap.has_errors(),
            has_render_error: snap.render_error.is_some(),
            has_last_good_html: snap.html.is_some(),
            layout_signature: snap.layout_signature.clone(),
            warnings: snap.warnings.clone(),
            render_error: snap.render_error.clone(),
            is_unsaved_overlay: snap.is_unsaved_overlay,
            referenced_entries: snap.referenced_entries.clone(),
            updated_at: snap.updated_at.to_rfc3339(),
            last_good_at: snap.last_good_at.map(|dt| dt.to_rfc3339()),
        }
    }
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `POST /cp/preview/session` — Mint a session- & user-bound Live Preview token and render initial HTML.
pub async fn create_session(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let payload: CreatePreviewSessionPayload = match read_bounded_preview_json(&mut request).await? {
        Ok(parsed) => parsed,
        Err(too_large) => return Ok(too_large),
    };
    let collection_handle = payload.collection.trim().to_owned();

    let base_graph = state.content_store.load();
    let Some(collection_cfg) = base_graph.collections.get(&collection_handle) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{collection_handle}' not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        PREVIEW_ACCESS_PERMISSIONS,
        Some(&collection_handle),
    ) {
        return Ok(preview_forbidden_json(&format!(
            "You do not have permission to preview entries in {}.",
            collection_cfg.title
        )));
    }

    let existing_entry = if let Some(ref raw_id) = payload.entry_id {
        let trimmed = raw_id.trim();
        if trimmed.is_empty() {
            None
        } else {
            let Some(found) = base_graph.entries_by_id.get(trimmed) else {
                return Ok(not_found_response(
                    &request,
                    &format!("Entry '{trimmed}' not found."),
                ));
            };
            if found.collection != collection_handle {
                return Ok(preview_forbidden_json(
                    "Entry does not belong to the requested collection.",
                ));
            }
            Some(Arc::clone(found))
        }
    } else {
        None
    };

    let site = if let Some(ref existing) = existing_entry {
        existing.site.clone()
    } else {
        let resolved = resolve_site(&state, &session, payload.site.as_deref());
        if !collection_cfg.sites.is_empty() && !collection_cfg.sites.iter().any(|s| s == &resolved) {
            collection_cfg
                .sites
                .first()
                .cloned()
                .unwrap_or(resolved)
        } else {
            resolved
        }
    };

    let now = Utc::now();
    let draft_input = DraftBuildInput {
        collection: &collection_handle,
        collection_cfg,
        existing: existing_entry.as_deref(),
        site: &site,
        blueprint: payload.blueprint.as_deref(),
        slug: payload.slug.as_deref(),
        status: payload.status.as_deref(),
        published_at: payload.published_at.as_deref(),
        origin_id: payload.origin_id.as_deref(),
        data: payload.data.as_ref(),
        body_markdown: payload.body_markdown.as_deref(),
        fallback_entry_id: None,
        author_name: &user.name,
        now,
    };

    let (transient_entry, warnings) = build_transient_entry(&base_graph, &draft_input);
    let computed_uri = base_graph.compute_preview_uri(&transient_entry);
    let session_id = session.id();
    let session_hash = (!session_id.trim().is_empty()).then(|| hash_preview_session_id(&session_id));

    let token_id = state.preview_store.mint_cp_session(
        user.id,
        Some(session_id.as_str()),
        Some(collection_handle.clone()),
        Some(site.clone()),
        computed_uri.clone(),
        Some(Arc::clone(&transient_entry)),
        DEFAULT_PREVIEW_TTL,
    );
    if let Some(minted) = state.preview_store.get(&token_id, now) {
        state.preview_store.mirror_to_shared_cache(&minted).await;
    }

    let snapshot = render_and_store_snapshot(
        &state,
        &base_graph,
        RenderSnapshotArgs {
            token_id: &token_id,
            owner_user: &user,
            owner_roles: &roles,
            owner_session_hash: session_hash,
            cp_prefix,
            collection: &collection_handle,
            entry_id: existing_entry.as_ref().map(|e| e.id.clone()),
            site: &site,
            transient_entry,
            warnings,
            is_unsaved_overlay: payload.is_dirty || existing_entry.is_none(),
            now,
        },
    )
    .await;

    let dto = PreviewSessionResponseDto::from_snapshot(&snapshot, cp_prefix);
    Ok(json_no_store(StatusCode::OK, dto))
}

/// `POST /cp/preview/{token}` — Render unsaved form JSON into memory, cache snapshot & broadcast `PreviewUpdated`.
pub async fn render_draft(
    Params(token): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let now = Utc::now();
    let session_id = session.id();

    // Fail closed on malformed, missing, expired, cross-user, or cross-session preview tokens.
    let Some(overlay) = state
        .preview_store
        .authorize_owner_shared(&token, user.id, Some(session_id.as_str()), now)
        .await
    else {
        return Ok(preview_forbidden_json(
            "Preview session is invalid, expired, or owned by another user or session.",
        ));
    };

    let Some(collection_handle) = overlay
        .collection
        .clone()
        .or_else(|| overlay.entry.as_ref().map(|e| e.collection.clone()))
    else {
        return Ok(preview_forbidden_json(
            "Preview session is missing a collection scope.",
        ));
    };

    let base_graph = state.content_store.load();
    let Some(collection_cfg) = base_graph.collections.get(&collection_handle) else {
        return Ok(preview_forbidden_json("Preview collection no longer exists."));
    };

    // Live RBAC re-verification on every preview render.
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        PREVIEW_ACCESS_PERMISSIONS,
        Some(&collection_handle),
    ) {
        return Ok(preview_forbidden_json(&format!(
            "You do not have permission to preview entries in {}.",
            collection_cfg.title
        )));
    }

    let payload: RenderDraftPreviewPayload = match read_bounded_preview_json(&mut request).await? {
        Ok(parsed) => parsed,
        Err(too_large) => return Ok(too_large),
    };

    // Reject attempts to pivot an existing token across collections or sites.
    if let Some(ref req_col) = payload.collection
        && !req_col.trim().is_empty()
        && req_col.trim() != collection_handle
    {
        return Ok(preview_forbidden_json(
            "Preview token cannot be reassigned to a different collection.",
        ));
    }

    let site = overlay
        .site
        .clone()
        .or_else(|| overlay.entry.as_ref().map(|e| e.site.clone()))
        .unwrap_or_else(|| resolve_site(&state, &session, payload.site.as_deref()));

    if let Some(ref req_site) = payload.site
        && !req_site.trim().is_empty()
        && req_site.trim() != site
    {
        return Ok(preview_forbidden_json(
            "Preview token cannot be reassigned to a different site.",
        ));
    }

    if payload.retry {
        // Reload templates on explicit "Try again" so developer template edits take effect immediately.
        let _ = state.templates.reload();
    }

    let existing_id = payload
        .entry_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            overlay
                .entry
                .as_ref()
                .map(|e| e.id.as_str())
                .filter(|id| base_graph.entries_by_id.contains_key(*id))
        });

    let existing_entry = if let Some(id) = existing_id {
        match base_graph.entries_by_id.get(id) {
            Some(found) if found.collection == collection_handle && found.site == site => {
                Some(Arc::clone(found))
            }
            Some(_) => {
                return Ok(preview_forbidden_json(
                    "Entry does not match this preview session's collection or site.",
                ));
            }
            None => None,
        }
    } else {
        None
    };

    let fallback_entry_id = overlay.entry.as_ref().map(|e| e.id.as_str());
    let draft_input = DraftBuildInput {
        collection: &collection_handle,
        collection_cfg,
        existing: existing_entry.as_deref(),
        site: &site,
        blueprint: payload
            .blueprint
            .as_deref()
            .or_else(|| overlay.entry.as_ref().map(|e| e.blueprint.as_str())),
        slug: payload
            .slug
            .as_deref()
            .or_else(|| overlay.entry.as_ref().map(|e| e.slug.as_str())),
        status: payload.status.as_deref(),
        published_at: payload.published_at.as_deref(),
        origin_id: payload.origin_id.as_deref(),
        data: payload.data.as_ref(),
        body_markdown: payload.body_markdown.as_deref(),
        fallback_entry_id,
        author_name: &user.name,
        now,
    };

    let (transient_entry, warnings) = build_transient_entry(&base_graph, &draft_input);
    let computed_uri = base_graph.compute_preview_uri(&transient_entry);

    // Refresh overlay TTL and transient entry in `PreviewOverlayStore` (re-verifying ownership).
    let Some(updated_overlay) = state
        .preview_store
        .update_cp_session_shared(
            &token,
            user.id,
            Some(session_id.as_str()),
            Some(Arc::clone(&transient_entry)),
            computed_uri,
            DEFAULT_PREVIEW_TTL,
            now,
        )
        .await
    else {
        return Ok(preview_forbidden_json(
            "Preview session expired or is no longer owned by this session.",
        ));
    };

    let is_unsaved = payload.is_dirty.unwrap_or(true);
    let snapshot = render_and_store_snapshot(
        &state,
        &base_graph,
        RenderSnapshotArgs {
            token_id: &token,
            owner_user: &user,
            owner_roles: &roles,
            owner_session_hash: updated_overlay.owner_session_hash,
            cp_prefix,
            collection: &collection_handle,
            entry_id: existing_entry.as_ref().map(|e| e.id.clone()),
            site: &site,
            transient_entry,
            warnings,
            is_unsaved_overlay: is_unsaved,
            now,
        },
    )
    .await;

    // Broadcast compact metadata immediately over `private-cp.preview.{token}` (never embed HTML).
    broadcast_preview_updated(&snapshot).await;

    let mut dto = PreviewSessionResponseDto::from_snapshot(&snapshot, cp_prefix);
    filter_referenced_entries_for_user(&mut dto.referenced_entries, &user, &roles);
    Ok(json_no_store(StatusCode::OK, dto))
}

/// `GET /cp/preview/{token}` — Serve cached preview HTML (strict CSP `frame-ancestors 'self'`)
/// or JSON snapshot metadata (`?format=json` / `Accept: application/json`) for polling fallback.
pub async fn show(
    Params(token): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let now = Utc::now();
    let session_id = session.id();

    // 1. Fail-closed owner + session verification against `PreviewOverlayStore`.
    let Some(overlay) = state
        .preview_store
        .authorize_owner_shared(&token, user.id, Some(session_id.as_str()), now)
        .await
    else {
        return Ok(preview_forbidden_response(&request));
    };

    // 2. Live RBAC re-check on the session's collection.
    let Some(collection_handle) = overlay
        .collection
        .as_deref()
        .or_else(|| overlay.entry.as_ref().map(|e| e.collection.as_str()))
    else {
        return Ok(preview_forbidden_response(&request));
    };

    {
        let base_graph = state.content_store.load();
        if !base_graph.collections.contains_key(collection_handle) {
            return Ok(preview_forbidden_response(&request));
        }
    }

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        PREVIEW_ACCESS_PERMISSIONS,
        Some(collection_handle),
    ) {
        return Ok(preview_forbidden_response(&request));
    }

    // 3. Defense-in-depth owner + session verification against `PreviewStore`.
    let Some(snapshot) = state
        .live_preview_store
        .get_owned_shared(&token, user.id, Some(session_id.as_str()), now)
        .await
    else {
        return Ok(preview_forbidden_response(&request));
    };

    let query = parse_query_map(&request);
    let wants_json = query
        .get("format")
        .is_some_and(|v| v.eq_ignore_ascii_case("json"))
        || wants_json_api(&request);

    if wants_json {
        let mut dto = PreviewSessionResponseDto::from_snapshot(&snapshot, cp_prefix);
        filter_referenced_entries_for_user(&mut dto.referenced_entries, &user, &roles);
        return Ok(json_no_store(StatusCode::OK, dto));
    }

    let html_body = snapshot
        .html
        .as_deref()
        .cloned()
        .unwrap_or_else(|| EMPTY_ERROR_PREVIEW_HTML.to_owned());

    let mut response = (StatusCode::OK, html_body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    let is_local_env = laravel::config().app.env == Environment::Local;
    let preview_csp = build_preview_csp(is_local_env, &state.root().join("public/hot"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&preview_csp)
            .unwrap_or_else(|_| HeaderValue::from_static(PREVIEW_CSP_HEADER)),
    );
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        HEADER_X_ROBOTS_TAG,
        HeaderValue::from_static("noindex, nofollow"),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    if let Ok(val) = HeaderValue::from_str(&snapshot.version.to_string()) {
        headers.insert(HEADER_PREVIEW_VERSION, val);
    }
    if let Ok(val) = HeaderValue::from_str(&snapshot.render_us.to_string()) {
        headers.insert(HEADER_PREVIEW_RENDER_US, val);
    }
    headers.insert(
        HEADER_PREVIEW_STALE,
        HeaderValue::from_static(if snapshot.render_error.is_some() {
            "true"
        } else {
            "false"
        }),
    );

    Ok(response)
}

/// `DELETE /cp/preview/{token}` — Release an active Live Preview session owned by the caller.
pub async fn destroy_session(
    Params(token): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
) -> laravel::Result<Response> {
    let now = Utc::now();
    let session_id = session.id();

    if !is_valid_preview_channel_token(&token) {
        return Ok(preview_forbidden_json("Invalid preview session token."));
    }

    let removed_overlay = match state
        .preview_store
        .remove_owned_shared(&token, user.id, Some(session_id.as_str()), now)
        .await
    {
        Ok(removed) => removed,
        Err(err) => {
            tracing::error!(
                target: "stoke::cp::preview",
                error = %err,
                "failed revoking preview overlay from shared cache"
            );
            return Ok(json_no_store(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "ok": false,
                    "error": "preview_revocation_failed",
                    "message": "Failed to revoke preview session in shared cache.",
                }),
            ));
        }
    };
    let removed_snapshot = match state
        .live_preview_store
        .remove_owned_shared(&token, user.id, Some(session_id.as_str()), now)
        .await
    {
        Ok(removed) => removed,
        Err(err) => {
            tracing::error!(
                target: "stoke::cp::preview",
                error = %err,
                "failed revoking preview snapshot from shared cache"
            );
            return Ok(json_no_store(
                StatusCode::SERVICE_UNAVAILABLE,
                json!({
                    "ok": false,
                    "error": "preview_revocation_failed",
                    "message": "Failed to revoke preview session in shared cache.",
                }),
            ));
        }
    };

    if !removed_overlay && !removed_snapshot {
        return Ok(preview_forbidden_json(
            "Preview session is invalid, expired, or owned by another user or session.",
        ));
    }

    Ok(json_no_store(StatusCode::OK, json!({ "ok": true })))
}

// ============================================================================
// Transient Draft Overlay & In-Memory MiniJinja Rendering Helpers
// ============================================================================

struct DraftBuildInput<'a> {
    collection: &'a str,
    collection_cfg: &'a CollectionConfig,
    existing: Option<&'a Entry>,
    site: &'a str,
    blueprint: Option<&'a str>,
    slug: Option<&'a str>,
    status: Option<&'a str>,
    published_at: Option<&'a str>,
    origin_id: Option<&'a str>,
    data: Option<&'a Map<String, Value>>,
    body_markdown: Option<&'a str>,
    fallback_entry_id: Option<&'a str>,
    author_name: &'a str,
    now: DateTime<Utc>,
}

struct RenderSnapshotArgs<'a> {
    token_id: &'a str,
    owner_user: &'a User,
    owner_roles: &'a [Role],
    owner_session_hash: Option<[u8; 32]>,
    cp_prefix: &'a str,
    collection: &'a str,
    entry_id: Option<String>,
    site: &'a str,
    transient_entry: Arc<Entry>,
    warnings: Vec<PreviewWarning>,
    is_unsaved_overlay: bool,
    now: DateTime<Utc>,
}

async fn read_bounded_preview_json<T: for<'de> Deserialize<'de>>(
    request: &mut Request,
) -> laravel::Result<Result<T, Response>> {
    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if bytes.len() > MAX_PREVIEW_REQUEST_BYTES {
        return Ok(Err(json_no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({
                "error": "payload_too_large",
                "message": "Live preview payload exceeds the 2 MiB safety limit.",
            }),
        )));
    }
    let parsed = serde_json::from_slice::<T>(bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new(
                "payload",
                format!("Invalid preview JSON payload: {err}"),
            )],
            None,
        )
    })?;
    Ok(Ok(parsed))
}

fn preview_forbidden_json(message: &str) -> Response {
    json_no_store(
        StatusCode::FORBIDDEN,
        json!({
            "error": "forbidden",
            "message": message,
        }),
    )
}

fn preview_forbidden_response(request: &Request) -> Response {
    if wants_json_api(request)
        || parse_query_map(request)
            .get("format")
            .is_some_and(|v| v.eq_ignore_ascii_case("json"))
    {
        return preview_forbidden_json(
            "Preview session is invalid, expired, or owned by another user or session.",
        );
    }

    let mut response = (
        StatusCode::FORBIDDEN,
        "Forbidden: preview session is invalid, expired, or belongs to another user.",
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'self'"),
    );
    response
}

fn parse_preview_status(raw: Option<&str>, fallback: EntryStatus) -> EntryStatus {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("draft") => EntryStatus::Draft,
        Some("in_review") => EntryStatus::InReview,
        Some("scheduled") => EntryStatus::Scheduled,
        Some("published") => EntryStatus::Published,
        Some("archived") => EntryStatus::Archived,
        _ => fallback,
    }
}

fn parse_preview_datetime(
    raw: Option<&str>,
    fallback: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    match raw {
        None => fallback,
        Some(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Some(dt.with_timezone(&Utc));
            }
            if let Ok(naive) = chrono::NaiveDate::parse_from_str(trimmed, "%Y-%m-%d")
                && let Some(ndt) = naive.and_hms_opt(0, 0, 0)
            {
                return Some(ndt.and_utc());
            }
            fallback
        }
    }
}

fn resolve_preview_blueprint<'a>(
    graph: &'a ContentGraph,
    collection_cfg: &CollectionConfig,
    requested: Option<&str>,
) -> Option<&'a Arc<Blueprint>> {
    let key = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(collection_cfg.default_blueprint.as_deref())
        .unwrap_or(&collection_cfg.handle);
    graph.resolve_collection_blueprint(key, &collection_cfg.handle)
}

fn build_transient_entry(
    graph: &ContentGraph,
    input: &DraftBuildInput<'_>,
) -> (Arc<Entry>, Vec<PreviewWarning>) {
    let mut warnings = Vec::new();

    let entry_id = input
        .existing
        .map(|e| e.id.clone())
        .or_else(|| input.fallback_entry_id.map(str::to_owned))
        .unwrap_or_else(|| format!("preview_{}", ulid::Ulid::generate()));

    let slug = input
        .slug
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| input.existing.map(|e| e.slug.clone()))
        .unwrap_or_else(|| "preview-draft".to_owned());

    let blueprint_key = input
        .blueprint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| input.existing.map(|e| e.blueprint.clone()))
        .or_else(|| input.collection_cfg.default_blueprint.clone())
        .unwrap_or_else(|| format!("collections/{}/{}", input.collection, input.collection));

    let blueprint_opt =
        resolve_preview_blueprint(graph, input.collection_cfg, Some(&blueprint_key));

    let status = parse_preview_status(
        input.status,
        input.existing.map_or(EntryStatus::Draft, |e| e.status),
    );
    let published_at =
        parse_preview_datetime(input.published_at, input.existing.and_then(|e| e.published_at));
    let origin_id = input
        .origin_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| input.existing.and_then(|e| e.origin_id.clone()));

    let raw_data = if let Some(payload_map) = input.data {
        match json_map_to_field_values(payload_map) {
            Ok(parsed) => parsed,
            Err(errs) => {
                for fe in errs {
                    warnings.push(PreviewWarning {
                        field_path: Some(fe.field_path),
                        rule: "type".to_owned(),
                        message: fe.message,
                    });
                }
                // Best-effort per-field fallback so partial edits still render live preview.
                let mut partial = IndexMap::with_capacity(payload_map.len());
                for (k, v) in payload_map {
                    if let Ok(fv) = FieldValue::from_json_value(v) {
                        partial.insert(k.clone(), fv);
                    }
                }
                partial
            }
        }
    } else if let Some(existing) = input.existing {
        existing.data.clone()
    } else {
        IndexMap::new()
    };

    // Coerce against Blueprint cleanly, retaining raw values on coercion errors so preview never
    // blanks out mid-keystroke while still surfacing Blueprint validation warnings.
    let mut final_data = if let Some(bp) = blueprint_opt {
        let mut json_map = IndexMap::with_capacity(raw_data.len() + 1);
        for (k, v) in &raw_data {
            if let Ok(jv) = v.to_json_value() {
                json_map.insert(k.clone(), jv);
            }
        }
        if graph.blueprint_declares_field(bp, "slug") && !json_map.contains_key("slug") {
            json_map.insert("slug".to_owned(), Value::String(slug.clone()));
        }

        let (coerced, coercion_errs) = coerce_data_for_blueprint(
            json_map,
            bp,
            &graph.fieldsets,
            &graph.blocks,
            CoercionOptions::default(),
        );
        for cerr in &coercion_errs {
            warnings.push(PreviewWarning {
                field_path: Some(cerr.field_path.clone()),
                rule: "coercion".to_owned(),
                message: cerr.message.clone(),
            });
        }
        if coercion_errs.is_empty() {
            coerced
        } else {
            // Merge coerced valid keys over raw fallback so valid fields still benefit from Tier-2 typing.
            let mut merged = raw_data;
            for (k, v) in coerced {
                merged.insert(k, v);
            }
            merged
        }
    } else {
        raw_data
    };

    if final_data.contains_key("slug") {
        final_data.insert("slug".to_owned(), FieldValue::String(slug.clone()));
    }

    let body_markdown = match input.body_markdown {
        Some(body) if !body.is_empty() => Some(body.to_owned()),
        Some(_) => None,
        None => input.existing.and_then(|e| e.body_markdown.clone()),
    };

    let source_path = input.existing.map_or_else(
        || PathBuf::from(format!("content/collections/{}/{slug}.md", input.collection)),
        |e| e.source_path.clone(),
    );

    let transient = Entry {
        id: entry_id.clone(),
        collection: input.collection.to_owned(),
        blueprint: blueprint_key,
        site: input.site.to_owned(),
        origin_id,
        slug,
        uri: None,
        status,
        published_at,
        updated_at: input.now,
        updated_by: Some(input.author_name.to_owned()),
        data: final_data,
        body_markdown,
        source_path,
        content_hash: String::new(),
    };

    // Non-blocking Blueprint validation checks on the unsaved transient entry.
    if let Some(bp) = blueprint_opt {
        let rel = transient.source_path.to_string_lossy().replace('\\', "/");
        let ctx = ValidationContext::new(&graph.fieldsets, &graph.blocks)
            .with_file(&rel)
            .with_site(input.site)
            .with_collection(input.collection)
            .with_entry_id(&entry_id)
            .with_referential(graph);

        for diag in graph.validate_entry_data_against_blueprint(bp, &transient.data, &ctx) {
            warnings.push(PreviewWarning {
                field_path: diag.field_path,
                rule: diag.rule,
                message: diag.message,
            });
        }
    }

    (Arc::new(transient), warnings)
}

async fn render_and_store_snapshot(
    state: &AppState,
    base_graph: &Arc<ContentGraph>,
    args: RenderSnapshotArgs<'_>,
) -> PreviewSnapshot {
    let started = Instant::now();
    // Hydrate any newer snapshot rendered on a sibling replica before recording this render so
    // `version` increments monotonically and `last_good_html` survives cross-replica errors.
    state
        .live_preview_store
        .hydrate_from_shared_cache(
            args.token_id,
            args.owner_user.id,
            args.owner_session_hash,
            args.now,
        )
        .await;
    let entry_id_for_lookup = args.transient_entry.id.clone();
    let collection_handle = args.collection.to_owned();
    let site_handle = args.site.to_owned();

    // Offload targeted single-entry graph overlay clone to blocking thread pool (never mutates
    // `ArcSwap<ContentGraph>` or disk).
    let graph_clone = Arc::clone(base_graph);
    let entry_clone = Arc::clone(&args.transient_entry);
    let overlay_res = tokio::task::spawn_blocking(move || {
        let (patched, uri) = graph_clone.with_transient_entry_overlay(entry_clone, None);
        (Arc::new(patched), uri)
    })
    .await;

    let (overlaid_graph, effective_uri) = match overlay_res {
        Ok(pair) => pair,
        Err(err) => {
            let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let snap = state.live_preview_store.record_error(
                RecordPreviewError {
                    token_id: args.token_id.to_owned(),
                    owner_user_id: args.owner_user.id,
                    owner_session_hash: args.owner_session_hash,
                    collection: collection_handle,
                    entry_id: args.entry_id,
                    site: site_handle,
                    uri: None,
                    render_us,
                    warnings: args.warnings,
                    render_error: PreviewRenderError {
                        template: None,
                        line: None,
                        message: {
                            tracing::error!(
                                target: "stoke::cp::preview",
                                error = %err,
                                "transient graph overlay task failed"
                            );
                            "Transient preview render failed.".to_owned()
                        },
                        occurred_at: args.now.to_rfc3339(),
                    },
                    is_unsaved_overlay: args.is_unsaved_overlay,
                    ttl: DEFAULT_PREVIEW_TTL,
                },
                args.now,
            );
            state.live_preview_store.mirror_to_shared_cache(&snap).await;
            return snap;
        }
    };

    let site_cfg: SiteConfig = overlaid_graph
        .config
        .site(&site_handle)
        .or_else(|| overlaid_graph.config.default_site())
        .cloned()
        .unwrap_or_default();

    let overlaid_entry = overlaid_graph
        .entries_by_id
        .get(&entry_id_for_lookup)
        .cloned()
        .unwrap_or(args.transient_entry);
    let collection_cfg = overlaid_graph.collections.get(&collection_handle).cloned();

    let local_uri = effective_uri
        .clone()
        .unwrap_or_else(|| format!("/{}", overlaid_entry.slug.trim_start_matches('/')));
    let public_uri = prepend_site_prefix(&site_cfg.url_prefix, &local_uri);

    let candidates = entry_template_candidates_in_graph(
        &overlaid_graph,
        &overlaid_entry,
        collection_cfg.as_deref(),
    );

    let Some(template_name) = candidates
        .iter()
        .find(|cand| state.templates.has_template(cand))
        .cloned()
    else {
        let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let snap = state.live_preview_store.record_error(
            RecordPreviewError {
                token_id: args.token_id.to_owned(),
                owner_user_id: args.owner_user.id,
                owner_session_hash: args.owner_session_hash,
                collection: collection_handle,
                entry_id: args.entry_id,
                site: site_handle,
                uri: Some(public_uri),
                render_us,
                warnings: args.warnings,
                render_error: PreviewRenderError {
                    template: candidates.first().map(|c| format_template_path(c)),
                    line: None,
                    message: format!(
                        "No matching template found (tried: {}).",
                        candidates.join(", ")
                    ),
                    occurred_at: args.now.to_rfc3339(),
                },
                is_unsaved_overlay: args.is_unsaved_overlay,
                ttl: DEFAULT_PREVIEW_TTL,
            },
            args.now,
        );
        state.live_preview_store.mirror_to_shared_cache(&snap).await;
        return snap;
    };

    let route_match = RouteMatch::Entry {
        site: site_cfg.clone(),
        matched_path: local_uri.clone(),
        entry: Arc::clone(&overlaid_entry),
        collection: collection_cfg,
        fallback_from_site: None,
        template: template_name.clone(),
        template_candidates: candidates,
    };

    let host = extract_site_domain(&site_cfg);
    let cascade_req = CascadeRequest::from_uri(&host, &public_uri);

    let augmenter = Augmenter::new(&overlaid_graph);
    let lazy_entry = Arc::new(LazyEntry::with_site(
        Arc::clone(&overlaid_graph),
        Arc::clone(&overlaid_entry),
        &site_cfg.handle,
    ));
    let cascade = DataCascade::assemble_lazy_base_with_options(
        &augmenter,
        &route_match,
        &cascade_req,
        true,
        args.now,
    );

    let mut base_vars: IndexMap<String, MiniJinjaValue> = cascade
        .variables()
        .iter()
        .map(|(k, v)| (k.clone(), MiniJinjaValue::from_serialize(v)))
        .collect();
    base_vars.insert("is_preview".to_owned(), MiniJinjaValue::from(true));
    base_vars.insert("seo_noindex".to_owned(), MiniJinjaValue::from(true));

    let referenced_collector = Arc::new(PreviewEntryCollector::with_excluded_entry(
        &overlaid_entry.id,
    ));
    let ctx = LazyCascadeContext::new(base_vars, Some(lazy_entry));
    let scope = RenderScope::new(
        Arc::clone(&overlaid_graph),
        site_cfg.handle.clone(),
        local_uri,
    )
    .with_include_drafts(true)
    .with_visual_edit_markers(true)
    .with_referenced_entries_collector(Arc::clone(&referenced_collector))
    .with_now(args.now);

    let snapshot = match state
        .templates
        .render_with_graph(&template_name, MiniJinjaValue::from_object(ctx), scope)
    {
        Ok(html) => {
            let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let layout_signature = compute_layout_signature(&template_name, &html);
            let collected_ids = referenced_collector.snapshot_ids();
            let referenced_entries = build_preview_referenced_entries(
                &overlaid_graph,
                &collected_ids,
                &overlaid_entry.id,
                args.owner_user,
                args.owner_roles,
                args.cp_prefix,
            );
            state.live_preview_store.record_success(
                RecordPreviewSuccess {
                    token_id: args.token_id.to_owned(),
                    owner_user_id: args.owner_user.id,
                    owner_session_hash: args.owner_session_hash,
                    collection: collection_handle,
                    entry_id: args.entry_id,
                    site: site_handle,
                    uri: Some(public_uri),
                    html,
                    render_us,
                    layout_signature,
                    warnings: args.warnings,
                    is_unsaved_overlay: args.is_unsaved_overlay,
                    referenced_entries,
                    ttl: DEFAULT_PREVIEW_TTL,
                },
                args.now,
            )
        }
        Err(err) => {
            let render_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
            let render_error = extract_preview_render_error(&template_name, &err, args.now);
            state.live_preview_store.record_error(
                RecordPreviewError {
                    token_id: args.token_id.to_owned(),
                    owner_user_id: args.owner_user.id,
                    owner_session_hash: args.owner_session_hash,
                    collection: collection_handle,
                    entry_id: args.entry_id,
                    site: site_handle,
                    uri: Some(public_uri),
                    render_us,
                    warnings: args.warnings,
                    render_error,
                    is_unsaved_overlay: args.is_unsaved_overlay,
                    ttl: DEFAULT_PREVIEW_TTL,
                },
                args.now,
            )
        }
    };
    state
        .live_preview_store
        .mirror_to_shared_cache(&snapshot)
        .await;
    snapshot
}

fn filter_referenced_entries_for_user(
    entries: &mut Vec<PreviewReferencedEntry>,
    user: &User,
    roles: &[Role],
) {
    entries.retain(|entry| {
        roles_allow_any(
            user,
            roles,
            REFERENCED_ENTRY_READ_PERMISSIONS,
            Some(&entry.collection),
        )
    });
    for entry in entries {
        entry.can_edit = roles_allow_permission(
            user,
            roles,
            "entries.edit",
            Some(&entry.collection),
        );
    }
}

fn build_preview_referenced_entries(
    graph: &ContentGraph,
    collected_ids: &[String],
    current_entry_id: &str,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
) -> Vec<PreviewReferencedEntry> {
    let mut out = Vec::with_capacity(collected_ids.len());
    for entry_id in collected_ids {
        if entry_id == current_entry_id {
            continue;
        }
        let Some(ref_entry) = graph.entry(entry_id) else {
            continue;
        };
        if !roles_allow_any(
            user,
            roles,
            REFERENCED_ENTRY_READ_PERMISSIONS,
            Some(&ref_entry.collection),
        ) {
            continue;
        }
        let can_edit = roles_allow_permission(
            user,
            roles,
            "entries.edit",
            Some(&ref_entry.collection),
        );
        let collection_title = graph
            .collections
            .get(&ref_entry.collection)
            .map_or_else(|| ref_entry.collection.clone(), |c| c.title.clone());
        let blueprint_title = graph
            .blueprint_for_entry(ref_entry)
            .map_or_else(|| ref_entry.blueprint.clone(), |bp| bp.title.clone());
        let title = match graph.resolve_entry_field(ref_entry, "title") {
            FieldValue::String(s) if !s.trim().is_empty() => s.trim().to_owned(),
            _ => match graph.resolve_entry_field(ref_entry, "name") {
                FieldValue::String(s) if !s.trim().is_empty() => s.trim().to_owned(),
                _ => ref_entry.slug.clone(),
            },
        };
        let uri = graph.public_entry_uri(ref_entry);
        let public_url = uri.as_deref().and_then(|public_path| {
            let site_url = graph
                .config
                .site(&ref_entry.site)
                .or_else(|| graph.config.default_site())
                .map(|s| s.url.trim().trim_end_matches('/'))
                .filter(|s| !s.is_empty())?;
            Some(format!("{site_url}{public_path}"))
        });
        let edit_url = format!(
            "{cp_prefix}/collections/{}/entries/{}",
            ref_entry.collection, ref_entry.id
        );
        out.push(PreviewReferencedEntry {
            id: ref_entry.id.clone(),
            collection: ref_entry.collection.clone(),
            collection_title,
            blueprint_title,
            title,
            site: ref_entry.site.clone(),
            status: ref_entry.status.as_str().to_owned(),
            uri,
            local_uri: ref_entry.uri.clone(),
            public_url,
            json_url: edit_url.clone(),
            edit_url,
            can_edit,
        });
    }
    out
}

fn prepend_site_prefix(url_prefix: &str, local_uri: &str) -> String {
    let trimmed_prefix = url_prefix.trim().trim_end_matches('/');
    let normalized_local = normalize_uri(local_uri);
    if trimmed_prefix.is_empty() || trimmed_prefix == "/" {
        return normalized_local;
    }
    let clean_prefix = if trimmed_prefix.starts_with('/') {
        trimmed_prefix.to_owned()
    } else {
        format!("/{trimmed_prefix}")
    };
    if normalized_local == "/" {
        clean_prefix
    } else {
        format!("{clean_prefix}{normalized_local}")
    }
}

fn format_template_path(raw: &str) -> String {
    let cleaned = raw.trim().trim_start_matches('/');
    if cleaned.starts_with("templates/") {
        cleaned.to_owned()
    } else {
        format!("templates/{cleaned}")
    }
}

fn extract_preview_render_error(
    fallback_template: &str,
    err: &TemplateError,
    now: DateTime<Utc>,
) -> PreviewRenderError {
    match err {
        TemplateError::Render { template, source }
        | TemplateError::Compile { template, source } => {
            let tpl = source
                .name()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(template.as_str());
            let line = source.line();
            let message = match source.detail() {
                Some(detail) if !detail.trim().is_empty() => {
                    format!("{}: {}", source.kind(), detail.trim())
                }
                _ => source.kind().to_string(),
            };
            PreviewRenderError {
                template: Some(format_template_path(tpl)),
                line,
                message,
                occurred_at: now.to_rfc3339(),
            }
        }
        other => PreviewRenderError {
            template: Some(format_template_path(fallback_template)),
            line: None,
            message: other.to_string(),
            occurred_at: now.to_rfc3339(),
        },
    }
}

/// Dispatches immediate `PreviewUpdated` over `private-cp.preview.{token}` (`T5.2`).
///
/// Best-effort: never fails the HTTP render response when Reverb is disabled or unreachable.
async fn broadcast_preview_updated(snapshot: &PreviewSnapshot) {
    let event = PreviewUpdated {
        token: snapshot.token_id.clone(),
        version: snapshot.version,
        render_us: snapshot.render_us,
        has_errors: snapshot.has_errors(),
        updated_at: snapshot.updated_at.to_rfc3339(),
    };

    if let Err(err) = event.dispatch().await {
        tracing::warn!(
            target: "stoke::broadcast",
            token = %snapshot.token_id,
            version = snapshot.version,
            error = %err,
            "failed to broadcast PreviewUpdated event"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{PREVIEW_CSP_HEADER, build_preview_csp};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn preview_csp_allows_site_vite_hmr_only_in_local_env_with_valid_hot_file() {
        let dir = TempDir::new().unwrap();
        let hot = dir.path().join("hot");
        fs::write(&hot, "http://127.0.0.1:5173\n").unwrap();

        // Production/Testing MUST ignore public/hot even when present on disk.
        assert_eq!(build_preview_csp(false, &hot), PREVIEW_CSP_HEADER);

        // Local env with valid public/hot adds HTTP + WS origins cleanly.
        let local_csp = build_preview_csp(true, &hot);
        assert!(local_csp.contains("style-src 'self' 'unsafe-inline' http://127.0.0.1:5173;"));
        assert!(local_csp.contains("script-src 'self' http://127.0.0.1:5173;"));
        assert!(
            local_csp.contains("connect-src 'self' http://127.0.0.1:5173 ws://127.0.0.1:5173;")
        );
        assert!(local_csp.contains("frame-ancestors 'self'"));

        // Malicious hot file fails closed back to strict baseline.
        fs::write(&hot, "http://127.0.0.1:5173; script-src 'unsafe-inline' *").unwrap();
        assert_eq!(build_preview_csp(true, &hot), PREVIEW_CSP_HEADER);
    }
}
