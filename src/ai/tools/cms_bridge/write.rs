//! Approval-gated write tools (`upsert_entry_draft`, `delete_entry`, `update_asset_meta`) and
//! live approval reason evaluation for [`StokeEditorialAgent`].

use std::collections::BTreeMap;
use std::future::Future;

use chrono::{DateTime, Utc};
use laravel::ai::{Approval, ToolCall, tool};
use laravel::db;
use laravel::model::{create, update};
use serde_json::{Value, json};
use stoke_core::schema::{CoercionOptions, EntryStatus, FieldValue};
use stoke_core::search::SearchIndex;
use stoke_core::store::UpsertEntryInput;
use stoke_git::GitAuthor;
use stoke_media::{AssetMetaUpdate, normalize_asset_rel_path};

use crate::ai::agents::StokeEditorialAgent;
use crate::http::handlers::cp::entries::{
    broadcast_entry_deleted, broadcast_entry_saved, entry_display_title, status_slug,
};
use crate::http::handlers::cp::revisions::delete_all_autosaves_for_entry;
use crate::http::handlers::cp::sites::{
    delete_localization_states_for_entry, sync_origin_entry_lineage,
};
use crate::http::handlers::cp::workflows::{
    cancel_open_reviews_for_entry, cleanup_entry_workflows_on_delete, current_wall_utc,
    replace_entry_schedule, restore_entry_after_tx_failure,
};
use crate::models::{AuditLog, EditorialReview, Revision, User};
use crate::workflows::{broadcast_review_updated, cancel_active_schedule_for_entry};

use super::invariants::{
    collect_entry_backlinks, find_live_or_scheduled_impact, is_or_goes_live, map_media_tool_error,
    map_store_tool_error, parse_entry_status, posix_path, read_asset_meta_sync,
    require_unpublished_entry, resolve_upsert_target, tool_conflict, tool_forbidden, tool_internal,
    tool_not_found, tool_unprocessable, validate_safe_slug, validate_safe_snake_handle,
};

/// Maximum character length for asset metadata text fields (`alt`, `caption`, `credit`).
const MAX_META_TEXT_CHARS: usize = 1_000;

/// Resolves human-readable actor name and [`GitAuthor`] for auto-commit and broadcast metadata.
async fn resolve_git_author(user_id: i64, fallback_actor: &str) -> (String, GitAuthor) {
    match User::find(user_id).await {
        Ok(Some(user)) => (user.name.clone(), GitAuthor::new(&user.name, &user.email)),
        _ => (fallback_actor.to_owned(), GitAuthor::stoke_default()),
    }
}

/// Runs a write and its follow-up work to completion even when the caller is dropped.
///
/// Closing an AI Studio tab cancels the agent run at its next await point. Without this, that could
/// land between saving a file and recording its review, schedule, and audit rows.
async fn run_to_completion<F>(work: F) -> laravel::Result<Value>
where
    F: Future<Output = laravel::Result<Value>> + Send + 'static,
{
    laravel::task::spawn(work)
        .await
        .map_err(|err| tool_internal(format!("content write task failed: {err}")))?
}

/// Dynamic approval predicate for [`upsert_entry_draft`].
///
/// Requires explicit human approval whenever:
/// 1. Modifying an existing `Published` or `Scheduled` entry (or an origin entry inherited by a
///    `Published`/`Scheduled` translation — `V2.3`),
/// 2. Requesting `"published"` or `"scheduled"` status, OR
/// 3. `agent.session.draft_only_policy` is enabled.
///
/// Returns `None` when the invoking user lacks collection edit/create RBAC so the tool fails
/// immediately with `403 Forbidden` without leaking hidden entry state.
#[allow(clippy::too_many_arguments)]
fn requires_entry_write_approval(
    agent: &StokeEditorialAgent,
    collection: &str,
    slug: &str,
    id: &Option<String>,
    site: &Option<String>,
    _blueprint: &Option<String>,
    _origin_id: &Option<String>,
    status: &Option<String>,
    _published_at: &Option<String>,
    _data: &Option<BTreeMap<String, Value>>,
    _body_markdown: &Option<String>,
    _expected_etag: &Option<String>,
    _commit_message: &Option<String>,
) -> Option<Approval> {
    let col = collection.trim();
    if col.is_empty() {
        return None;
    }

    let graph = agent.state.content_store.load();

    // If an explicit ID belongs to another collection, let execute() fail fast with 403/422.
    if let Some(eid) = id.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && let Some(found) = graph.entry(eid)
        && found.collection != col
    {
        return None;
    }

    let Ok((_effective_site, existing)) = resolve_upsert_target(
        &graph,
        &agent.session,
        col,
        slug,
        site.as_deref(),
        id.as_deref(),
    ) else {
        return None;
    };

    // Fail fast in execute() with 403 when user lacks permission — never prompt for approval or
    // leak whether a hidden entry is published in a restricted collection.
    let authorized = if existing.is_some() {
        agent.session.can_edit_collection(col)
    } else {
        agent.session.can_create_collection(col)
    };
    if !authorized {
        return None;
    }

    let requested_status = status
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase);
    let requests_live = matches!(
        requested_status.as_deref(),
        Some("published" | "scheduled")
    );

    if let Some(entry) = existing
        && let Some((affected, relation)) = find_live_or_scheduled_impact(&graph, &entry.id)
    {
        let state = if affected.status == EntryStatus::Scheduled {
            "scheduled"
        } else {
            "published"
        };
        return Some(Approval::required(Some(format!(
            "Updating entry '{}' ('{}') in collection '{}' affects {relation} which is currently {state} and requires approval.",
            entry.id,
            entry_display_title(entry),
            col
        ))));
    }

    if requests_live {
        return Some(Approval::required(Some(format!(
            "Setting entry '{col}/{}' to '{}' requires explicit human approval.",
            slug.trim(),
            requested_status.as_deref().unwrap_or("published")
        ))));
    }

    if agent.session.draft_only_policy {
        return Some(Approval::required(Some(format!(
            "Workspace draft_only_policy requires human approval before writing entry '{col}/{}'.",
            slug.trim()
        ))));
    }

    None
}

/// Create or update a CMS entry validated against its Blueprint and `V2.3`/`V2.4` invariants.
///
/// When updating an existing entry, omitted `status`, `body_markdown`, and untouched `data` keys
/// are preserved rather than silently cleared or unpublished. Requires explicit human approval when
/// modifying a `Published`/`Scheduled` entry (or its multi-site origin), requesting
/// `published`/`scheduled` status, or when `draft_only_policy` is active. Under `draft_only_policy`
/// or when the user lacks `entries.publish`, live publish requests are downgraded to `in_review`
/// and queued for editorial review with a pre-edit rollback baseline.
#[tool(sequential, approve = requires_entry_write_approval)]
#[allow(clippy::too_many_arguments)]
pub async fn upsert_entry_draft(
    agent: &StokeEditorialAgent,
    /// Owning collection handle (e.g., `"articles"`).
    collection: String,
    /// Lowercase hyphenated URL slug (`^[a-z0-9]+(?:-[a-z0-9]+)*$`).
    slug: String,
    /// Optional existing entry ID to update.
    id: Option<String>,
    /// Optional site handle (defaults to existing entry's site or active Control Panel site).
    site: Option<String>,
    /// Optional Blueprint key override (e.g., `"collections/articles/article"`).
    blueprint: Option<String>,
    /// Optional multi-site translation lineage origin entry ID.
    origin_id: Option<String>,
    /// Requested status: `"draft"`, `"in_review"`, `"scheduled"`, `"published"`, or `"archived"`. Defaults to existing entry status on update, or `"draft"` on create.
    status: Option<String>,
    /// Optional RFC 3339 publication timestamp. Required, and must be in the future, when `status` is `"scheduled"`. Defaults to now when publishing an entry without a date.
    published_at: Option<String>,
    /// Blueprint-governed content fields keyed by field handle (merged onto existing fields on update).
    data: Option<BTreeMap<String, Value>>,
    /// Optional trailing Markdown body content (preserved when omitted on update; pass `""` to clear).
    body_markdown: Option<String>,
    /// Optional BLAKE3 ETag for optimistic concurrency control.
    expected_etag: Option<String>,
    /// Optional human-readable audit or review note.
    commit_message: Option<String>,
) -> laravel::Result<Value> {
    let col = collection.trim();
    validate_safe_snake_handle("collection", col)?;
    let slug_trimmed = slug.trim();
    validate_safe_slug(slug_trimmed)?;

    let graph = agent.state.content_store.load();

    // Check explicit ID cross-collection safety without leaking restricted collection names.
    let explicit_id = id.as_deref().map(str::trim).filter(|s| !s.is_empty());
    if let Some(eid) = explicit_id
        && let Some(existing_by_id) = graph.entry(eid)
        && existing_by_id.collection != col
    {
        if !agent.session.can_view_collection(&existing_by_id.collection) {
            return Err(tool_forbidden(
                "Permission denied: you do not have permission to modify this entry.",
            ));
        }
        return Err(tool_unprocessable(format!(
            "Entry '{eid}' belongs to collection '{}', not '{col}'.",
            existing_by_id.collection
        )));
    }

    let (effective_site, existing) = resolve_upsert_target(
        &graph,
        &agent.session,
        col,
        slug_trimmed,
        site.as_deref(),
        explicit_id,
    )?;

    // Enforce exact CP Role RBAC before checking collection existence so restricted collections
    // fail closed with 403.
    if existing.is_some() {
        if !agent.session.can_edit_collection(col) {
            return Err(tool_forbidden(format!(
                "Permission denied: editing entries in collection '{col}' requires `entries.edit:{col}`."
            )));
        }
    } else if !agent.session.can_create_collection(col) {
        return Err(tool_forbidden(format!(
            "Permission denied: creating entries in collection '{col}' requires `entries.create:{col}` or `entries.edit:{col}`."
        )));
    }

    let Some(collection_cfg) = graph.collections.get(col) else {
        return Err(tool_not_found(format!("Collection '{col}' was not found.")));
    };

    // Fail closed if caller passes an `origin_id` belonging to a different or unauthorized
    // collection (prevents cross-collection field inheritance leaks).
    let normalized_origin_id = origin_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(ref oid) = normalized_origin_id {
        let Some(origin_entry) = graph.entry(oid) else {
            return Err(tool_not_found(format!(
                "Origin entry '{oid}' was not found."
            )));
        };
        if origin_entry.collection != col {
            if !agent.session.can_view_collection(&origin_entry.collection) {
                return Err(tool_forbidden(
                    "Permission denied: you do not have permission to reference that origin entry.",
                ));
            }
            return Err(tool_unprocessable(format!(
                "Origin entry '{oid}' belongs to collection '{}', not '{col}'.",
                origin_entry.collection
            )));
        }
    }

    if !collection_cfg.sites.is_empty() && !collection_cfg.sites.iter().any(|s| s == &effective_site)
    {
        return Err(tool_unprocessable(format!(
            "Collection '{col}' is not enabled for site '{effective_site}'."
        )));
    }

    // Preserve existing status when `status` is omitted on update so editing a live entry never
    // silently unpublishes it back to `draft`.
    let requested_status = match status.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => existing.map_or(EntryStatus::Draft, |e| e.status),
        Some(raw) => parse_entry_status(raw)?,
    };

    let parsed_published_at = match published_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => existing.and_then(|e| e.published_at),
        Some(raw) => {
            let parsed = DateTime::parse_from_rfc3339(raw).map_err(|err| {
                tool_unprocessable(format!(
                    "Invalid RFC 3339 `published_at` timestamp '{raw}': {err}"
                ))
            })?;
            Some(parsed.with_timezone(&Utc))
        }
    };

    let can_publish_live =
        !agent.session.draft_only_policy && agent.session.can_publish_collection(col);

    // V2.3 invariant: callers without live publish authority (or under draft_only_policy) cannot
    // mutate an existing Published/Scheduled entry OR an origin entry inherited by a live/scheduled
    // translation.
    if let Some(existing_entry) = existing
        && !can_publish_live
    {
        require_unpublished_entry(&graph, &existing_entry.id, "modify")?;
    }

    let mut warnings: Vec<String> = Vec::new();
    let (effective_status, policy_downgraded_to_draft) =
        if is_or_goes_live(requested_status) && !can_publish_live {
            warnings.push(format!(
                "Requested status '{}' was downgraded to 'in_review' because draft_only_policy is active or you lack `entries.publish:{col}`.",
                status_slug(requested_status)
            ));
            (EntryStatus::InReview, true)
        } else {
            (requested_status, false)
        };

    let now = current_wall_utc();
    let effective_published_at = match effective_status {
        EntryStatus::Published => parsed_published_at.or(Some(now)),
        _ => parsed_published_at,
    };
    let schedule_at = if effective_status == EntryStatus::Scheduled {
        match effective_published_at {
            Some(at) if at > now => Some(at),
            _ => {
                return Err(tool_unprocessable(
                    "Scheduling an entry requires a `published_at` timestamp in the future.",
                ));
            }
        }
    } else {
        None
    };

    let existing_before_save = existing.cloned();
    let before_hash = existing_before_save.as_ref().map(|e| e.content_hash.clone());
    let before_rel_path = existing_before_save
        .as_ref()
        .map(|e| posix_path(&e.source_path));
    let before_snapshot = existing_before_save
        .as_deref()
        .and_then(|e| agent.state.content_store.serialize_entry_snapshot(e).ok());

    let resolved_id = explicit_id
        .map(str::to_owned)
        .or_else(|| existing_before_save.as_ref().map(|e| e.id.clone()));

    let resolved_blueprint_key = blueprint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| existing_before_save.as_ref().map(|e| e.blueprint.clone()))
        .or_else(|| collection_cfg.default_blueprint.clone());

    // Preserve untouched Blueprint-declared fields and body when updating an existing entry with
    // partial parameters (filtering out any stray legacy keys on disk so partial edits never get
    // wedged, while still rejecting unknown keys explicitly supplied in `data`).
    let mut field_data = existing_before_save
        .as_ref()
        .map(|e| {
            let bp_lookup = resolved_blueprint_key
                .as_deref()
                .unwrap_or(e.blueprint.as_str());
            if let Some(bp) = graph.resolve_collection_blueprint(bp_lookup, col)
                && let Ok(resolved_fields) = bp.resolve_fields(&graph.fieldsets, &graph.blocks)
            {
                let declared: std::collections::HashSet<&str> = resolved_fields
                    .iter()
                    .map(|rf| rf.field.handle.as_str())
                    .collect();
                return e
                    .data
                    .iter()
                    .filter(|(k, _)| declared.contains(k.as_str()))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
            }
            e.data.clone()
        })
        .unwrap_or_default();
    if let Some(raw_map) = data {
        for (k, v) in raw_map {
            let fv = FieldValue::from_json_value(&v).map_err(|err| {
                tool_unprocessable(
                    json!({
                        "code": "blueprint_validation_failed",
                        "message": format!("Invalid JSON value for field '{k}': {err}"),
                        "diagnostics": [{
                            "field_path": format!("data.{k}"),
                            "rule": "type",
                            "message": err.to_string(),
                        }],
                    })
                    .to_string(),
                )
            })?;
            field_data.insert(k, fv);
        }
    }

    let resolved_body = match body_markdown {
        Some(body) => Some(body),
        None => existing_before_save
            .as_ref()
            .and_then(|e| e.body_markdown.clone()),
    };

    let input = UpsertEntryInput {
        id: resolved_id,
        collection: col.to_owned(),
        blueprint: resolved_blueprint_key.clone(),
        site: Some(effective_site.clone()),
        origin_id: normalized_origin_id
            .or_else(|| existing_before_save.as_ref().and_then(|e| e.origin_id.clone())),
        slug: slug_trimmed.to_owned(),
        status: effective_status,
        published_at: effective_published_at,
        updated_at: None,
        updated_by: Some(agent.session.actor_id()),
        data: field_data,
        body_markdown: resolved_body,
        // The fields above were merged onto this exact version, so always pin it: a concurrent save,
        // schedule, or publish must surface as a conflict instead of being overwritten.
        expected_etag: expected_etag.or_else(|| before_hash.clone()),
        coercion_options: CoercionOptions {
            generate_missing_block_ids: true,
            parse_markdown_aesop: true,
        },
    };

    drop(graph);

    let agent = agent.clone();
    run_to_completion(async move {
        let saved = agent
            .state
            .content_store
            .upsert_entry(input)
            .await
            .map_err(|err| map_store_tool_error(err, resolved_blueprint_key.as_deref()))?;

        // `ScheduledPublishWorkflow` is what publishes a scheduled entry, so an entry without one must
        // not stay on disk: put back the previous version when the schedule cannot be created.
        if let Some(publish_at) = schedule_at
            && let Err(err) = replace_entry_schedule(&saved, publish_at, agent.session.user_id).await
        {
            match existing_before_save.as_deref() {
                Some(prior) => {
                    restore_entry_after_tx_failure(
                        &agent.state,
                        prior,
                        &saved.content_hash,
                        "ai_schedule_entry",
                    )
                    .await;
                }
                None => {
                    let _ = agent
                        .state
                        .content_store
                        .delete_entry(&saved.id, Some(&saved.content_hash))
                        .await;
                }
            }
            return Err(tool_internal(format!(
                "the entry could not be scheduled, so no changes were kept: {err}"
            )));
        }

        // Sync FTS5 search index best-effort with full graph inheritance so multi-site
        // `origin_id` inherited fields stay searchable.
        if let Ok(index) = agent.state.search_index().await {
            let latest_graph = agent.state.content_store.load();
            if let Err(err) = index.index_entry_in_graph(&saved, &latest_graph).await {
                tracing::warn!(
                    target: "stoke::ai::tools",
                    entry_id = %saved.id,
                    error = %err,
                    "failed to update FTS5 search index after AI upsert_entry_draft"
                );
            }
        }

        let yaml_snapshot = agent
            .state
            .content_store
            .serialize_entry_snapshot(&saved)
            .inspect_err(|err| {
                tracing::warn!(
                    target: "stoke::ai::tools",
                    entry_id = %saved.id,
                    error = %err,
                    "failed to serialize revision snapshot after AI upsert_entry_draft"
                );
            })
            .ok();

        let entry_id_tx = saved.id.clone();
        let col_tx = saved.collection.clone();
        let site_tx = saved.site.clone();
        let etag_tx = saved.content_hash.clone();
        let before_hash_tx = before_hash.clone();
        let saved_rel = posix_path(&saved.source_path);
        let target_path_tx = saved_rel.clone();
        let actor_id_tx = agent.session.actor_id();
        let user_id_tx = agent.session.user_id;
        let note_tx = commit_message.clone().unwrap_or_else(|| {
            if policy_downgraded_to_draft {
                format!(
                    "AI Studio draft downgraded from '{}' to 'in_review' (user:{}).",
                    status_slug(requested_status),
                    user_id_tx
                )
            } else {
                format!(
                    "AI Studio upserted '{}/{}' (status={}).",
                    saved.collection,
                    saved.slug,
                    status_slug(saved.status)
                )
            }
        });
        let audit_summary = json!({
            "entry_id": saved.id,
            "collection": saved.collection,
            "site": saved.site,
            "slug": saved.slug,
            "status": status_slug(saved.status),
            "policy_downgraded_to_draft": policy_downgraded_to_draft,
        })
        .to_string();

        // Wrap non-unique SQL inserts (`Revision`, `EditorialReview`, `AuditLog`) in a single
        // `db::transaction(...)` so `laravel-rust v0.5.0` lost-connection auto-retry cannot duplicate rows.
        // Record the *pre-edit* baseline revision/ETag on `EditorialReview` (or `None` for new entries)
        // so AI Inbox diffs and Reject rollbacks restore the pre-AI state rather than the new draft.
        //
        // The file is already saved, so a database failure is reported as a warning. Returning an error
        // would tell the model the edit failed and skip the cache, Git, and broadcast work below.
        let state_for_tx = std::sync::Arc::clone(&agent.state);
        let recorded = db::transaction(async move |_tx| {
            let is_noop_save = before_hash_tx.as_deref() == Some(etag_tx.as_str());

            // Reuse any already-open `in_review` review for `(entry_id, site)` so repeated
            // policy-downgraded writes never insert duplicate open reviews or overwrite the
            // original pre-AI rollback baseline (`base_etag` / `base_revision_id`).
            let existing_open_review = if policy_downgraded_to_draft {
                EditorialReview::query()
                    .filter(EditorialReview::entry_id.eq(entry_id_tx.as_str()))
                    .filter(EditorialReview::site.eq(site_tx.as_str()))
                    .filter(EditorialReview::status.eq("in_review"))
                    .order_by(EditorialReview::id.desc())
                    .first()
                    .await?
            } else {
                None
            };

            // Guard against a concurrent `approve_review` / `reject_review` / delete racing
            // between disk save and SQL commit: if the entry was already deleted or mutated on
            // disk, skip opening a phantom `EditorialReview` (and skip broadcasting `in_review`).
            let should_create_new_review = policy_downgraded_to_draft
                && existing_open_review.is_none()
                && state_for_tx
                    .content_store
                    .load()
                    .entry(&entry_id_tx)
                    .is_some_and(|current| current.content_hash == etag_tx);

            let mut base_revision_id: Option<i64> = None;
            if should_create_new_review
                && let Some(ref pre_snapshot) = before_snapshot
            {
                let pre_hash = blake3::hash(pre_snapshot.as_bytes()).to_hex().to_string();
                let existing_base = Revision::query()
                    .filter(Revision::entry_id.eq(entry_id_tx.as_str()))
                    .filter(Revision::collection.eq(col_tx.as_str()))
                    .filter(Revision::site.eq(site_tx.as_str()))
                    .filter(Revision::content_hash.eq(pre_hash.as_str()))
                    .first()
                    .await?;
                if let Some(found) = existing_base {
                    base_revision_id = Some(found.id);
                } else {
                    let base_rev = create!(Revision {
                        entry_id: entry_id_tx.clone(),
                        collection: col_tx.clone(),
                        site: site_tx.clone(),
                        content_hash: pre_hash,
                        yaml_snapshot: pre_snapshot.clone(),
                        author_id: None,
                        message: Some("Baseline snapshot before AI Studio draft".to_owned()),
                    })
                    .await?;
                    base_revision_id = Some(base_rev.id);
                }
            }

            let revision_id = if is_noop_save {
                None
            } else {
                match yaml_snapshot {
                    Some(yaml_snapshot) => {
                        let rev = create!(Revision {
                            entry_id: entry_id_tx.clone(),
                            collection: col_tx.clone(),
                            site: site_tx.clone(),
                            content_hash: blake3::hash(yaml_snapshot.as_bytes())
                                .to_hex()
                                .to_string(),
                            yaml_snapshot: yaml_snapshot,
                            author_id: Some(user_id_tx),
                            message: Some(note_tx.clone()),
                        })
                        .await?;
                        Some(rev.id)
                    }
                    None => None,
                }
            };

            let created_review_id = if policy_downgraded_to_draft {
                if let Some(mut open_review) = existing_open_review {
                    update!(open_review {
                        notes: Some(note_tx),
                    })
                    .await?;
                    Some(open_review.id)
                } else if should_create_new_review {
                    let review = create!(EditorialReview {
                        entry_id: entry_id_tx.clone(),
                        collection: col_tx.clone(),
                        site: site_tx.clone(),
                        status: "in_review",
                        author_id: Some(user_id_tx),
                        notes: Some(note_tx),
                        base_etag: before_hash_tx.clone(),
                        base_revision_id: base_revision_id,
                    })
                    .await?;
                    Some(review.id)
                } else {
                    None
                }
            } else {
                None
            };

            let _ = create!(AuditLog {
                actor_type: "ai_sdk",
                actor_id: Some(actor_id_tx),
                transport: Some("laravel_ai".to_owned()),
                action: "ai.tool.upsert_entry_draft",
                target_path: Some(target_path_tx),
                outcome: "ok",
                diff_summary: Some(audit_summary),
                before_hash: before_hash_tx,
                after_hash: Some(etag_tx),
            })
            .await?;

            Ok::<_, laravel::Error>((revision_id, created_review_id))
        })
        .await;
        let (revision_id, review_id) = match recorded {
            Ok(ids) => ids,
            Err(err) => {
                tracing::error!(
                    target: "stoke::ai::tools",
                    entry_id = %saved.id,
                    error = %err,
                    "failed to persist Revision/EditorialReview/AuditLog after AI upsert_entry_draft"
                );
                warnings.push(if policy_downgraded_to_draft {
                    "The entry was saved as in_review, but its revision and review request could not be recorded, so it is missing from the AI Inbox. Do not repeat the save; submit the entry for review from the Control Panel.".to_owned()
                } else {
                    "The entry was saved, but its revision history could not be recorded. Do not repeat the save.".to_owned()
                });
                (None, None)
            }
        };

        // Post-commit cache invalidation, lifecycle sync, Git auto-commit, and Reverb broadcasts.
        agent
            .state
            .html_cache
            .invalidate_tag(&format!("entry:{}", saved.id));
        agent
            .state
            .html_cache
            .invalidate_tag(&format!("collection:{}", saved.collection));
        agent
            .state
            .html_cache
            .invalidate_tag(&format!("site:{}", saved.site));
        if let Ok(mut guard) = agent.state.sitemap_cache.write() {
            guard.clear();
        }

        let actor_fallback = agent.session.actor_id();
        let (actor_name, git_author) = resolve_git_author(agent.session.user_id, &actor_fallback).await;

        if let Some(ref prev) = existing_before_save {
            sync_origin_entry_lineage(&agent.state, prev, &saved, Some(&actor_name)).await;
            if prev.status == EntryStatus::Scheduled
                && saved.status != EntryStatus::Scheduled
                && let Err(err) =
                    cancel_active_schedule_for_entry(&saved.id, &saved.site, "ai_studio_unscheduled")
                        .await
            {
                tracing::warn!(
                    target: "stoke::ai::tools",
                    entry_id = %saved.id,
                    error = %err,
                    "failed to cancel superseded schedule after AI Studio entry update"
                );
            }
            // A review left open here could later be rejected in the AI Inbox, which would discard or
            // revert the version saved now.
            if prev.status == EntryStatus::InReview
                && saved.status != EntryStatus::InReview
                && let Err(err) =
                    cancel_open_reviews_for_entry(&saved.id, &saved.site, "ai_studio_status_changed")
                        .await
            {
                tracing::error!(
                    target: "stoke::ai::tools",
                    entry_id = %saved.id,
                    error = %err,
                    "failed to cancel superseded reviews after AI Studio entry update"
                );
            }
        }

        let mut commit_paths = vec![saved_rel.clone()];
        if let Some(ref old_rel) = before_rel_path
            && old_rel != &saved_rel
        {
            commit_paths.push(old_rel.clone());
        }
        let git_action = if existing_before_save.is_some() {
            "update"
        } else {
            "create"
        };
        agent
            .state
            .auto_commit_if_enabled(
                &commit_paths,
                &saved.collection,
                git_action,
                &saved.slug,
                &git_author,
            )
            .await;

        let title = entry_display_title(&saved);
        broadcast_entry_saved(&saved, &title).await;
        if let Some(rid) = review_id {
            broadcast_review_updated(
                rid,
                &saved.id,
                &saved.collection,
                &saved.site,
                "in_review",
                None,
            )
            .await;
        }

        let mut response = json!({
            "id": saved.id,
            "collection": saved.collection,
            "site": saved.site,
            "slug": saved.slug,
            "uri": saved.uri,
            "status": status_slug(saved.status),
            "policy_downgraded_to_draft": policy_downgraded_to_draft,
            "source_path": saved_rel,
            "etag": saved.content_hash,
            "revision_id": revision_id,
            "warnings": warnings,
        });
        if let Some(rid) = review_id {
            response["editorial_review_id"] = json!(rid);
        }

        Ok(response)
    })
    .await
}

/// Approval predicate for [`delete_entry`]: **always** requires explicit human approval for
/// authorized callers, computing and embedding the live backlink count in the approval reason.
///
/// Returns `None` when the caller lacks `entries.delete` on the entry's collection (or has zero
/// delete permissions on a missing ID) so `execute()` fails closed immediately with `403` without
/// pausing workflows or leaking hidden collection metadata.
fn delete_entry_approval_reason(
    agent: &StokeEditorialAgent,
    id: &str,
    _force: &Option<bool>,
    _expected_etag: &Option<String>,
) -> Option<Approval> {
    let entry_id = id.trim();
    let graph = agent.state.content_store.load();

    if let Some(entry) = graph.entry(entry_id) {
        if agent.session.can_delete_collection(&entry.collection) {
            let backlinks = collect_entry_backlinks(&graph, entry_id);
            let count = backlinks.len();
            let title = entry_display_title(entry);
            let status = status_slug(entry.status);
            let reason = if count == 0 {
                format!(
                    "Deleting entry '{entry_id}' ('{title}', status: {status}) in collection '{}' requires explicit approval. Live backlinks: 0.",
                    entry.collection
                )
            } else {
                format!(
                    "Deleting entry '{entry_id}' ('{title}', status: {status}) in collection '{}' requires explicit approval. Live backlinks: {count} item(s) reference this entry.",
                    entry.collection
                )
            };
            return Some(Approval::required(Some(reason)));
        }
        // If the caller can already view this collection, fail fast in `execute()` with 403
        // without prompting. When the caller CANNOT view the collection, fall through so an
        // unreadable existing entry is handled identically to a non-existent ID (no existence
        // oracle or restricted collection leak).
        if agent.session.can_view_collection(&entry.collection) {
            return None;
        }
    }

    if !agent.session.has_any_delete_access(&graph) {
        return None;
    }

    Some(Approval::required(Some(format!(
        "Deleting entry '{entry_id}' requires explicit approval."
    ))))
}

/// Safely delete a CMS entry after explicit human approval, enforcing collection delete RBAC,
/// `V2.3` live/scheduled protection, backlink checks, and full workflow/autosave/broadcast cleanup.
#[tool(sequential, approve = delete_entry_approval_reason)]
pub async fn delete_entry(
    agent: &StokeEditorialAgent,
    /// Unique ID of the entry to delete.
    id: String,
    /// Force deletion even when other entries or navigations reference this entry (default: `false`).
    force: Option<bool>,
    /// Optional BLAKE3 ETag for optimistic concurrency control.
    expected_etag: Option<String>,
) -> laravel::Result<Value> {
    let entry_id = id.trim();
    if entry_id.is_empty() {
        return Err(tool_not_found("Entry `id` must not be empty."));
    }

    let graph = agent.state.content_store.load();
    let Some(entry) = graph.entry(entry_id).cloned() else {
        if !agent.session.has_any_delete_access(&graph) {
            return Err(tool_forbidden(
                "Permission denied: you do not have permission to delete this entry.",
            ));
        }
        return Err(tool_not_found(format!("Entry '{entry_id}' was not found.")));
    };

    if !agent.session.can_delete_collection(&entry.collection) {
        if !agent.session.can_view_collection(&entry.collection) {
            return Err(tool_forbidden(
                "Permission denied: you do not have permission to delete this entry.",
            ));
        }
        return Err(tool_forbidden(format!(
            "Permission denied: deleting entries in collection '{}' requires `entries.delete:{}`.",
            entry.collection, entry.collection
        )));
    }

    let can_publish_live =
        !agent.session.draft_only_policy && agent.session.can_publish_collection(&entry.collection);
    if !can_publish_live {
        require_unpublished_entry(&graph, &entry.id, "delete")?;
    }

    let backlinks = collect_entry_backlinks(&graph, &entry.id);
    let visible_backlinks: Vec<String> = backlinks
        .iter()
        .filter(|ref_id| {
            if let Some(rest) = ref_id.strip_prefix("navigation:") {
                let nav_handle = rest.rsplit('/').next().unwrap_or("");
                agent.session.can_view_navigation(nav_handle)
            } else {
                graph
                    .entry(ref_id)
                    .is_some_and(|e| agent.session.can_view_collection(&e.collection))
            }
        })
        .cloned()
        .collect();
    if !backlinks.is_empty() && !force.unwrap_or(false) {
        return Err(tool_conflict(format!(
            "Cannot delete entry '{}' because {} live backlink(s) still reference it. Remove those references first or pass `force: true`.",
            entry.id,
            backlinks.len()
        )));
    }

    let before_hash = Some(entry.content_hash.clone());
    let effective_etag = expected_etag.or_else(|| before_hash.clone());
    drop(graph);

    let agent = agent.clone();
    run_to_completion(async move {
        let deleted = agent
            .state
            .content_store
            .delete_entry(&entry.id, effective_etag.as_deref())
            .await
            .map_err(|err| map_store_tool_error(err, None))?;

        // Clean up associated SQL operational state (autosaves, workflows/schedules, localization rows).
        delete_all_autosaves_for_entry(&deleted.id).await;
        cleanup_entry_workflows_on_delete(&deleted.id, &deleted.site).await;
        delete_localization_states_for_entry(&deleted.id).await;

        if let Ok(index) = agent.state.search_index().await
            && let Err(err) = index.remove_entry(&deleted.id, Some(&deleted.site)).await
        {
            tracing::warn!(
                target: "stoke::ai::tools",
                entry_id = %deleted.id,
                error = %err,
                "failed to remove deleted entry from FTS5 index"
            );
        }

        agent
            .state
            .html_cache
            .invalidate_tag(&format!("entry:{}", deleted.id));
        agent
            .state
            .html_cache
            .invalidate_tag(&format!("collection:{}", deleted.collection));
        agent
            .state
            .html_cache
            .invalidate_tag(&format!("site:{}", deleted.site));
        if let Ok(mut guard) = agent.state.sitemap_cache.write() {
            guard.clear();
        }

        let removed_path = posix_path(&deleted.source_path);
        let deleted_id_tx = deleted.id.clone();
        let now_ts = crate::compat::workflow::chrono_to_jiff(Utc::now())
            .unwrap_or_else(|_| laravel::now().timestamp());
        let actor_id_tx = agent.session.actor_id();
        let removed_path_tx = removed_path.clone();
        let diff_summary_tx = json!({
            "deleted_id": deleted.id,
            "collection": deleted.collection,
            "site": deleted.site,
            "backlink_count": backlinks.len(),
            "force": force.unwrap_or(false),
        })
        .to_string();

        if let Err(err) = db::transaction(async move |_tx| {
            // Reject pending `seo_metadata` AI proposals for the deleted entry so stale
            // proposals never starve live ones in AI Inbox (matching `entries::destroy`).
            db::query!(
                "UPDATE ai_proposals SET status = 'rejected', decided_at = {now_ts}, updated_at = {now_ts} WHERE kind = 'seo_metadata' AND status = 'pending' AND target_key = {deleted_id_tx}"
            )
            .update()
            .await?;
            let _ = create!(AuditLog {
                actor_type: "ai_sdk",
                actor_id: Some(actor_id_tx),
                transport: Some("laravel_ai".to_owned()),
                action: "ai.tool.delete_entry",
                target_path: Some(removed_path_tx),
                outcome: "ok",
                diff_summary: Some(diff_summary_tx),
                before_hash: before_hash,
                after_hash: None,
            })
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        {
            tracing::error!(
                target: "stoke::ai::tools",
                entry_id = %deleted.id,
                error = %err,
                "failed to persist cleanup/AuditLog after AI delete_entry"
            );
        }

        let actor_fallback = agent.session.actor_id();
        let (actor_name, git_author) = resolve_git_author(agent.session.user_id, &actor_fallback).await;
        agent
            .state
            .auto_commit_if_enabled(
                std::slice::from_ref(&removed_path),
                &deleted.collection,
                "delete",
                &deleted.slug,
                &git_author,
            )
            .await;

        let deleted_title = entry_display_title(&deleted);
        broadcast_entry_deleted(&deleted, &deleted_title, Some(actor_name)).await;

        Ok(json!({
            "deleted_id": deleted.id,
            "collection": deleted.collection,
            "site": deleted.site,
            "removed_path": removed_path,
            "backlink_count": backlinks.len(),
            "broken_backlinks": visible_backlinks,
        }))
    })
    .await
}

/// Dynamic approval predicate for [`update_asset_meta`].
///
/// Always requires explicit human approval when `ai.draft_only_policy` is active (since writing
/// `.meta/*.yaml` immediately updates live public `<img alt>`, captions, attribution credits, and
/// image crops). When `draft_only_policy` is disabled, requires approval before overwriting
/// existing non-empty `alt`, `caption`, `credit`, or non-default `focal_point`.
fn requires_asset_meta_approval(
    agent: &StokeEditorialAgent,
    path: &str,
    alt: &Option<String>,
    caption: &Option<String>,
    credit: &Option<String>,
    focal_point: &Option<Vec<f32>>,
) -> Option<Approval> {
    if !agent.session.can_edit_assets() {
        return None;
    }

    let clean = normalize_asset_rel_path(path).ok()?;

    if agent.session.draft_only_policy {
        return Some(Approval::required(Some(format!(
            "Draft-only AI policy is enabled; updating live asset metadata on '{clean}' requires approval."
        ))));
    }

    if alt.is_none() && caption.is_none() && credit.is_none() && focal_point.is_none() {
        return None;
    }

    let existing = match read_asset_meta_sync(&agent.state.media_service, &clean) {
        Ok(meta) => meta,
        Err(()) => {
            // Fail closed when remote sidecar metadata cannot be inspected synchronously.
            return Some(Approval::required(Some(format!(
                "Updating metadata on remote asset '{clean}' requires approval."
            ))));
        }
    };

    let meta = existing?;

    let mut overwritten = Vec::new();
    if alt.is_some() && meta.has_alt() {
        overwritten.push("alt");
    }
    if caption.is_some()
        && meta
            .caption
            .as_deref()
            .is_some_and(|existing_cap| !existing_cap.trim().is_empty())
    {
        overwritten.push("caption");
    }
    if credit.is_some()
        && meta
            .credit
            .as_deref()
            .is_some_and(|existing_credit| !existing_credit.trim().is_empty())
    {
        overwritten.push("credit");
    }
    if focal_point.is_some()
        && ((meta.focal_point[0] - 0.5).abs() > 1e-4 || (meta.focal_point[1] - 0.5).abs() > 1e-4)
    {
        overwritten.push("focal_point");
    }

    if overwritten.is_empty() {
        return None;
    }

    Some(Approval::required(Some(format!(
        "Overwriting existing non-empty {} on asset '{clean}' requires approval.",
        overwritten.join(" and ")
    ))))
}

/// Update `.meta/*.yaml` sidecar metadata (`alt`, `caption`, `credit`, `focal_point`) for an
/// existing asset. Requires `assets.edit` and prompts for approval before overwriting non-empty
/// `alt` or `caption`.
#[tool(sequential, approve = requires_asset_meta_approval)]
pub async fn update_asset_meta(
    agent: &StokeEditorialAgent,
    /// Relative asset path (e.g., `"heroes/autumn.jpg"`).
    path: String,
    /// Optional replacement alt text (<= 1000 chars).
    alt: Option<String>,
    /// Optional replacement caption (<= 1000 chars).
    caption: Option<String>,
    /// Optional replacement credit (<= 1000 chars).
    credit: Option<String>,
    /// Optional normalized `[x, y]` focal point coordinates in `0.0..=1.0`.
    focal_point: Option<Vec<f32>>,
) -> laravel::Result<Value> {
    if !agent.session.can_edit_assets() {
        return Err(tool_forbidden(
            "Permission denied: editing asset metadata requires `assets.edit` or `assets.manage`.",
        ));
    }

    let clean = normalize_asset_rel_path(&path).map_err(map_media_tool_error)?;
    let exists = agent
        .state
        .media_service
        .disk()
        .exists(&clean)
        .await
        .map_err(map_media_tool_error)?;
    if !exists {
        return Err(tool_not_found(format!("Asset '{clean}' was not found.")));
    }

    let default_site_handle = agent
        .state
        .content_store
        .config()
        .default_site()
        .map(|s| s.handle.clone());
    let mut patch = AssetMetaUpdate::new();
    if let Some(raw_alt) = alt {
        let trimmed = raw_alt.trim();
        if trimmed.chars().count() > MAX_META_TEXT_CHARS {
            return Err(tool_unprocessable(format!(
                "Alt text cannot exceed {MAX_META_TEXT_CHARS} characters."
            )));
        }
        patch = patch.with_alt_preserving_localized(
            (!trimmed.is_empty()).then(|| trimmed.to_owned()),
            default_site_handle,
        );
    }
    if let Some(raw_caption) = caption {
        let trimmed = raw_caption.trim();
        if trimmed.chars().count() > MAX_META_TEXT_CHARS {
            return Err(tool_unprocessable(format!(
                "Caption cannot exceed {MAX_META_TEXT_CHARS} characters."
            )));
        }
        patch = patch.with_caption((!trimmed.is_empty()).then(|| trimmed.to_owned()));
    }
    if let Some(raw_credit) = credit {
        let trimmed = raw_credit.trim();
        if trimmed.chars().count() > MAX_META_TEXT_CHARS {
            return Err(tool_unprocessable(format!(
                "Credit cannot exceed {MAX_META_TEXT_CHARS} characters."
            )));
        }
        patch = patch.with_credit((!trimmed.is_empty()).then(|| trimmed.to_owned()));
    }
    if let Some(fp) = focal_point {
        if fp.len() != 2
            || !fp[0].is_finite()
            || !fp[1].is_finite()
            || !(0.0..=1.0).contains(&fp[0])
            || !(0.0..=1.0).contains(&fp[1])
        {
            return Err(tool_unprocessable(
                "`focal_point` must be a two-element `[x, y]` array with values in `0.0..=1.0`.",
            ));
        }
        patch = patch.with_focal_point([fp[0], fp[1]]);
    }

    let agent = agent.clone();
    run_to_completion(async move {
        let updated = agent
            .state
            .media_service
            .update_meta(&clean, patch)
            .await
            .map_err(map_media_tool_error)?;
        agent.state.invalidate_media_metadata_cache(Some(&clean));

        let actor_id_tx = agent.session.actor_id();
        let path_tx = clean.clone();
        let after_hash_tx = updated.content_hash.clone();
        let summary_tx = json!({
            "path": clean,
            "alt": updated.alt,
            "caption": updated.caption,
            "credit": updated.credit,
            "focal_point": updated.focal_point,
        })
        .to_string();

        if let Err(err) = db::transaction(async move |_tx| {
            let _ = create!(AuditLog {
                actor_type: "ai_sdk",
                actor_id: Some(actor_id_tx),
                transport: Some("laravel_ai".to_owned()),
                action: "ai.tool.update_asset_meta",
                target_path: Some(path_tx),
                outcome: "ok",
                diff_summary: Some(summary_tx),
                before_hash: None,
                after_hash: after_hash_tx,
            })
            .await?;
            Ok::<_, laravel::Error>(())
        })
        .await
        {
            tracing::error!(
                target: "stoke::ai::tools",
                asset_path = %clean,
                error = %err,
                "failed to persist AuditLog after AI update_asset_meta"
            );
        }

        let actor_fallback = agent.session.actor_id();
        let (_, git_author) = resolve_git_author(agent.session.user_id, &actor_fallback).await;
        agent
            .state
            .auto_commit_media_if_enabled(&[clean.as_str()], "update", &clean, &git_author)
            .await;

        Ok(json!({
            "path": clean,
            "alt": updated.alt,
            "caption": updated.caption,
            "credit": updated.credit,
            "focal_point": updated.focal_point,
            "etag": updated.content_hash,
        }))
    })
    .await
}

/// Evaluates the live human-readable approval reason for a stored pending [`ToolCall`] using the
/// exact approval predicates registered on [`StokeEditorialAgent`].
#[must_use]
pub(crate) fn approval_reason_for_tool_call(
    agent: &StokeEditorialAgent,
    call: &ToolCall,
) -> Option<String> {
    let args = &call.arguments;
    match call.name.as_str() {
        "upsert_entry_draft" => {
            let collection = args
                .get("collection")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let slug = args
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let id = args.get("id").and_then(Value::as_str).map(str::to_owned);
            let site = args.get("site").and_then(Value::as_str).map(str::to_owned);
            let status = args
                .get("status")
                .and_then(Value::as_str)
                .map(str::to_owned);
            requires_entry_write_approval(
                agent,
                &collection,
                &slug,
                &id,
                &site,
                &None,
                &None,
                &status,
                &None,
                &None,
                &None,
                &None,
                &None,
            )
            .and_then(|a| a.reason)
        }
        "delete_entry" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            delete_entry_approval_reason(agent, &id, &None, &None).and_then(|a| a.reason)
        }
        "update_asset_meta" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let alt = args.get("alt").and_then(Value::as_str).map(str::to_owned);
            let caption = args
                .get("caption")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let credit = args.get("credit").and_then(Value::as_str).map(str::to_owned);
            let focal_point = args
                .get("focal_point")
                .and_then(|v| serde_json::from_value::<Vec<f32>>(v.clone()).ok());
            requires_asset_meta_approval(agent, &path, &alt, &caption, &credit, &focal_point)
                .and_then(|a| a.reason)
        }
        _ => None,
    }
}
