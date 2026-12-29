//! Durable batch SEO metadata workflow (`T10.4`, `R10.1 §4`).
//!
//! [`AiBulkSeoMetaWorkflow`] generates validated SEO titles, meta descriptions, excerpts, and
//! keywords for up to [`MAX_BULK_SEO_BATCH`] collection entries via per-item memoized
//! `laravel::workflow` steps (`seo_item_{idx}`) on the `ai` queue:
//! - Stages every generated result strictly into `ai_proposals` (`kind = "seo_metadata"`) inside
//!   `db::transaction(...)` with `expectedEtag: entry.content_hash`, leaving flat files and live
//!   `Published` entries 100% untouched until human approval in `/cp/ai-inbox`.
//! - Isolates per-item failures cleanly while allowing bounded `.tries(2)` retries on transient
//!   provider errors, and stops cleanly when the workspace daily token budget is exhausted.

use chrono::Utc;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::model::create;
use laravel::queue::Queueable;
use laravel::workflow::{Run, fatal, workflow};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ai::agents::generate_seo_meta_for_entry;
use crate::ai::{AiServiceError, ensure_daily_budget_available};
use crate::compat::ai::{AiCapability, ensure_ai_capability, resolve_live_ai_config};
use crate::events::McpActionLogged;
use crate::http::handlers::cp::ai_proposals::{
    resolve_entry_seo_field_handles, stage_ai_proposal,
};
use crate::models::AuditLog;
use crate::services::ai_audit::sanitize_error;
use crate::state::AppState;
use crate::workflows::{WORKFLOW_ATTR_MAX_CHARS, truncate_workflow_attr};

/// Registered durable workflow name for [`AiBulkSeoMetaWorkflow`].
pub const AI_BULK_SEO_WORKFLOW_NAME: &str = "stoke.ai_bulk_seo";

/// Maximum entries accepted per durable bulk SEO metadata batch.
pub const MAX_BULK_SEO_BATCH: usize = 50;

/// Journaled per-item result for [`AiBulkSeoMetaWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BulkSeoStepResult {
    Staged {
        proposal_id: i64,
        model: String,
        tokens: u64,
    },
    Failed {
        reason: String,
    },
    BudgetExhausted,
}

/// Deterministic completion outcome returned by [`AiBulkSeoMetaWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiBulkSeoMetaOutcome {
    /// Owning collection handle.
    pub collection: String,
    /// Optional site handle filter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Terminal batch status (`"completed"`, `"partial"`, `"budget_exhausted"`, or `"failed"`).
    pub status: String,
    /// Total number of target entries in the batch.
    pub total_items: usize,
    /// Number of items processed before completion or budget stop.
    pub processed_items: usize,
    /// Number of SEO proposals successfully staged into `ai_proposals`.
    pub succeeded_items: usize,
    /// Number of items that failed cleanly without aborting the batch.
    pub failed_items: usize,
    /// Cumulative tokens consumed across all successful items.
    pub total_tokens: u64,
    /// Last model identifier reported by the AI provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Created `ai_proposals.id` primary keys for staged SEO proposals.
    pub proposal_ids: Vec<i64>,
    /// Optional human-readable stop reason when stopped early (e.g. daily budget exhausted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
}

/// Durable batch workflow generating staged SEO metadata proposals for collection entries.
#[derive(Debug, Clone, Queueable)]
pub struct AiBulkSeoMetaWorkflow {
    /// Owning collection handle.
    pub collection: String,
    /// Optional site handle scoping target entries.
    pub site: Option<String>,
    /// Entry ULIDs belonging to `collection` (capped at [`MAX_BULK_SEO_BATCH`]).
    pub entry_ids: Vec<String>,
    /// Authenticated CP `users.id` who queued the batch.
    pub requested_by_user_id: i64,
    /// Display name of the requesting CP user for inbox/audit attribution.
    pub requested_by_name: String,
}

#[workflow(name = "stoke.ai_bulk_seo", queue = "ai")]
impl AiBulkSeoMetaWorkflow {
    async fn handle(
        self,
        run: &Run,
        state: Inject<AppState>,
    ) -> laravel::Result<AiBulkSeoMetaOutcome> {
        let total_items = self.entry_ids.len().min(MAX_BULK_SEO_BATCH);

        run.set_attribute("owner_user_id", self.requested_by_user_id.to_string());
        run.set_attribute(
            "collection",
            truncate_workflow_attr(&self.collection, WORKFLOW_ATTR_MAX_CHARS),
        );
        if let Some(ref site) = self.site {
            run.set_attribute("site", truncate_workflow_attr(site, WORKFLOW_ATTR_MAX_CHARS));
        }
        run.set_attribute("total_items", total_items.to_string());
        run.set_attribute("processed_items", "0");
        run.set_attribute("succeeded_items", "0");
        run.set_attribute("failed_items", "0");
        run.set_attribute("total_tokens", "0");
        run.set_attribute("status", "running");

        // Fail fast (into retryable `Failed` workflow status) when AI text generation is
        // globally disabled or unconfigured at start time so an admin can enable AI and requeue.
        if let Err(err) = run
            .step("check_ai_ready", async {
                let live_cfg = state.content_store.config();
                let app_cfg = laravel::config();
                let effective_ai =
                    resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg).map_err(|e| {
                        fatal(laravel::Error::msg(sanitize_error(&e.to_string())))
                    })?;
                ensure_ai_capability(&live_cfg, &effective_ai, AiCapability::Text)
                    .map_err(|e| fatal(laravel::Error::msg(sanitize_error(&e.to_string()))))?;
                Ok::<(), laravel::Error>(())
            })
            .tries(1)
            .await
        {
            run.set_attribute("status", "failed");
            return Err(err);
        }

        let mut processed_items: usize = 0;
        let mut succeeded_items: usize = 0;
        let mut failed_items: usize = 0;
        let mut total_tokens: u64 = 0;
        let mut last_model: Option<String> = None;
        let mut proposal_ids: Vec<i64> = Vec::new();
        let mut stopped_budget = false;

        for (idx, entry_id) in self.entry_ids.iter().take(total_items).enumerate() {
            let step_name = format!("seo_item_{idx}");
            let step_res = match run
                .step(step_name, async {
                    let graph = state.content_store.load();
                    let Some(entry) = graph
                        .entries_by_id
                        .get(entry_id)
                        .filter(|e| e.collection == self.collection)
                        .filter(|e| self.site.as_deref().is_none_or(|s| e.site == s))
                        .cloned()
                    else {
                        return Ok(BulkSeoStepResult::Failed {
                            reason: format!(
                                "Entry '{entry_id}' not found in collection '{}'.",
                                self.collection
                            ),
                        });
                    };
                    let (title_target, desc_target) =
                        resolve_entry_seo_field_handles(&graph, &entry);
                    if title_target.is_none() && desc_target.is_none() {
                        return Ok(BulkSeoStepResult::Failed {
                            reason: "Blueprint declares no SEO fields.".to_owned(),
                        });
                    }
                    drop(graph);

                    let live_cfg = state.content_store.config();
                    let app_cfg = laravel::config();
                    let effective_ai =
                        match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg) {
                            Ok(ai) => ai,
                            Err(err) => {
                                return Ok(BulkSeoStepResult::Failed {
                                    reason: sanitize_error(&err.to_string()),
                                });
                            }
                        };
                    if let Err(err) =
                        ensure_ai_capability(&live_cfg, &effective_ai, AiCapability::Text)
                    {
                        return Ok(BulkSeoStepResult::Failed {
                            reason: sanitize_error(&err.to_string()),
                        });
                    }
                    match ensure_daily_budget_available(&live_cfg.ai).await {
                        Ok(()) => {}
                        Err(AiServiceError::BudgetExhausted) => {
                            return Ok(BulkSeoStepResult::BudgetExhausted);
                        }
                        Err(err) => {
                            return Ok(BulkSeoStepResult::Failed {
                                reason: sanitize_error(&err.to_string()),
                            });
                        }
                    }

                    match generate_seo_meta_for_entry(&state, &entry, &effective_ai).await {
                        Ok(result) => {
                            let tokens = result.usage.total_tokens();
                            let proposal_payload = json!({
                                "expectedEtag": entry.content_hash,
                                "seoTitle": result.meta.seo_title,
                                "seoDescription": result.meta.seo_description,
                                "excerpt": result.meta.excerpt,
                                "suggestedKeywords": result.meta.suggested_keywords,
                                "provider": result.provider,
                                "model": result.model,
                                "totalTokens": tokens,
                            });
                            let payload_str = serde_json::to_string(&proposal_payload)
                                .unwrap_or_else(|_| "{}".to_owned());
                            let created = stage_ai_proposal(
                                "seo_metadata",
                                entry.id.clone(),
                                Some(entry.collection.clone()),
                                Some(entry.site.clone()),
                                payload_str,
                                Some(self.requested_by_user_id),
                            )
                            .await
                            .map_err(|err| laravel::Error::msg(sanitize_error(&err.to_string())))?;

                            let _ = laravel::event::dispatch(McpActionLogged {
                                actor_type: "ai_sdk".to_owned(),
                                actor_id: Some(self.requested_by_name.clone()),
                                transport: Some("laravel_ai".to_owned()),
                                action: "ai.seo.proposed".to_owned(),
                                target_path: Some(
                                    entry.source_path.to_string_lossy().replace('\\', "/"),
                                ),
                                outcome: "awaiting_approval".to_owned(),
                                duration_ms: None,
                                created_at: Utc::now().to_rfc3339(),
                            })
                            .await;

                            Ok(BulkSeoStepResult::Staged {
                                proposal_id: created.id,
                                model: result.model,
                                tokens,
                            })
                        }
                        Err(AiServiceError::BudgetExhausted) => {
                            Ok(BulkSeoStepResult::BudgetExhausted)
                        }
                        Err(
                            err @ (AiServiceError::Unavailable(_)
                            | AiServiceError::Attachment(_)
                            | AiServiceError::Media(_)
                            | AiServiceError::InvalidInput { .. }
                            | AiServiceError::NotFound { .. }
                            | AiServiceError::Conflict { .. }
                            | AiServiceError::ValidationFailed { .. }),
                        ) => Ok(BulkSeoStepResult::Failed {
                            reason: sanitize_error(&err.to_string()),
                        }),
                        Err(AiServiceError::Provider(msg)) => {
                            Err(laravel::Error::msg(sanitize_error(&msg)))
                        }
                        Err(AiServiceError::Internal(msg)) => {
                            Err(laravel::Error::msg(sanitize_error(&msg)))
                        }
                    }
                })
                .tries(2)
                .await
            {
                Ok(res) => res,
                Err(err) => BulkSeoStepResult::Failed {
                    reason: sanitize_error(&err.to_string()),
                },
            };

            match step_res {
                BulkSeoStepResult::Staged {
                    proposal_id,
                    model,
                    tokens,
                } => {
                    processed_items += 1;
                    succeeded_items += 1;
                    total_tokens = total_tokens.saturating_add(tokens);
                    if !model.trim().is_empty() {
                        last_model = Some(model);
                    }
                    proposal_ids.push(proposal_id);
                }
                BulkSeoStepResult::Failed { .. } => {
                    processed_items += 1;
                    failed_items += 1;
                }
                BulkSeoStepResult::BudgetExhausted => {
                    stopped_budget = true;
                }
            }

            run.set_attribute("processed_items", processed_items.to_string());
            run.set_attribute("succeeded_items", succeeded_items.to_string());
            run.set_attribute("failed_items", failed_items.to_string());
            run.set_attribute("total_tokens", total_tokens.to_string());
            if let Some(ref model) = last_model {
                run.set_attribute(
                    "model",
                    truncate_workflow_attr(model, WORKFLOW_ATTR_MAX_CHARS),
                );
            }

            if stopped_budget {
                break;
            }
        }

        let final_status = if stopped_budget {
            if succeeded_items > 0 {
                "partial"
            } else {
                "budget_exhausted"
            }
        } else if failed_items > 0 && succeeded_items > 0 {
            "partial"
        } else if failed_items > 0 && succeeded_items == 0 {
            "failed"
        } else {
            "completed"
        };
        run.set_attribute("status", final_status);

        let stopped_reason = stopped_budget
            .then(|| "Daily AI token budget exhausted; stopped remaining items.".to_owned());

        let audit_summary = json!({
            "collection": self.collection,
            "site": self.site,
            "total_items": total_items,
            "processed": processed_items,
            "staged": succeeded_items,
            "failed": failed_items,
            "status": final_status,
            "model": last_model,
            "total_tokens": total_tokens,
            "requested_by": self.requested_by_name,
        })
        .to_string();
        let audit_outcome = if succeeded_items > 0 {
            "awaiting_approval"
        } else if failed_items > 0 || stopped_budget {
            "error"
        } else {
            "ok"
        };
        let actor_id_tx = format!("user:{}", self.requested_by_user_id);
        let target_path_tx = format!("content/collections/{}", self.collection);

        let _ = run
            .step("record_audit_summary", async move {
                db::transaction(async move |_tx| {
                    create!(AuditLog {
                        actor_type: "ai_sdk",
                        actor_id: Some(actor_id_tx),
                        transport: Some("laravel_ai".to_owned()),
                        action: "ai.seo.bulk",
                        target_path: Some(target_path_tx),
                        diff_summary: Some(audit_summary),
                        before_hash: None::<String>,
                        after_hash: None::<String>,
                        outcome: audit_outcome,
                        duration_ms: None::<i64>,
                    })
                    .await
                })
                .await
                .map_err(|err| laravel::Error::msg(sanitize_error(&err.to_string())))?;
                Ok::<(), laravel::Error>(())
            })
            .tries(2)
            .await;

        Ok(AiBulkSeoMetaOutcome {
            collection: self.collection,
            site: self.site,
            status: final_status.to_owned(),
            total_items,
            processed_items,
            succeeded_items,
            failed_items,
            total_tokens,
            model: last_model,
            proposal_ids,
            stopped_reason,
        })
    }
}
