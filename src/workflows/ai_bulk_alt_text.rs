//! Durable batch raster alt-text workflow (`T10.3`, `R10.1 §4`).
//!
//! [`AiBulkAltTextWorkflow`] generates accessible alt text & optional captions for up to
//! [`MAX_BULK_ALT_TEXT_BATCH`] raster images via per-item memoized `laravel::workflow` steps
//! (`alt_item_{idx}`) on the `ai` queue:
//! - Each item runs in an isolated, retry-bounded step (`.tries(2)` for transient provider
//!   errors; permanent per-item errors such as missing assets or unsupported MIME types return
//!   [`BulkAltStepResult::Failed`] without aborting the batch).
//! - Daily workspace token budget exhaustion returns [`BulkAltStepResult::BudgetExhausted`]
//!   without retrying and stops remaining items cleanly (`"budget_exhausted"` or `"partial"`).
//! - Generated results are staged transactionally into `ai_proposals` (`kind = "alt_text"`) via
//!   [`crate::http::handlers::cp::ai_proposals::stage_ai_proposal`] without mutating `.meta/*.yaml`
//!   files on disk, broadcasting `McpActionLogged` so `/cp/ai-inbox` updates live.

use chrono::Utc;
use laravel::config::ai::Ai;
use laravel::container::Inject;
use laravel::db;
use laravel::model::create;
use laravel::queue::Queueable;
use laravel::workflow::{Run, fatal, workflow};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ai::media::generate_asset_alt_text_in_locale;
use crate::ai::{AiServiceError, ensure_daily_budget_available};
use crate::compat::ai::{ensure_ai_alt_text_enabled, resolve_live_ai_config};
use crate::events::McpActionLogged;
use crate::http::handlers::cp::ai_proposals::stage_ai_proposal;
use crate::models::AuditLog;
use crate::services::ai_audit::sanitize_error;
use crate::state::AppState;
use crate::workflows::{WORKFLOW_ATTR_MAX_CHARS, truncate_workflow_attr};

/// Registered durable workflow name for [`AiBulkAltTextWorkflow`].
pub const AI_BULK_ALT_TEXT_WORKFLOW_NAME: &str = "stoke.ai_bulk_alt_text";

/// Maximum raster assets accepted per durable bulk alt-text batch.
pub const MAX_BULK_ALT_TEXT_BATCH: usize = 50;

/// Journaled per-item result for [`AiBulkAltTextWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BulkAltStepResult {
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

/// Deterministic completion outcome returned by [`AiBulkAltTextWorkflow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiBulkAltTextOutcome {
    /// Target asset folder label (or `"assets"` for root/selected batches).
    pub folder: String,
    /// Terminal batch status (`"completed"`, `"partial"`, `"budget_exhausted"`, or `"failed"`).
    pub status: String,
    /// Total number of target raster paths in the batch.
    pub total_items: usize,
    /// Number of items processed before completion or budget stop.
    pub processed_items: usize,
    /// Number of proposals successfully staged into `ai_proposals`.
    pub succeeded_items: usize,
    /// Number of items that failed cleanly without aborting the batch.
    pub failed_items: usize,
    /// Cumulative tokens consumed across all successful items.
    pub total_tokens: u64,
    /// Last model identifier reported by the AI provider.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Created `ai_proposals.id` primary keys for staged alt-text proposals.
    pub proposal_ids: Vec<i64>,
    /// Optional human-readable stop reason when stopped early (e.g. daily budget exhausted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<String>,
}

/// Durable batch workflow generating accessible alt-text proposals for raster media assets.
#[derive(Debug, Clone, Queueable)]
pub struct AiBulkAltTextWorkflow {
    /// Normalized disk-relative raster asset paths (capped at [`MAX_BULK_ALT_TEXT_BATCH`]).
    pub paths: Vec<String>,
    /// Target folder label (e.g. `"heroes"` or `"assets"`).
    pub folder: String,
    /// Optional BCP-47 / ISO-639 locale hint.
    pub language: Option<String>,
    /// Authenticated CP `users.id` who queued the batch.
    pub requested_by_user_id: i64,
    /// Display name of the requesting CP user for inbox/audit attribution.
    pub requested_by_name: String,
}

#[workflow(name = "stoke.ai_bulk_alt_text", queue = "ai")]
impl AiBulkAltTextWorkflow {
    async fn handle(
        self,
        run: &Run,
        state: Inject<AppState>,
    ) -> laravel::Result<AiBulkAltTextOutcome> {
        let folder_label = {
            let trimmed = self.folder.trim();
            if trimmed.is_empty() {
                "assets".to_owned()
            } else {
                trimmed.to_owned()
            }
        };
        let total_items = self.paths.len().min(MAX_BULK_ALT_TEXT_BATCH);

        run.set_attribute("owner_user_id", self.requested_by_user_id.to_string());
        run.set_attribute(
            "folder",
            truncate_workflow_attr(&folder_label, WORKFLOW_ATTR_MAX_CHARS),
        );
        run.set_attribute("total_items", total_items.to_string());
        run.set_attribute("processed_items", "0");
        run.set_attribute("succeeded_items", "0");
        run.set_attribute("failed_items", "0");
        run.set_attribute("total_tokens", "0");
        run.set_attribute("status", "running");

        // Fail fast (into retryable `Failed` workflow status) when AI alt text is globally
        // disabled or unconfigured at start time so an admin can enable AI and requeue cleanly.
        if let Err(err) = run
            .step("check_ai_ready", async {
                let live_cfg = state.content_store.config();
                let app_cfg = laravel::config();
                let effective_ai =
                    resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg).map_err(|e| {
                        fatal(laravel::Error::msg(sanitize_error(&e.to_string())))
                    })?;
                ensure_ai_alt_text_enabled(&live_cfg, &effective_ai)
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

        for (idx, path) in self.paths.iter().take(total_items).enumerate() {
            let step_name = format!("alt_item_{idx}");
            let step_res = match run
                .step(step_name, async {
                    let live_cfg = state.content_store.config();
                    let app_cfg = laravel::config();
                    let effective_ai =
                        match resolve_live_ai_config(app_cfg.section::<Ai>(), &live_cfg) {
                            Ok(ai) => ai,
                            Err(err) => {
                                return Ok(BulkAltStepResult::Failed {
                                    reason: sanitize_error(&err.to_string()),
                                });
                            }
                        };
                    if let Err(err) = ensure_ai_alt_text_enabled(&live_cfg, &effective_ai) {
                        return Ok(BulkAltStepResult::Failed {
                            reason: sanitize_error(&err.to_string()),
                        });
                    }
                    match ensure_daily_budget_available(&live_cfg.ai).await {
                        Ok(()) => {}
                        Err(AiServiceError::BudgetExhausted) => {
                            return Ok(BulkAltStepResult::BudgetExhausted);
                        }
                        Err(err) => {
                            return Ok(BulkAltStepResult::Failed {
                                reason: sanitize_error(&err.to_string()),
                            });
                        }
                    }

                    match generate_asset_alt_text_in_locale(
                        &state,
                        path,
                        false,
                        self.language.as_deref(),
                        &effective_ai,
                    )
                    .await
                    {
                        Ok(generated) => {
                            let tokens = generated.usage.total_tokens();
                            let payload_val = json!({
                                "alt": generated.alt,
                                "caption": generated.caption,
                                "provider": generated.provider,
                                "model": generated.model,
                                "totalTokens": tokens,
                                "language": self.language,
                            });
                            let payload_str = serde_json::to_string(&payload_val)
                                .unwrap_or_else(|_| "{}".to_owned());
                            let created = stage_ai_proposal(
                                "alt_text",
                                generated.path.clone(),
                                None,
                                None,
                                payload_str,
                                Some(self.requested_by_user_id),
                            )
                            .await
                            .map_err(|err| laravel::Error::msg(sanitize_error(&err.to_string())))?;

                            let _ = laravel::event::dispatch(McpActionLogged {
                                actor_type: "ai_sdk".to_owned(),
                                actor_id: Some(self.requested_by_name.clone()),
                                transport: Some("laravel_ai".to_owned()),
                                action: "ai.alt_text.staged".to_owned(),
                                target_path: Some(generated.path),
                                outcome: "awaiting_approval".to_owned(),
                                duration_ms: None,
                                created_at: Utc::now().to_rfc3339(),
                            })
                            .await;

                            Ok(BulkAltStepResult::Staged {
                                proposal_id: created.id,
                                model: generated.model,
                                tokens,
                            })
                        }
                        Err(AiServiceError::BudgetExhausted) => {
                            Ok(BulkAltStepResult::BudgetExhausted)
                        }
                        Err(
                            err @ (AiServiceError::Unavailable(_)
                            | AiServiceError::Attachment(_)
                            | AiServiceError::Media(_)
                            | AiServiceError::InvalidInput { .. }
                            | AiServiceError::NotFound { .. }
                            | AiServiceError::Conflict { .. }
                            | AiServiceError::ValidationFailed { .. }),
                        ) => Ok(BulkAltStepResult::Failed {
                            reason: sanitize_error(&err.to_string()),
                        }),
                        // Allow bounded retry (`.tries(2)`) for transient provider/internal failures.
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
                Err(err) => BulkAltStepResult::Failed {
                    reason: sanitize_error(&err.to_string()),
                },
            };

            match step_res {
                BulkAltStepResult::Staged {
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
                BulkAltStepResult::Failed { .. } => {
                    processed_items += 1;
                    failed_items += 1;
                }
                BulkAltStepResult::BudgetExhausted => {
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
            "folder": folder_label,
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
        let target_folder_tx = folder_label.clone();

        let _ = run
            .step("record_audit_summary", async move {
                db::transaction(async move |_tx| {
                    create!(AuditLog {
                        actor_type: "ai_sdk",
                        actor_id: Some(actor_id_tx),
                        transport: Some("laravel_ai".to_owned()),
                        action: "ai.alt_text.bulk",
                        target_path: Some(target_folder_tx),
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

        Ok(AiBulkAltTextOutcome {
            folder: folder_label,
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
