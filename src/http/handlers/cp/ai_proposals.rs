//! Control Panel Staged AI Proposals & Durable Workflow Cancellation Handlers (`R8.1` Wave 6).
//!
//! Extracted from `ai_inbox.rs` for SRP cohesion. Enforces fail-closed RBAC (including
//! `entries.publish` on live/scheduled entries and inheriting translations, non-enumeration
//! `404` when callers lack view permissions), optimistic concurrency (`expected_etag`),
//! single-pass backlink counting, guarded rollbacks, and post-write lineage/sitemap/Git hooks.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use futures_util::stream::{self, StreamExt as _};
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{Request, Response, StatusCode};
use laravel::model::create;
use laravel::routing::Params;
use laravel::workflow::RunId;
use serde::Deserialize;
use serde_json::{Value, json};
use stoke_core::models::Entry;
use stoke_core::schema::{
    CoercionOptions, EntryStatus, FieldValue, SeoFieldLocation, resolve_entry_seo_schema,
};
use stoke_core::store::{ContentGraph, StoreError, UpsertEntryInput};
use stoke_media::{
    AssetMetaUpdate, MediaError, normalize_asset_rel_path, preset_url, validate_focal_point,
};

use crate::compat::workflow::{WorkflowController, chrono_to_jiff, jiff_to_chrono};
use crate::events::McpActionLogged;
use crate::http::handlers::cp::ai_inbox::{
    AiAltTextProposalDto, AiSeoProposalDto, extract_entry_seo_str, json_no_store_strict,
    parse_optional_json_payload,
};
use crate::http::handlers::cp::assets::{
    compute_asset_backlink_counts_for_paths, encode_url_path, guess_mime_from_filename,
};
use crate::http::handlers::cp::entries::{
    broadcast_entry_saved, entry_display_title, forbidden_response, format_relative_time,
    load_user_roles, not_found_response, record_cp_audit, roles_allow_any, roles_allow_permission,
    status_slug,
};
use crate::http::handlers::cp::revisions::record_entry_revision_best_effort;
use crate::http::handlers::cp::shared::extract_site_domain;
use crate::http::handlers::cp::sites::sync_origin_entry_lineage;
use crate::models::{AiProposal, Role, User};
use crate::state::AppState;
use crate::workflows::{
    AI_BULK_ALT_TEXT_WORKFLOW_NAME, AI_BULK_SEO_WORKFLOW_NAME, AI_EDITORIAL_TASK_WORKFLOW_NAME,
    AI_TASK_ADMIN_PERMISSIONS,
};

const MAX_PROPOSALS_PER_KIND: u64 = 100;

/// Atomically supersedes prior pending proposals for `(kind, target_key)` and inserts a new
/// pending [`AiProposal`] inside a single database transaction (`v0.5.0` retry-safe).
///
/// Shared across single-item CP AI actions (`ai_actions.rs`), durable bulk workflows
/// (`ai_bulk_alt_text.rs`, `ai_bulk_seo.rs`), and headless CLI staging (`ai_seo_fill.rs`).
pub(crate) async fn stage_ai_proposal(
    kind: &'static str,
    target_key: String,
    collection: Option<String>,
    site: Option<String>,
    payload_str: String,
    requested_by_user_id: Option<i64>,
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
            requested_by_user_id: requested_by_user_id,
            decided_by_user_id: None,
            decided_at: None,
        })
        .await
    })
    .await
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ApproveProposalPayload {
    #[serde(default)]
    alt: Option<String>,
    #[serde(default)]
    caption: Option<String>,
    #[serde(default, alias = "seo_title")]
    seo_title: Option<String>,
    #[serde(default, alias = "seo_description")]
    seo_description: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct ApproveAllProposalsPayload {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    overrides: HashMap<String, String>,
}

/// Returns `true` if `user` can view entry content in `collection` (mirrors `entries.rs` and
/// `EditorSession::can_view_collection`; schema/collection admin permissions do not grant
/// entry-content read access).
pub(crate) fn user_can_view_collection(user: &User, roles: &[Role], collection: &str) -> bool {
    if user.is_super_admin {
        return true;
    }
    roles_allow_permission(user, roles, "settings.manage", None)
        || roles_allow_any(
            user,
            roles,
            &[
                "entries.view",
                "entries.edit",
                "entries.publish",
                "entries.create",
            ],
            Some(collection),
        )
}

pub(crate) fn user_can_view_assets(user: &User, roles: &[Role]) -> bool {
    roles_allow_any(
        user,
        roles,
        &["assets.view", "assets.edit", "assets.upload", "assets.manage"],
        None,
    )
}

/// Checks whether modifying `entry` touches a `Published` or `Scheduled` entry directly or via
/// any live/scheduled localized translation inheriting from `entry.id` (`origin_id` chain).
pub(crate) fn entry_requires_publish_permission(graph: &ContentGraph, entry: &Entry) -> bool {
    if matches!(entry.status, EntryStatus::Published | EntryStatus::Scheduled) {
        return true;
    }
    graph.entries_by_id.values().any(|candidate| {
        if !matches!(candidate.status, EntryStatus::Published | EntryStatus::Scheduled) {
            return false;
        }
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(candidate.id.as_str());
        let mut cursor = candidate.origin_id.as_deref();
        let mut hops = 0usize;
        while let Some(origin_id) = cursor {
            if origin_id == entry.id {
                return true;
            }
            if !visited.insert(origin_id) {
                break;
            }
            hops += 1;
            if hops > 16 {
                break;
            }
            cursor = graph
                .entries_by_id
                .get(origin_id)
                .and_then(|parent| parent.origin_id.as_deref());
        }
        false
    })
}

fn user_can_approve_seo_for_entry(
    user: &User,
    roles: &[Role],
    graph: &ContentGraph,
    entry: &Entry,
) -> bool {
    if !roles_allow_permission(user, roles, "entries.edit", Some(&entry.collection)) {
        return false;
    }
    if entry_requires_publish_permission(graph, entry)
        && !roles_allow_permission(user, roles, "entries.publish", Some(&entry.collection))
    {
        return false;
    }
    true
}

pub(crate) type SeoFieldTarget = SeoFieldLocation;

pub(crate) fn apply_seo_field_target(
    data: &mut indexmap::IndexMap<String, FieldValue>,
    target: SeoFieldTarget,
    value: String,
) {
    target.apply_str(data, value);
}

pub(crate) fn extract_nested_seo_group_str(
    data: &indexmap::IndexMap<String, FieldValue>,
    keys: &[&str],
) -> Option<String> {
    let Some(FieldValue::Map(seo_obj)) = data.get("seo") else {
        return None;
    };
    for &key in keys {
        if let Some(FieldValue::String(s)) = seo_obj.get(key)
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_owned());
        }
    }
    None
}

pub(crate) fn read_seo_field_target(
    data: &indexmap::IndexMap<String, FieldValue>,
    target: &SeoFieldTarget,
) -> Option<String> {
    target.read_non_empty_str(data)
}

fn resolve_entry_seo_schema_strict(
    graph: &ContentGraph,
    entry: &Entry,
) -> stoke_core::schema::EntrySeoSchema {
    let bp = graph.blueprint_for_entry(entry).or_else(|| {
        graph
            .collections
            .get(&entry.collection)
            .and_then(|col| col.default_blueprint.as_deref())
            .and_then(|key| graph.resolve_collection_blueprint(key, &entry.collection))
    });
    let resolved = bp.and_then(|b| b.resolve_fields(&graph.fieldsets, &graph.blocks).ok());
    resolve_entry_seo_schema(resolved.as_deref(), &graph.fieldsets, &entry.data, false)
}

fn read_seo_slot_value(
    graph: &ContentGraph,
    entry: &Entry,
    slot: &stoke_core::schema::SeoFieldSlot,
) -> Option<String> {
    if slot.localizable {
        return slot.location.read_non_empty_str(&entry.data);
    }
    match &slot.location {
        SeoFieldLocation::TopLevel(handle) => match graph.resolve_entry_field(entry, handle) {
            FieldValue::String(s) if !s.trim().is_empty() => Some(s.trim().to_owned()),
            _ => None,
        },
        SeoFieldLocation::NestedGroup { group, subfield } => {
            match graph.resolve_entry_field(entry, group) {
                FieldValue::Map(map) => match map.get(subfield) {
                    Some(FieldValue::String(s)) if !s.trim().is_empty() => {
                        Some(s.trim().to_owned())
                    }
                    _ => None,
                },
                _ => None,
            }
        }
    }
}

/// Returns `true` when `entry` is missing any Blueprint-declared SEO meta title or description
/// slot (returning `false` when the Blueprint declares neither slot).
pub(crate) fn entry_is_missing_seo(graph: &ContentGraph, entry: &Entry) -> bool {
    let schema = resolve_entry_seo_schema_strict(graph, entry);
    if schema.title.is_none() && schema.description.is_none() {
        return false;
    }
    let missing_title = schema
        .title
        .as_ref()
        .is_some_and(|slot| read_seo_slot_value(graph, entry, slot).is_none());
    let missing_desc = schema
        .description
        .as_ref()
        .is_some_and(|slot| read_seo_slot_value(graph, entry, slot).is_none());
    missing_title || missing_desc
}

pub(crate) fn resolve_entry_seo_field_handles(
    graph: &ContentGraph,
    entry: &Entry,
) -> (Option<SeoFieldTarget>, Option<SeoFieldTarget>) {
    let schema = resolve_entry_seo_schema_strict(graph, entry);
    (
        schema.title.map(|s| s.location),
        schema.description.map(|s| s.location),
    )
}

async fn rollback_claimed_proposal(proposal_id: i64) {
    let rollback_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let res = db::transaction(async move |_tx| {
        db::query!(
            "UPDATE ai_proposals SET status = 'pending', decided_by_user_id = NULL, decided_at = NULL, updated_at = {rollback_ts} WHERE id = {proposal_id} AND status = 'approved'"
        )
        .update()
        .await
    })
    .await;
    if let Err(err) = res {
        tracing::error!(
            proposal_id,
            error = %err,
            "failed rolling back claimed AI proposal after disk write failure"
        );
    }
}

struct ValidatedAltTextProposal {
    norm_path: String,
    alt: Option<Option<String>>,
    alt_by_site: Option<indexmap::IndexMap<String, String>>,
    site: Option<String>,
    caption: Option<Option<String>>,
    credit: Option<Option<String>>,
    focal_point: Option<[f32; 2]>,
    expected_etag: Option<String>,
}

fn validate_optional_meta_field(
    raw: &str,
    error_code: &'static str,
    label: &'static str,
) -> Result<Option<String>, Response> {
    if raw.contains('\0') {
        return Err(json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": error_code,
                "message": format!("{label} must not contain NUL characters."),
            }),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.chars().count() > 2_000 {
        return Err(json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": error_code,
                "message": format!("{label} must be at most 2,000 characters."),
            }),
        ));
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}

fn map_alt_text_media_error(err: MediaError, norm_path: &str, proposal_id: i64) -> Response {
    match err {
        MediaError::AssetNotFound(_) => json_no_store_strict(
            StatusCode::NOT_FOUND,
            json!({
                "ok": false,
                "error": "asset_not_found",
                "message": "Asset not found.",
            }),
        ),
        MediaError::InvalidPath(_) => json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "invalid_path",
                "message": "Invalid asset path.",
            }),
        ),
        MediaError::SidecarParse(_) => json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "meta_update_failed",
                "message": "Asset sidecar metadata could not be parsed.",
            }),
        ),
        MediaError::SidecarSerialize(_) => json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "meta_update_failed",
                "message": "Asset sidecar metadata could not be serialized.",
            }),
        ),
        MediaError::InvalidFocalPoint { .. } => json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "invalid_focal_point",
                "message": "Invalid asset focal point coordinates.",
            }),
        ),
        MediaError::EtagMismatch { .. } => json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "etag_mismatch",
                "message": "Asset metadata was modified on disk since this proposal was staged; please review and retry.",
            }),
        ),
        other => {
            tracing::error!(
                target: "stoke::ai_proposals",
                proposal_id,
                asset_path = %norm_path,
                error = %other,
                "failed to update asset metadata for approved AI alt-text proposal"
            );
            json_no_store_strict(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({
                    "ok": false,
                    "error": "meta_update_failed",
                    "message": "Failed to update asset metadata.",
                }),
            )
        }
    }
}

fn extract_valid_focal_point_opt(payload: &Value) -> Option<[f32; 2]> {
    let val = payload
        .get("focalPoint")
        .or_else(|| payload.get("focal_point"))
        .filter(|v| !v.is_null())?;
    let arr = val.as_array().filter(|arr| arr.len() == 2)?;
    let (x, y) = (arr[0].as_f64()?, arr[1].as_f64()?);
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let fp = [x as f32, y as f32];
    validate_focal_point(fp).ok()?;
    Some(fp)
}

fn proposal_has_non_alt_patch(payload: &Value) -> bool {
    let has_alt_by_site = payload
        .get("altBySite")
        .or_else(|| payload.get("alt_by_site"))
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let has_site = payload
        .get("site")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_caption = payload
        .get("caption")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_credit = payload
        .get("credit")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let has_focal_point = payload
        .get("focalPoint")
        .or_else(|| payload.get("focal_point"))
        .is_some_and(|v| !v.is_null());
    let clear_alt = payload
        .get("clearAlt")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let clear_caption = payload
        .get("clearCaption")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let clear_credit = payload
        .get("clearCredit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    has_alt_by_site
        || has_site
        || has_caption
        || has_credit
        || has_focal_point
        || clear_alt
        || clear_caption
        || clear_credit
}

fn prevalidate_alt_text_input(
    proposal: &AiProposal,
    config: &stoke_core::config::StokeConfig,
    override_alt: Option<String>,
    override_caption: Option<String>,
) -> Result<ValidatedAltTextProposal, Response> {
    let payload: Value =
        serde_json::from_str(&proposal.payload_json).unwrap_or_else(|_| json!({}));

    let clear_alt = payload
        .get("clearAlt")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let clear_caption = payload
        .get("clearCaption")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let clear_credit = payload
        .get("clearCredit")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let caption = if let Some(raw_override) = override_caption {
        match validate_optional_meta_field(&raw_override, "invalid_caption", "Caption")? {
            Some(val) => Some(Some(val)),
            None if clear_caption => Some(None),
            None => None,
        }
    } else if clear_caption {
        Some(None)
    } else if let Some(raw) = payload.get("caption").and_then(Value::as_str) {
        validate_optional_meta_field(raw, "invalid_caption", "Caption")?.map(Some)
    } else {
        None
    };

    let credit = if clear_credit {
        Some(None)
    } else if let Some(raw) = payload.get("credit").and_then(Value::as_str) {
        validate_optional_meta_field(raw, "invalid_credit", "Credit")?.map(Some)
    } else {
        None
    };

    let focal_point = match payload
        .get("focalPoint")
        .or_else(|| payload.get("focal_point"))
    {
        Some(val) if !val.is_null() => {
            let coords = val
                .as_array()
                .filter(|arr| arr.len() == 2)
                .and_then(|arr| Some((arr[0].as_f64()?, arr[1].as_f64()?)));
            let Some((x, y)) = coords else {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_focal_point",
                        "message": "Invalid asset focal point coordinates.",
                    }),
                ));
            };
            if !x.is_finite() || !y.is_finite() {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_focal_point",
                        "message": "Invalid asset focal point coordinates.",
                    }),
                ));
            }
            #[allow(clippy::cast_possible_truncation)]
            let fp = [x as f32, y as f32];
            if validate_focal_point(fp).is_err() {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_focal_point",
                        "message": "Invalid asset focal point coordinates.",
                    }),
                ));
            }
            Some(fp)
        }
        _ => None,
    };

    let site = payload
        .get("site")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref site_handle) = site
        && (site_handle.len() > 64
            || !site_handle
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            || config.site(site_handle).is_none())
    {
        return Err(json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "invalid_site",
                "message": format!("Unknown or invalid site handle '{site_handle}'."),
            }),
        ));
    }
    let payload_has_alt_by_site = payload
        .get("altBySite")
        .or_else(|| payload.get("alt_by_site"))
        .and_then(Value::as_object)
        .is_some_and(|m| !m.is_empty());
    let mut alt_by_site = if let Some(obj) = payload
        .get("altBySite")
        .or_else(|| payload.get("alt_by_site"))
        .and_then(Value::as_object)
    {
        let mut map = indexmap::IndexMap::with_capacity(obj.len());
        let mut seen_sites = HashSet::with_capacity(obj.len());
        for (k, v) in obj {
            let trimmed_k = k.trim();
            if trimmed_k.is_empty()
                || trimmed_k.len() > 64
                || !trimmed_k
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_alt",
                        "message": format!("Invalid site handle '{k}' in localized alt map."),
                    }),
                ));
            }
            if config.site(trimmed_k).is_none() {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_alt",
                        "message": format!("Unknown site handle '{trimmed_k}' in localized alt map."),
                    }),
                ));
            }
            if !seen_sites.insert(trimmed_k.to_owned()) {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_alt",
                        "message": format!("Duplicate site handle '{trimmed_k}' in localized alt map."),
                    }),
                ));
            }
            let Some(raw_s) = v.as_str() else {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_alt",
                        "message": format!("Localized alt text for site '{trimmed_k}' must be a string."),
                    }),
                ));
            };
            if let Some(clean_s) =
                validate_optional_meta_field(raw_s, "invalid_alt", "Alt text")?
            {
                map.insert(trimmed_k.to_owned(), clean_s);
            }
        }
        if map.is_empty() {
            return Err(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "invalid_alt",
                    "message": "Localized alt map must include at least one non-empty site value.",
                }),
            ));
        }
        Some(map)
    } else {
        None
    };

    // When a proposal carries `altBySite`, leave the localized map intact if the reviewer left
    // the single-line input blank; if the reviewer typed a non-empty override, honor it cleanly
    // instead of silently discarding their edit.
    let effective_override_alt = if payload_has_alt_by_site {
        match override_alt {
            Some(ref s) if !s.trim().is_empty() => {
                alt_by_site = None;
                override_alt
            }
            _ => None,
        }
    } else {
        override_alt
    };

    let has_other_patch =
        caption.is_some() || credit.is_some() || focal_point.is_some() || alt_by_site.is_some();
    let payload_has_alt = payload
        .get("alt")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());

    let alt = if let Some(raw_override) = effective_override_alt {
        if raw_override.contains('\0') {
            return Err(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "invalid_alt",
                    "message": "Alt text must not contain NUL characters.",
                }),
            ));
        }
        let trimmed = raw_override.trim();
        if trimmed.chars().count() > 2_000 {
            return Err(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "invalid_alt",
                    "message": "Alt text must be between 1 and 2,000 characters.",
                }),
            ));
        }
        if trimmed.is_empty() {
            if clear_alt {
                Some(None)
            } else if !payload_has_alt && has_other_patch {
                None
            } else {
                return Err(json_no_store_strict(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "ok": false,
                        "error": "invalid_alt",
                        "message": "Alt text must be between 1 and 2,000 characters.",
                    }),
                ));
            }
        } else {
            Some(Some(trimmed.to_owned()))
        }
    } else if clear_alt {
        Some(None)
    } else if let Some(raw) = payload.get("alt").and_then(Value::as_str) {
        validate_optional_meta_field(raw, "invalid_alt", "Alt text")?.map(Some)
    } else {
        None
    };

    if alt.is_none() && !has_other_patch {
        return Err(json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "invalid_alt",
                "message": "Alt text must be between 1 and 2,000 characters.",
            }),
        ));
    }

    let expected_etag = payload
        .get("expectedEtag")
        .or_else(|| payload.get("expected_etag"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let norm_path = normalize_asset_rel_path(&proposal.target_key).map_err(|err| {
        json_no_store_strict(
            StatusCode::BAD_REQUEST,
            json!({
                "ok": false,
                "error": "invalid_path",
                "message": format!("Invalid asset path: {err}"),
            }),
        )
    })?;

    Ok(ValidatedAltTextProposal {
        norm_path,
        alt,
        alt_by_site,
        site,
        caption,
        credit,
        focal_point,
        expected_etag,
    })
}

async fn apply_validated_alt_text(
    state: &AppState,
    user: &User,
    proposal_id: i64,
    validated: ValidatedAltTextProposal,
    auto_commit: bool,
) -> Result<Vec<String>, Response> {
    let mut patch = AssetMetaUpdate::new();
    let default_site_handle = state
        .content_store
        .config()
        .default_site()
        .map(|s| s.handle.clone());
    if let Some(map) = validated.alt_by_site {
        patch.alt = Some(if map.is_empty() {
            None
        } else {
            Some(stoke_media::LocalizedText::Localized(map))
        });
    } else if let Some(site_handle) = validated.site {
        if let Some(site_alt_opt) = validated.alt {
            patch = patch.with_alt_for_site(site_handle, site_alt_opt, default_site_handle);
        }
    } else if let Some(alt_opt) = validated.alt {
        match alt_opt {
            Some(text) => {
                // Atomically preserve sibling languages under `MediaService::write_lock`.
                patch = patch.with_alt_preserving_localized(Some(text), default_site_handle);
            }
            None => {
                // Explicit clear_alt without `site` clears the entire alt field.
                patch.alt = Some(None);
            }
        }
    }
    patch.caption = validated.caption;
    patch.credit = validated.credit;
    patch.focal_point = validated.focal_point;

    let norm_path = validated.norm_path;
    let updated_meta = state
        .media_service
        .update_meta_with_etag(&norm_path, patch, validated.expected_etag.as_deref())
        .await
        .map_err(|err| map_alt_text_media_error(err, &norm_path, proposal_id))?;
    state.invalidate_media_metadata_cache(Some(&norm_path));

    record_cp_audit(
        user,
        "cp.ai.proposals.alt_approved",
        Some(norm_path.clone()),
        Some(format!("Approved AI alt-text proposal #{proposal_id}")),
        None,
        updated_meta.content_hash,
    )
    .await;

    let git_paths = state.media_git_paths(&[norm_path.as_str()]).await;

    if auto_commit && !git_paths.is_empty() {
        state
            .auto_commit_if_enabled(
                &git_paths,
                "assets",
                "update",
                &norm_path,
                &stoke_git::GitAuthor::new(&user.name, &user.email),
            )
            .await;
    }

    Ok(git_paths)
}

/// Loads pending `alt_text` and `seo_metadata` proposals separately (avoiding cross-kind
/// `LIMIT 100` starvation), filtered strictly by the caller's RBAC permissions, with single-pass
/// backlink counting and asset existence verification.
pub(crate) async fn load_pending_ai_proposals(
    state: &AppState,
    graph: &ContentGraph,
    user: &User,
    roles: &[Role],
    cp_prefix: &str,
    now: DateTime<Utc>,
) -> (Vec<AiAltTextProposalDto>, Vec<AiSeoProposalDto>) {
    let can_view_assets = user_can_view_assets(user, roles);
    let can_edit_assets = roles_allow_any(user, roles, &["assets.edit", "assets.manage"], None);

    let mut alt_proposals = Vec::new();
    if can_view_assets {
        let alt_rows: Vec<AiProposal> = AiProposal::query()
            .filter(AiProposal::kind.eq("alt_text"))
            .filter(AiProposal::status.eq("pending"))
            .order_by(AiProposal::id.desc())
            .limit(MAX_PROPOSALS_PER_KIND)
            .get()
            .await
            .unwrap_or_default();

        // Filter to valid, existing assets and fetch sidecar metadata concurrently (bounded) so
        // backlinks are computed in a single graph pass without sequential storage round-trips.
        struct PreparedAltRow {
            idx: usize,
            row: AiProposal,
            norm_path: String,
            meta: Option<stoke_media::AssetMeta>,
            source: Option<String>,
            has_proposed_alt: bool,
            proposed_alt: String,
            proposed_alt_by_site: Option<indexmap::IndexMap<String, String>>,
            proposed_site: Option<String>,
            proposed_caption: Option<String>,
            proposed_credit: Option<String>,
            proposed_focal_point: Option<[f32; 2]>,
            clear_alt: bool,
            clear_caption: bool,
            clear_credit: bool,
            has_non_alt_patch: bool,
            model: Option<String>,
            total_tokens: Option<u64>,
            created_relative: String,
        }

        let media_service = &state.media_service;
        let mut prepared: Vec<PreparedAltRow> = stream::iter(alt_rows.into_iter().enumerate())
            .map(|(idx, row)| async move {
                let Ok(norm_path) = normalize_asset_rel_path(&row.target_key) else {
                    return None;
                };
                let payload: Value =
                    serde_json::from_str(&row.payload_json).unwrap_or_else(|_| json!({}));
                let source = payload
                    .get("source")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| Some("builtin_ai".to_owned()));
                let proposed_alt_opt = payload
                    .get("alt")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let proposed_site = payload
                    .get("site")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let proposed_alt_by_site = payload
                    .get("altBySite")
                    .or_else(|| payload.get("alt_by_site"))
                    .and_then(Value::as_object)
                    .map(|obj| {
                        let mut map = indexmap::IndexMap::with_capacity(obj.len());
                        for (k, v) in obj {
                            let tk = k.trim();
                            if !tk.is_empty()
                                && let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                            {
                                map.insert(tk.to_owned(), s.to_owned());
                            }
                        }
                        map
                    })
                    .filter(|m| !m.is_empty());
                let proposed_caption = payload
                    .get("caption")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let proposed_credit = payload
                    .get("credit")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                let proposed_focal_point = extract_valid_focal_point_opt(&payload);
                let clear_alt = payload
                    .get("clearAlt")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let clear_caption = payload
                    .get("clearCaption")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let clear_credit = payload
                    .get("clearCredit")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let has_non_alt_patch = proposal_has_non_alt_patch(&payload);

                if proposed_alt_opt.is_none() && !has_non_alt_patch {
                    return None;
                }
                if !media_service
                    .disk()
                    .exists(&norm_path)
                    .await
                    .unwrap_or(false)
                {
                    return None;
                }
                let meta = media_service.get_meta(&norm_path).await.ok().flatten();
                let has_proposed_alt = proposed_alt_opt.is_some();
                let proposed_alt = match proposed_alt_opt {
                    Some(alt) => alt,
                    None if clear_alt || proposed_alt_by_site.is_some() => String::new(),
                    None => meta
                        .as_ref()
                        .and_then(|m| m.alt_text().map(str::to_owned))
                        .unwrap_or_default(),
                };
                let model = payload
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned);
                let total_tokens = payload.get("totalTokens").and_then(Value::as_u64);
                let created_dt = jiff_to_chrono(row.created_at).unwrap_or(now);
                let created_relative = format_relative_time(created_dt, now);

                Some(PreparedAltRow {
                    idx,
                    row,
                    norm_path,
                    meta,
                    source,
                    has_proposed_alt,
                    proposed_alt,
                    proposed_alt_by_site,
                    proposed_site,
                    proposed_caption,
                    proposed_credit,
                    proposed_focal_point,
                    clear_alt,
                    clear_caption,
                    clear_credit,
                    has_non_alt_patch,
                    model,
                    total_tokens,
                    created_relative,
                })
            })
            .buffer_unordered(8)
            .filter_map(|item| async move { item })
            .collect()
            .await;
        prepared.sort_by_key(|p| p.idx);

        let target_paths: Vec<String> = prepared.iter().map(|p| p.norm_path.clone()).collect();
        let backlink_counts = compute_asset_backlink_counts_for_paths(
            graph,
            state.media_service.disk_name(),
            &target_paths,
        );

        for item in prepared {
            let filename = item
                .norm_path
                .rsplit('/')
                .next()
                .unwrap_or(&item.norm_path)
                .to_owned();
            let meta = item.meta;
            let mime = meta
                .as_ref()
                .map(|m| m.mime.as_str())
                .unwrap_or_else(|| guess_mime_from_filename(&filename));
            let is_raster = matches!(
                mime,
                "image/jpeg" | "image/png" | "image/webp" | "image/gif"
            );
            let thumb_url = if is_raster {
                Some(preset_url("thumb", &item.norm_path))
            } else if mime.starts_with("image/") {
                Some(format!(
                    "{cp_prefix}/assets/file/{}",
                    encode_url_path(&item.norm_path)
                ))
            } else {
                None
            };
            let dimensions = meta
                .as_ref()
                .and_then(|m| match (m.width, m.height) {
                    (Some(w), Some(h)) => Some(format!("{w}×{h}")),
                    _ => None,
                });
            let backlink_count = backlink_counts.get(&item.norm_path).copied().unwrap_or(0);

            alt_proposals.push(AiAltTextProposalDto {
                id: item.row.id,
                path: item.norm_path,
                filename,
                thumb_url,
                dimensions,
                backlink_count,
                source: item.source,
                has_proposed_alt: item.has_proposed_alt,
                proposed_alt: item.proposed_alt,
                proposed_alt_by_site: item.proposed_alt_by_site,
                proposed_site: item.proposed_site,
                proposed_caption: item.proposed_caption,
                proposed_credit: item.proposed_credit,
                proposed_focal_point: item.proposed_focal_point,
                clear_alt: item.clear_alt,
                clear_caption: item.clear_caption,
                clear_credit: item.clear_credit,
                has_non_alt_patch: item.has_non_alt_patch,
                model: item.model,
                total_tokens: item.total_tokens,
                created_relative: item.created_relative,
                can_decide: can_edit_assets,
                approve_url: format!("{cp_prefix}/ai/proposals/{}/approve", item.row.id),
                reject_url: format!("{cp_prefix}/ai/proposals/{}/reject", item.row.id),
            });
        }
    }

    let seo_rows: Vec<AiProposal> = AiProposal::query()
        .filter(AiProposal::kind.eq("seo_metadata"))
        .filter(AiProposal::status.eq("pending"))
        .order_by(AiProposal::id.desc())
        .limit(MAX_PROPOSALS_PER_KIND)
        .get()
        .await
        .unwrap_or_default();

    let mut seo_proposals = Vec::new();
    for row in seo_rows {
        let Some(entry) = graph.entries_by_id.get(&row.target_key) else {
            continue;
        };
        if !user_can_view_collection(user, roles, &entry.collection) {
            continue;
        }
        let payload: Value =
            serde_json::from_str(&row.payload_json).unwrap_or_else(|_| json!({}));
        let created_dt = jiff_to_chrono(row.created_at).unwrap_or(now);
        let created_relative = format_relative_time(created_dt, now);
        let model = payload
            .get("model")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let total_tokens = payload.get("totalTokens").and_then(Value::as_u64);

        let col_title = graph
            .collections
            .get(&entry.collection)
            .map(|c| c.title.clone())
            .unwrap_or_else(|| entry.collection.clone());
        let site_domain = graph
            .config
            .site(&entry.site)
            .or_else(|| graph.config.default_site())
            .map(extract_site_domain)
            .unwrap_or_else(|| "localhost".to_owned());

        let before_title = extract_entry_seo_str(
            &entry.data,
            &["seo_meta_title", "meta_title", "seo_title"],
        )
        .or_else(|| extract_nested_seo_group_str(&entry.data, &["title"]));
        let before_description = extract_entry_seo_str(
            &entry.data,
            &["seo_meta_description", "meta_description", "seo_description"],
        )
        .or_else(|| extract_nested_seo_group_str(&entry.data, &["description"]));
        let missing_summary = match (before_title.is_some(), before_description.is_some()) {
            (false, false) => "Missing title & description".to_owned(),
            (false, true) => "Missing title".to_owned(),
            (true, false) => "Missing description".to_owned(),
            (true, true) => "Update title & description".to_owned(),
        };

        let proposed_title = payload
            .get("seoTitle")
            .or_else(|| payload.get("seo_title"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let proposed_description = payload
            .get("seoDescription")
            .or_else(|| payload.get("seo_description"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let proposed_excerpt = payload
            .get("excerpt")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let can_decide = user_can_approve_seo_for_entry(user, roles, graph, entry);

        seo_proposals.push(AiSeoProposalDto {
            id: row.id,
            entry_id: entry.id.clone(),
            collection: entry.collection.clone(),
            collection_title: col_title,
            site: entry.site.clone(),
            site_domain,
            entry_title: entry_display_title(entry),
            entry_uri: entry
                .uri
                .clone()
                .unwrap_or_else(|| format!("/{}", entry.slug)),
            entry_status: status_slug(entry.status).to_owned(),
            missing_summary,
            before_title,
            before_description,
            proposed_title,
            proposed_description,
            proposed_excerpt,
            model,
            total_tokens,
            created_relative,
            can_decide,
            edit_url: format!(
                "{cp_prefix}/collections/{}/entries/{}",
                entry.collection, entry.id
            ),
            approve_url: format!("{cp_prefix}/ai/proposals/{}/approve", row.id),
            reject_url: format!("{cp_prefix}/ai/proposals/{}/reject", row.id),
        });
    }

    (alt_proposals, seo_proposals)
}

/// `POST /cp/ai/proposals/{id}/approve` — Approves a pending alt-text or SEO metadata proposal
/// and atomically persists the edited/approved values to `.meta/*.yaml` or the entry file.
pub async fn approve_proposal(
    Params(proposal_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    let Some(proposal) = AiProposal::find(proposal_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("AI proposal #{proposal_id} not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    let graph_snapshot = state.content_store.load();

    match proposal.kind.as_str() {
        "alt_text" => {
            // Non-enumeration: callers who cannot even view assets receive `404`.
            if !user_can_view_assets(&user, &roles) {
                return Ok(not_found_response(
                    &request,
                    &format!("AI proposal #{proposal_id} not found."),
                ));
            }
            if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
                return Ok(forbidden_response(
                    &user,
                    &request,
                    &cp_prefix,
                    "assets.edit",
                    None,
                    "AI / MCP Inbox",
                    "approve AI alt-text proposals",
                    Some("ai-inbox"),
                )
                .await);
            }
        }
        "seo_metadata" => {
            let entry_opt = graph_snapshot.entries_by_id.get(&proposal.target_key);
            let effective_col = entry_opt
                .map(|e| e.collection.as_str())
                .or(proposal.collection.as_deref());
            // Non-enumeration: callers who cannot view the target collection receive `404`
            // without revealing whether the proposal exists or which collection it belongs to.
            let can_view = effective_col
                .is_some_and(|col| user_can_view_collection(&user, &roles, col));
            if !can_view {
                return Ok(not_found_response(
                    &request,
                    &format!("AI proposal #{proposal_id} not found."),
                ));
            }
            if !roles_allow_permission(&user, &roles, "entries.edit", effective_col) {
                return Ok(forbidden_response(
                    &user,
                    &request,
                    &cp_prefix,
                    "entries.edit",
                    effective_col,
                    "AI / MCP Inbox",
                    "approve AI SEO metadata proposals",
                    Some("ai-inbox"),
                )
                .await);
            }
            if let Some(existing) = entry_opt {
                if let Some(ref prop_col) = proposal.collection
                    && prop_col != &existing.collection
                {
                    return Ok(not_found_response(
                        &request,
                        &format!("Entry '{}' no longer matches proposal collection.", proposal.target_key),
                    ));
                }
                if let Some(ref prop_site) = proposal.site
                    && prop_site != &existing.site
                {
                    return Ok(not_found_response(
                        &request,
                        &format!("Entry '{}' no longer matches proposal site.", proposal.target_key),
                    ));
                }
                // P0 RBAC invariant: mutating any Published/Scheduled entry (or an origin with a
                // live inheriting localization) strictly requires `entries.publish:{collection}`.
                if entry_requires_publish_permission(&graph_snapshot, existing)
                    && !roles_allow_permission(
                        &user,
                        &roles,
                        "entries.publish",
                        Some(&existing.collection),
                    )
                {
                    return Ok(forbidden_response(
                        &user,
                        &request,
                        &cp_prefix,
                        "entries.publish",
                        Some(&existing.collection),
                        "AI / MCP Inbox",
                        "apply SEO updates to published or scheduled entries",
                        Some("ai-inbox"),
                    )
                    .await);
                }
            }
        }
        _ => {
            return Ok(json_no_store_strict(
                StatusCode::BAD_REQUEST,
                json!({
                    "ok": false,
                    "error": "unknown_proposal_kind",
                    "message": "Unsupported AI proposal kind.",
                }),
            ));
        }
    }

    if proposal.status != "pending" {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "proposal_already_decided",
                "status": proposal.status,
                "message": "This AI proposal has already been decided.",
            }),
        ));
    }

    request.load_input().await?;
    let body: ApproveProposalPayload = parse_optional_json_payload(&request)?;

    // Pre-validate BOTH `alt_text` and `seo_metadata` inputs and target existence BEFORE claiming
    // the SQL row so bad input or missing files never transition the row to `approved`.
    let prevalidated_alt = if proposal.kind == "alt_text" {
        let validated = match prevalidate_alt_text_input(
            &proposal,
            &graph_snapshot.config,
            body.alt,
            body.caption,
        ) {
            Ok(v) => v,
            Err(resp) => return Ok(resp),
        };
        if !state
            .media_service
            .disk()
            .exists(&validated.norm_path)
            .await
            .unwrap_or(false)
        {
            return Ok(not_found_response(
                &request,
                &format!("Asset '{}' no longer exists on disk.", validated.norm_path),
            ));
        }
        Some(validated)
    } else {
        None
    };

    let prevalidated_seo = if proposal.kind == "seo_metadata" {
        let payload_val: Value =
            serde_json::from_str(&proposal.payload_json).unwrap_or_else(|_| json!({}));
        let next_title = body
            .seo_title
            .clone()
            .or_else(|| {
                payload_val
                    .get("seoTitle")
                    .or_else(|| payload_val.get("seo_title"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
            .trim()
            .to_owned();
        let next_desc = body
            .seo_description
            .clone()
            .or_else(|| {
                payload_val
                    .get("seoDescription")
                    .or_else(|| payload_val.get("seo_description"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default()
            .trim()
            .to_owned();
        if next_title.is_empty() && next_desc.is_empty() {
            return Ok(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "empty_seo_proposal",
                    "message": "Provide a meta title or meta description before applying.",
                }),
            ));
        }
        if next_title.chars().count() > 300 {
            return Ok(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "invalid_seo_title",
                    "message": "Meta title must be at most 300 characters.",
                }),
            ));
        }
        if next_desc.chars().count() > 1_000 {
            return Ok(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "invalid_seo_description",
                    "message": "Meta description must be at most 1,000 characters.",
                }),
            ));
        }
        let Some(existing) = graph_snapshot
            .entries_by_id
            .get(&proposal.target_key)
            .cloned()
        else {
            return Ok(not_found_response(
                &request,
                &format!("Entry '{}' no longer exists on disk.", proposal.target_key),
            ));
        };
        let (title_target, desc_target) =
            resolve_entry_seo_field_handles(&graph_snapshot, &existing);
        if title_target.is_none() && desc_target.is_none() {
            return Ok(json_no_store_strict(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "no_seo_fields",
                    "message": "Entry blueprint declares no SEO fields.",
                }),
            ));
        }
        let expected_etag = payload_val
            .get("expectedEtag")
            .or_else(|| payload_val.get("expected_etag"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if let Some(ref expected) = expected_etag
            && existing.content_hash != *expected
        {
            return Ok(json_no_store_strict(
                StatusCode::CONFLICT,
                json!({
                    "ok": false,
                    "error": "etag_mismatch",
                    "message": "Entry was modified on disk since this SEO proposal was staged; please review or regenerate.",
                }),
            ));
        }
        Some((next_title, next_desc, existing, expected_etag))
    } else {
        None
    };

    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let decider_id = user.id;

    let claimed = db::transaction(async move |_tx| {
        db::query!(
            "UPDATE ai_proposals SET status = 'approved', decided_by_user_id = {decider_id}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {proposal_id} AND status = 'pending'"
        )
        .update()
        .await
    })
    .await?;

    if claimed == 0 {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "proposal_already_decided",
                "message": "This AI proposal has already been decided.",
            }),
        ));
    }

    let message = match proposal.kind.as_str() {
        "alt_text" => {
            let validated = prevalidated_alt.expect("prevalidated alt_text");
            let norm_path = validated.norm_path.clone();
            match apply_validated_alt_text(&state, &user, proposal_id, validated, true).await {
                Ok(_) => format!("Saved approved alt text to .meta/{norm_path}.yaml."),
                Err(resp) => {
                    rollback_claimed_proposal(proposal_id).await;
                    return Ok(resp);
                }
            }
        }
        "seo_metadata" => {
            let (next_title, next_desc, existing, expected_etag) =
                prevalidated_seo.expect("prevalidated seo");
            let (title_target, desc_target) =
                resolve_entry_seo_field_handles(&graph_snapshot, &existing);
            let mut next_data = existing.data.clone();
            if let Some(target) = title_target
                && !next_title.is_empty()
            {
                apply_seo_field_target(&mut next_data, target, next_title);
            }
            if let Some(target) = desc_target
                && !next_desc.is_empty()
            {
                apply_seo_field_target(&mut next_data, target, next_desc);
            }
            let before_hash = existing.content_hash.clone();
            let upsert_result = state
                .content_store
                .upsert_entry(UpsertEntryInput {
                    id: Some(existing.id.clone()),
                    collection: existing.collection.clone(),
                    blueprint: Some(existing.blueprint.clone()),
                    site: Some(existing.site.clone()),
                    origin_id: existing.origin_id.clone(),
                    slug: existing.slug.clone(),
                    status: existing.status,
                    published_at: existing.published_at,
                    updated_at: None,
                    updated_by: Some(user.name.clone()),
                    data: next_data,
                    body_markdown: existing.body_markdown.clone(),
                    expected_etag: Some(
                        expected_etag.unwrap_or_else(|| existing.content_hash.clone()),
                    ),
                    coercion_options: CoercionOptions::default(),
                })
                .await;

            match upsert_result {
                Ok(saved) => {
                    let saved_title = entry_display_title(&saved);
                    let rel = saved.source_path.to_string_lossy().replace('\\', "/");
                    record_entry_revision_best_effort(
                        &state,
                        &saved,
                        Some(user.id),
                        Some(format!("Applied AI SEO metadata proposal #{proposal_id}")),
                    )
                    .await;
                    sync_origin_entry_lineage(&state, &existing, &saved, Some(&user.name)).await;
                    record_cp_audit(
                        &user,
                        "cp.ai.proposals.seo_approved",
                        Some(rel.clone()),
                        Some(format!(
                            "Applied AI SEO metadata proposal #{proposal_id} to '{saved_title}'"
                        )),
                        Some(before_hash),
                        Some(saved.content_hash.clone()),
                    )
                    .await;
                    state
                        .html_cache
                        .invalidate_tag(&format!("entry:{}", saved.id));
                    state
                        .html_cache
                        .invalidate_tag(&format!("collection:{}", saved.collection));
                    if let Ok(mut sm) = state.sitemap_cache.write() {
                        sm.clear();
                    }
                    state
                        .auto_commit_if_enabled(
                            &[rel],
                            &saved.collection,
                            "update",
                            &saved.slug,
                            &stoke_git::GitAuthor::new(&user.name, &user.email),
                        )
                        .await;
                    broadcast_entry_saved(&saved, &saved_title).await;
                    format!("Applied SEO metadata update to \"{saved_title}\".")
                }
                Err(StoreError::EtagMismatch { .. }) => {
                    rollback_claimed_proposal(proposal_id).await;
                    return Ok(json_no_store_strict(
                        StatusCode::CONFLICT,
                        json!({
                            "ok": false,
                            "error": "etag_mismatch",
                            "message": "Entry was modified concurrently on disk; please retry.",
                        }),
                    ));
                }
                Err(StoreError::ValidationFailed { diagnostics }) => {
                    rollback_claimed_proposal(proposal_id).await;
                    let safe_details: Vec<Value> = diagnostics
                        .iter()
                        .map(|d| {
                            json!({
                                "field": d.field_path,
                                "rule": d.rule,
                                "message": d.message,
                            })
                        })
                        .collect();
                    let summary = diagnostics
                        .first()
                        .map(|d| match d.field_path.as_deref() {
                            Some(path) if !path.is_empty() => format!("{path}: {}", d.message),
                            _ => d.message.clone(),
                        })
                        .unwrap_or_else(|| "Entry failed blueprint validation.".to_owned());
                    return Ok(json_no_store_strict(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        json!({
                            "ok": false,
                            "error": "seo_validation_failed",
                            "message": format!("SEO update failed blueprint validation: {summary}"),
                            "diagnostics": safe_details,
                        }),
                    ));
                }
                Err(err) => {
                    rollback_claimed_proposal(proposal_id).await;
                    tracing::error!(
                        target: "stoke::ai_proposals",
                        proposal_id,
                        entry_id = %existing.id,
                        error = %err,
                        "failed to apply approved AI SEO proposal"
                    );
                    return Ok(json_no_store_strict(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        json!({
                            "ok": false,
                            "error": "seo_update_failed",
                            "message": "Failed to apply SEO update.",
                        }),
                    ));
                }
            }
        }
        _ => unreachable!(),
    };

    let _ = laravel::event::dispatch(McpActionLogged {
        actor_type: "ai_sdk".to_owned(),
        actor_id: Some(user.name.clone()),
        transport: Some("laravel_ai".to_owned()),
        action: "ai.proposal.approved".to_owned(),
        target_path: Some(proposal.target_key),
        outcome: "ok".to_owned(),
        duration_ms: None,
        created_at: Utc::now().to_rfc3339(),
    })
    .await;

    Ok(json_no_store_strict(
        StatusCode::OK,
        json!({
            "ok": true,
            "id": proposal_id,
            "status": "approved",
            "message": message,
        }),
    ))
}

/// `POST /cp/ai/proposals/{id}/reject` — Rejects a pending AI proposal leaving flat files untouched.
pub async fn reject_proposal(
    Params(proposal_id): Params<i64>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    let Some(proposal) = AiProposal::find(proposal_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("AI proposal #{proposal_id} not found."),
        ));
    };

    let roles = load_user_roles(&user).await;
    match proposal.kind.as_str() {
        "alt_text" => {
            if !user_can_view_assets(&user, &roles) {
                return Ok(not_found_response(
                    &request,
                    &format!("AI proposal #{proposal_id} not found."),
                ));
            }
            if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
                return Ok(forbidden_response(
                    &user,
                    &request,
                    &cp_prefix,
                    "assets.edit",
                    None,
                    "AI / MCP Inbox",
                    "reject AI alt-text proposals",
                    Some("ai-inbox"),
                )
                .await);
            }
        }
        "seo_metadata" => {
            let graph = state.content_store.load();
            let effective_col = graph
                .entries_by_id
                .get(&proposal.target_key)
                .map(|e| e.collection.as_str())
                .or(proposal.collection.as_deref());
            let can_view = effective_col
                .is_some_and(|col| user_can_view_collection(&user, &roles, col));
            if !can_view {
                return Ok(not_found_response(
                    &request,
                    &format!("AI proposal #{proposal_id} not found."),
                ));
            }
            if !roles_allow_permission(&user, &roles, "entries.edit", effective_col) {
                return Ok(forbidden_response(
                    &user,
                    &request,
                    &cp_prefix,
                    "entries.edit",
                    effective_col,
                    "AI / MCP Inbox",
                    "reject AI SEO metadata proposals",
                    Some("ai-inbox"),
                )
                .await);
            }
        }
        _ => {
            return Ok(not_found_response(
                &request,
                &format!("AI proposal #{proposal_id} not found."),
            ));
        }
    }

    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let decider_id = user.id;
    let claimed = db::transaction(async move |_tx| {
        db::query!(
            "UPDATE ai_proposals SET status = 'rejected', decided_by_user_id = {decider_id}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {proposal_id} AND status = 'pending'"
        )
        .update()
        .await
    })
    .await?;

    if claimed == 0 {
        return Ok(json_no_store_strict(
            StatusCode::CONFLICT,
            json!({
                "ok": false,
                "error": "proposal_already_decided",
                "message": "This AI proposal has already been decided.",
            }),
        ));
    }

    record_cp_audit(
        &user,
        "cp.ai.proposals.rejected",
        Some(proposal.target_key.clone()),
        Some(format!(
            "Rejected {} proposal #{proposal_id}",
            proposal.kind
        )),
        None,
        None,
    )
    .await;

    let _ = laravel::event::dispatch(McpActionLogged {
        actor_type: "ai_sdk".to_owned(),
        actor_id: Some(user.name.clone()),
        transport: Some("laravel_ai".to_owned()),
        action: "ai.proposal.rejected".to_owned(),
        target_path: Some(proposal.target_key),
        outcome: "ok".to_owned(),
        duration_ms: None,
        created_at: Utc::now().to_rfc3339(),
    })
    .await;

    Ok(json_no_store_strict(
        StatusCode::OK,
        json!({
            "ok": true,
            "id": proposal_id,
            "status": "rejected",
            "message": "Proposal rejected.",
        }),
    ))
}

/// `POST /cp/ai/proposals/approve-all` — Batch-approves pending alt-text proposals
/// (`frame:vwfyyoovh6` "Approve all (N)").
pub async fn approve_all_proposals(
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();
    let roles = load_user_roles(&user).await;
    if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
        return Ok(forbidden_response(
            &user,
            &request,
            &cp_prefix,
            "assets.edit",
            None,
            "AI / MCP Inbox",
            "approve AI alt-text proposals",
            Some("ai-inbox"),
        )
        .await);
    }

    request.load_input().await?;
    let payload: ApproveAllProposalsPayload = parse_optional_json_payload(&request)?;
    let kind = payload.kind.as_deref().unwrap_or("alt_text");
    if kind != "alt_text" {
        return Ok(json_no_store_strict(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "unsupported_kind",
                "message": "Batch approval is supported for alt_text proposals.",
            }),
        ));
    }

    let pending: Vec<AiProposal> = AiProposal::query()
        .filter(AiProposal::kind.eq("alt_text"))
        .filter(AiProposal::status.eq("pending"))
        .order_by(AiProposal::id.asc())
        .limit(MAX_PROPOSALS_PER_KIND)
        .get()
        .await?;

    let mut approved_count: usize = 0;
    let mut failed_count: usize = 0;
    let mut skipped_count: usize = 0;
    let mut git_paths: Vec<String> = Vec::new();
    let mut seen_git_paths: HashSet<String> = HashSet::new();
    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());

    for prop in pending {
        let prop_id = prop.id;
        let payload_val: Value =
            serde_json::from_str(&prop.payload_json).unwrap_or_else(|_| json!({}));
        // Never silently apply non-alt mutations (`caption`, `credit`, `focalPoint`, `clear*`)
        // in one-click "Approve all"; skip them for individual human review.
        if proposal_has_non_alt_patch(&payload_val) {
            skipped_count += 1;
            continue;
        }
        let override_alt = payload.overrides.get(&prop_id.to_string()).cloned();
        let active_cfg = state.content_store.config();
        let Ok(validated) = prevalidate_alt_text_input(&prop, &active_cfg, override_alt, None)
        else {
            failed_count += 1;
            continue;
        };
        if !state
            .media_service
            .disk()
            .exists(&validated.norm_path)
            .await
            .unwrap_or(false)
        {
            failed_count += 1;
            continue;
        }

        let decider_id = user.id;
        let claimed = db::transaction(async move |_tx| {
            db::query!(
                "UPDATE ai_proposals SET status = 'approved', decided_by_user_id = {decider_id}, decided_at = {now_ts}, updated_at = {now_ts} WHERE id = {prop_id} AND status = 'pending'"
            )
            .update()
            .await
        })
        .await?;
        if claimed == 0 {
            continue;
        }
        match apply_validated_alt_text(&state, &user, prop_id, validated, false).await {
            Ok(batch_paths) => {
                approved_count += 1;
                for gp in batch_paths {
                    if seen_git_paths.insert(gp.clone()) {
                        git_paths.push(gp);
                    }
                }
            }
            Err(_) => {
                rollback_claimed_proposal(prop_id).await;
                failed_count += 1;
            }
        }
    }

    if !git_paths.is_empty() {
        let label = format!(
            "{approved_count} {}",
            if approved_count == 1 {
                "asset"
            } else {
                "assets"
            }
        );
        state
            .auto_commit_if_enabled(
                &git_paths,
                "assets",
                "approve-alt-text",
                &label,
                &stoke_git::GitAuthor::new(&user.name, &user.email),
            )
            .await;
    }

    let remaining_count = AiProposal::query()
        .filter(AiProposal::kind.eq("alt_text"))
        .filter(AiProposal::status.eq("pending"))
        .count()
        .await
        .unwrap_or(0);

    if approved_count > 0 {
        let _ = laravel::event::dispatch(McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id: Some(user.name.clone()),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.proposal.approved_all".to_owned(),
            target_path: None,
            outcome: "ok".to_owned(),
            duration_ms: None,
            created_at: Utc::now().to_rfc3339(),
        })
        .await;
    }

    let message = match (approved_count, failed_count, skipped_count) {
        (0, 0, s) if s > 0 => format!(
            "Skipped {s} {} with additional metadata changes — review individually.",
            if s == 1 { "proposal" } else { "proposals" }
        ),
        (0, f, 0) if f > 0 => format!("Could not approve {f} alt-text proposal(s)."),
        (0, f, s) if f > 0 => format!(
            "Could not approve {f} alt-text proposal(s) ({s} skipped for individual review)."
        ),
        (a, 0, 0) => format!(
            "Approved {a} alt-text {}.",
            if a == 1 { "proposal" } else { "proposals" }
        ),
        (a, 0, s) => format!(
            "Approved {a} alt-text {} ({s} skipped for individual review).",
            if a == 1 { "proposal" } else { "proposals" }
        ),
        (a, f, 0) => format!(
            "Approved {a} alt-text {} ({f} failed).",
            if a == 1 { "proposal" } else { "proposals" }
        ),
        (a, f, s) => format!(
            "Approved {a} alt-text {} ({f} failed, {s} skipped for individual review).",
            if a == 1 { "proposal" } else { "proposals" }
        ),
    };

    Ok(json_no_store_strict(
        StatusCode::OK,
        json!({
            "ok": true,
            "approvedCount": approved_count,
            "failedCount": failed_count,
            "skippedCount": skipped_count,
            "remainingCount": remaining_count,
            "message": message,
        }),
    ))
}

/// `POST /cp/ai/workflows/{run_id}/cancel` — Cancels an active durable AI workflow
/// (`stoke.ai_editorial_task`, `stoke.ai_translate`, `stoke.ai_bulk_alt_text`, or
/// `stoke.ai_bulk_seo`) with fail-closed owner / AI-admin / asset / collection RBAC.
pub async fn cancel_workflow(
    Params(raw_run_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state
        .content_store
        .config()
        .brand
        .cp_prefix
        .trim_end_matches('/')
        .to_owned();

    let Ok(run_id) = raw_run_id.trim().parse::<RunId>() else {
        return Ok(not_found_response(&request, "Workflow run not found."));
    };
    let Some(info) = WorkflowController::find(run_id).await? else {
        return Ok(not_found_response(&request, "Workflow run not found."));
    };

    let wf_name = info.workflow();
    if wf_name != AI_EDITORIAL_TASK_WORKFLOW_NAME
        && wf_name != "stoke.ai_translate"
        && wf_name != AI_BULK_ALT_TEXT_WORKFLOW_NAME
        && wf_name != AI_BULK_SEO_WORKFLOW_NAME
    {
        return Ok(not_found_response(&request, "Workflow run not found."));
    }

    let roles = load_user_roles(&user).await;
    let is_ai_admin =
        user.is_super_admin || roles_allow_any(&user, &roles, AI_TASK_ADMIN_PERMISSIONS, None);
    let owner_id = info
        .attributes()
        .get("owner_user_id")
        .and_then(|s| s.parse::<i64>().ok());
    let is_owner = owner_id == Some(user.id);

    match wf_name {
        AI_EDITORIAL_TASK_WORKFLOW_NAME => {
            if !is_owner && !is_ai_admin {
                return Ok(not_found_response(&request, "Workflow run not found."));
            }
        }
        AI_BULK_ALT_TEXT_WORKFLOW_NAME => {
            if !is_ai_admin {
                if !user_can_view_assets(&user, &roles) {
                    return Ok(not_found_response(&request, "Workflow run not found."));
                }
                if !roles_allow_any(&user, &roles, &["assets.edit", "assets.manage"], None) {
                    return Ok(forbidden_response(
                        &user,
                        &request,
                        &cp_prefix,
                        "assets.edit",
                        None,
                        "AI / MCP Inbox",
                        "cancel bulk alt-text workflows",
                        Some("ai-inbox"),
                    )
                    .await);
                }
            }
        }
        AI_BULK_SEO_WORKFLOW_NAME => {
            if !is_ai_admin {
                let Some(col) = info
                    .attributes()
                    .get("collection")
                    .map(String::as_str)
                    .filter(|c| !c.is_empty())
                else {
                    return Ok(not_found_response(&request, "Workflow run not found."));
                };
                if !user_can_view_collection(&user, &roles, col) {
                    return Ok(not_found_response(&request, "Workflow run not found."));
                }
                if !roles_allow_permission(&user, &roles, "entries.edit", Some(col)) {
                    return Ok(forbidden_response(
                        &user,
                        &request,
                        &cp_prefix,
                        "entries.edit",
                        Some(col),
                        "AI / MCP Inbox",
                        "cancel bulk SEO workflows",
                        Some("ai-inbox"),
                    )
                    .await);
                }
            }
        }
        _ => {
            if !is_ai_admin {
                let Some(col) = info
                    .attributes()
                    .get("collection")
                    .map(String::as_str)
                    .filter(|c| !c.is_empty())
                else {
                    return Ok(not_found_response(&request, "Workflow run not found."));
                };
                if !user_can_view_collection(&user, &roles, col) || !is_owner {
                    return Ok(not_found_response(&request, "Workflow run not found."));
                }
                if !roles_allow_permission(&user, &roles, "entries.edit", Some(col)) {
                    return Ok(forbidden_response(
                        &user,
                        &request,
                        &cp_prefix,
                        "entries.edit",
                        Some(col),
                        "AI / MCP Inbox",
                        "cancel translation workflows",
                        Some("ai-inbox"),
                    )
                    .await);
                }
            }
        }
    }

    let cancelled = WorkflowController::cancel(run_id, "cancelled_in_ai_inbox").await?;

    if cancelled {
        record_cp_audit(
            &user,
            "cp.ai.workflow.cancelled",
            Some(format!("workflow:{run_id}")),
            Some(format!("Cancelled workflow run {run_id} ({wf_name})")),
            None,
            None,
        )
        .await;

        let _ = laravel::event::dispatch(McpActionLogged {
            actor_type: "ai_sdk".to_owned(),
            actor_id: Some(user.name.clone()),
            transport: Some("laravel_ai".to_owned()),
            action: "ai.workflow.cancelled".to_owned(),
            target_path: Some(format!("workflow:{run_id}")),
            outcome: "ok".to_owned(),
            duration_ms: None,
            created_at: Utc::now().to_rfc3339(),
        })
        .await;
    }

    Ok(json_no_store_strict(
        StatusCode::OK,
        json!({
            "ok": true,
            "runId": run_id.to_string(),
            "cancelled": cancelled,
            "message": if cancelled {
                "Workflow cancelled."
            } else {
                "Workflow had already finished."
            },
        }),
    ))
}
