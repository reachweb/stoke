//! Control Panel Drafts vs. Revisions Manager & Provisional Auto-Save Handlers (`T5.5`).
//!
//! Strictly separates two distinct editorial lifecycles:
//! 1. **Provisional Draft Auto-Saves** (`draft_autosaves` SQL table, unique per `(entry_id, user_id)`):
//!    Debounced 30-second working scratchpads stored purely in operational SQL without ever
//!    mutating flat-file Markdown/YAML on disk or publishing changes.
//! 2. **Immutable Revisions** (`revisions` SQL table):
//!    Deterministic YAML/Markdown snapshots + BLAKE3 content hashes recorded on every explicit
//!    save, publish, or restore. Snapshots are append-only (never deleted or overwritten).
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + session + CSRF):
//! - `GET    /cp/entries/{id}/revisions`                   — List immutable revisions + caller's provisional auto-save
//! - `PUT    /cp/entries/{id}/autosave`                    — Save/update caller's provisional draft scratchpad (zero disk write)
//! - `DELETE /cp/entries/{id}/autosave`                    — Discard caller's provisional draft scratchpad
//! - `POST   /cp/entries/{id}/revisions/{rev_id}/restore`  — Restore revision content (preserving current status & publish date)

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{Request, Response, StatusCode};
use laravel::model::{create, update};
use laravel::routing::Params;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use stoke_core::models::Entry;
use stoke_core::schema::{CoercionOptions, EntryStatus, FieldValue};
use stoke_core::store::{StoreError, UpsertEntryInput, parse_entry_snapshot};

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::compat::workflow::jiff_to_chrono;
use crate::http::handlers::cp::sites::sync_origin_entry_lineage;
use crate::http::handlers::cp::entries::{
    broadcast_entry_saved, entry_display_title, forbidden_response, format_relative_time,
    format_table_timestamp, json_no_store, load_user_roles, map_store_error_to_field_errors,
    not_found_response, record_cp_audit, resolve_expected_etag, roles_allow_any,
    roles_allow_permission, status_slug,
};
use crate::http::handlers::cp::shared::{extract_site_domain, initials_for_name};
use crate::models::{DraftAutosave, Revision, User};
use crate::state::AppState;

/// Maximum serialized JSON payload accepted for a provisional draft auto-save (2 MiB).
const MAX_AUTOSAVE_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

/// Maximum number of immutable revision snapshots returned in a single drawer response.
const MAX_REVISIONS_RETURNED: usize = 200;

// ============================================================================
// Wire DTOs
// ============================================================================

/// Serialized JSON blob stored inside `draft_autosaves.payload_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAutosaveBlob {
    slug: String,
    status: String,
    published_at: Option<String>,
    blueprint: Option<String>,
    data: Map<String, Value>,
    body_markdown: String,
}

/// Active provisional auto-save scratchpad returned to the owning editor.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvisionalAutosaveDto {
    pub id: i64,
    pub entry_id: String,
    pub base_etag: Option<String>,
    pub content_hash: String,
    pub updated_at: String,
    pub updated_relative: String,
    pub slug: String,
    pub status: String,
    pub published_at: Option<String>,
    pub blueprint: Option<String>,
    pub data: Value,
    pub body_markdown: String,
}

/// Single immutable revision snapshot displayed in `RevisionsDrawer.tsx` (`frame:gf41rk97bi`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionItemDto {
    pub id: i64,
    pub number: usize,
    pub content_hash: String,
    pub short_hash: String,
    pub status: String,
    pub origin: String,
    pub author_name: String,
    pub author_initials: String,
    pub message: Option<String>,
    pub is_current: bool,
    pub created_at: String,
    pub created_label: String,
    pub created_relative: String,
    pub slug: String,
    pub published_at: Option<String>,
    pub data: Value,
    pub body_markdown: String,
}

/// Current persisted entry snapshot used as the comparison baseline in `RevisionsDrawer.tsx`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentEntrySnapshotDto {
    pub id: String,
    pub slug: String,
    pub status: String,
    pub published_at: Option<String>,
    pub updated_at: String,
    pub updated_label: String,
    pub updated_by: Option<String>,
    pub etag: String,
    pub short_hash: String,
    pub data: Value,
    pub body_markdown: String,
}

/// Response payload for `GET /cp/entries/{id}/revisions`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RevisionsIndexResponseDto {
    pub entry_id: String,
    pub collection: String,
    pub site: String,
    pub site_domain: String,
    pub current: CurrentEntrySnapshotDto,
    pub revisions: Vec<RevisionItemDto>,
    pub total_snapshots: usize,
    pub next_revision_number: usize,
    pub autosave: Option<ProvisionalAutosaveDto>,
    pub can_edit: bool,
    pub can_publish: bool,
    pub can_restore: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpsertAutosavePayload {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default, alias = "published_at")]
    published_at: Option<String>,
    #[serde(default)]
    blueprint: Option<String>,
    #[serde(default)]
    data: Map<String, Value>,
    #[serde(default, alias = "body_markdown")]
    body_markdown: Option<String>,
    #[serde(default, alias = "base_etag")]
    base_etag: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RestoreRevisionPayload {
    #[serde(default, alias = "expected_etag")]
    expected_etag: Option<String>,
}

// ============================================================================
// Shared Persistence Helpers (used by `entries.rs` and `revisions.rs`)
// ============================================================================

/// Formats a BLAKE3 hex digest as a compact studio hash badge (`b3:9f4a…c21e`).
#[must_use]
pub fn format_short_blake3(hash: &str) -> String {
    let trimmed = hash.trim();
    if trimmed.len() >= 8 {
        format!("b3:{}…{}", &trimmed[..4], &trimmed[trimmed.len() - 4..])
    } else {
        format!("b3:{trimmed}")
    }
}

fn format_autosave_age(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let delta = now.signed_duration_since(ts);
    let secs = delta.num_seconds().max(0);
    if secs < 5 {
        return "just now".to_owned();
    }
    if secs < 60 {
        return format!("{secs}s ago");
    }
    let mins = delta.num_minutes();
    if mins < 60 {
        return format!("{mins}m ago");
    }
    let hours = delta.num_hours();
    if hours < 24 {
        return format!("{hours}h ago");
    }
    format_table_timestamp(ts, now)
}

fn format_revision_timestamp(ts: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let today = now.date_naive();
    let date = ts.date_naive();
    if date == today {
        return format!("Today {}", ts.format("%H:%M"));
    }
    if let Some(yesterday) = today.pred_opt()
        && date == yesterday
    {
        return format!("Yesterday {}", ts.format("%H:%M"));
    }
    ts.format("%b %d").to_string()
}

pub(crate) fn field_map_to_json_value(data: &IndexMap<String, FieldValue>) -> Value {
    let mut map = Map::with_capacity(data.len());
    for (k, v) in data {
        if let Ok(jv) = v.to_json_value() {
            map.insert(k.clone(), jv);
        }
    }
    Value::Object(map)
}

fn project_autosave_dto(row: &DraftAutosave, now: DateTime<Utc>) -> Option<ProvisionalAutosaveDto> {
    let blob: StoredAutosaveBlob = serde_json::from_str(&row.payload_json).ok()?;
    let updated_dt = jiff_to_chrono(row.updated_at).unwrap_or(now);
    Some(ProvisionalAutosaveDto {
        id: row.id,
        entry_id: row.entry_id.clone(),
        base_etag: row.base_etag.clone(),
        content_hash: row.content_hash.clone(),
        updated_at: updated_dt.to_rfc3339(),
        updated_relative: format_autosave_age(updated_dt, now),
        slug: blob.slug,
        status: blob.status,
        published_at: blob.published_at,
        blueprint: blob.blueprint,
        data: Value::Object(blob.data),
        body_markdown: blob.body_markdown,
    })
}

/// Records an immutable deterministic YAML/Markdown revision snapshot in the SQL `revisions` table
/// whenever an entry is explicitly created, saved, published, or restored.
pub(crate) async fn record_entry_revision(
    state: &AppState,
    entry: &Entry,
    author_id: Option<i64>,
    message: Option<String>,
) -> laravel::Result<Revision> {
    let yaml_snapshot = state
        .content_store
        .serialize_entry_snapshot(entry)
        .map_err(|err| std::io::Error::other(format!("failed to serialize revision snapshot: {err}")))?;
    let content_hash = blake3::hash(yaml_snapshot.as_bytes()).to_hex().to_string();
    let entry_id = entry.id.clone();
    let collection = entry.collection.clone();
    let site = entry.site.clone();

    // Execute inside an explicit transaction so `laravel-rust v0.5+` lost-connection auto-retry
    // can never duplicate an immutable revision row if a connection drops mid-commit.
    db::transaction(async move |_tx| {
        create!(Revision {
            entry_id: entry_id,
            collection: collection,
            site: site,
            content_hash: content_hash,
            yaml_snapshot: yaml_snapshot,
            author_id: author_id,
            message: message,
        })
        .await
    })
    .await
}

/// Best-effort wrapper around [`record_entry_revision`] for explicit save/publish paths.
pub(crate) async fn record_entry_revision_best_effort(
    state: &AppState,
    entry: &Entry,
    author_id: Option<i64>,
    message: Option<String>,
) {
    if let Err(err) = record_entry_revision(state, entry, author_id, message).await {
        tracing::warn!(
            target: "stoke::revisions",
            entry_id = %entry.id,
            collection = %entry.collection,
            error = %err,
            "failed to persist immutable revision snapshot"
        );
    }
}

/// Deletes a user's provisional auto-save row for `entry_id` without affecting any other user.
pub(crate) async fn delete_user_autosave(entry_id: &str, user_id: i64) -> bool {
    let Ok(Some(row)) = DraftAutosave::query()
        .filter(DraftAutosave::entry_id.eq(entry_id))
        .filter(DraftAutosave::user_id.eq(user_id))
        .first()
        .await
    else {
        return false;
    };
    row.delete().await.is_ok()
}

/// Removes all provisional auto-save rows across all users when an entry is permanently deleted.
pub(crate) async fn delete_all_autosaves_for_entry(entry_id: &str) {
    let _ = db::query!("DELETE FROM draft_autosaves WHERE entry_id = {entry_id}")
        .delete()
        .await;
}

/// Loads the total immutable snapshot count and the current user's active provisional auto-save
/// (if any) for initializing `Entries/Edit.tsx`.
pub(crate) async fn load_entry_revision_summary(
    entry_id: &str,
    collection: &str,
    site: &str,
    user_id: i64,
) -> (usize, Option<ProvisionalAutosaveDto>) {
    let count: i64 = db::query!(
        "SELECT COUNT(*) FROM revisions WHERE entry_id = {entry_id} AND collection = {collection} AND site = {site}"
    )
    .scalar()
    .await
    .ok()
    .flatten()
    .unwrap_or(0);
    let rev_count = usize::try_from(count.max(0)).unwrap_or(0);

    let now = Utc::now();
    let autosave = DraftAutosave::query()
        .filter(DraftAutosave::entry_id.eq(entry_id))
        .filter(DraftAutosave::user_id.eq(user_id))
        .first()
        .await
        .ok()
        .flatten()
        .and_then(|row| project_autosave_dto(&row, now));

    (rev_count, autosave)
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `GET /cp/entries/{id}/revisions` — List immutable revisions and the caller's provisional auto-save.
pub async fn index(
    Params(entry_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(entry) = graph.entries_by_id.get(&entry_id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{entry_id}' not found."),
        ));
    };

    let collection_title = graph
        .collections
        .get(&entry.collection)
        .map_or_else(|| entry.collection.clone(), |c| c.title.clone());

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        &["entries.view", "entries.edit", "entries.publish"],
        Some(&entry.collection),
    ) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.view",
            Some(&entry.collection),
            &collection_title,
            &format!("view revision history in {collection_title}"),
            Some("collections"),
        )
        .await);
    }

    let can_edit = roles_allow_permission(&user, &roles, "entries.edit", Some(&entry.collection));
    let can_publish =
        roles_allow_permission(&user, &roles, "entries.publish", Some(&entry.collection));
    let requires_publish =
        crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(&graph, entry);
    let can_restore = can_edit && (!requires_publish || can_publish);

    // Fetch only the newest `MAX_REVISIONS_RETURNED` rows with eager-loaded authors first, then
    // compute the exact ordinal of the newest returned row (`id <= newest.id`) so revision numbers
    // stay mathematically exact even if a concurrent save inserts a newer revision mid-request.
    let rows = Revision::query()
        .filter(Revision::entry_id.eq(&entry.id))
        .filter(Revision::collection.eq(&entry.collection))
        .filter(Revision::site.eq(&entry.site))
        .with(Revision::author)
        .order_by(Revision::id.desc())
        .limit(MAX_REVISIONS_RETURNED as u64)
        .get()
        .await?;

    let total_snapshots = if let Some(newest) = rows.first() {
        let newest_ordinal_u64 = Revision::query()
            .filter(Revision::entry_id.eq(&entry.id))
            .filter(Revision::collection.eq(&entry.collection))
            .filter(Revision::site.eq(&entry.site))
            .filter(Revision::id.le(newest.id))
            .count()
            .await?;
        usize::try_from(newest_ordinal_u64)
            .unwrap_or(rows.len())
            .max(rows.len())
    } else {
        0
    };
    let next_revision_number = total_snapshots + 1;

    let now = Utc::now();
    // Rows are already ordered newest-first (`Rev #N` down to `Rev #(N - len + 1)`).
    let projected: Vec<RevisionItemDto> = rows
        .iter()
        .enumerate()
        .map(|(idx, rev)| {
            let number = total_snapshots.saturating_sub(idx);
            let parsed = parse_entry_snapshot(&rev.yaml_snapshot).ok();
            let created_dt = jiff_to_chrono(rev.created_at).unwrap_or(now);

            let snapshot_updated_by = parsed.as_ref().and_then(|p| p.updated_by.clone());
            let is_mcp = rev.author_id.is_none()
                && (snapshot_updated_by
                    .as_deref()
                    .is_some_and(|s| s.to_ascii_lowercase().contains("mcp") || s.to_ascii_lowercase().contains("agent"))
                    || rev
                        .message
                        .as_deref()
                        .is_some_and(|m| m.to_ascii_lowercase().contains("mcp")));

            let author_name = rev
                .author
                .try_loaded()
                .and_then(|u| u.as_ref())
                .map(|u| u.name.clone())
                .or(snapshot_updated_by)
                .unwrap_or_else(|| {
                    if is_mcp {
                        "MCP Agent".to_owned()
                    } else {
                        "System".to_owned()
                    }
                });

            let status = parsed
                .as_ref()
                .and_then(|p| p.status)
                .map_or_else(|| status_slug(entry.status).to_owned(), |s| status_slug(s).to_owned());
            let slug = parsed
                .as_ref()
                .and_then(|p| p.slug.clone())
                .unwrap_or_else(|| entry.slug.clone());
            let published_at = parsed
                .as_ref()
                .and_then(|p| p.published_at)
                .map(|dt| dt.to_rfc3339());
            let data = parsed
                .as_ref()
                .map(|p| field_map_to_json_value(&p.data))
                .unwrap_or_else(|| json!({}));
            let body_markdown = parsed
                .and_then(|p| p.body_markdown)
                .unwrap_or_default();

            RevisionItemDto {
                id: rev.id,
                number,
                content_hash: rev.content_hash.clone(),
                short_hash: format_short_blake3(&rev.content_hash),
                status,
                origin: if is_mcp { "mcp".to_owned() } else { "human".to_owned() },
                author_initials: initials_for_name(&author_name),
                author_name,
                message: rev.message.clone(),
                is_current: number == total_snapshots && rev.content_hash == entry.content_hash,
                created_at: created_dt.to_rfc3339(),
                created_label: format_revision_timestamp(created_dt, now),
                created_relative: format_relative_time(created_dt, now),
                slug,
                published_at,
                data,
                body_markdown,
            }
        })
        .collect();

    let autosave = DraftAutosave::query()
        .filter(DraftAutosave::entry_id.eq(&entry.id))
        .filter(DraftAutosave::user_id.eq(user.id))
        .first()
        .await?
        .and_then(|row| project_autosave_dto(&row, now));

    let live_config = state.content_store.config();
    let site_domain = live_config
        .site(&entry.site)
        .or_else(|| live_config.default_site())
        .map(extract_site_domain)
        .unwrap_or_else(|| "localhost".to_owned());

    let current = CurrentEntrySnapshotDto {
        id: entry.id.clone(),
        slug: entry.slug.clone(),
        status: status_slug(entry.status).to_owned(),
        published_at: entry.published_at.map(|dt| dt.to_rfc3339()),
        updated_at: entry.updated_at.to_rfc3339(),
        updated_label: format_revision_timestamp(entry.updated_at, now),
        updated_by: entry.updated_by.clone(),
        etag: entry.content_hash.clone(),
        short_hash: format_short_blake3(&entry.content_hash),
        data: field_map_to_json_value(&entry.data),
        body_markdown: entry.body_markdown.clone().unwrap_or_default(),
    };

    let response = RevisionsIndexResponseDto {
        entry_id: entry.id.clone(),
        collection: entry.collection.clone(),
        site: entry.site.clone(),
        site_domain,
        current,
        revisions: projected,
        total_snapshots,
        next_revision_number,
        autosave,
        can_edit,
        can_publish,
        can_restore,
    };

    Ok(json_no_store(StatusCode::OK, response))
}

/// `PUT /cp/entries/{id}/autosave` — Save/update caller's provisional draft scratchpad in SQL.
///
/// Strictly never writes to disk, never mutates `ContentStore`, and never publishes live content.
pub async fn upsert_autosave(
    Params(entry_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(entry) = graph.entries_by_id.get(&entry_id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{entry_id}' not found."),
        ));
    };

    let collection_title = graph
        .collections
        .get(&entry.collection)
        .map_or_else(|| entry.collection.clone(), |c| c.title.clone());

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.edit", Some(&entry.collection)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.edit",
            Some(&entry.collection),
            &collection_title,
            &format!("auto-save entries in {collection_title}"),
            Some("collections"),
        )
        .await);
    }

    request.load_input().await?;
    let raw_bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if raw_bytes.len() > MAX_AUTOSAVE_PAYLOAD_BYTES {
        return Ok(json_no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({
                "error": "payload_too_large",
                "message": "Provisional auto-save payload exceeds the 2 MiB limit.",
            }),
        ));
    }

    let payload: UpsertAutosavePayload = serde_json::from_slice(raw_bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new(
                "payload",
                format!("Invalid auto-save JSON payload: {err}"),
            )],
            None,
        )
    })?;

    let blob = StoredAutosaveBlob {
        slug: if payload.slug.trim().is_empty() {
            entry.slug.clone()
        } else {
            payload.slug.trim().to_owned()
        },
        status: payload
            .status
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| status_slug(entry.status).to_owned()),
        published_at: payload
            .published_at
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty()),
        blueprint: payload
            .blueprint
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .or_else(|| Some(entry.blueprint.clone())),
        data: payload.data,
        body_markdown: payload.body_markdown.unwrap_or_default(),
    };

    let serialized = serde_json::to_string(&blob)
        .map_err(|err| std::io::Error::other(format!("failed to serialize autosave: {err}")))?;
    if serialized.len() > MAX_AUTOSAVE_PAYLOAD_BYTES {
        return Ok(json_no_store(
            StatusCode::PAYLOAD_TOO_LARGE,
            json!({
                "error": "payload_too_large",
                "message": "Provisional auto-save payload exceeds the 2 MiB limit.",
            }),
        ));
    }

    let content_hash = blake3::hash(serialized.as_bytes()).to_hex().to_string();
    let base_etag = payload
        .base_etag
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| Some(entry.content_hash.clone()));

    let saved_row = if let Some(mut existing) = DraftAutosave::query()
        .filter(DraftAutosave::entry_id.eq(&entry.id))
        .filter(DraftAutosave::user_id.eq(user.id))
        .first()
        .await?
    {
        update!(existing {
            collection: entry.collection.clone(),
            site: entry.site.clone(),
            base_etag: base_etag.clone(),
            payload_json: serialized.clone(),
            content_hash: content_hash.clone(),
        })
        .await?;
        existing
    } else {
        match create!(DraftAutosave {
            entry_id: entry.id.clone(),
            collection: entry.collection.clone(),
            site: entry.site.clone(),
            user_id: user.id,
            base_etag: base_etag.clone(),
            payload_json: serialized.clone(),
            content_hash: content_hash.clone(),
        })
        .await
        {
            Ok(created) => created,
            Err(_) => {
                // Handle concurrent first-save race on `(entry_id, user_id)` unique index cleanly.
                let mut existing = DraftAutosave::query()
                    .filter(DraftAutosave::entry_id.eq(&entry.id))
                    .filter(DraftAutosave::user_id.eq(user.id))
                    .first_or_fail()
                    .await?;
                update!(existing {
                    collection: entry.collection.clone(),
                    site: entry.site.clone(),
                    base_etag: base_etag,
                    payload_json: serialized,
                    content_hash: content_hash,
                })
                .await?;
                existing
            }
        }
    };

    let dto = project_autosave_dto(&saved_row, Utc::now());
    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "autosave": dto,
        }),
    ))
}

/// `DELETE /cp/entries/{id}/autosave` — Discard the caller's provisional draft scratchpad.
pub async fn discard_autosave(
    Params(entry_id): Params<String>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(entry) = graph.entries_by_id.get(&entry_id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{entry_id}' not found."),
        ));
    };

    let collection_title = graph
        .collections
        .get(&entry.collection)
        .map_or_else(|| entry.collection.clone(), |c| c.title.clone());

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.edit", Some(&entry.collection)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.edit",
            Some(&entry.collection),
            &collection_title,
            &format!("discard auto-saves in {collection_title}"),
            Some("collections"),
        )
        .await);
    }

    let discarded = delete_user_autosave(&entry.id, user.id).await;
    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "discarded": discarded,
        }),
    ))
}

/// `POST /cp/entries/{id}/revisions/{rev_id}/restore` — Restore content from an immutable snapshot.
///
/// Enforces T5.5 restore rules (`frame:2pbre0d4qv`):
/// - Restores content (`data` + `body_markdown`) ONLY; preserves current `status`, `published_at`,
///   `slug`, `site`, `blueprint`, and `origin_id`.
/// - Requires `entries.edit`, AND additionally requires `entries.publish` when restoring a
///   `Published` entry (since the change goes live immediately).
/// - Validates against the current Blueprint before writing atomically to disk.
/// - Records a new immutable revision snapshot (never deleting any prior snapshot), clears the
///   caller's provisional auto-save, logs an `AuditLog` entry, and broadcasts `EntrySaved`.
pub async fn restore(
    Params((entry_id, raw_rev_id)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();

    let Some(existing) = graph.entries_by_id.get(&entry_id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{entry_id}' not found."),
        ));
    };

    let collection_title = graph
        .collections
        .get(&existing.collection)
        .map_or_else(|| existing.collection.clone(), |c| c.title.clone());

    let roles = load_user_roles(&user).await;
    if !roles_allow_permission(&user, &roles, "entries.edit", Some(&existing.collection)) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.edit",
            Some(&existing.collection),
            &collection_title,
            &format!("restore revisions in {collection_title}"),
            Some("collections"),
        )
        .await);
    }

    let can_publish =
        roles_allow_permission(&user, &roles, "entries.publish", Some(&existing.collection));
    // Restoring a Published, Scheduled, or live-inherited origin entry mutates live/queued
    // publication content -> require `entries.publish`.
    if crate::http::handlers::cp::ai_proposals::entry_requires_publish_permission(&graph, existing)
        && !can_publish
    {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.publish",
            Some(&existing.collection),
            &collection_title,
            &format!("restore published or scheduled entries in {collection_title}"),
            Some("collections"),
        )
        .await);
    }

    let Ok(rev_id) = raw_rev_id.trim().parse::<i64>() else {
        return Ok(not_found_response(
            &request,
            &format!("Revision '{raw_rev_id}' not found."),
        ));
    };

    let Some(target_rev) = Revision::find(rev_id).await? else {
        return Ok(not_found_response(
            &request,
            &format!("Revision '{rev_id}' not found."),
        ));
    };

    // Strict ownership/scope check preventing cross-entry or cross-collection revision IDOR.
    if target_rev.entry_id != existing.id
        || target_rev.collection != existing.collection
        || target_rev.site != existing.site
    {
        return Ok(not_found_response(
            &request,
            &format!("Revision '{rev_id}' does not belong to entry '{entry_id}'."),
        ));
    }

    let payload: RestoreRevisionPayload = {
        let _ = request.load_input().await;
        request
            .content()
            .and_then(|b| (!b.is_empty()).then(|| serde_json::from_slice(b).ok()).flatten())
            .unwrap_or_default()
    };

    // Determine the chronological ordinal of the source revision (`Rev #N`) using lightweight
    // SQL `COUNT(*)` queries instead of loading every historical YAML snapshot into memory.
    let source_rev_count = Revision::query()
        .filter(Revision::entry_id.eq(&existing.id))
        .filter(Revision::collection.eq(&existing.collection))
        .filter(Revision::site.eq(&existing.site))
        .filter(Revision::id.le(target_rev.id))
        .count()
        .await?;
    let total_rev_count = Revision::query()
        .filter(Revision::entry_id.eq(&existing.id))
        .filter(Revision::collection.eq(&existing.collection))
        .filter(Revision::site.eq(&existing.site))
        .count()
        .await?;
    let source_rev_number = usize::try_from(source_rev_count).unwrap_or(1).max(1);
    let new_rev_number = usize::try_from(total_rev_count).unwrap_or(0) + 1;

    let parsed = parse_entry_snapshot(&target_rev.yaml_snapshot).map_err(|err| {
        to_invalid_input(
            &[FieldError::new(
                "revision",
                format!("Stored revision snapshot could not be parsed: {err}"),
            )],
            None,
        )
    })?;

    // Preserve current `slug` (never break live URLs on content restore) while restoring all
    // content fields from the snapshot.
    let mut restored_data = parsed.data;
    if let Some(bp) = graph.resolve_collection_blueprint(&existing.blueprint, &existing.collection) {
        if graph.blueprint_declares_field(bp, "slug") {
            restored_data.insert("slug".to_owned(), FieldValue::String(existing.slug.clone()));
        } else {
            restored_data.shift_remove("slug");
        }
    } else if restored_data.contains_key("slug") {
        restored_data.insert("slug".to_owned(), FieldValue::String(existing.slug.clone()));
    }

    let expected_etag = match resolve_expected_etag(&request, payload.expected_etag.as_deref()) {
        Ok(tag) => {
            if !can_publish {
                tag.or_else(|| Some(existing.content_hash.clone()))
            } else {
                tag
            }
        }
        Err(conflicting) => {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "error": "etag_mismatch",
                    "expected": conflicting,
                    "actual": existing.content_hash,
                    "message": "This entry was modified elsewhere. Reload before restoring a revision.",
                }),
            ));
        }
    };

    let before_hash = existing.content_hash.clone();
    let input = UpsertEntryInput {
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
        data: restored_data,
        body_markdown: parsed.body_markdown,
        expected_etag,
        coercion_options: CoercionOptions::default(),
    };

    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(StoreError::EtagMismatch { expected, actual }) => {
            return Ok(json_no_store(
                StatusCode::CONFLICT,
                json!({
                    "error": "etag_mismatch",
                    "expected": expected,
                    "actual": actual,
                    "message": "This entry was modified elsewhere. Reload before restoring a revision.",
                }),
            ));
        }
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_title, &existing.slug)
            {
                // A revision that is too large or too deeply nested has nothing to do with the Blueprint.
                let message = match &err {
                    StoreError::ValidationFailed { diagnostics }
                        if diagnostics.iter().all(|d| d.rule == "unstorable") =>
                    {
                        format!("This revision can't be restored. {}", errs[0].message)
                    }
                    _ => "This revision does not match the current Blueprint schema and cannot be restored as-is."
                        .to_owned(),
                };
                return Ok(json_no_store(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    json!({
                        "error": "blueprint_validation_failed",
                        "message": message,
                        "fieldErrors": errs.iter().map(|e| json!({
                            "field": e.field_path,
                            "message": e.message,
                        })).collect::<Vec<_>>(),
                    }),
                ));
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    // Append a new immutable restorative revision (no prior revision is ever deleted).
    let new_rev = record_entry_revision(
        &state,
        &saved,
        Some(user.id),
        Some(format!("Restored from Rev #{source_rev_number}")),
    )
    .await?;

    // Clear the restoring user's provisional auto-save (per `frame:2pbre0d4qv`).
    let autosave_replaced = delete_user_autosave(&saved.id, user.id).await;

    // Synchronously invalidate public HTML and sitemap caches so restored live entries reflect
    // immediately without waiting for TTL expiry.
    state.invalidate_entry_caches(&saved.id, &saved.collection);

    let title = entry_display_title(&saved);
    record_cp_audit(
        &user,
        "cp.entries.restore_revision",
        Some(saved.source_path.to_string_lossy().replace('\\', "/")),
        Some(format!(
            "Restored '{title}' from Rev #{source_rev_number} (saved as Rev #{new_rev_number})"
        )),
        Some(before_hash),
        Some(saved.content_hash.clone()),
    )
    .await;

    sync_origin_entry_lineage(&state, existing, &saved, Some(&user.name)).await;
    broadcast_entry_saved(&saved, &title).await;

    let now = Utc::now();
    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "id": saved.id,
            "etag": saved.content_hash,
            "status": status_slug(saved.status),
            "publishedAt": saved.published_at.map(|dt| dt.to_rfc3339()),
            "updatedAt": saved.updated_at.to_rfc3339(),
            "updatedLabel": format!("Saved · {}", format_relative_time(saved.updated_at, now)),
            "updatedBy": saved.updated_by,
            "data": field_map_to_json_value(&saved.data),
            "bodyMarkdown": saved.body_markdown.clone().unwrap_or_default(),
            "restoredFromRevisionId": target_rev.id,
            "restoredFromNumber": source_rev_number,
            "newRevisionId": new_rev.id,
            "newRevisionNumber": new_rev_number,
            "autosaveReplaced": autosave_replaced,
            "message": if saved.status == EntryStatus::Published {
                format!("Restored Rev #{source_rev_number} and published as Rev #{new_rev_number}.")
            } else {
                format!("Restored Rev #{source_rev_number} as Rev #{new_rev_number}.")
            },
        }),
    ))
}
