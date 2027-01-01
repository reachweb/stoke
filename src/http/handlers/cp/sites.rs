//! Multi-Site Switcher, Entry Localization, Origin Lineage Sync & Outdated Field Tracking (`T5.8`).
//!
//! Endpoints (mounted inside `cp_routes` under `CpAuthenticate` + session + CSRF):
//! - `POST /cp/sites/switch`                        — Switch active CP site in session (strictly validated against `config.sites`)
//! - `POST /cp/entries/{id}/localize/{target_site}` — Create a linked translation entry sharing `origin_id`
//! - `POST /cp/entries/{id}/localization/acknowledge` — Mark reviewed `Outdated` field(s) up to date without overwriting translations
//!
//! Invariants:
//! - Non-localizable (`localizable: false`) fields inherit automatically from the root origin via
//!   `stoke-core`'s `origin_id` lineage (`ContentGraph::resolve_entry_field`); syncing NEVER
//!   overwrites `localizable: true` translated fields.
//! - Operational `Outdated` flags and origin previous/current diff snapshots live exclusively in
//!   the SQL `entry_localization_field_states` table so flat-file Markdown/YAML Git diffs remain
//!   100% clean.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::Utc;
use indexmap::IndexMap;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::db;
use laravel::http::{IntoResponse, Redirect, Request, Response, StatusCode};
use laravel::inertia::Inertia;
use laravel::model::{create, update};
use laravel::routing::Params;
use laravel::session::Session;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::{CoercionOptions, EntryStatus, FieldValue};
use stoke_core::store::{ContentGraph, UpsertEntryInput};

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::compat::workflow::{chrono_to_jiff, jiff_to_chrono};
use crate::http::handlers::cp::entries::{
    broadcast_entry_saved, entry_display_title, forbidden_response, format_relative_time,
    json_no_store, load_user_roles, map_store_error_to_field_errors, not_found_response,
    read_json_payload, record_cp_audit, roles_allow_any, roles_allow_permission, status_slug,
    wants_json_api,
};
use crate::http::handlers::cp::revisions::record_entry_revision_best_effort;
use crate::http::handlers::cp::shared::{ACTIVE_SITE_SESSION_KEY, SharedSite};
use crate::models::{EntryLocalizationFieldState, User};
use crate::state::AppState;

const MAX_LINEAGE_HOPS: usize = 16;

// ============================================================================
// Wire DTOs
// ============================================================================

/// Single outdated `localizable: true` field change reported to `LocalizationPanel` and
/// `TranslationChangesDrawer` (`frame:1wo4w6opw7`, `frame:026ak1gury`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutdatedFieldDiffDto {
    pub handle: String,
    pub label: String,
    pub field_type: String,
    pub origin_previous: Value,
    pub origin_current: Value,
    pub origin_updated_at: String,
    pub origin_updated_relative: String,
    pub origin_updated_by: Option<String>,
}

/// Multi-site lineage metadata attached to `EntryEditorPayloadDto` (`T5.8`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryLocalizationDto {
    pub is_localized: bool,
    pub origin_entry_id: Option<String>,
    pub origin_site: Option<String>,
    pub origin_code: Option<String>,
    pub origin_name: Option<String>,
    pub origin_edit_url: Option<String>,
    pub origin_updated_at: Option<String>,
    pub origin_updated_relative: Option<String>,
    pub origin_updated_by: Option<String>,
    pub non_localizable_fields: Vec<String>,
    pub outdated_fields: Vec<OutdatedFieldDiffDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SwitchSitePayload {
    site: String,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct LocalizeEntryPayload {
    #[serde(default)]
    slug: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct AcknowledgeLocalizationPayload {
    #[serde(default)]
    fields: Vec<String>,
    #[serde(default)]
    all: bool,
}

// ============================================================================
// Lineage Helpers & Automatic Origin Sync
// ============================================================================

/// Walks `entry.origin_id` to its root origin entry in `graph` with cycle protection.
pub(crate) fn walk_to_root_origin<'a>(graph: &'a ContentGraph, entry: &'a Entry) -> &'a Entry {
    let mut visited: HashSet<&str> = HashSet::new();
    let mut current = entry;
    visited.insert(current.id.as_str());

    for _ in 0..MAX_LINEAGE_HOPS {
        let Some(oid) = current.origin_id.as_deref() else {
            break;
        };
        if !visited.insert(oid) {
            break;
        }
        let Some(parent) = graph.entries_by_id.get(oid) else {
            break;
        };
        current = parent.as_ref();
    }

    current
}

/// Returns `true` if `candidate` has `ancestor_id` anywhere in its `origin_id` lineage chain.
fn entry_has_ancestor(graph: &ContentGraph, candidate: &Entry, ancestor_id: &str) -> bool {
    let mut visited: HashSet<&str> = HashSet::new();
    visited.insert(candidate.id.as_str());
    let mut cursor = candidate.origin_id.as_deref();

    for _ in 0..MAX_LINEAGE_HOPS {
        let Some(oid) = cursor else {
            return false;
        };
        if oid == ancestor_id {
            return true;
        }
        if !visited.insert(oid) {
            return false;
        }
        cursor = graph
            .entries_by_id
            .get(oid)
            .and_then(|parent| parent.origin_id.as_deref());
    }

    false
}

/// Finds all linked localization entries in `graph` descending from `origin_entry_id`.
pub(crate) fn find_linked_localizations(
    graph: &ContentGraph,
    collection: &str,
    origin_entry_id: &str,
) -> Vec<Arc<Entry>> {
    let mut out: Vec<Arc<Entry>> = graph
        .entries_by_id
        .values()
        .filter(|candidate| {
            candidate.collection == collection
                && candidate.id != origin_entry_id
                && entry_has_ancestor(graph, candidate, origin_entry_id)
        })
        .cloned()
        .collect();
    out.sort_by(|a, b| a.site.cmp(&b.site).then_with(|| a.id.cmp(&b.id)));
    out
}

fn site_code(locale: &str, handle: &str) -> String {
    let base = locale.split(['-', '_']).next().unwrap_or(handle).trim();
    if base.is_empty() {
        handle.to_ascii_uppercase()
    } else {
        base.to_ascii_uppercase()
    }
}

fn field_value_to_json(val: Option<&FieldValue>) -> Value {
    match val {
        Some(v) => v.to_json_value().unwrap_or(Value::Null),
        None => Value::Null,
    }
}

fn canonical_json_eq(a: &Value, b: &Value) -> bool {
    a == b
}

/// Runs automatic origin lineage sync after an entry is saved or published (`T5.8`):
///
/// 1. Non-localizable (`localizable: false`) fields inherit automatically from the root origin
///    via `ContentGraph::resolve_entry_field`; this helper invalidates cached public HTML for all
///    linked localizations and never overwrites any `localizable: true` translated field.
/// 2. Whenever a `localizable: true` field (or `body_markdown`) changes on the origin, upserts an
///    operational SQL row in `entry_localization_field_states` marking that field `Outdated` on
///    every linked localization while preserving the first unacknowledged `origin_previous_json`
///    snapshot so translators always see the full accumulated change.
pub(crate) async fn sync_origin_entry_lineage(
    state: &AppState,
    before: &Entry,
    after: &Entry,
    updated_by: Option<&str>,
) {
    let graph = state.content_store.load();
    let localizations = find_linked_localizations(&graph, &after.collection, &after.id);
    if localizations.is_empty() {
        return;
    }

    let bp = graph.resolve_collection_blueprint(&after.blueprint, &after.collection);
    let resolved_fields = bp
        .and_then(|blueprint| blueprint.resolve_fields(&graph.fieldsets, &graph.blocks).ok())
        .unwrap_or_default();

    let mut localizable_handles: Vec<String> = Vec::new();
    let mut non_localizable_handles: Vec<String> = Vec::new();
    let mut seen_handles: HashSet<String> = HashSet::new();

    for rf in &resolved_fields {
        let handle = rf.field.handle.clone();
        if handle == "slug" || !seen_handles.insert(handle.clone()) {
            continue;
        }
        if rf.field.localizable {
            localizable_handles.push(handle);
        } else if graph.field_has_nested_localizable(&rf.field) {
            // Partially-localizable container: track drift for nested localizable fields AND
            // invalidate linked localization caches when non-localizable siblings change.
            localizable_handles.push(handle.clone());
            non_localizable_handles.push(handle);
        } else {
            non_localizable_handles.push(handle);
        }
    }

    // Also inspect any undeclared `title` key on zero-blueprint collections.
    if !seen_handles.contains("title")
        && (before.data.contains_key("title") || after.data.contains_key("title"))
    {
        localizable_handles.push("title".to_owned());
    }

    // 1. Check whether any non-localizable field or publication status changed so linked
    //    localizations' static HTML caches (and hreflang clusters) invalidate immediately.
    let non_localizable_changed = non_localizable_handles.iter().any(|handle| {
        field_value_to_json(before.data.get(handle)) != field_value_to_json(after.data.get(handle))
    }) || before.status != after.status
        || before.published_at != after.published_at;

    if non_localizable_changed {
        for loc in &localizations {
            state.html_cache.invalidate_tag(&format!("entry:{}", loc.id));
            state.html_cache.invalidate_tag(&format!("site:{}", loc.site));
        }
        if let Ok(mut guard) = state.sitemap_cache.write() {
            guard.clear();
        }
    }

    // 2. Collect every changed `localizable: true` field (plus `body_markdown`).
    let mut changed_localizable: Vec<(String, Value, Value)> = Vec::new();
    for handle in &localizable_handles {
        let prev_val = field_value_to_json(before.data.get(handle));
        let next_val = field_value_to_json(after.data.get(handle));
        if !canonical_json_eq(&prev_val, &next_val) {
            changed_localizable.push((handle.clone(), prev_val, next_val));
        }
    }

    let prev_body = before.body_markdown.clone().unwrap_or_default();
    let next_body = after.body_markdown.clone().unwrap_or_default();
    if prev_body.trim_end() != next_body.trim_end() {
        changed_localizable.push((
            "body_markdown".to_owned(),
            Value::String(prev_body),
            Value::String(next_body),
        ));
    }

    if changed_localizable.is_empty() {
        return;
    }

    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let actor = updated_by
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| after.updated_by.clone());

    let origin_entry_id = after.id.clone();
    let loc_targets: Vec<(String, String, String)> = localizations
        .iter()
        .map(|loc| (loc.id.clone(), loc.collection.clone(), loc.site.clone()))
        .collect();
    let changed_serialized: Vec<(String, String, String)> = changed_localizable
        .iter()
        .map(|(handle, prev_val, next_val)| {
            (
                handle.clone(),
                serde_json::to_string(prev_val).unwrap_or_else(|_| "null".to_owned()),
                serde_json::to_string(next_val).unwrap_or_else(|_| "null".to_owned()),
            )
        })
        .collect();

    if let Err(err) = Box::pin(db::transaction(async move |tx| {
        let loc_ids: Vec<&str> = loc_targets.iter().map(|(id, _, _)| id.as_str()).collect();
        let handles: Vec<&str> = changed_serialized
            .iter()
            .map(|(handle, _, _)| handle.as_str())
            .collect();

        // Batch-load all existing localization drift rows in one query (zero N*M SELECTs),
        // locking existing rows on PostgreSQL (`lock_for_update` is a no-op on SQLite).
        let mut existing_by_key: HashMap<(String, String), EntryLocalizationFieldState> =
            EntryLocalizationFieldState::query()
                .filter(EntryLocalizationFieldState::entry_id.is_in(loc_ids))
                .filter(EntryLocalizationFieldState::field_handle.is_in(handles))
                .lock_for_update()
                .get()
                .await?
                .into_iter()
                .map(|row| ((row.entry_id.clone(), row.field_handle.clone()), row))
                .collect();

        for (loc_id, loc_collection, loc_site) in &loc_targets {
            for (handle, prev_json, next_json) in &changed_serialized {
                let maybe_row = existing_by_key.remove(&(loc_id.clone(), handle.clone()));
                if let Some(mut row) = maybe_row {
                    // Preserve the earliest unacknowledged `origin_previous_json` so repeated
                    // origin edits before review never lose the initial diff baseline. If the
                    // origin value reverts back to that baseline, clear `is_outdated` cleanly.
                    let kept_prev = if row.is_outdated {
                        row.origin_previous_json
                            .clone()
                            .or_else(|| Some(prev_json.clone()))
                    } else {
                        Some(prev_json.clone())
                    };
                    let still_outdated = kept_prev.as_deref() != Some(next_json.as_str());
                    update!(row {
                        origin_entry_id: origin_entry_id.clone(),
                        collection: loc_collection.clone(),
                        site: loc_site.clone(),
                        is_outdated: still_outdated,
                        origin_previous_json: kept_prev,
                        origin_current_json: Some(next_json.clone()),
                        origin_updated_at: now_ts,
                        origin_updated_by: actor.clone(),
                        acknowledged_at: if still_outdated { None } else { Some(now_ts) },
                        acknowledged_by: None,
                    })
                    .await?;
                } else {
                    // Run insert inside a savepoint so a PostgreSQL concurrent-insert unique
                    // violation on `(entry_id, field_handle)` rolls back only the savepoint
                    // (preventing SQLSTATE 25P02) and converges via locked update.
                    let insert_result = {
                        let mut savepoint = tx.begin().await?;
                        let res = savepoint
                            .scope(async |_sp| {
                                create!(EntryLocalizationFieldState {
                                    entry_id: loc_id.clone(),
                                    origin_entry_id: origin_entry_id.clone(),
                                    collection: loc_collection.clone(),
                                    site: loc_site.clone(),
                                    field_handle: handle.clone(),
                                    is_outdated: true,
                                    origin_previous_json: Some(prev_json.clone()),
                                    origin_current_json: Some(next_json.clone()),
                                    origin_updated_at: now_ts,
                                    origin_updated_by: actor.clone(),
                                })
                                .await
                            })
                            .await;
                        match res {
                            Ok(_) => {
                                savepoint.commit().await?;
                                Ok(())
                            }
                            Err(err) => {
                                savepoint.rollback().await?;
                                Err(err)
                            }
                        }
                    };

                    if let Err(err) = insert_result {
                        if !db::is_unique_violation(&err) {
                            return Err(err);
                        }
                        if let Some(mut row) = EntryLocalizationFieldState::query()
                            .filter(EntryLocalizationFieldState::entry_id.eq(loc_id.as_str()))
                            .filter(EntryLocalizationFieldState::field_handle.eq(handle.as_str()))
                            .lock_for_update()
                            .first()
                            .await?
                        {
                            let kept_prev = if row.is_outdated {
                                row.origin_previous_json
                                    .clone()
                                    .or_else(|| Some(prev_json.clone()))
                            } else {
                                Some(prev_json.clone())
                            };
                            let still_outdated = kept_prev.as_deref() != Some(next_json.as_str());
                            update!(row {
                                origin_entry_id: origin_entry_id.clone(),
                                collection: loc_collection.clone(),
                                site: loc_site.clone(),
                                is_outdated: still_outdated,
                                origin_previous_json: kept_prev,
                                origin_current_json: Some(next_json.clone()),
                                origin_updated_at: now_ts,
                                origin_updated_by: actor.clone(),
                                acknowledged_at: if still_outdated { None } else { Some(now_ts) },
                                acknowledged_by: None,
                            })
                            .await?;
                        }
                    }
                }
            }
        }

        Ok::<_, laravel::Error>(())
    }))
    .await
    {
        tracing::warn!(
            target: "stoke::multisite",
            origin_entry_id = %after.id,
            error = %err,
            "failed to sync localization outdated state transactionally"
        );
    }
}

/// Removes operational localization drift records when an entry (or its origin) is deleted.
pub(crate) async fn delete_localization_states_for_entry(entry_id: &str) {
    let _ = db::query!(
        "DELETE FROM entry_localization_field_states WHERE entry_id = {entry_id} OR origin_entry_id = {entry_id}"
    )
    .delete()
    .await;
}

#[derive(db::FromRow)]
struct EntryOutdatedCountRow {
    entry_id: String,
    outdated_count: i64,
}

/// Counts currently outdated fields per localized entry ID for a translation cluster in a single
/// grouped SQL query (PostgreSQL- and SQLite-compatible boolean binding; zero N+1 queries).
pub(crate) async fn load_outdated_counts_for_entries(
    entry_ids: &[String],
) -> HashMap<String, usize> {
    if entry_ids.is_empty() {
        return HashMap::new();
    }

    let mut counts: HashMap<String, usize> = HashMap::new();
    for chunk in entry_ids.chunks(500) {
        let Ok(rows) = db::table("entry_localization_field_states")
            .select((
                EntryLocalizationFieldState::entry_id,
                EntryLocalizationFieldState::id
                    .count()
                    .alias("outdated_count"),
            ))
            .filter(
                EntryLocalizationFieldState::entry_id.is_in(chunk.iter().map(String::as_str)),
            )
            .filter(EntryLocalizationFieldState::is_outdated.eq(true))
            .group_by([EntryLocalizationFieldState::entry_id])
            .get::<EntryOutdatedCountRow>()
            .await
        else {
            continue;
        };

        for row in rows {
            if row.outdated_count > 0 {
                counts.insert(
                    row.entry_id,
                    usize::try_from(row.outdated_count).unwrap_or(0),
                );
            }
        }
    }
    counts
}

/// Loads full [`EntryLocalizationDto`] for `entry` in `Entries/Edit.tsx`.
pub(crate) async fn load_localization_context_for_entry(
    state: &AppState,
    graph: &ContentGraph,
    entry: &Entry,
    fields: &[crate::http::handlers::cp::entries::ResolvedFieldDto],
    cp_prefix: &str,
) -> EntryLocalizationDto {
    let config = state.content_store.config();
    let nested_localizable: std::collections::HashSet<String> = graph
        .blueprint_for_entry(entry)
        .and_then(|bp| bp.resolve_fields(&graph.fieldsets, &graph.blocks).ok())
        .map(|resolved| {
            resolved
                .into_iter()
                .filter(|rf| graph.field_has_nested_localizable(&rf.field))
                .map(|rf| rf.field.handle)
                .collect()
        })
        .unwrap_or_default();
    let non_localizable_fields: Vec<String> = fields
        .iter()
        .filter(|f| !f.localizable && f.handle != "slug" && !nested_localizable.contains(&f.handle))
        .map(|f| f.handle.clone())
        .collect();

    if entry.origin_id.is_none() {
        return EntryLocalizationDto {
            is_localized: false,
            origin_entry_id: None,
            origin_site: None,
            origin_code: None,
            origin_name: None,
            origin_edit_url: None,
            origin_updated_at: None,
            origin_updated_relative: None,
            origin_updated_by: None,
            non_localizable_fields,
            outdated_fields: Vec::new(),
        };
    }

    let root_origin = walk_to_root_origin(graph, entry);
    let origin_site_cfg = config.site(&root_origin.site);
    let origin_code = origin_site_cfg
        .map(|s| site_code(&s.locale, &s.handle))
        .unwrap_or_else(|| root_origin.site.to_ascii_uppercase());
    let origin_name = origin_site_cfg
        .map(|s| s.name.clone())
        .unwrap_or_else(|| root_origin.site.clone());

    let now = Utc::now();
    let rows = EntryLocalizationFieldState::query()
        .filter(EntryLocalizationFieldState::entry_id.eq(&entry.id))
        .filter(EntryLocalizationFieldState::is_outdated.eq(true))
        .get()
        .await
        .unwrap_or_default();

    let field_meta_by_handle: HashMap<&str, (&str, &str)> = fields
        .iter()
        .map(|f| (f.handle.as_str(), (f.display.as_str(), f.field_type.as_str())))
        .collect();

    let mut latest_origin_ts = root_origin.updated_at;
    let mut latest_origin_by = root_origin.updated_by.clone();
    let mut outdated_fields: Vec<OutdatedFieldDiffDto> = Vec::with_capacity(rows.len());

    // Preserve Blueprint field ordering (with `body_markdown` last).
    let mut order_map: HashMap<&str, usize> = fields
        .iter()
        .enumerate()
        .map(|(i, f)| (f.handle.as_str(), i))
        .collect();
    order_map.insert("body_markdown", usize::MAX);

    let mut sorted_rows = rows;
    sorted_rows.sort_by_key(|row| {
        (
            order_map
                .get(row.field_handle.as_str())
                .copied()
                .unwrap_or(usize::MAX - 1),
            row.field_handle.clone(),
        )
    });

    for row in sorted_rows {
        let updated_dt = jiff_to_chrono(row.origin_updated_at).unwrap_or(root_origin.updated_at);
        if updated_dt >= latest_origin_ts {
            latest_origin_ts = updated_dt;
            if row.origin_updated_by.is_some() {
                latest_origin_by = row.origin_updated_by.clone();
            }
        }
        let (label, field_type) = if row.field_handle == "body_markdown" {
            ("Body".to_owned(), "markdown".to_owned())
        } else if let Some((disp, ft)) = field_meta_by_handle.get(row.field_handle.as_str()) {
            ((*disp).to_owned(), (*ft).to_owned())
        } else {
            (row.field_handle.clone(), "text".to_owned())
        };

        let origin_previous = row
            .origin_previous_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or(Value::Null);
        let origin_current = row
            .origin_current_json
            .as_deref()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or(Value::Null);

        outdated_fields.push(OutdatedFieldDiffDto {
            handle: row.field_handle,
            label,
            field_type,
            origin_previous,
            origin_current,
            origin_updated_at: updated_dt.to_rfc3339(),
            origin_updated_relative: format_relative_time(updated_dt, now),
            origin_updated_by: row.origin_updated_by,
        });
    }

    EntryLocalizationDto {
        is_localized: true,
        origin_entry_id: Some(root_origin.id.clone()),
        origin_site: Some(root_origin.site.clone()),
        origin_code: Some(origin_code),
        origin_name: Some(origin_name),
        origin_edit_url: Some(format!(
            "{cp_prefix}/collections/{}/entries/{}",
            root_origin.collection, root_origin.id
        )),
        origin_updated_at: Some(latest_origin_ts.to_rfc3339()),
        origin_updated_relative: Some(format_relative_time(latest_origin_ts, now)),
        origin_updated_by: latest_origin_by,
        non_localizable_fields,
        outdated_fields,
    }
}

/// Computes a collision-free slug in `target_site` starting from `desired_slug`.
fn resolve_unique_localized_slug(
    graph: &ContentGraph,
    collection: &CollectionConfig,
    target_site: &str,
    desired_slug: &str,
) -> String {
    let base = desired_slug.trim().to_ascii_lowercase();
    let existing_slugs: HashSet<&str> = graph
        .entries_by_id
        .values()
        .filter(|e| e.collection == collection.handle && e.site == target_site)
        .map(|e| e.slug.as_str())
        .collect();

    if !existing_slugs.contains(base.as_str()) {
        return base;
    }

    let site_candidate = format!("{base}-{target_site}");
    if !existing_slugs.contains(site_candidate.as_str()) {
        return site_candidate;
    }

    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if !existing_slugs.contains(candidate.as_str()) {
            return candidate;
        }
    }

    format!("{base}-{}", ulid::Ulid::generate().to_string().to_ascii_lowercase())
}

// ============================================================================
// HTTP Handlers
// ============================================================================

/// `POST /cp/sites/switch` (also aliased at `POST /cp/site`) — Persist active CP site in session.
pub async fn switch_site(
    Authenticated(_user): Authenticated<User>,
    state: Inject<AppState>,
    session: Session,
    mut request: Request,
) -> laravel::Result<Response> {
    let payload: SwitchSitePayload = read_json_payload(&mut request).await?;
    let requested = payload.site.trim();
    let config = state.content_store.config();

    let Some(site_cfg) = config.sites.iter().find(|s| s.handle == requested) else {
        return Err(to_invalid_input(
            &[FieldError::new(
                "site",
                format!("Unknown site handle '{requested}'."),
            )],
            None,
        )
        .into());
    };

    session.put(ACTIVE_SITE_SESSION_KEY, &site_cfg.handle);

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "ok": true,
                "activeSite": SharedSite::for_host(&config, &request.host(), site_cfg),
            }),
        ));
    }

    Ok(Redirect::back().into_response())
}

/// `POST /cp/entries/{id}/localize/{target_site}` — Create a linked translation entry (`T5.8`).
///
/// Enforces fail-closed RBAC (`entries.create` or `entries.edit`), site/collection eligibility,
/// duplicate localization protection (`409 Conflict`), and `origin_id` root normalization:
/// - Non-localizable fields inherit automatically from the root origin (`stoke-core` R1.1 §1.3).
/// - Localizable fields are initialized cleanly from the origin so the translator can begin
///   translating immediately without breaking required validation rules.
pub async fn localize_entry(
    Params((entry_id, target_site)): Params<(String, String)>,
    Authenticated(user): Authenticated<User>,
    state: Inject<AppState>,
    inertia: Inertia,
    mut request: Request,
) -> laravel::Result<Response> {
    let cp_prefix = state.config.brand.cp_prefix.trim_end_matches('/');
    let graph = state.content_store.load();
    let config = state.content_store.config();

    let Some(source_entry) = graph.entries_by_id.get(&entry_id) else {
        return Ok(not_found_response(
            &request,
            &format!("Entry '{entry_id}' not found."),
        ));
    };

    let Some(collection_cfg) = graph.collections.get(&source_entry.collection) else {
        return Ok(not_found_response(
            &request,
            &format!("Collection '{}' not found.", source_entry.collection),
        ));
    };

    let roles = load_user_roles(&user).await;
    if !roles_allow_any(
        &user,
        &roles,
        &["entries.create", "entries.edit"],
        Some(&collection_cfg.handle),
    ) {
        return Ok(forbidden_response(
            &user,
            &request,
            cp_prefix,
            "entries.create",
            Some(&collection_cfg.handle),
            &collection_cfg.title,
            &format!("localize entries in {}", collection_cfg.title),
            Some("collections"),
        )
        .await);
    }

    let trimmed_target = target_site.trim();
    let Some(target_site_cfg) = config.site(trimmed_target) else {
        return Err(to_invalid_input(
            &[FieldError::new(
                "target_site",
                format!("Unknown site handle '{trimmed_target}'."),
            )],
            None,
        )
        .into());
    };

    if !collection_cfg.sites.is_empty()
        && !collection_cfg.sites.iter().any(|s| s == trimmed_target)
    {
        return Err(to_invalid_input(
            &[FieldError::new(
                "target_site",
                format!(
                    "Collection '{}' is not enabled for site '{}'.",
                    collection_cfg.handle, trimmed_target
                ),
            )],
            None,
        )
        .into());
    }

    let root_origin = walk_to_root_origin(&graph, source_entry);
    if root_origin.site == trimmed_target || source_entry.site == trimmed_target {
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "already_localized",
                "message": format!("Entry already exists for site '{}'.", trimmed_target),
                "existingEntryId": root_origin.id,
                "editUrl": format!("{cp_prefix}/collections/{}/entries/{}", collection_cfg.handle, root_origin.id),
            }),
        ));
    }

    // Reject duplicate localization for the same `(origin_cluster, target_site)`.
    if let Some(existing_loc) = graph.entries_by_id.values().find(|candidate| {
        candidate.collection == collection_cfg.handle
            && candidate.site == trimmed_target
            && (candidate.id == root_origin.id
                || entry_has_ancestor(&graph, candidate, &root_origin.id))
    }) {
        return Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "already_localized",
                "message": format!("A localization for '{}' already exists.", target_site_cfg.name),
                "existingEntryId": existing_loc.id,
                "editUrl": format!("{cp_prefix}/collections/{}/entries/{}", collection_cfg.handle, existing_loc.id),
            }),
        ));
    }

    let payload: LocalizeEntryPayload = {
        let _ = request.load_input().await;
        request
            .content()
            .and_then(|b| (!b.is_empty()).then(|| serde_json::from_slice(b).ok()).flatten())
            .unwrap_or_default()
    };

    let desired_slug = payload
        .slug
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&root_origin.slug);
    let slug = resolve_unique_localized_slug(&graph, collection_cfg, trimmed_target, desired_slug);

    // Initialize `localizable: true` fields cleanly from the origin while leaving `localizable: false`
    // fields omitted so `stoke-core` inherits them live from `origin_id` with zero flat-file drift.
    let bp = graph.resolve_collection_blueprint(&root_origin.blueprint, &collection_cfg.handle);
    let mut localized_data = IndexMap::new();
    if let Some(blueprint) = bp
        && let Ok(resolved) = blueprint.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for rf in resolved {
            if rf.field.handle == "slug" {
                localized_data.insert("slug".to_owned(), FieldValue::String(slug.clone()));
            } else if rf.field.localizable
                && let Some(val) = root_origin.data.get(&rf.field.handle)
            {
                localized_data.insert(rf.field.handle.clone(), val.clone());
            }
        }
    } else {
        for (k, v) in &root_origin.data {
            if k == "slug" {
                localized_data.insert("slug".to_owned(), FieldValue::String(slug.clone()));
            } else {
                localized_data.insert(k.clone(), v.clone());
            }
        }
    }

    let input = UpsertEntryInput {
        id: None,
        collection: collection_cfg.handle.clone(),
        blueprint: Some(root_origin.blueprint.clone()),
        site: Some(trimmed_target.to_owned()),
        origin_id: Some(root_origin.id.clone()),
        slug: slug.clone(),
        status: EntryStatus::Draft,
        published_at: None,
        updated_at: None,
        updated_by: Some(user.name.clone()),
        data: localized_data,
        body_markdown: root_origin.body_markdown.clone(),
        expected_etag: None,
        coercion_options: CoercionOptions::default(),
    };

    let saved = match state.content_store.upsert_entry(input).await {
        Ok(entry) => entry,
        Err(err) => {
            if let Some(errs) =
                map_store_error_to_field_errors(&err, &collection_cfg.title, &slug)
            {
                return Err(to_invalid_input(&errs, None).into());
            }
            return Err(std::io::Error::other(err.to_string()).into());
        }
    };

    let title = entry_display_title(&saved);
    record_entry_revision_best_effort(
        &state,
        &saved,
        Some(user.id),
        Some(format!(
            "Localized from {} ({}) to {}",
            root_origin.site, root_origin.id, trimmed_target
        )),
    )
    .await;
    record_cp_audit(
        &user,
        "cp.entries.localize",
        Some(saved.source_path.to_string_lossy().replace('\\', "/")),
        Some(format!(
            "Localized '{}' ({}) to site '{}'",
            title, root_origin.id, trimmed_target
        )),
        None,
        Some(saved.content_hash.clone()),
    )
    .await;
    broadcast_entry_saved(&saved, &title).await;

    let edit_url = format!(
        "{cp_prefix}/collections/{}/entries/{}",
        saved.collection, saved.id
    );

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::CREATED,
            json!({
                "ok": true,
                "id": saved.id,
                "collection": saved.collection,
                "site": saved.site,
                "originId": saved.origin_id,
                "slug": saved.slug,
                "uri": saved.uri,
                "status": status_slug(saved.status),
                "etag": saved.content_hash,
                "editUrl": edit_url,
                "message": format!("Created {} localization.", target_site_cfg.name),
            }),
        ));
    }

    inertia.flash("success", format!("Created {} localization.", target_site_cfg.name));
    Ok(Redirect::to(edit_url).into_response())
}

/// `POST /cp/entries/{id}/localization/acknowledge` — Mark reviewed `Outdated` fields up to date
/// without ever modifying or overwriting translated flat-file content (`T5.8`).
pub async fn acknowledge_localization(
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
            &format!("update translation status in {collection_title}"),
            Some("collections"),
        )
        .await);
    }

    if entry.origin_id.is_none() {
        return Err(to_invalid_input(
            &[FieldError::new(
                "entry",
                "Origin entries do not have localization drift to acknowledge.",
            )],
            None,
        )
        .into());
    }

    let payload: AcknowledgeLocalizationPayload = {
        let _ = request.load_input().await;
        request
            .content()
            .and_then(|b| (!b.is_empty()).then(|| serde_json::from_slice(b).ok()).flatten())
            .unwrap_or_default()
    };

    let requested_set: HashSet<String> = payload
        .fields
        .into_iter()
        .map(|f| f.trim().to_owned())
        .filter(|f| !f.is_empty())
        .collect();
    if !payload.all && requested_set.is_empty() {
        return Err(to_invalid_input(
            &[FieldError::new(
                "fields",
                "Specify at least one field handle to acknowledge, or set all: true.",
            )],
            None,
        )
        .into());
    }
    let acknowledge_all = payload.all;

    let rows = EntryLocalizationFieldState::query()
        .filter(EntryLocalizationFieldState::entry_id.eq(&entry.id))
        .filter(EntryLocalizationFieldState::is_outdated.eq(true))
        .get()
        .await?;

    let now_ts = chrono_to_jiff(Utc::now()).unwrap_or_else(|_| laravel::now().timestamp());
    let mut acknowledged_fields: Vec<String> = Vec::new();
    let mut remaining_fields: Vec<String> = Vec::new();

    for mut row in rows {
        if acknowledge_all || requested_set.contains(&row.field_handle) {
            let handle = row.field_handle.clone();
            update!(row {
                is_outdated: false,
                acknowledged_at: Some(now_ts),
                acknowledged_by: Some(user.id),
            })
            .await?;
            acknowledged_fields.push(handle);
        } else {
            remaining_fields.push(row.field_handle);
        }
    }

    acknowledged_fields.sort();
    remaining_fields.sort();

    record_cp_audit(
        &user,
        "cp.entries.acknowledge_localization",
        Some(entry.source_path.to_string_lossy().replace('\\', "/")),
        Some(format!(
            "Marked {} localization {} up to date ({})",
            acknowledged_fields.len(),
            if acknowledged_fields.len() == 1 {
                "field"
            } else {
                "fields"
            },
            acknowledged_fields.join(", ")
        )),
        None,
        None,
    )
    .await;

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "entryId": entry.id,
            "acknowledgedFields": acknowledged_fields,
            "remainingOutdatedCount": remaining_fields.len(),
            "remainingOutdatedFields": remaining_fields,
        }),
    ))
}
