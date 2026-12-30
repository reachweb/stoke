//! Form Connect delivery engine: conditional email notifications & auto-responders
//! (`laravel::mail` + `lettre` SMTP), Slack Block Kit notifications (`laravel::slack`),
//! form-scoped HMAC webhooks, delivery receipt tracking, retry, and spam-rescue dispatch
//! (`T11.4`, `R11.1 §1 & §4`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use laravel::db;
use laravel::mail::{self, Attachment, Message as MailMessage};
use laravel::model::{create, update};
use laravel::queue::Refused;
use laravel::slack::{Message as SlackMessage, Section as SlackSection};
use minijinja::Value as MiniJinjaValue;
use reqwest::redirect::Policy;
use serde::{Deserialize, Serialize};
use serde_json::{Value as JsonValue, json};
use stoke_core::augment::render_markdown;
use stoke_core::models::{
    EmailBodyMode, FormConfig, FormEmailRule, FormSlackRule, FormWebhookRule,
};
use stoke_core::schema::{Blueprint, ConditionContext, FieldValue, ResolvedField};
use stoke_core::store::ContentGraph;
use stoke_templates::{RenderScope, validate_template_name};
use thiserror::Error;
use ulid::Ulid;
use url::Host;

use crate::jobs::deliver_form_connect::{
    DeliverFormEmailJob, DeliverFormSlackJob, DeliverFormWebhookJob,
};
use crate::models::{FormDelivery, FormSubmission, FormSubmissionFile};
use crate::services::form_submissions::{FormSubmissionService, field_value_to_plain_text};
use crate::services::form_uploads::FormUploadService;
use crate::services::webhooks::{
    HEADER_WEBHOOK_DELIVERY, HEADER_WEBHOOK_EVENT, HEADER_WEBHOOK_SIGNATURE,
    HEADER_WEBHOOK_TIMESTAMP, ValidatedWebhookTarget, redact_webhook_url, sign_webhook_payload,
    validate_webhook_url_and_resolve_with_timeout,
};
use crate::state::AppState;

/// Hard per-email attachment ceiling enforced by Stoke Connect (20 MiB, strictly below
/// `laravel::mail`'s 25 MiB limit).
pub const HARD_MAX_CONNECT_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;

/// Maximum sanitized error length stored in `form_deliveries.error_message`.
const MAX_CONNECT_ERROR_CHARS: usize = 512;

/// Default Slack Web API base URL for `channel` mode (`chat.postMessage`).
pub const DEFAULT_SLACK_API_BASE_URL: &str = "https://slack.com";

/// Runtime configuration and test overrides for [`FormConnectService`].
#[derive(Debug, Clone)]
pub struct FormConnectConfig {
    /// Permit loopback targets (`127.0.0.1` / `::1`) for integration tests ONLY.
    pub allow_loopback_for_tests: bool,
    /// Override Slack Web API base URL (defaults to `https://slack.com`).
    pub slack_api_base_url: String,
    /// Optional in-memory env overrides used in tests without mutating global process env.
    env_overrides: Arc<Mutex<HashMap<String, String>>>,
}

impl Default for FormConnectConfig {
    fn default() -> Self {
        Self {
            allow_loopback_for_tests: false,
            slack_api_base_url: DEFAULT_SLACK_API_BASE_URL.to_owned(),
            env_overrides: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

impl FormConnectConfig {
    /// Enables or disables loopback targets for integration tests.
    #[must_use]
    pub const fn with_allow_loopback_for_tests(mut self, allow: bool) -> Self {
        self.allow_loopback_for_tests = allow;
        self
    }

    /// Overrides the Slack API base URL (for mocked Slack `chat.postMessage` tests).
    #[must_use]
    pub fn with_slack_api_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.slack_api_base_url = base_url.into();
        self
    }

    /// Inserts an in-memory env override for test isolation.
    pub fn set_env_override(&self, key: impl Into<String>, value: impl Into<String>) {
        self.env_overrides
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.into(), value.into());
    }

    /// Looks up a configured secret env var (checking test overrides first, then process env).
    #[must_use]
    pub fn get_env(&self, key: &str) -> Option<String> {
        if let Some(val) = self
            .env_overrides
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
        {
            return (!val.trim().is_empty()).then(|| val.clone());
        }
        std::env::var(key)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }
}

/// Errors returned by Form Connect evaluation or delivery.
#[derive(Debug, Error)]
pub enum FormConnectError {
    /// A header value (subject, recipient, reply-to) contained CR/LF/NUL/control bytes or invalid syntax.
    #[error("unsafe email header value in '{field}': {reason}")]
    HeaderInjection { field: String, reason: String },

    /// Email rule resolved to zero valid recipients.
    #[error("email rule '{rule_id}' resolved to zero valid recipients")]
    NoRecipients { rule_id: String },

    /// Referenced form or Connect rule no longer exists.
    #[error("connect target not found: {0}")]
    NotFound(String),

    /// Required `.env` secret was not configured.
    #[error("missing required environment variable '{0}'")]
    MissingSecretEnv(String),

    /// Template validation or rendering error.
    #[error("email template error: {0}")]
    Template(String),

    /// SSRF or webhook target validation failed.
    #[error("connect HTTP target rejected: {0}")]
    TargetRejected(String),

    /// Upstream delivery error (retryable unless `permanent == true`).
    #[error("connect delivery error: {message}")]
    Delivery {
        message: String,
        http_status: Option<u16>,
        permanent: bool,
    },

    /// Operational database failure.
    #[error("connect database error: {0}")]
    Database(String),
}

/// Immutable snapshot of submission data passed into queued Connect jobs when `store: false`
/// (pass-through mode) or when executing a CP Connect rule test-send.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormConnectSnapshot {
    pub submission_id: String,
    pub form_handle: String,
    pub site: String,
    pub entry_id: Option<String>,
    pub origin_uri: Option<String>,
    pub submitted_at: String,
    pub data: IndexMap<String, FieldValue>,
    pub file_ids: Vec<String>,
}

/// Summary of a queued Connect dispatch batch.
#[derive(Debug, Clone, Default)]
pub struct ConnectDispatchReport {
    pub delivery_ids: Vec<String>,
    pub emails_queued: usize,
    pub skipped_rules: usize,
    /// `true` when produced by a spam rescue that transitioned the row out of `"spam"`.
    pub rescued_from_spam: bool,
}

/// Summary returned by a single immediate delivery execution (email, Slack, or webhook).
#[derive(Debug, Clone)]
pub struct ConnectExecutionOutcome {
    pub http_status: Option<i32>,
    pub provider_message_id: Option<String>,
}

// =============================================================================
// Header Injection Defense & Token Interpolation
// =============================================================================

/// Rejects any string containing `\r`, `\n`, `\0`, or ASCII control characters.
pub fn reject_header_control_chars(field: &str, value: &str) -> Result<(), FormConnectError> {
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == b'\0' || b < 0x20 || b == 0x7f)
    {
        return Err(FormConnectError::HeaderInjection {
            field: field.to_owned(),
            reason: "header values must not contain CR, LF, NUL, or control characters".to_owned(),
        });
    }
    Ok(())
}

/// Strict single-address email check preventing multi-recipient smuggling (`a@b.com, evil@c.com`),
/// angle-bracket display-name spoofing, or whitespace/CRLF injection.
pub fn is_valid_single_email_address(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 254
        || trimmed.contains(',')
        || trimmed.contains(';')
        || trimmed.contains('<')
        || trimmed.contains('>')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !(local.is_empty()
        || local.len() > 64
        || domain.is_empty()
        || domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains(".."))
}

/// Resolves a single `{token}` placeholder against form metadata and submission data.
fn lookup_token_value(
    token: &str,
    form: &FormConfig,
    snapshot: &FormConnectSnapshot,
) -> Option<String> {
    match token {
        "form.handle" => Some(form.handle.clone()),
        "form.title" => Some(form.title.clone()),
        "submission.id" | "submission_id" => Some(snapshot.submission_id.clone()),
        "site" => Some(snapshot.site.clone()),
        "entry_id" => Some(snapshot.entry_id.clone().unwrap_or_default()),
        "origin_uri" => Some(snapshot.origin_uri.clone().unwrap_or_default()),
        "submitted_at" => Some(snapshot.submitted_at.clone()),
        other => snapshot.data.get(other).map(field_value_to_plain_text),
    }
}

/// Interpolates `{field}` placeholders in body/Slack text (preserving newlines inside body text).
#[must_use]
pub fn interpolate_body_tokens(
    template: &str,
    form: &FormConfig,
    snapshot: &FormConnectSnapshot,
) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            out.push('{');
            out.push_str(after_open);
            return out;
        };
        let key = &after_open[..close];
        if !key.is_empty()
            && key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.'))
        {
            if let Some(val) = lookup_token_value(key, form, snapshot) {
                out.push_str(&val);
            }
        } else {
            out.push('{');
            out.push_str(key);
            out.push('}');
        }
        rest = &after_open[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Interpolates `{field}` placeholders for an email header (`subject`), strictly rejecting any
/// CR, LF, NUL, or ASCII control bytes in either the template or any substituted visitor value.
pub fn interpolate_header_tokens(
    field_name: &str,
    template: &str,
    form: &FormConfig,
    snapshot: &FormConnectSnapshot,
) -> Result<String, FormConnectError> {
    reject_header_control_chars(field_name, template)?;
    let rendered = interpolate_body_tokens(template, form, snapshot);
    reject_header_control_chars(field_name, &rendered)?;
    Ok(rendered)
}

/// Resolves a list of recipient specs (`"editorial@example.com"` or `"{email}"`) into validated
/// email addresses while blocking header injection and multi-recipient smuggling via `{field}`.
pub fn resolve_recipient_list(
    field_name: &str,
    specs: &[String],
    form: &FormConfig,
    snapshot: &FormConnectSnapshot,
) -> Result<Vec<String>, FormConnectError> {
    let mut resolved = Vec::new();
    for spec in specs {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            continue;
        }
        reject_header_control_chars(field_name, trimmed)?;
        let candidate = if trimmed.contains('{') {
            // Substituted visitor tokens MUST resolve to a single valid address — never split on
            // commas/semicolons so a visitor cannot inject extra recipients via `{email}`.
            let substituted = interpolate_header_tokens(field_name, trimmed, form, snapshot)?;
            substituted.trim().to_owned()
        } else {
            trimmed.to_owned()
        };

        if candidate.is_empty() {
            continue;
        }
        if !is_valid_single_email_address(&candidate) {
            return Err(FormConnectError::HeaderInjection {
                field: field_name.to_owned(),
                reason: format!("invalid or unsafe email address '{candidate}'"),
            });
        }
        if !resolved
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&candidate))
        {
            resolved.push(candidate);
        }
    }
    Ok(resolved)
}

// =============================================================================
// Email Body Rendering (Summary / Markdown / MiniJinja Template)
// =============================================================================

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn ordered_field_rows(
    blueprint: Option<&Blueprint>,
    graph: &ContentGraph,
    data: &IndexMap<String, FieldValue>,
) -> Vec<(String, String, String)> {
    let mut rows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(bp) = blueprint
        && let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks)
    {
        for ResolvedField { field, .. } in resolved {
            seen.insert(field.handle.clone());
            if let Some(val) = data.get(&field.handle) {
                let label = if field.display.trim().is_empty() {
                    field.handle.clone()
                } else {
                    field.display.clone()
                };
                rows.push((field.handle.clone(), label, field_value_to_plain_text(val)));
            }
        }
    }
    for (handle, val) in data {
        if !seen.contains(handle) {
            rows.push((
                handle.clone(),
                handle.clone(),
                field_value_to_plain_text(val),
            ));
        }
    }
    rows
}

fn render_summary_bodies(
    form: &FormConfig,
    blueprint: Option<&Blueprint>,
    graph: &ContentGraph,
    snapshot: &FormConnectSnapshot,
) -> (String, String) {
    let rows = ordered_field_rows(blueprint, graph, &snapshot.data);

    let mut text = format!(
        "New submission for {}\nSubmission ID: {}\nSite: {}\n",
        form.title, snapshot.submission_id, snapshot.site
    );
    if let Some(entry_id) = snapshot.entry_id.as_deref().filter(|s| !s.is_empty()) {
        text.push_str(&format!("Entry: {entry_id}\n"));
    }
    text.push('\n');
    for (_, label, value) in &rows {
        text.push_str(&format!("{label}: {value}\n"));
    }

    let mut html_rows = String::new();
    for (_, label, value) in &rows {
        let escaped_label = escape_html(label);
        let escaped_val = escape_html(value).replace('\n', "<br>");
        html_rows.push_str(&format!(
            "<tr><th style=\"text-align:left;padding:8px 12px;border-bottom:1px solid #e4e4e8;color:#56565f;font-size:13px;vertical-align:top;width:180px;\">{escaped_label}</th><td style=\"padding:8px 12px;border-bottom:1px solid #e4e4e8;color:#1b1b1f;font-size:14px;\">{escaped_val}</td></tr>"
        ));
    }

    let title_esc = escape_html(&form.title);
    let id_esc = escape_html(&snapshot.submission_id);
    let html = format!(
        "<!doctype html><html><body style=\"margin:0;padding:24px;background:#fafafb;font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Inter,sans-serif;color:#1b1b1f;\"><div style=\"max-width:600px;margin:0 auto;background:#ffffff;border:1px solid #e4e4e8;border-radius:12px;padding:24px;\"><h2 style=\"margin:0 0 8px;font-size:18px;font-weight:600;\">{title_esc}</h2><p style=\"margin:0 0 16px;font-size:12px;color:#6b6b75;\">Submission {id_esc}</p><table style=\"width:100%;border-collapse:collapse;\">{html_rows}</table></div></body></html>"
    );

    (html, text)
}

/// Renders `(html_body, plain_text_body)` for an email Connect rule.
pub fn render_form_email_bodies(
    state: &AppState,
    graph: &Arc<ContentGraph>,
    form: &FormConfig,
    rule: &FormEmailRule,
    snapshot: &FormConnectSnapshot,
) -> Result<(String, String), FormConnectError> {
    let blueprint = graph.blueprint_for_form(form).map(|b| &**b);

    match rule.body_mode {
        EmailBodyMode::Summary => Ok(render_summary_bodies(form, blueprint, graph, snapshot)),
        EmailBodyMode::Markdown => {
            let raw_md = rule.markdown_body.as_deref().unwrap_or("");
            let interpolated = interpolate_body_tokens(raw_md, form, snapshot);
            let html = render_markdown(&interpolated).html;
            Ok((html, interpolated))
        }
        EmailBodyMode::Template => {
            let template_name = rule
                .template
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    FormConnectError::Template(format!(
                        "email rule '{}' uses body_mode 'template' without a template path",
                        rule.id
                    ))
                })?;

            validate_template_name(template_name)
                .map_err(|err| FormConnectError::Template(err.to_string()))?;

            let rows = ordered_field_rows(blueprint, graph, &snapshot.data);
            let fields_list: Vec<JsonValue> = rows
                .iter()
                .map(|(handle, label, value)| {
                    json!({
                        "handle": handle,
                        "label": label,
                        "value": value,
                    })
                })
                .collect();

            let ctx = json!({
                "form": {
                    "handle": form.handle,
                    "title": form.title,
                    "description": form.description,
                },
                "submission": {
                    "id": snapshot.submission_id,
                    "site": snapshot.site,
                    "entry_id": snapshot.entry_id,
                    "origin_uri": snapshot.origin_uri,
                    "submitted_at": snapshot.submitted_at,
                },
                "data": snapshot.data,
                "fields": fields_list,
            });

            let scope = RenderScope::new(
                Arc::clone(graph),
                snapshot.site.clone(),
                snapshot
                    .origin_uri
                    .clone()
                    .unwrap_or_else(|| format!("/f/{}", form.handle)),
            );

            let rendered_html = state
                .templates
                .render_with_graph(template_name, MiniJinjaValue::from_serialize(&ctx), scope)
                .map_err(|err| FormConnectError::Template(err.to_string()))?;

            let (_, fallback_text) = render_summary_bodies(form, blueprint, graph, snapshot);
            Ok((rendered_html, fallback_text))
        }
    }
}

// =============================================================================
// Slack Block Kit & Form Webhook Builders
// =============================================================================

/// Builds a validated `laravel::slack::Message` (automatic markdown escaping via `IntoMarkdown`).
#[must_use]
pub fn build_slack_message(
    form: &FormConfig,
    blueprint: Option<&Blueprint>,
    graph: &ContentGraph,
    rule: &FormSlackRule,
    snapshot: &FormConnectSnapshot,
) -> SlackMessage {
    let summary_text = rule
        .message
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|tpl| interpolate_body_tokens(tpl, form, snapshot))
        .unwrap_or_else(|| format!("New submission on {}", form.title));

    let mut message = SlackMessage::new(summary_text.clone())
        .header(truncate_chars(&format!("New {} submission", form.title), 140));

    if rule.include_fields {
        let rows = ordered_field_rows(blueprint, graph, &snapshot.data);
        let mut section = SlackSection::new(summary_text);
        // Slack limits section fields to 10 items.
        for (_, label, value) in rows.into_iter().take(10) {
            let trimmed_val = if value.trim().is_empty() {
                "—".to_owned()
            } else {
                truncate_chars(&value, 300)
            };
            section = section.field(truncate_chars(&label, 80), trimmed_val);
        }
        message = message.section(section);
    } else {
        message = message.section(SlackSection::new(summary_text));
    }

    let context_line = match snapshot.entry_id.as_deref().filter(|s| !s.is_empty()) {
        Some(entry_id) => format!(
            "Submission {} · Site: {} · Entry: {}",
            snapshot.submission_id, snapshot.site, entry_id
        ),
        None => format!("Submission {} · Site: {}", snapshot.submission_id, snapshot.site),
    };
    message.context([context_line])
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    let count = raw.chars().count();
    if count <= max_chars {
        return raw.to_owned();
    }
    let mut out: String = raw.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn sanitize_error_message(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_CONNECT_ERROR_CHARS)
        .collect()
}

fn build_pinned_connect_client(
    target: &ValidatedWebhookTarget,
    timeout: Duration,
) -> Result<reqwest::Client, FormConnectError> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    }

    let mut builder = reqwest::Client::builder()
        .redirect(Policy::none())
        .timeout(timeout)
        .no_proxy();

    if matches!(target.url.host(), Some(Host::Domain(_))) {
        builder = builder.resolve_to_addrs(&target.host, &target.resolved_addrs);
    }

    builder
        .build()
        .map_err(|err| FormConnectError::TargetRejected(format!("HTTP client init failed: {err}")))
}

fn should_fire_rule(
    send_when: Option<&stoke_core::schema::ConditionExpr>,
    data: &IndexMap<String, FieldValue>,
) -> bool {
    match send_when {
        Some(cond) => cond.evaluate_in(&ConditionContext {
            root: data,
            local: data,
        }),
        None => true,
    }
}

// =============================================================================
// FormConnectService Orchestrator
// =============================================================================

/// Orchestrates conditional Connect delivery creation, queueing, execution, retry, and testing.
pub struct FormConnectService;

impl FormConnectService {
    /// Dispatches all enabled Connect rules matching `send_when` for a persisted submission.
    ///
    /// Uses deterministic `idempotency_key`s (`form:{submission_id}:{channel}:{rule_id}`) so
    /// initial dispatch and spam-rescue dispatch can never fire the same rule twice.
    pub async fn dispatch_for_submission(
        form: &FormConfig,
        submission: &FormSubmission,
        data: &IndexMap<String, FieldValue>,
    ) -> Result<ConnectDispatchReport, FormConnectError> {
        let mut report = ConnectDispatchReport::default();

        // 1. Email rules
        for rule in &form.connect.emails {
            if !rule.enabled || !should_fire_rule(rule.send_when.as_ref(), data) {
                report.skipped_rules += 1;
                continue;
            }
            let idem_key = format!("form:{}:email:{}", submission.submission_id, rule.id);
            let target_summary = rule.to.join(", ");
            if let Some(delivery) = Self::insert_delivery_if_absent(
                Some(submission.id),
                &form.handle,
                "email",
                &rule.id,
                &rule.name,
                &target_summary,
                Some(idem_key),
            )
            .await?
            {
                let job = DeliverFormEmailJob {
                    delivery_id: delivery.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: rule.id.clone(),
                    submission_db_id: Some(submission.id),
                    passthrough: None,
                };
                let _job_id = job
                    .dispatch()
                    .await
                    .map_err(|e| FormConnectError::Database(e.to_string()))?;
                report.emails_queued += 1;
                report.delivery_ids.push(delivery.delivery_id);
            }
        }

        // 2. Slack rules
        for rule in &form.connect.slack {
            if !rule.enabled || !should_fire_rule(rule.send_when.as_ref(), data) {
                report.skipped_rules += 1;
                continue;
            }
            let idem_key = format!("form:{}:slack:{}", submission.submission_id, rule.id);
            let target_summary = slack_target_summary(rule);
            if let Some(delivery) = Self::insert_delivery_if_absent(
                Some(submission.id),
                &form.handle,
                "slack",
                &rule.id,
                &rule.name,
                &target_summary,
                Some(idem_key),
            )
            .await?
            {
                let job = DeliverFormSlackJob {
                    delivery_id: delivery.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: rule.id.clone(),
                    submission_db_id: Some(submission.id),
                    passthrough: None,
                };
                let _job_id = job
                    .dispatch()
                    .await
                    .map_err(|e| FormConnectError::Database(e.to_string()))?;
                report.delivery_ids.push(delivery.delivery_id);
            }
        }

        // 3. Form-scoped Webhook rules
        for rule in &form.connect.webhooks {
            if !rule.enabled || !should_fire_rule(rule.send_when.as_ref(), data) {
                report.skipped_rules += 1;
                continue;
            }
            let idem_key = format!("form:{}:webhook:{}", submission.submission_id, rule.id);
            let target_summary = redact_webhook_url(&rule.url);
            if let Some(delivery) = Self::insert_delivery_if_absent(
                Some(submission.id),
                &form.handle,
                "webhook",
                &rule.id,
                &rule.name,
                &target_summary,
                Some(idem_key),
            )
            .await?
            {
                let job = DeliverFormWebhookJob {
                    delivery_id: delivery.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: rule.id.clone(),
                    submission_db_id: Some(submission.id),
                    passthrough: None,
                };
                let _job_id = job
                    .dispatch()
                    .await
                    .map_err(|e| FormConnectError::Database(e.to_string()))?;
                report.delivery_ids.push(delivery.delivery_id);
            }
        }

        Ok(report)
    }

    /// Dispatches Connect rules for a `store: false` pass-through submission (no DB submission row).
    pub async fn dispatch_passthrough(
        form: &FormConfig,
        snapshot: FormConnectSnapshot,
    ) -> Result<ConnectDispatchReport, FormConnectError> {
        let mut report = ConnectDispatchReport::default();

        for rule in &form.connect.emails {
            if !rule.enabled || !should_fire_rule(rule.send_when.as_ref(), &snapshot.data) {
                report.skipped_rules += 1;
                continue;
            }
            let target_summary = rule.to.join(", ");
            if let Some(delivery) = Self::insert_delivery_if_absent(
                None,
                &form.handle,
                "email",
                &rule.id,
                &rule.name,
                &target_summary,
                None,
            )
            .await?
            {
                let job = DeliverFormEmailJob {
                    delivery_id: delivery.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: rule.id.clone(),
                    submission_db_id: None,
                    passthrough: Some(snapshot.clone()),
                };
                let _job_id = job
                    .dispatch()
                    .await
                    .map_err(|e| FormConnectError::Database(e.to_string()))?;
                report.emails_queued += 1;
                report.delivery_ids.push(delivery.delivery_id);
            }
        }

        for rule in &form.connect.slack {
            if !rule.enabled || !should_fire_rule(rule.send_when.as_ref(), &snapshot.data) {
                report.skipped_rules += 1;
                continue;
            }
            let target_summary = slack_target_summary(rule);
            if let Some(delivery) = Self::insert_delivery_if_absent(
                None,
                &form.handle,
                "slack",
                &rule.id,
                &rule.name,
                &target_summary,
                None,
            )
            .await?
            {
                let job = DeliverFormSlackJob {
                    delivery_id: delivery.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: rule.id.clone(),
                    submission_db_id: None,
                    passthrough: Some(snapshot.clone()),
                };
                let _job_id = job
                    .dispatch()
                    .await
                    .map_err(|e| FormConnectError::Database(e.to_string()))?;
                report.delivery_ids.push(delivery.delivery_id);
            }
        }

        for rule in &form.connect.webhooks {
            if !rule.enabled || !should_fire_rule(rule.send_when.as_ref(), &snapshot.data) {
                report.skipped_rules += 1;
                continue;
            }
            let target_summary = redact_webhook_url(&rule.url);
            if let Some(delivery) = Self::insert_delivery_if_absent(
                None,
                &form.handle,
                "webhook",
                &rule.id,
                &rule.name,
                &target_summary,
                None,
            )
            .await?
            {
                let job = DeliverFormWebhookJob {
                    delivery_id: delivery.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: rule.id.clone(),
                    submission_db_id: None,
                    passthrough: Some(snapshot.clone()),
                };
                let _job_id = job
                    .dispatch()
                    .await
                    .map_err(|e| FormConnectError::Database(e.to_string()))?;
                report.delivery_ids.push(delivery.delivery_id);
            }
        }

        Ok(report)
    }

    /// Retroactively rescues a spam submission (`Not spam`) and dispatches missed Connect rules
    /// idempotently when `dispatch_notifications == true` and `connect_dispatched_at` was unset.
    pub async fn rescue_spam_and_dispatch(
        form: &FormConfig,
        submission_id: &str,
        dispatch_notifications: bool,
    ) -> Result<(FormSubmission, ConnectDispatchReport), FormConnectError> {
        let outcome = FormSubmissionService::rescue_spam(
            &form.handle,
            submission_id,
            dispatch_notifications,
        )
        .await
        .map_err(|err| FormConnectError::Database(err.to_string()))?;

        if !outcome.should_dispatch_connect {
            return Ok((
                outcome.submission,
                ConnectDispatchReport {
                    rescued_from_spam: outcome.was_spam,
                    ..ConnectDispatchReport::default()
                },
            ));
        }

        let data: IndexMap<String, FieldValue> =
            serde_json::from_str(&outcome.submission.data_json).unwrap_or_default();
        let mut report = Self::dispatch_for_submission(form, &outcome.submission, &data).await?;
        report.rescued_from_spam = outcome.was_spam;
        Ok((outcome.submission, report))
    }

    /// Retries a single existing `form_deliveries` record by resetting it to `pending` and
    /// enqueueing a fresh delivery job.
    pub async fn retry_delivery(
        form: &FormConfig,
        delivery_id: &str,
    ) -> Result<FormDelivery, FormConnectError> {
        let existing = FormDelivery::query()
            .filter(
                FormDelivery::form_handle.eq(form.handle.as_str())
                    & FormDelivery::delivery_id.eq(delivery_id),
            )
            .first()
            .await
            .map_err(|e| FormConnectError::Database(e.to_string()))?
            .ok_or_else(|| FormConnectError::NotFound(format!("delivery '{delivery_id}'")))?;

        let Some(sub_db_id) = existing.submission_id else {
            return Err(FormConnectError::NotFound(
                "cannot retry delivery without a stored submission".to_owned(),
            ));
        };

        let mut row = existing.clone();
        let updated = db::transaction(async move |_tx| {
            update!(row {
                status: "pending".to_owned(),
                error_message: None::<String>,
                completed_at: None,
            })
            .await?;
            Ok(row)
        })
        .await
        .map_err(|e| FormConnectError::Database(e.to_string()))?;

        match updated.channel.as_str() {
            "email" => {
                let _ = DeliverFormEmailJob {
                    delivery_id: updated.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: updated.rule_id.clone(),
                    submission_db_id: Some(sub_db_id),
                    passthrough: None,
                }
                .dispatch()
                .await
                .map_err(|e| FormConnectError::Database(e.to_string()))?;
            }
            "slack" => {
                let _ = DeliverFormSlackJob {
                    delivery_id: updated.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: updated.rule_id.clone(),
                    submission_db_id: Some(sub_db_id),
                    passthrough: None,
                }
                .dispatch()
                .await
                .map_err(|e| FormConnectError::Database(e.to_string()))?;
            }
            "webhook" => {
                let _ = DeliverFormWebhookJob {
                    delivery_id: updated.delivery_id.clone(),
                    form_handle: form.handle.clone(),
                    rule_id: updated.rule_id.clone(),
                    submission_db_id: Some(sub_db_id),
                    passthrough: None,
                }
                .dispatch()
                .await
                .map_err(|e| FormConnectError::Database(e.to_string()))?;
            }
            other => {
                return Err(FormConnectError::NotFound(format!(
                    "unknown delivery channel '{other}'"
                )));
            }
        }

        Ok(updated)
    }

    /// Executes an immediate test send for a Connect rule (used by the CP Connect "Test" action).
    pub async fn send_test_rule(
        state: &AppState,
        connect_cfg: &FormConnectConfig,
        form: &FormConfig,
        channel: &str,
        rule_id: &str,
        override_to: Option<&str>,
    ) -> Result<ConnectExecutionOutcome, FormConnectError> {
        let graph = state.content_store.load();
        let blueprint = graph.blueprint_for_form(form).map(|b| &**b);
        let sample_data = build_sample_data(blueprint, &graph);
        let snapshot = FormConnectSnapshot {
            submission_id: format!("sub_test_{}", Ulid::generate()),
            form_handle: form.handle.clone(),
            site: graph
                .config
                .default_site()
                .map_or_else(|| "default".to_owned(), |s| s.handle.clone()),
            entry_id: None,
            origin_uri: Some(format!("/f/{}", form.handle)),
            submitted_at: Utc::now().to_rfc3339(),
            data: sample_data,
            file_ids: Vec::new(),
        };

        match channel {
            "email" => {
                let mut rule = form
                    .connect
                    .emails
                    .iter()
                    .find(|r| r.id == rule_id)
                    .cloned()
                    .ok_or_else(|| FormConnectError::NotFound(format!("email rule '{rule_id}'")))?;
                if let Some(addr) = override_to.map(str::trim).filter(|s| !s.is_empty()) {
                    rule.to = vec![addr.to_owned()];
                }
                rule.attach_files = false;
                Self::execute_email_rule(state, &graph, form, &rule, &snapshot, &[]).await
            }
            "slack" => {
                let rule = form
                    .connect
                    .slack
                    .iter()
                    .find(|r| r.id == rule_id)
                    .ok_or_else(|| FormConnectError::NotFound(format!("slack rule '{rule_id}'")))?;
                Self::execute_slack_rule(connect_cfg, &graph, form, rule, &snapshot).await
            }
            "webhook" => {
                let rule = form
                    .connect
                    .webhooks
                    .iter()
                    .find(|r| r.id == rule_id)
                    .ok_or_else(|| {
                        FormConnectError::NotFound(format!("webhook rule '{rule_id}'"))
                    })?;
                Self::execute_webhook_rule(
                    connect_cfg,
                    form,
                    rule,
                    &snapshot,
                    &[],
                    &format!("del_test_{}", Ulid::generate()),
                )
                .await
            }
            other => Err(FormConnectError::NotFound(format!(
                "unknown connect channel '{other}'"
            ))),
        }
    }

    // =========================================================================
    // Low-level Delivery Execution (Invoked by Queue Jobs & Tests)
    // =========================================================================

    /// Executes a single email Connect rule against `laravel::mail` (works with `mail::fake()`).
    pub async fn execute_email_rule(
        state: &AppState,
        graph: &Arc<ContentGraph>,
        form: &FormConfig,
        rule: &FormEmailRule,
        snapshot: &FormConnectSnapshot,
        files: &[FormSubmissionFile],
    ) -> Result<ConnectExecutionOutcome, FormConnectError> {
        let to_addrs = resolve_recipient_list("to", &rule.to, form, snapshot)?;
        if to_addrs.is_empty() {
            return Err(FormConnectError::NoRecipients {
                rule_id: rule.id.clone(),
            });
        }
        let cc_addrs = resolve_recipient_list("cc", &rule.cc, form, snapshot)?;
        let bcc_addrs = resolve_recipient_list("bcc", &rule.bcc, form, snapshot)?;
        let reply_to_addrs = match rule.reply_to.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(spec) => resolve_recipient_list("reply_to", &[spec.to_owned()], form, snapshot)?,
            None => Vec::new(),
        };

        let subject = interpolate_header_tokens("subject", &rule.subject, form, snapshot)?;
        let (html_body, text_body) =
            render_form_email_bodies(state, graph, form, rule, snapshot)?;

        let mut msg = MailMessage::new()
            .subject(subject)
            .html(html_body)
            .text(text_body)
            .tag("form", form.handle.clone())
            .tag("rule", rule.id.clone());

        if !reply_to_addrs.is_empty() {
            msg = msg.reply_to(reply_to_addrs);
        }

        if rule.attach_files && !files.is_empty() {
            let uploads = FormUploadService::new(state.root_dir.as_ref());
            let max_total = u64::from(rule.max_attachment_mb.clamp(1, 20))
                .saturating_mul(1024 * 1024)
                .min(HARD_MAX_CONNECT_ATTACHMENT_BYTES);
            let mut accumulated: u64 = 0;

            for file in files {
                if file.deleted_at.is_some() {
                    continue;
                }
                let size = u64::try_from(file.size_bytes.max(0)).unwrap_or(0);
                if accumulated.saturating_add(size) > max_total {
                    tracing::warn!(
                        form = %form.handle,
                        rule = %rule.id,
                        file_id = %file.file_id,
                        "skipping form email attachment because cumulative size exceeds max_attachment_mb"
                    );
                    continue;
                }
                let bytes = uploads
                    .read_upload_bytes(file, max_total)
                    .await
                    .map_err(|err| FormConnectError::Delivery {
                        message: format!("failed reading attachment '{}': {err}", file.original_name),
                        http_status: None,
                        permanent: false,
                    })?;
                accumulated = accumulated.saturating_add(bytes.len() as u64);
                let attachment = Attachment::from_bytes(bytes, file.original_name.clone())
                    .content_type(file.mime_type.clone());
                msg = msg.attach(attachment);
            }
        }

        let mut pending = mail::to(to_addrs);
        if !cc_addrs.is_empty() {
            pending = pending.cc(cc_addrs);
        }
        if !bcc_addrs.is_empty() {
            pending = pending.bcc(bcc_addrs);
        }
        if let Some(mailer_name) = rule.mailer.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            pending = pending.mailer(mailer_name);
        }

        let sent = pending.send(msg).await.map_err(|err| {
            let permanent = err.is::<Refused>();
            FormConnectError::Delivery {
                message: err.to_string(),
                http_status: None,
                permanent,
            }
        })?;

        Ok(ConnectExecutionOutcome {
            http_status: None,
            provider_message_id: sent.id().map(str::to_owned),
        })
    }

    /// Executes a single Slack Connect rule (incoming webhook via `.env` or bot token channel).
    pub async fn execute_slack_rule(
        connect_cfg: &FormConnectConfig,
        graph: &ContentGraph,
        form: &FormConfig,
        rule: &FormSlackRule,
        snapshot: &FormConnectSnapshot,
    ) -> Result<ConnectExecutionOutcome, FormConnectError> {
        let blueprint = graph.blueprint_for_form(form).map(|b| &**b);
        let slack_msg = build_slack_message(form, blueprint, graph, rule, snapshot);
        let mut payload = serde_json::to_value(&slack_msg)
            .map_err(|err| FormConnectError::TargetRejected(err.to_string()))?;

        let (target_url, bearer_token) = if let Some(env_name) = rule
            .webhook_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let url = connect_cfg
                .get_env(env_name)
                .ok_or_else(|| FormConnectError::MissingSecretEnv(env_name.to_owned()))?;
            (url, None)
        } else if let Some(channel) = rule
            .channel
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let bot_token = connect_cfg
                .get_env("SLACK_BOT_TOKEN")
                .ok_or_else(|| FormConnectError::MissingSecretEnv("SLACK_BOT_TOKEN".to_owned()))?;
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("channel".to_owned(), JsonValue::String(channel.to_owned()));
            }
            let base = connect_cfg.slack_api_base_url.trim_end_matches('/');
            (format!("{base}/api/chat.postMessage"), Some(bot_token))
        } else {
            return Err(FormConnectError::TargetRejected(format!(
                "slack rule '{}' has neither webhook_env nor channel configured",
                rule.id
            )));
        };

        let validated = validate_webhook_url_and_resolve_with_timeout(
            &target_url,
            connect_cfg.allow_loopback_for_tests,
            Duration::from_secs(10),
        )
        .await
        .map_err(|err| FormConnectError::TargetRejected(err.to_string()))?;

        let client = build_pinned_connect_client(&validated, Duration::from_secs(15))?;
        let mut req = client.post(validated.url.clone()).json(&payload);
        if let Some(token) = bearer_token {
            req = req.bearer_auth(token);
        }

        let resp = req.send().await.map_err(|err| FormConnectError::Delivery {
            message: format!("Slack request failed: {err}"),
            http_status: None,
            permanent: false,
        })?;

        let status = resp.status();
        let body_text = resp.text().await.unwrap_or_default();
        let status_code = status.as_u16();

        if !status.is_success() {
            let permanent = status.is_client_error() && status_code != 429 && status_code != 408;
            return Err(FormConnectError::Delivery {
                message: format!("Slack returned HTTP {status_code}: {}", sanitize_error_message(&body_text)),
                http_status: Some(status_code),
                permanent,
            });
        }

        // Slack Web API returns HTTP 200 with `{"ok": false, "error": "..."}` on API errors.
        if let Ok(parsed) = serde_json::from_str::<JsonValue>(&body_text)
            && parsed.get("ok").and_then(JsonValue::as_bool) == Some(false)
        {
            let err_code = parsed
                .get("error")
                .and_then(JsonValue::as_str)
                .unwrap_or("unknown_error");
            return Err(FormConnectError::Delivery {
                message: format!("Slack API error: {err_code}"),
                http_status: Some(status_code),
                permanent: matches!(
                    err_code,
                    "invalid_auth" | "channel_not_found" | "not_in_channel" | "account_inactive"
                ),
            });
        }

        let provider_id = serde_json::from_str::<JsonValue>(&body_text)
            .ok()
            .and_then(|v| v.get("ts").and_then(JsonValue::as_str).map(str::to_owned));

        Ok(ConnectExecutionOutcome {
            http_status: Some(i32::from(status_code)),
            provider_message_id: provider_id,
        })
    }

    /// Executes a single form-scoped outgoing HMAC webhook rule with full SSRF + DNS pinning.
    pub async fn execute_webhook_rule(
        connect_cfg: &FormConnectConfig,
        form: &FormConfig,
        rule: &FormWebhookRule,
        snapshot: &FormConnectSnapshot,
        files: &[FormSubmissionFile],
        delivery_id: &str,
    ) -> Result<ConnectExecutionOutcome, FormConnectError> {
        let timeout = Duration::from_millis(rule.timeout_ms.clamp(100, 30_000));
        let validated = validate_webhook_url_and_resolve_with_timeout(
            &rule.url,
            connect_cfg.allow_loopback_for_tests,
            timeout.min(Duration::from_secs(10)),
        )
        .await
        .map_err(|err| FormConnectError::TargetRejected(err.to_string()))?;

        let files_meta: Vec<JsonValue> = files
            .iter()
            .map(|f| {
                json!({
                    "file_id": f.file_id,
                    "field": f.field_handle,
                    "original_name": f.original_name,
                    "mime_type": f.mime_type,
                    "size_bytes": f.size_bytes,
                    "storage_mode": f.storage_mode,
                })
            })
            .collect();

        let payload = json!({
            "event": "form.submitted",
            "delivery_id": delivery_id,
            "form": form.handle,
            "submission_id": snapshot.submission_id,
            "site": snapshot.site,
            "entry_id": snapshot.entry_id,
            "origin_uri": snapshot.origin_uri,
            "submitted_at": snapshot.submitted_at,
            "data": snapshot.data,
            "files": files_meta,
        });

        let body_bytes = serde_json::to_vec(&payload)
            .map_err(|err| FormConnectError::TargetRejected(err.to_string()))?;
        let timestamp = Utc::now().timestamp();

        let client = build_pinned_connect_client(&validated, timeout)?;
        let mut req = client
            .post(validated.url.clone())
            .header("Content-Type", "application/json")
            .header(HEADER_WEBHOOK_EVENT, "form.submitted")
            .header(HEADER_WEBHOOK_DELIVERY, delivery_id)
            .header(HEADER_WEBHOOK_TIMESTAMP, timestamp.to_string());

        if let Some(secret_env) = rule
            .secret_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let secret = connect_cfg
                .get_env(secret_env)
                .ok_or_else(|| FormConnectError::MissingSecretEnv(secret_env.to_owned()))?;
            let sig = sign_webhook_payload(&secret, timestamp, &body_bytes);
            req = req.header(HEADER_WEBHOOK_SIGNATURE, sig);
        }

        let resp = req
            .body(body_bytes)
            .send()
            .await
            .map_err(|err| FormConnectError::Delivery {
                message: format!("webhook HTTP request failed: {err}"),
                http_status: None,
                permanent: false,
            })?;

        let status = resp.status();
        let status_code = status.as_u16();
        if !status.is_success() {
            let body_text = resp.text().await.unwrap_or_default();
            let permanent = status.is_client_error() && status_code != 429 && status_code != 408;
            return Err(FormConnectError::Delivery {
                message: format!(
                    "webhook returned HTTP {status_code}: {}",
                    sanitize_error_message(&body_text)
                ),
                http_status: Some(status_code),
                permanent,
            });
        }

        Ok(ConnectExecutionOutcome {
            http_status: Some(i32::from(status_code)),
            provider_message_id: None,
        })
    }

    // =========================================================================
    // Database Helpers (Transactional)
    // =========================================================================

    async fn insert_delivery_if_absent(
        submission_db_id: Option<i64>,
        form_handle: &str,
        channel: &str,
        rule_id: &str,
        rule_name: &str,
        target_summary: &str,
        idempotency_key: Option<String>,
    ) -> Result<Option<FormDelivery>, FormConnectError> {
        let form_handle = form_handle.to_owned();
        let channel = channel.to_owned();
        let rule_id = rule_id.to_owned();
        let rule_name = rule_name.to_owned();
        let target_summary = truncate_chars(target_summary, 240);
        let delivery_id = format!("del_{}", Ulid::generate());
        let now = laravel::now().timestamp();

        db::transaction(async move |_tx| {
            if let Some(ref key) = idempotency_key {
                let exists = FormDelivery::query()
                    .filter(FormDelivery::idempotency_key.eq(key.as_str()))
                    .exists()
                    .await?;
                if exists {
                    return Ok(None);
                }
            }

            let created = create!(FormDelivery {
                delivery_id: delivery_id,
                submission_id: submission_db_id,
                form_handle: form_handle,
                channel: channel,
                rule_id: rule_id,
                rule_name: rule_name,
                target_summary: target_summary,
                status: "pending".to_owned(),
                attempts: 0,
                http_status: None::<i32>,
                provider_message_id: None::<String>,
                error_message: None::<String>,
                idempotency_key: idempotency_key,
                dispatched_at: now,
                completed_at: None,
            })
            .await?;

            Ok(Some(created))
        })
        .await
        .map_err(|err| FormConnectError::Database(err.to_string()))
    }

    /// Loads submission snapshot + linked files for a queued Connect job.
    pub async fn load_job_context(
        submission_db_id: Option<i64>,
        passthrough: Option<FormConnectSnapshot>,
    ) -> Result<(FormConnectSnapshot, Vec<FormSubmissionFile>), FormConnectError> {
        if let Some(sub_id) = submission_db_id {
            let sub = FormSubmission::query()
                .filter(FormSubmission::id.eq(sub_id))
                .first()
                .await
                .map_err(|e| FormConnectError::Database(e.to_string()))?
                .ok_or_else(|| FormConnectError::NotFound(format!("submission id {sub_id}")))?;

            let files = FormSubmissionFile::query()
                .filter(FormSubmissionFile::submission_id.eq(sub.id))
                .get()
                .await
                .map_err(|e| FormConnectError::Database(e.to_string()))?;

            let data: IndexMap<String, FieldValue> =
                serde_json::from_str(&sub.data_json).unwrap_or_default();
            let submitted_at = crate::compat::workflow::jiff_to_chrono(sub.created_at)
                .map(|dt: DateTime<Utc>| dt.to_rfc3339())
                .unwrap_or_default();

            let snapshot = FormConnectSnapshot {
                submission_id: sub.submission_id,
                form_handle: sub.form_handle,
                site: sub.site,
                entry_id: sub.entry_id,
                origin_uri: sub.origin_uri,
                submitted_at,
                data,
                file_ids: files.iter().map(|f| f.file_id.clone()).collect(),
            };
            return Ok((snapshot, files));
        }

        let snapshot = passthrough.ok_or_else(|| {
            FormConnectError::NotFound("missing passthrough submission snapshot".to_owned())
        })?;
        let mut files = Vec::new();
        for fid in &snapshot.file_ids {
            if let Some(file) = FormSubmissionFile::query()
                .filter(FormSubmissionFile::file_id.eq(fid.as_str()))
                .first()
                .await
                .map_err(|e| FormConnectError::Database(e.to_string()))?
            {
                files.push(file);
            }
        }
        Ok((snapshot, files))
    }

    /// Updates a `form_deliveries` row after a delivery attempt succeeds or fails.
    pub async fn record_delivery_outcome(
        delivery_id: &str,
        status: &str,
        attempts: i32,
        http_status: Option<i32>,
        provider_message_id: Option<String>,
        error_message: Option<String>,
        settled: bool,
    ) -> Result<(), FormConnectError> {
        let Some(mut row) = FormDelivery::query()
            .filter(FormDelivery::delivery_id.eq(delivery_id))
            .first()
            .await
            .map_err(|e| FormConnectError::Database(e.to_string()))?
        else {
            return Ok(());
        };

        let status_owned = status.to_owned();
        let sanitized_err = error_message.map(|e| sanitize_error_message(&e));
        let completed_at = settled.then(|| laravel::now().timestamp());

        db::transaction(async move |_tx| {
            update!(row {
                status: status_owned,
                attempts: attempts,
                http_status: http_status,
                provider_message_id: provider_message_id,
                error_message: sanitized_err,
                completed_at: completed_at,
            })
            .await?;
            Ok(())
        })
        .await
        .map_err(|e| FormConnectError::Database(e.to_string()))
    }
}

fn slack_target_summary(rule: &FormSlackRule) -> String {
    if let Some(ch) = rule.channel.as_deref().filter(|s| !s.trim().is_empty()) {
        ch.to_owned()
    } else if let Some(env_name) = rule.webhook_env.as_deref().filter(|s| !s.trim().is_empty()) {
        format!("env:{env_name}")
    } else {
        rule.name.clone()
    }
}

fn build_sample_data(
    blueprint: Option<&Blueprint>,
    graph: &ContentGraph,
) -> IndexMap<String, FieldValue> {
    let mut data = IndexMap::new();
    let Some(bp) = blueprint else {
        return data;
    };
    let Ok(fields) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
        return data;
    };
    for ResolvedField { field, .. } in fields {
        use stoke_core::schema::FieldType;
        let sample = match field.field_type {
            FieldType::Text => {
                let input_type = field
                    .config
                    .get("input_type")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("text");
                match input_type {
                    "email" => FieldValue::String("test-reader@example.com".to_owned()),
                    "tel" => FieldValue::String("+1 555-0100".to_owned()),
                    "url" => FieldValue::String("https://example.com".to_owned()),
                    _ => FieldValue::String(format!("Sample {}", field.handle)),
                }
            }
            FieldType::Textarea => FieldValue::String("Sample test submission message.".to_owned()),
            FieldType::Number => FieldValue::Integer(5),
            FieldType::Toggle => FieldValue::Bool(true),
            FieldType::Select => {
                let first = field
                    .config
                    .get("options")
                    .and_then(|o| {
                        o.as_array()
                            .and_then(|arr| arr.first())
                            .and_then(|v| {
                                v.as_str()
                                    .or_else(|| v.get("value").and_then(JsonValue::as_str))
                            })
                            .or_else(|| o.as_object().and_then(|m| m.keys().next().map(String::as_str)))
                    })
                    .unwrap_or("option_1");
                FieldValue::String(first.to_owned())
            }
            FieldType::Checkboxes => FieldValue::List(vec![FieldValue::String("option_1".to_owned())]),
            FieldType::Date => FieldValue::String("2026-12-30".to_owned()),
            FieldType::Time => FieldValue::String("14:30".to_owned()),
            FieldType::Color => FieldValue::String("#FF5A4D".to_owned()),
            _ => FieldValue::String("sample".to_owned()),
        };
        data.insert(field.handle.clone(), sample);
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_crlf_and_multi_recipient_injection_in_email_headers() {
        let (form, _) = stoke_core::models::FormStarterPreset::Contact.scaffold(
            "contact",
            "Contact",
            true,
        );
        let mut data = IndexMap::new();
        data.insert(
            "name".to_owned(),
            FieldValue::String("Mallory\r\nBcc: spy@evil.com".to_owned()),
        );
        data.insert(
            "email".to_owned(),
            FieldValue::String("user@example.com, victim@evil.com".to_owned()),
        );

        let snap = FormConnectSnapshot {
            submission_id: "sub_01TEST".to_owned(),
            form_handle: "contact".to_owned(),
            site: "default".to_owned(),
            entry_id: None,
            origin_uri: None,
            submitted_at: "2026-12-30T00:00:00Z".to_owned(),
            data,
            file_ids: Vec::new(),
        };

        let subj_err = interpolate_header_tokens("subject", "New contact from {name}", &form, &snap);
        assert!(matches!(subj_err, Err(FormConnectError::HeaderInjection { .. })));

        let to_err = resolve_recipient_list("to", &["{email}".to_owned()], &form, &snap);
        assert!(matches!(to_err, Err(FormConnectError::HeaderInjection { .. })));
    }
}
