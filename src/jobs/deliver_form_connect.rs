//! Queued Form Connect delivery jobs (`DeliverFormEmailJob`, `DeliverFormSlackJob`,
//! `DeliverFormWebhookJob`) (`T11.4`, `R11.1 §1 & §5.3`).
//!
//! Queue payloads store only IDs (never SMTP passwords, Slack webhook URLs, or raw file bytes).
//! Attachments are loaded from private storage at execution time, and `ephemeral_email_only`
//! uploads are cleaned up immediately once all email jobs for a submission settle.
//! Permanent failures call `attempt.fail(...)` and return `Ok(())` so workers do not burn
//! retries on 4xx/5xx SMTP rejections, SSRF blocks, or missing secrets.

use laravel::container::Inject;
use laravel::context;
use laravel::queue::Attempt;

use crate::services::form_connect::{
    CTX_FORM_DELIVERY_ID, CTX_FORM_PASSTHROUGH_SUB_ID, CTX_FORM_SUBMISSION_DB_ID,
    FormConnectConfig, FormConnectError, FormConnectService, FormConnectSnapshot,
};
use crate::services::form_uploads::FormUploadService;
use crate::state::AppState;

/// Queued job delivering a single Form Connect email notification or visitor auto-responder.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct DeliverFormEmailJob {
    pub delivery_id: String,
    pub form_handle: String,
    pub rule_id: String,
    pub submission_db_id: Option<i64>,
    pub passthrough: Option<FormConnectSnapshot>,
}

#[laravel::queue::job(
    queue = "mail",
    tries = 3,
    backoff = [10.seconds(), 60.seconds()],
    timeout = 60.seconds()
)]
impl DeliverFormEmailJob {
    async fn handle(
        self,
        state: Inject<AppState>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        context::add(CTX_FORM_DELIVERY_ID, self.delivery_id.clone());
        if let Some(sub_id) = self.submission_db_id {
            context::add(CTX_FORM_SUBMISSION_DB_ID, sub_id);
        }
        if let Some(ref pt) = self.passthrough {
            context::add(CTX_FORM_PASSTHROUGH_SUB_ID, pt.submission_id.clone());
        }

        let attempt_num = i32::try_from(attempt.number()).unwrap_or(1);
        let is_final_try = attempt.number() >= 3;

        let graph = state.content_store.load();
        let Some(form) = graph.form(&self.form_handle).cloned() else {
            record_outcome_logged(
                &self.delivery_id,
                "failed",
                attempt_num,
                None,
                None,
                Some(format!("form '{}' not found", self.form_handle)),
                true,
            )
            .await;
            cleanup_ephemeral_after_email(&state, self.submission_db_id, self.passthrough.as_ref())
                .await;
            return Ok(());
        };

        let Some(rule) = form.connect.emails.iter().find(|r| r.id == self.rule_id).cloned() else {
            record_outcome_logged(
                &self.delivery_id,
                "failed",
                attempt_num,
                None,
                None,
                Some(format!("email rule '{}' not found", self.rule_id)),
                true,
            )
            .await;
            cleanup_ephemeral_after_email(&state, self.submission_db_id, self.passthrough.as_ref())
                .await;
            return Ok(());
        };

        let (snapshot, files) = match FormConnectService::load_job_context(
            self.submission_db_id,
            self.passthrough.clone(),
        )
        .await
        {
            Ok(ctx) => ctx,
            Err(err) => {
                let msg = err.to_string();
                record_outcome_logged(
                    &self.delivery_id,
                    "failed",
                    attempt_num,
                    None,
                    None,
                    Some(msg.clone()),
                    true,
                )
                .await;
                cleanup_ephemeral_after_email(
                    &state,
                    self.submission_db_id,
                    self.passthrough.as_ref(),
                )
                .await;
                attempt.fail(std::io::Error::other(msg));
                return Ok(());
            }
        };

        match FormConnectService::execute_email_rule(&state, &graph, &form, &rule, &snapshot, &files)
            .await
        {
            Ok(outcome) => {
                record_outcome_logged(
                    &self.delivery_id,
                    "delivered",
                    attempt_num,
                    outcome.http_status,
                    outcome.provider_message_id,
                    None,
                    true,
                )
                .await;
                cleanup_ephemeral_after_email(&state, self.submission_db_id, Some(&snapshot)).await;
                Ok(())
            }
            Err(err) => {
                let permanent = is_permanent_connect_error(&err) || is_final_try;
                let status = if permanent { "failed" } else { "pending" };
                let msg = err.to_string();
                record_outcome_logged(
                    &self.delivery_id,
                    status,
                    attempt_num,
                    extract_http_status(&err),
                    None,
                    Some(msg.clone()),
                    permanent,
                )
                .await;
                if permanent {
                    cleanup_ephemeral_after_email(&state, self.submission_db_id, Some(&snapshot))
                        .await;
                    attempt.fail(std::io::Error::other(msg));
                    Ok(())
                } else {
                    Err(laravel::Error::new(503, std::io::Error::other(msg)))
                }
            }
        }
    }
}

/// Queued job delivering a single Form Connect Slack Block Kit notification.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct DeliverFormSlackJob {
    pub delivery_id: String,
    pub form_handle: String,
    pub rule_id: String,
    pub submission_db_id: Option<i64>,
    pub passthrough: Option<FormConnectSnapshot>,
}

#[laravel::queue::job(
    queue = "webhooks",
    tries = 3,
    backoff = [10.seconds(), 60.seconds()],
    timeout = 30.seconds()
)]
impl DeliverFormSlackJob {
    async fn handle(
        self,
        state: Inject<AppState>,
        connect_cfg: Inject<FormConnectConfig>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        context::add(CTX_FORM_DELIVERY_ID, self.delivery_id.clone());

        let attempt_num = i32::try_from(attempt.number()).unwrap_or(1);
        let is_final_try = attempt.number() >= 3;

        let graph = state.content_store.load();
        let Some(form) = graph.form(&self.form_handle).cloned() else {
            record_outcome_logged(
                &self.delivery_id,
                "failed",
                attempt_num,
                None,
                None,
                Some(format!("form '{}' not found", self.form_handle)),
                true,
            )
            .await;
            return Ok(());
        };

        let Some(rule) = form.connect.slack.iter().find(|r| r.id == self.rule_id).cloned() else {
            record_outcome_logged(
                &self.delivery_id,
                "failed",
                attempt_num,
                None,
                None,
                Some(format!("slack rule '{}' not found", self.rule_id)),
                true,
            )
            .await;
            return Ok(());
        };

        let (snapshot, _files) = match FormConnectService::load_job_context(
            self.submission_db_id,
            self.passthrough.clone(),
        )
        .await
        {
            Ok(ctx) => ctx,
            Err(err) => {
                let msg = err.to_string();
                record_outcome_logged(
                    &self.delivery_id,
                    "failed",
                    attempt_num,
                    None,
                    None,
                    Some(msg.clone()),
                    true,
                )
                .await;
                attempt.fail(std::io::Error::other(msg));
                return Ok(());
            }
        };

        match FormConnectService::execute_slack_rule(&connect_cfg, &graph, &form, &rule, &snapshot)
            .await
        {
            Ok(outcome) => {
                record_outcome_logged(
                    &self.delivery_id,
                    "delivered",
                    attempt_num,
                    outcome.http_status,
                    outcome.provider_message_id,
                    None,
                    true,
                )
                .await;
                Ok(())
            }
            Err(err) => {
                let permanent = is_permanent_connect_error(&err) || is_final_try;
                let status = if permanent { "failed" } else { "pending" };
                let msg = err.to_string();
                record_outcome_logged(
                    &self.delivery_id,
                    status,
                    attempt_num,
                    extract_http_status(&err),
                    None,
                    Some(msg.clone()),
                    permanent,
                )
                .await;
                if permanent {
                    attempt.fail(std::io::Error::other(msg));
                    Ok(())
                } else {
                    Err(laravel::Error::new(503, std::io::Error::other(msg)))
                }
            }
        }
    }
}

/// Queued job delivering a single form-scoped outgoing HMAC-SHA256 webhook.
#[derive(Debug, Clone, laravel::queue::Queueable)]
pub struct DeliverFormWebhookJob {
    pub delivery_id: String,
    pub form_handle: String,
    pub rule_id: String,
    pub submission_db_id: Option<i64>,
    pub passthrough: Option<FormConnectSnapshot>,
}

#[laravel::queue::job(
    queue = "webhooks",
    tries = 3,
    backoff = [10.seconds(), 60.seconds()],
    timeout = 45.seconds()
)]
impl DeliverFormWebhookJob {
    async fn handle(
        self,
        state: Inject<AppState>,
        connect_cfg: Inject<FormConnectConfig>,
        attempt: &Attempt,
    ) -> laravel::Result<()> {
        context::add(CTX_FORM_DELIVERY_ID, self.delivery_id.clone());

        let attempt_num = i32::try_from(attempt.number()).unwrap_or(1);
        let is_final_try = attempt.number() >= 3;

        let graph = state.content_store.load();
        let Some(form) = graph.form(&self.form_handle).cloned() else {
            record_outcome_logged(
                &self.delivery_id,
                "failed",
                attempt_num,
                None,
                None,
                Some(format!("form '{}' not found", self.form_handle)),
                true,
            )
            .await;
            return Ok(());
        };

        let Some(rule) = form
            .connect
            .webhooks
            .iter()
            .find(|r| r.id == self.rule_id)
            .cloned()
        else {
            record_outcome_logged(
                &self.delivery_id,
                "failed",
                attempt_num,
                None,
                None,
                Some(format!("webhook rule '{}' not found", self.rule_id)),
                true,
            )
            .await;
            return Ok(());
        };

        let (snapshot, files) = match FormConnectService::load_job_context(
            self.submission_db_id,
            self.passthrough.clone(),
        )
        .await
        {
            Ok(ctx) => ctx,
            Err(err) => {
                let msg = err.to_string();
                record_outcome_logged(
                    &self.delivery_id,
                    "failed",
                    attempt_num,
                    None,
                    None,
                    Some(msg.clone()),
                    true,
                )
                .await;
                attempt.fail(std::io::Error::other(msg));
                return Ok(());
            }
        };

        match FormConnectService::execute_webhook_rule(
            &connect_cfg,
            &form,
            &rule,
            &snapshot,
            &files,
            &self.delivery_id,
        )
        .await
        {
            Ok(outcome) => {
                record_outcome_logged(
                    &self.delivery_id,
                    "delivered",
                    attempt_num,
                    outcome.http_status,
                    outcome.provider_message_id,
                    None,
                    true,
                )
                .await;
                Ok(())
            }
            Err(err) => {
                let permanent = is_permanent_connect_error(&err) || is_final_try;
                let status = if permanent { "failed" } else { "pending" };
                let msg = err.to_string();
                record_outcome_logged(
                    &self.delivery_id,
                    status,
                    attempt_num,
                    extract_http_status(&err),
                    None,
                    Some(msg.clone()),
                    permanent,
                )
                .await;
                if permanent {
                    attempt.fail(std::io::Error::other(msg));
                    Ok(())
                } else {
                    Err(laravel::Error::new(503, std::io::Error::other(msg)))
                }
            }
        }
    }
}

fn is_permanent_connect_error(err: &FormConnectError) -> bool {
    match err {
        FormConnectError::HeaderInjection { .. }
        | FormConnectError::NoRecipients { .. }
        | FormConnectError::NotFound(_)
        | FormConnectError::MissingSecretEnv(_)
        | FormConnectError::Template(_)
        | FormConnectError::TargetRejected(_)
        | FormConnectError::Conflict(_) => true,
        FormConnectError::Delivery { permanent, .. } => *permanent,
        FormConnectError::Database(_) => false,
    }
}

fn extract_http_status(err: &FormConnectError) -> Option<i32> {
    match err {
        FormConnectError::Delivery { http_status, .. } => http_status.map(i32::from),
        _ => None,
    }
}

async fn record_outcome_logged(
    delivery_id: &str,
    status: &str,
    attempts: i32,
    http_status: Option<i32>,
    provider_message_id: Option<String>,
    error_message: Option<String>,
    settled: bool,
) {
    if let Err(err) = FormConnectService::record_delivery_outcome(
        delivery_id,
        status,
        attempts,
        http_status,
        provider_message_id,
        error_message,
        settled,
    )
    .await
    {
        tracing::warn!(
            delivery_id = %delivery_id,
            status = %status,
            error = %err,
            "failed persisting form_deliveries outcome"
        );
    }
}

async fn cleanup_ephemeral_after_email(
    state: &AppState,
    submission_db_id: Option<i64>,
    snapshot: Option<&FormConnectSnapshot>,
) {
    let uploads = FormUploadService::new(state.root_dir.as_ref());
    let file_ids: &[String] = snapshot.map_or(&[], |s| s.file_ids.as_slice());
    let pt_sub_id = if submission_db_id.is_none() {
        snapshot.map(|s| s.submission_id.as_str())
    } else {
        None
    };
    if let Err(err) = uploads
        .cleanup_ephemeral_if_settled_with_batch(submission_db_id, pt_sub_id, file_ids)
        .await
    {
        tracing::warn!(error = %err, "failed cleaning up ephemeral form email uploads");
    }
}
