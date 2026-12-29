//! Durable Blueprint-aware multi-site translation workflow (`R8.1` Wave 3).
//!
//! [`AiTranslateEntryWorkflow`] separates LLM inference from flat-file & SQL persistence across
//! two durable `laravel::workflow` steps:
//! 1. `"translate_fields"` — runs [`crate::ai::agents::TranslatorAgent`] (with Blueprint
//!    validation, immutable block ID/type checks, V2.4 readback checks, and 1 self-healing retry)
//!    and memoizes the serializable [`TranslationValidationResult`] in the workflow journal so
//!    write retries never re-bill the LLM.
//! 2. `"write_localized_draft"` — persists the localized entry via `ContentStore::upsert_entry`
//!    strictly as `InReview` (when `ai.draft_only_policy == true`) or `Draft`, honoring all V2.4
//!    readback guards, records a `Revision` + `EditorialReview` + `AuditLog` inside a single DB
//!    transaction, and broadcasts `EditorialReviewUpdated` + `EntrySaved` post-commit.

use std::sync::Arc;

use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::model::{create, update};
use laravel::queue::Queueable;
use laravel::workflow::{Run, fatal, workflow};
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::models::{CollectionConfig, Entry};
use stoke_core::schema::{CoercionOptions, EntryStatus, FieldValue, coerce_data_for_blueprint};
use stoke_core::store::{ContentGraph, StoreError};

use crate::ai::{AiServiceError, sanitize_slug};
use crate::ai::agents::translator::bounded_slug_with_suffix;
use crate::ai::agents::{
    TranslationValidationResult, apply_translated_patch_to_entry_input,
    extract_localizable_source, translate_entry_with_validation,
};
use crate::http::handlers::cp::entries::{broadcast_entry_saved, entry_display_title, status_slug};
use crate::models::{AuditLog, EditorialReview, Revision};
use crate::state::AppState;
use crate::workflows::{
    WORKFLOW_ATTR_MAX_CHARS, broadcast_review_updated, truncate_workflow_attr,
};

/// Deterministic completion outcome returned by [`AiTranslateEntryWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiTranslateOutcome {
    /// Persisted localized entry ULID.
    pub entry_id: String,
    /// Root origin entry ULID.
    pub origin_entry_id: String,
    /// Collection handle.
    pub collection: String,
    /// Root origin site handle.
    pub origin_site: String,
    /// Actual source site handle translated from (equals `origin_site` for root translations).
    #[serde(default)]
    pub source_site: String,
    /// Target site handle.
    pub target_site: String,
    /// Final resolved slug in `target_site`.
    pub slug: String,
    /// Final entry status (`"in_review"` under `draft_only_policy`, else `"draft"`).
    pub status: String,
    /// `true` when `ai.draft_only_policy` held the translation in review.
    pub policy_downgraded_to_draft: bool,
    /// Created `editorial_reviews.id` primary key.
    pub review_id: i64,
    /// Created `revisions.id` primary key.
    pub revision_id: i64,
    /// Latest BLAKE3 ETag of the written localized entry.
    pub etag: String,
    /// Number of LLM translation attempts (`1` or `2` with self-healing retry).
    pub attempts: u8,
    /// Provider name that fulfilled the translation.
    pub provider: String,
    /// Model ID that produced the translation.
    pub model: String,
    /// Optional translator notes surfaced to reviewers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translator_notes: Option<String>,
}

/// Durable workflow translating a collection entry into a target site locale.
#[derive(Debug, Clone, Queueable)]
pub struct AiTranslateEntryWorkflow {
    /// Source entry ID (resolved to its root origin for lineage).
    pub entry_id: String,
    /// Owning collection handle.
    pub collection: String,
    /// Destination site handle configured in `config/stoke.yaml`.
    pub target_site: String,
    /// Optional authenticated CP user ID who requested the translation.
    pub requested_by_user_id: Option<i64>,
    /// Optional display name recorded in `updated_by` / audit trail.
    pub requested_by_name: Option<String>,
    /// Whether an existing non-live localization in `target_site` may be updated in place.
    pub overwrite_existing: bool,
}

#[workflow(name = "stoke.ai_translate")]
impl AiTranslateEntryWorkflow {
    async fn handle(
        self,
        run: &Run,
        state: Inject<AppState>,
    ) -> laravel::Result<AiTranslateOutcome> {
        run.set_attribute(
            "collection",
            truncate_workflow_attr(&self.collection, WORKFLOW_ATTR_MAX_CHARS),
        );
        run.set_attribute(
            "target_site",
            truncate_workflow_attr(&self.target_site, WORKFLOW_ATTR_MAX_CHARS),
        );
        if let Some(uid) = self.requested_by_user_id {
            run.set_attribute("owner_user_id", uid.to_string());
        }

        let translated = run
            .step("translate_fields", async {
                let graph = state.content_store.load();
                let source_entry = graph
                    .entries_by_id
                    .get(&self.entry_id)
                    .filter(|e| e.collection == self.collection)
                    .cloned()
                    .ok_or_else(|| {
                        fatal(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!(
                                "entry '{}' not found in collection '{}'",
                                self.entry_id, self.collection
                            ),
                        ))
                    })?;

                let live_config = state.content_store.config();
                let app_cfg = laravel::config();
                let effective_ai = crate::compat::ai::build_ai_config_for_workspace(
                    app_cfg.section::<Ai>(),
                    &live_config,
                )
                .map_err(|err| {
                    fatal(AiServiceError::Internal(
                        crate::services::ai_audit::sanitize_error(&err),
                    ))
                })?;

                translate_entry_with_validation(
                    &state,
                    &source_entry,
                    &self.target_site,
                    self.overwrite_existing,
                    &effective_ai,
                )
                .await
                .map_err(map_translate_step_error)
            })
            .tries(2)
            .await?;

        run.step("write_localized_draft", async {
            persist_translated_draft(
                &state,
                &translated,
                self.requested_by_user_id,
                self.requested_by_name.clone(),
                self.overwrite_existing,
            )
            .await
            .map_err(map_write_step_error)
        })
        .tries(3)
        .await
    }
}

fn map_translate_step_error(err: AiServiceError) -> laravel::Error {
    match err {
        // Deterministic policy, validation, budget, or missing-resource errors must fail fast
        // without re-calling the LLM.
        AiServiceError::Unavailable(_)
        | AiServiceError::Attachment(_)
        | AiServiceError::Media(_)
        | AiServiceError::BudgetExhausted
        | AiServiceError::InvalidInput { .. }
        | AiServiceError::NotFound { .. }
        | AiServiceError::Conflict { .. }
        | AiServiceError::ValidationFailed { .. } => fatal(err),
        // Provider/network errors may succeed on retry; redact any leaked secrets before journaling.
        AiServiceError::Provider(msg) => {
            AiServiceError::Provider(crate::services::ai_audit::sanitize_error(&msg)).into()
        }
        AiServiceError::Internal(msg) => {
            AiServiceError::Internal(crate::services::ai_audit::sanitize_error(&msg)).into()
        }
    }
}

fn map_write_step_error(err: AiServiceError) -> laravel::Error {
    match err {
        AiServiceError::Unavailable(_)
        | AiServiceError::Attachment(_)
        | AiServiceError::Media(_)
        | AiServiceError::BudgetExhausted
        | AiServiceError::InvalidInput { .. }
        | AiServiceError::NotFound { .. }
        | AiServiceError::Conflict { .. }
        | AiServiceError::ValidationFailed { .. } => fatal(err),
        AiServiceError::Provider(msg) => {
            AiServiceError::Provider(crate::services::ai_audit::sanitize_error(&msg)).into()
        }
        AiServiceError::Internal(msg) => {
            AiServiceError::Internal(crate::services::ai_audit::sanitize_error(&msg)).into()
        }
    }
}

/// Persists a validated [`TranslationValidationResult`] as a localized draft/in-review entry,
/// records an immutable `Revision`, `EditorialReview`, and `AuditLog` inside a single SQL
/// transaction, invalidates affected caches, and broadcasts `EditorialReviewUpdated` +
/// `EntrySaved` strictly post-commit.
pub async fn persist_translated_draft(
    state: &AppState,
    translated: &TranslationValidationResult,
    requested_by_user_id: Option<i64>,
    requested_by_name: Option<String>,
    overwrite_existing: bool,
) -> Result<AiTranslateOutcome, AiServiceError> {
    Box::pin(persist_translated_draft_with_broadcast(
        state,
        translated,
        requested_by_user_id,
        requested_by_name,
        overwrite_existing,
        true,
    ))
    .await
}

/// Internal variant of [`persist_translated_draft`] allowing external `--path` CLI invocations
/// to disable host Reverb broadcasts while still persisting flat files and isolated SQL rows.
pub(crate) async fn persist_translated_draft_with_broadcast(
    state: &AppState,
    translated: &TranslationValidationResult,
    requested_by_user_id: Option<i64>,
    requested_by_name: Option<String>,
    overwrite_existing: bool,
    emit_broadcasts: bool,
) -> Result<AiTranslateOutcome, AiServiceError> {
    let graph = state.content_store.load();
    let draft_only_policy = state.content_store.config().ai.draft_only_policy;

    let source_entry_id = translated.effective_source_entry_id();
    let source_site = translated.effective_source_site();

    let source_entry = graph
        .entries_by_id
        .get(source_entry_id)
        .filter(|e| e.collection == translated.collection)
        .or_else(|| {
            graph
                .entries_by_id
                .get(&translated.origin_entry_id)
                .filter(|e| e.collection == translated.collection)
        })
        .cloned()
        .ok_or_else(|| {
            AiServiceError::not_found(format!(
                "Source entry '{}' not found in collection '{}'.",
                source_entry_id, translated.collection
            ))
        })?;

    let collection_cfg = graph
        .collections
        .get(&translated.collection)
        .ok_or_else(|| {
            AiServiceError::not_found(format!(
                "Collection '{}' not found.",
                translated.collection
            ))
        })?;

    let expected_status = if draft_only_policy {
        EntryStatus::InReview
    } else {
        EntryStatus::Draft
    };

    // Crash-safe Step-2 idempotency: if an earlier attempt of `write_localized_draft` already
    // persisted THIS EXACT localized draft on disk before a transient DB error triggered a
    // workflow retry, reuse it cleanly. Strictly verify content equality against
    // `translated.patch` so an unrelated human-authored draft with the same slug is NEVER hijacked
    // (failing with `409 already_localized` instead).
    let existing_for_target = crate::http::handlers::cp::sites::find_linked_localizations(
        &graph,
        &translated.collection,
        &translated.origin_entry_id,
    )
    .into_iter()
    .find(|loc| loc.site == translated.target_site);

    let reused_saved: Option<Arc<Entry>> = if let Some(ref existing) = existing_for_target
        && existing_matches_translated_patch(
            &graph,
            collection_cfg,
            &source_entry,
            existing,
            translated,
            expected_status,
            draft_only_policy,
        )
    {
        Some(Arc::clone(existing))
    } else {
        None
    };

    let (saved, before_hash, before_snapshot, pre_persisted_base_rev_id, was_reused_saved): (
        Arc<Entry>,
        Option<String>,
        Option<String>,
        Option<i64>,
        bool,
    ) =
        if let Some(existing_entry) = reused_saved {
            // Fast-path Step-2 crash-retry idempotency: detect prior SQL completion via
            // `AuditLog(action='ai.translate.write', after_hash=saved_etag)` OR an existing
            // post-translation `Revision(content_hash=saved_etag)` paired with an open
            // `EditorialReview` — never by overloading `EditorialReview.base_etag`.
            //
            // Only allow falling back to a non-open (e.g., already-decided) review when Step 1 did
            // NOT already observe `existing_entry` at this exact hash (i.e., `existing_entry` came
            // from an earlier Step-2 attempt that crashed after writing disk + SQL). When Step 1
            // already saw this exact hash, short-circuit ONLY if an open `in_review` review exists;
            // otherwise fall through to open a fresh `in_review` `EditorialReview`.
            let allow_closed_review_fallback = translated.existing_target_etag.as_deref()
                != Some(existing_entry.content_hash.as_str());
            let existing_target_path = existing_entry.source_path.to_string_lossy().replace('\\', "/");
            let prior_audit = AuditLog::query()
                .filter(AuditLog::action.eq("ai.translate.write"))
                .filter(AuditLog::after_hash.eq(existing_entry.content_hash.as_str()))
                .filter(AuditLog::target_path.eq(existing_target_path.as_str()))
                .order_by(AuditLog::id.desc())
                .first()
                .await
                .ok()
                .flatten();
            let matching_rev = Revision::query()
                .filter(Revision::entry_id.eq(existing_entry.id.as_str()))
                .filter(Revision::collection.eq(existing_entry.collection.as_str()))
                .filter(Revision::site.eq(existing_entry.site.as_str()))
                .filter(Revision::content_hash.eq(existing_entry.content_hash.as_str()))
                .order_by(Revision::id.desc())
                .first()
                .await
                .ok()
                .flatten();
            let open_review = EditorialReview::query()
                .filter(EditorialReview::entry_id.eq(existing_entry.id.as_str()))
                .filter(EditorialReview::collection.eq(existing_entry.collection.as_str()))
                .filter(EditorialReview::site.eq(existing_entry.site.as_str()))
                .filter(EditorialReview::status.eq("in_review"))
                .order_by(EditorialReview::id.desc())
                .first()
                .await
                .ok()
                .flatten();

            if prior_audit.is_some() || (matching_rev.is_some() && open_review.is_some()) {
                let existing_review = match open_review {
                    Some(rev) => Some(rev),
                    None if allow_closed_review_fallback => EditorialReview::query()
                        .filter(EditorialReview::entry_id.eq(existing_entry.id.as_str()))
                        .filter(EditorialReview::collection.eq(existing_entry.collection.as_str()))
                        .filter(EditorialReview::site.eq(existing_entry.site.as_str()))
                        .order_by(EditorialReview::id.desc())
                        .first()
                        .await
                        .ok()
                        .flatten(),
                    None => None,
                };
                if let Some(existing_review) = existing_review {
                    let revision_id = match matching_rev {
                        Some(r) => r.id,
                        None => Revision::query()
                            .filter(Revision::entry_id.eq(existing_entry.id.as_str()))
                            .filter(Revision::collection.eq(existing_entry.collection.as_str()))
                            .filter(Revision::site.eq(existing_entry.site.as_str()))
                            .order_by(Revision::id.desc())
                            .first()
                            .await
                            .ok()
                            .flatten()
                            .map_or(0, |r| r.id),
                    };
                    return Ok(AiTranslateOutcome {
                        entry_id: existing_entry.id.clone(),
                        origin_entry_id: translated.origin_entry_id.clone(),
                        collection: existing_entry.collection.clone(),
                        origin_site: translated.origin_site.clone(),
                        source_site: source_site.to_owned(),
                        target_site: existing_entry.site.clone(),
                        slug: existing_entry.slug.clone(),
                        status: status_slug(existing_entry.status).to_owned(),
                        policy_downgraded_to_draft: draft_only_policy,
                        review_id: existing_review.id,
                        revision_id,
                        etag: existing_entry.content_hash.clone(),
                        attempts: translated.attempts,
                        provider: translated.provider.clone(),
                        model: translated.model.clone(),
                        translator_notes: translated.patch.translator_notes.clone(),
                    });
                }
            }
            // Disk write already succeeded on an earlier attempt before SQL committed (or Step 1
            // observed this exact hash with no open review): recover pre-edit baseline ETag from
            // Step 1 (`None` for brand-new translations).
            (
                existing_entry,
                translated.existing_target_etag.clone(),
                None,
                None,
                true,
            )
        } else {
            let source = extract_localizable_source(
                &graph,
                &source_entry,
                &translated.target_site,
                overwrite_existing,
                draft_only_policy,
            )?;

            // Capture the pre-overwrite target entry's ETag and YAML snapshot strictly BEFORE
            // writing to disk (`None` for brand-new translations; pre-overwrite draft baseline
            // for overwrites) so AI Inbox diffs and Reject rollbacks behave accurately.
            let (before_hash, before_snapshot) = match existing_for_target.as_deref() {
                Some(prior) => {
                    let snap = state
                        .content_store
                        .serialize_entry_snapshot(prior)
                        .map_err(|err| {
                            AiServiceError::Internal(format!("serialize baseline snapshot: {err}"))
                        })?;
                    (Some(prior.content_hash.clone()), Some(snap))
                }
                None => (None, None),
            };

            let actor_display = requested_by_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|name| format!("{name} (AI Translator)"))
                .unwrap_or_else(|| "Stoke AI Translator".to_owned());

            let (mut upsert_input, _resolved_slug, structural_diags) =
                apply_translated_patch_to_entry_input(
                    &graph,
                    collection_cfg,
                    &source,
                    &translated.patch,
                    &translated.target_site,
                    draft_only_policy,
                    Some(actor_display),
                )?;

            if !structural_diags.is_empty() {
                return Err(AiServiceError::ValidationFailed {
                    message: "Translated entry failed structural block invariant verification."
                        .to_owned(),
                    diagnostics: structural_diags,
                });
            }

            // Optimistic concurrency guard for overwrites: pin Step-2 writes to the exact target
            // entry ID and ETag observed in Step 1 (`translate_fields`), so a concurrent human edit
            // between Step 1 and Step 2 fails closed with `409 etag_mismatch` instead of silently
            // clobbering human work.
            if overwrite_existing {
                if source.existing_target_id != translated.existing_target_id {
                    return Err(AiServiceError::Conflict {
                        code: "etag_mismatch",
                        message: format!(
                            "Target localization in site '{}' changed concurrently since translation began.",
                            translated.target_site
                        ),
                        existing_id: source.existing_target_id.clone(),
                    });
                }
                if let Some(ref expected) = translated.existing_target_etag
                    && existing_for_target
                        .as_deref()
                        .map(|e| e.content_hash.as_str())
                        != Some(expected.as_str())
                {
                    return Err(AiServiceError::Conflict {
                        code: "etag_mismatch",
                        message: format!(
                            "Target localization changed concurrently (expected ETag '{expected}', found {}).",
                            existing_for_target
                                .as_deref()
                                .map_or("<none>", |e| e.content_hash.as_str())
                        ),
                        existing_id: source.existing_target_id.clone(),
                    });
                }
                upsert_input.expected_etag = translated.existing_target_etag.clone();
            }

            // Defense in depth: guarantee AI translation writes NEVER publish or schedule live.
            debug_assert!(matches!(
                upsert_input.status,
                EntryStatus::Draft | EntryStatus::InReview
            ));

            // Persist the pre-overwrite baseline `Revision` row strictly BEFORE mutating disk so
            // that if the post-write SQL transaction fails and Step 2 retries via `reused_saved`,
            // `Revision::query().filter(content_hash == pre_etag)` resolves `base_revision_id`
            // cleanly, preserving both AI Inbox diffing and Revert-on-Reject.
            let pre_persisted_base_rev_id: Option<i64> =
                if let (Some(prior), Some(pre_hash), Some(pre_snapshot)) = (
                    existing_for_target.as_deref(),
                    before_hash.as_deref(),
                    before_snapshot.as_deref(),
                ) {
                    let prior_entry_id = prior.id.clone();
                    let prior_collection = prior.collection.clone();
                    let prior_site = prior.site.clone();
                    let pre_hash_owned = pre_hash.to_owned();
                    let pre_snapshot_owned = pre_snapshot.to_owned();

                    db::transaction(async move |_tx| {
                        let open_review_exists = EditorialReview::query()
                            .filter(EditorialReview::entry_id.eq(prior_entry_id.as_str()))
                            .filter(EditorialReview::site.eq(prior_site.as_str()))
                            .filter(EditorialReview::status.eq("in_review"))
                            .first()
                            .await?
                            .is_some();
                        if open_review_exists {
                            return Ok::<Option<i64>, laravel::Error>(None);
                        }

                        if let Some(found) = Revision::query()
                            .filter(Revision::entry_id.eq(prior_entry_id.as_str()))
                            .filter(Revision::collection.eq(prior_collection.as_str()))
                            .filter(Revision::site.eq(prior_site.as_str()))
                            .filter(Revision::content_hash.eq(pre_hash_owned.as_str()))
                            .order_by(Revision::id.desc())
                            .first()
                            .await?
                        {
                            return Ok(Some(found.id));
                        }

                        let base_rev = create!(Revision {
                            entry_id: prior_entry_id,
                            collection: prior_collection,
                            site: prior_site,
                            content_hash: pre_hash_owned,
                            yaml_snapshot: pre_snapshot_owned,
                            author_id: None,
                            message: Some("Baseline snapshot before AI translation".to_owned()),
                        })
                        .await?;
                        Ok(Some(base_rev.id))
                    })
                    .await
                    .map_err(|err| {
                        AiServiceError::Internal(format!(
                            "failed to persist pre-overwrite baseline revision: {err}"
                        ))
                    })?
                } else {
                    None
                };

            // Persist flat-file entry atomically (enforcing Blueprint validation + V2.4 readback guards).
            let entry = match state.content_store.upsert_entry(upsert_input).await {
                Ok(entry) => entry,
                Err(StoreError::ValidationFailed { diagnostics }) => {
                    return Err(AiServiceError::ValidationFailed {
                        message: "Translated entry failed Blueprint or V2.4 readback validation."
                            .to_owned(),
                        diagnostics,
                    });
                }
                Err(StoreError::EtagMismatch { expected, actual }) => {
                    return Err(AiServiceError::Conflict {
                        code: "etag_mismatch",
                        message: format!(
                            "Target localization changed concurrently (expected ETag '{expected}', found {}).",
                            actual.as_deref().unwrap_or("<none>")
                        ),
                        existing_id: source.existing_target_id.clone(),
                    });
                }
                Err(StoreError::AlreadyExists { id, .. }) => {
                    return Err(AiServiceError::Conflict {
                        code: "already_localized",
                        message: format!("Target entry path already exists: {id}"),
                        existing_id: None,
                    });
                }
                Err(err) => return Err(AiServiceError::Internal(err.to_string())),
            };

            (entry, before_hash, before_snapshot, pre_persisted_base_rev_id, false)
        };

    // Keep FTS5 search index synchronized with full graph inheritance so multi-site `origin_id`
    // inherited fields remain searchable (best-effort).
    if let Ok(index) = state.search_index().await {
        let latest_graph = state.content_store.load();
        if let Err(err) = index.index_entry_in_graph(&saved, &latest_graph).await {
            tracing::warn!(
                target: "stoke::ai::translate",
                entry_id = %saved.id,
                error = %err,
                "failed to update FTS5 search index after AI translation"
            );
        }
    }

    let yaml_snapshot = state
        .content_store
        .serialize_entry_snapshot(&saved)
        .map_err(|err| AiServiceError::Internal(format!("serialize revision snapshot: {err}")))?;
    let snapshot_hash = blake3::hash(yaml_snapshot.as_bytes()).to_hex().to_string();

    let base_note = format!("AI translation from {} -> {}", source_site, translated.target_site);
    let review_notes = match translated
        .patch
        .translator_notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(extra) => format!("{base_note}: {extra}"),
        None => base_note.clone(),
    };

    let entry_id_tx = saved.id.clone();
    let collection_tx = saved.collection.clone();
    let site_tx = saved.site.clone();
    let saved_etag_tx = saved.content_hash.clone();
    let before_hash_tx = before_hash;
    let target_path_tx = saved.source_path.to_string_lossy().replace('\\', "/");
    let review_notes_tx = review_notes.clone();
    let rev_msg_tx = base_note.clone();
    let audit_summary = json!({
        "origin_entry_id": translated.origin_entry_id,
        "origin_site": translated.origin_site,
        "source_entry_id": source_entry_id,
        "source_site": source_site,
        "target_site": translated.target_site,
        "slug": saved.slug,
        "status": status_slug(saved.status),
        "attempts": translated.attempts,
        "provider": translated.provider,
        "model": translated.model,
        "draft_only_policy": draft_only_policy,
    })
    .to_string();
    let actor_id_tx = requested_by_user_id.map(|uid| format!("user:{uid}"));

    let allow_closed_review_fallback_tx = was_reused_saved
        && translated.existing_target_etag.as_deref() != Some(saved.content_hash.as_str());

    // Wrap non-unique SQL inserts (`Revision`, `EditorialReview`, `AuditLog`) in a single
    // `db::transaction(...)` so `laravel-rust v0.5.0` lost-connection auto-retry can never
    // duplicate operational rows. Record the *pre-edit* baseline (`None` for brand-new
    // translations, pre-overwrite draft revision/ETag for overwrites) on `EditorialReview` so
    // AI Inbox diffs and Reject discard/revert actions behave accurately.
    let (revision_row, review_row, already_existed) = db::transaction(async move |_tx| {
        let existing_rev_for_saved = Revision::query()
            .filter(Revision::entry_id.eq(entry_id_tx.as_str()))
            .filter(Revision::collection.eq(collection_tx.as_str()))
            .filter(Revision::site.eq(site_tx.as_str()))
            .filter(Revision::content_hash.eq(snapshot_hash.as_str()))
            .order_by(Revision::id.desc())
            .first()
            .await?;

        let mut existing_open_review = EditorialReview::query()
            .filter(EditorialReview::entry_id.eq(entry_id_tx.as_str()))
            .filter(EditorialReview::site.eq(site_tx.as_str()))
            .filter(EditorialReview::status.eq("in_review"))
            .order_by(EditorialReview::id.desc())
            .first()
            .await?;

        let existing_audit = AuditLog::query()
            .filter(AuditLog::action.eq("ai.translate.write"))
            .filter(AuditLog::after_hash.eq(saved_etag_tx.as_str()))
            .filter(AuditLog::target_path.eq(target_path_tx.as_str()))
            .order_by(AuditLog::id.desc())
            .first()
            .await?;

        if existing_audit.is_some()
            || (existing_rev_for_saved.is_some() && existing_open_review.is_some())
        {
            let matched_review = if existing_open_review.is_some() {
                existing_open_review.take()
            } else if allow_closed_review_fallback_tx {
                EditorialReview::query()
                    .filter(EditorialReview::entry_id.eq(entry_id_tx.as_str()))
                    .filter(EditorialReview::collection.eq(collection_tx.as_str()))
                    .filter(EditorialReview::site.eq(site_tx.as_str()))
                    .order_by(EditorialReview::id.desc())
                    .first()
                    .await?
            } else {
                None
            };
            if let Some(existing_review) = matched_review {
                let rev = match existing_rev_for_saved {
                    Some(r) => r,
                    None => create!(Revision {
                        entry_id: entry_id_tx.clone(),
                        collection: collection_tx.clone(),
                        site: site_tx.clone(),
                        content_hash: snapshot_hash,
                        yaml_snapshot: yaml_snapshot,
                        author_id: requested_by_user_id,
                        message: Some(rev_msg_tx),
                    })
                    .await?,
                };
                return Ok::<_, laravel::Error>((rev, existing_review, true));
            }
        }

        // Only create/resolve a pre-edit baseline revision when opening a new `EditorialReview`
        // for an overwrite; reusing an existing open review preserves its original pre-AI baseline,
        // and brand-new translations keep `base_etag = None` / `base_revision_id = None`.
        let mut base_revision_id: Option<i64> = None;
        if existing_open_review.is_none() {
            if let Some(id) = pre_persisted_base_rev_id {
                base_revision_id = Some(id);
            } else if let Some(ref pre_snapshot) = before_snapshot {
                let pre_hash = before_hash_tx
                    .clone()
                    .unwrap_or_else(|| blake3::hash(pre_snapshot.as_bytes()).to_hex().to_string());
                if let Some(found) = Revision::query()
                    .filter(Revision::entry_id.eq(entry_id_tx.as_str()))
                    .filter(Revision::collection.eq(collection_tx.as_str()))
                    .filter(Revision::site.eq(site_tx.as_str()))
                    .filter(Revision::content_hash.eq(pre_hash.as_str()))
                    .order_by(Revision::id.desc())
                    .first()
                    .await?
                {
                    base_revision_id = Some(found.id);
                } else {
                    let base_rev = create!(Revision {
                        entry_id: entry_id_tx.clone(),
                        collection: collection_tx.clone(),
                        site: site_tx.clone(),
                        content_hash: pre_hash,
                        yaml_snapshot: pre_snapshot.clone(),
                        author_id: None,
                        message: Some("Baseline snapshot before AI translation".to_owned()),
                    })
                    .await?;
                    base_revision_id = Some(base_rev.id);
                }
            } else if let Some(ref pre_etag) = before_hash_tx {
                base_revision_id = Revision::query()
                    .filter(Revision::entry_id.eq(entry_id_tx.as_str()))
                    .filter(Revision::collection.eq(collection_tx.as_str()))
                    .filter(Revision::site.eq(site_tx.as_str()))
                    .filter(Revision::content_hash.eq(pre_etag.as_str()))
                    .order_by(Revision::id.desc())
                    .first()
                    .await?
                    .map(|r| r.id);
            }
        }

        let rev = match existing_rev_for_saved {
            Some(existing_rev) => existing_rev,
            None => {
                create!(Revision {
                    entry_id: entry_id_tx.clone(),
                    collection: collection_tx.clone(),
                    site: site_tx.clone(),
                    content_hash: snapshot_hash,
                    yaml_snapshot: yaml_snapshot,
                    author_id: requested_by_user_id,
                    message: Some(rev_msg_tx),
                })
                .await?
            }
        };

        let review = if let Some(mut open_review) = existing_open_review {
            update!(open_review {
                notes: Some(review_notes_tx),
            })
            .await?;
            open_review
        } else {
            create!(EditorialReview {
                entry_id: entry_id_tx.clone(),
                collection: collection_tx.clone(),
                site: site_tx.clone(),
                status: "in_review",
                author_id: requested_by_user_id,
                notes: Some(review_notes_tx),
                base_etag: before_hash_tx.clone(),
                base_revision_id: base_revision_id,
            })
            .await?
        };

        let _ = create!(AuditLog {
            actor_type: "ai_sdk",
            actor_id: actor_id_tx,
            transport: Some("laravel_ai".to_owned()),
            action: "ai.translate.write",
            target_path: Some(target_path_tx),
            outcome: "ok",
            diff_summary: Some(audit_summary),
            before_hash: before_hash_tx,
            after_hash: Some(saved_etag_tx),
        })
        .await?;

        Ok::<_, laravel::Error>((rev, review, false))
    })
    .await
    .map_err(|err| AiServiceError::Internal(format!("failed to persist translation review: {err}")))?;

    // Post-commit cache invalidation & real-time Reverb broadcasts (skip duplicate broadcasts
    // when an idempotent retry discovered the exact review already committed, and skip host
    // Reverb broadcasts when writing to an external `--path` CLI workspace).
    if !already_existed {
        state
            .html_cache
            .invalidate_tag(&format!("collection:{}", saved.collection));
        state
            .html_cache
            .invalidate_tag(&format!("site:{}", saved.site));
        if let Ok(mut guard) = state.sitemap_cache.write() {
            guard.clear();
        }

        if emit_broadcasts {
            let title = entry_display_title(&saved);
            broadcast_review_updated(
                review_row.id,
                &saved.id,
                &saved.collection,
                &saved.site,
                "in_review",
                None,
            )
            .await;
            broadcast_entry_saved(&saved, &title).await;
        }
    }

    Ok(AiTranslateOutcome {
        entry_id: saved.id.clone(),
        origin_entry_id: translated.origin_entry_id.clone(),
        collection: saved.collection.clone(),
        origin_site: translated.origin_site.clone(),
        source_site: source_site.to_owned(),
        target_site: saved.site.clone(),
        slug: saved.slug.clone(),
        status: status_slug(saved.status).to_owned(),
        policy_downgraded_to_draft: draft_only_policy,
        review_id: review_row.id,
        revision_id: revision_row.id,
        etag: saved.content_hash.clone(),
        attempts: translated.attempts,
        provider: translated.provider.clone(),
        model: translated.model.clone(),
        translator_notes: translated.patch.translator_notes.clone(),
    })
}

/// Returns `true` when `existing_slug` equals `translated_resolved_slug` or is a valid
/// collision-disambiguated variant derived from `base_slug` (e.g., `base-{site}`, `base-2`,
/// or `base-{ulid}`).
fn slug_matches_translated_base(
    existing_slug: &str,
    translated_resolved_slug: &str,
    base_slug: &str,
    target_site: &str,
) -> bool {
    if existing_slug == translated_resolved_slug || existing_slug == base_slug {
        return true;
    }
    if let Some(safe_site) = sanitize_slug(target_site)
        && existing_slug == bounded_slug_with_suffix(base_slug, &safe_site)
    {
        return true;
    }
    if (2..=999).any(|n| existing_slug == bounded_slug_with_suffix(base_slug, &n.to_string())) {
        return true;
    }
    if let Some((prefix, tail)) = existing_slug.rsplit_once('-')
        && !prefix.is_empty()
        && tail.len() == 26
        && ulid::Ulid::from_string(tail).is_ok()
        && existing_slug == bounded_slug_with_suffix(base_slug, tail)
    {
        return true;
    }
    false
}

/// Returns `true` ONLY when `existing` in `target_site` matches the exact localized content
/// produced by `translated.patch` (status, lineage, resolved or disambiguated slug, coerced
/// localizable `data`, and normalized `body_markdown`). This makes Step-2 workflow retries
/// crash-safe (for both fresh creates and overwrites) without ever hijacking an unrelated
/// human-authored draft.
fn existing_matches_translated_patch(
    graph: &ContentGraph,
    collection_cfg: &CollectionConfig,
    source_entry: &Entry,
    existing: &Entry,
    translated: &TranslationValidationResult,
    expected_status: EntryStatus,
    draft_only_policy: bool,
) -> bool {
    if existing.status != expected_status
        || existing.origin_id.as_deref() != Some(translated.origin_entry_id.as_str())
    {
        return false;
    }

    let base_slug = translated
        .patch
        .slug
        .as_deref()
        .and_then(sanitize_slug)
        .or_else(|| sanitize_slug(&source_entry.slug))
        .unwrap_or_else(|| "entry".to_owned());

    if !slug_matches_translated_base(
        &existing.slug,
        &translated.resolved_slug,
        &base_slug,
        &translated.target_site,
    ) {
        return false;
    }

    let Ok(source) = extract_localizable_source(
        graph,
        source_entry,
        &translated.target_site,
        true,
        draft_only_policy,
    ) else {
        return false;
    };

    let Ok((mut candidate_input, _resolved_slug, diags)) = apply_translated_patch_to_entry_input(
        graph,
        collection_cfg,
        &source,
        &translated.patch,
        &translated.target_site,
        draft_only_policy,
        None,
    ) else {
        return false;
    };
    if !diags.is_empty() {
        return false;
    }

    // Align the candidate's slug (already verified above to match the translated base slug or
    // its collision-disambiguated variant) so blueprints that declare a `"slug"` field compare
    // every content field strictly without false-negative mismatches after disambiguation.
    candidate_input.slug = existing.slug.clone();
    if candidate_input.data.contains_key("slug") {
        candidate_input
            .data
            .insert("slug".to_owned(), FieldValue::String(existing.slug.clone()));
    }

    let norm_body = |b: Option<&str>| -> Option<String> {
        b.map(|s| s.trim_end().to_owned()).filter(|s| !s.is_empty())
    };
    if norm_body(existing.body_markdown.as_deref())
        != norm_body(candidate_input.body_markdown.as_deref())
    {
        return false;
    }

    let expected_data = if let Some(bp) =
        graph.resolve_collection_blueprint(&translated.blueprint, &collection_cfg.handle)
    {
        let mut raw_json = indexmap::IndexMap::new();
        for (k, v) in &candidate_input.data {
            let Ok(jv) = v.to_json_value() else {
                return false;
            };
            raw_json.insert(k.clone(), jv);
        }
        if graph.blueprint_declares_field(bp, "slug") && !raw_json.contains_key("slug") {
            raw_json.insert(
                "slug".to_owned(),
                serde_json::Value::String(candidate_input.slug.clone()),
            );
        }
        let (mut coerced, errs) = coerce_data_for_blueprint(
            raw_json,
            bp,
            &graph.fieldsets,
            &graph.blocks,
            CoercionOptions {
                generate_missing_block_ids: false,
                parse_markdown_aesop: false,
            },
        );
        if !errs.is_empty() {
            return false;
        }
        if coerced.contains_key("slug") {
            coerced.insert(
                "slug".to_owned(),
                FieldValue::String(candidate_input.slug.clone()),
            );
        }
        coerced
    } else {
        candidate_input.data
    };

    if existing.data.len() != expected_data.len() {
        return false;
    }
    for (k, expected_val) in &expected_data {
        let Some(existing_val) = existing.data.get(k) else {
            return false;
        };
        if existing_val.to_json_value().ok() != expected_val.to_json_value().ok() {
            return false;
        }
    }

    true
}
