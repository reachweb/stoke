//! Control Panel Form Connect Tab & Test Delivery Handlers (`T11.7`, `F6` & `F7`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::Utc;
use laravel::auth::Authenticated;
use laravel::container::Inject;
use laravel::http::{IntoResponse, Request, Response, StatusCode};
use laravel::inertia::props;
use laravel::routing::Params;
use serde::Deserialize;
use serde_json::{Value, json};
use stoke_core::models::{
    ConnectConfig, EmailBodyMode, FormConfig, is_allowed_email_template_path,
    is_valid_slack_webhook_env, is_valid_webhook_secret_env, validate_form_webhook_url_ssrf,
};
use stoke_core::schema::FieldDefinition;
use stoke_core::store::ContentGraph;

use crate::compat::inertia::{FieldError, render_cp, to_invalid_input};
use crate::compat::mail::mail_health_summary;
use crate::http::handlers::cp::entries::{
    forbidden_response, format_relative_time, json_no_store, load_user_roles, not_found_response,
    read_json_payload, record_cp_audit, wants_json_api,
};
use crate::http::handlers::cp::forms::{
    ConnectRuleLastDeliveryDto, FormConnectWireDto, FormFieldVariableDto, MailHealthWireDto,
    build_workspace_header, map_store_error_response, user_can_manage_form,
    user_can_view_form_config,
};
use crate::models::User;
use crate::services::form_connect::{
    FormConnectConfig as RuntimeConnectConfig, FormConnectError, FormConnectService,
    reject_header_control_chars,
};
use crate::services::form_submissions::FormSubmissionService;
use crate::state::AppState;

const CONNECT_TEST_RATE_LIMIT_MAX: usize = 10;
const CONNECT_TEST_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const CONNECT_TEST_RATE_LIMIT_MAX_BUCKETS: usize = 4_096;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveFormConnectPayload {
    connect: ConnectConfig,
    #[serde(default)]
    expected_etag: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TestFormConnectPayload {
    channel: String,
    rule_id: String,
    #[serde(default)]
    override_to: Option<String>,
}

type ConnectTestRateBuckets = HashMap<(i64, String), VecDeque<Instant>>;

fn check_connect_test_rate_limit(user_id: i64, form_handle: &str) -> bool {
    static BUCKETS: OnceLock<Mutex<ConnectTestRateBuckets>> = OnceLock::new();
    let map_lock = BUCKETS.get_or_init(|| Mutex::new(HashMap::new()));
    let Ok(mut map) = map_lock.lock() else {
        return true;
    };

    let now = Instant::now();
    if map.len() >= CONNECT_TEST_RATE_LIMIT_MAX_BUCKETS {
        map.retain(|_, q| {
            while let Some(&front) = q.front() {
                if now.duration_since(front) >= CONNECT_TEST_RATE_LIMIT_WINDOW {
                    q.pop_front();
                } else {
                    break;
                }
            }
            !q.is_empty()
        });
    }

    let queue = map.entry((user_id, form_handle.to_owned())).or_default();
    while let Some(&front) = queue.front() {
        if now.duration_since(front) >= CONNECT_TEST_RATE_LIMIT_WINDOW {
            queue.pop_front();
        } else {
            break;
        }
    }
    if queue.len() >= CONNECT_TEST_RATE_LIMIT_MAX {
        return false;
    }
    queue.push_back(now);
    true
}

fn extract_field_variables(graph: &ContentGraph, form: &FormConfig) -> Vec<FormFieldVariableDto> {
    let Some(bp) = graph.blueprint_for_form(form) else {
        return Vec::new();
    };
    let Ok(resolved) = bp.resolve_fields(&graph.fieldsets, &graph.blocks) else {
        return Vec::new();
    };
    resolved
        .into_iter()
        .map(|rf| {
            let options = extract_field_option_values(&rf.field);
            FormFieldVariableDto {
                handle: rf.field.handle,
                display: rf.field.display,
                field_type: rf.field.field_type.as_str().to_owned(),
                options,
            }
        })
        .collect()
}

fn extract_field_option_values(field: &FieldDefinition) -> Vec<String> {
    let Some(raw) = field.config.get("options") else {
        return Vec::new();
    };
    match raw {
        Value::Array(arr) => arr
            .iter()
            .filter_map(|item| {
                item.as_str().map(str::to_owned).or_else(|| {
                    item.as_object()
                        .and_then(|o| o.get("value").or_else(|| o.get("key")))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
            })
            .collect(),
        Value::Object(map) => map.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

fn build_connect_env_status(
    connect: &ConnectConfig,
    runtime_cfg: &RuntimeConnectConfig,
) -> BTreeMap<String, bool> {
    let mut status = BTreeMap::new();
    for rule in &connect.slack {
        if let Some(env_name) = rule
            .webhook_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && is_valid_slack_webhook_env(env_name)
        {
            status.insert(
                env_name.to_owned(),
                runtime_cfg.get_slack_webhook_env(env_name).is_some(),
            );
        }
        if rule
            .channel
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
        {
            status.insert(
                "SLACK_BOT_TOKEN".to_owned(),
                runtime_cfg.get_slack_bot_token().is_some(),
            );
        }
    }
    for rule in &connect.webhooks {
        if let Some(env_name) = rule
            .secret_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && is_valid_webhook_secret_env(env_name)
        {
            status.insert(
                env_name.to_owned(),
                runtime_cfg.get_webhook_secret_env(env_name).is_some(),
            );
        }
    }
    status
}

fn validate_connect_config(
    connect: &ConnectConfig,
    allow_loopback: bool,
) -> Result<(), Vec<FieldError>> {
    let mut errors = Vec::new();
    let mut email_ids = HashSet::new();
    for (idx, rule) in connect.emails.iter().enumerate() {
        let p = format!("connect.emails.{idx}");
        let id = rule.id.trim();
        if id.is_empty() || id.len() > 64 || !email_ids.insert(id.to_owned()) {
            errors.push(FieldError::new(
                format!("{p}.id"),
                "Email rule ID must be unique and 1..=64 characters.",
            ));
        }
        let name = rule.name.trim();
        if name.is_empty() || name.chars().count() > 120 {
            errors.push(FieldError::new(
                format!("{p}.name"),
                "Email rule name must be 1..=120 characters.",
            ));
        }
        if rule.to.is_empty() {
            errors.push(FieldError::new(
                format!("{p}.to"),
                "Provide at least one recipient address or {field} token.",
            ));
        }
        for addr in rule.to.iter().chain(rule.cc.iter()).chain(rule.bcc.iter()) {
            if let Err(err) = reject_header_control_chars("recipient", addr) {
                errors.push(FieldError::new(format!("{p}.to"), err.to_string()));
            }
        }
        if let Some(rt) = rule.reply_to.as_deref()
            && let Err(err) = reject_header_control_chars("reply_to", rt)
        {
            errors.push(FieldError::new(format!("{p}.reply_to"), err.to_string()));
        }
        if let Err(err) = reject_header_control_chars("subject", &rule.subject) {
            errors.push(FieldError::new(format!("{p}.subject"), err.to_string()));
        }
        if rule.body_mode == EmailBodyMode::Template {
            let tpl = rule.template.as_deref().unwrap_or("").trim();
            if !is_allowed_email_template_path(tpl) {
                errors.push(FieldError::new(
                    format!("{p}.template"),
                    "Email template path must be a safe relative HTML template (e.g. emails/contact.html).",
                ));
            }
        }
    }

    let mut slack_ids = HashSet::new();
    for (idx, rule) in connect.slack.iter().enumerate() {
        let p = format!("connect.slack.{idx}");
        let id = rule.id.trim();
        if id.is_empty() || id.len() > 64 || !slack_ids.insert(id.to_owned()) {
            errors.push(FieldError::new(
                format!("{p}.id"),
                "Slack rule ID must be unique and 1..=64 characters.",
            ));
        }
        let name = rule.name.trim();
        if name.is_empty() || name.chars().count() > 120 {
            errors.push(FieldError::new(
                format!("{p}.name"),
                "Slack rule name must be 1..=120 characters.",
            ));
        }
        let has_env = rule
            .webhook_env
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let has_channel = rule
            .channel
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_env && !has_channel {
            errors.push(FieldError::new(
                format!("{p}.webhook_env"),
                "Specify either a webhook environment variable name or a Slack channel.",
            ));
        }
        if let Some(env_name) = rule
            .webhook_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !is_valid_slack_webhook_env(env_name)
        {
            errors.push(FieldError::new(
                format!("{p}.webhook_env"),
                "Use an allowed Slack webhook environment variable name (SLACK_WEBHOOK_* or STOKE_SLACK_*), never a raw webhook URL.",
            ));
        }
    }

    let mut hook_ids = HashSet::new();
    for (idx, rule) in connect.webhooks.iter().enumerate() {
        let p = format!("connect.webhooks.{idx}");
        let id = rule.id.trim();
        if id.is_empty() || id.len() > 64 || !hook_ids.insert(id.to_owned()) {
            errors.push(FieldError::new(
                format!("{p}.id"),
                "Webhook rule ID must be unique and 1..=64 characters.",
            ));
        }
        let name = rule.name.trim();
        if name.is_empty() || name.chars().count() > 120 {
            errors.push(FieldError::new(
                format!("{p}.name"),
                "Webhook rule name must be 1..=120 characters.",
            ));
        }
        if let Err(reason) = validate_form_webhook_url_ssrf(&rule.url, allow_loopback) {
            errors.push(FieldError::new(format!("{p}.url"), reason));
        }
        if let Some(env_name) = rule
            .secret_env
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && !is_valid_webhook_secret_env(env_name)
        {
            errors.push(FieldError::new(
                format!("{p}.secret_env"),
                "Use an allowed webhook secret env var name (STOKE_FORM_* or WEBHOOK_SECRET_*), never a raw secret.",
            ));
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// `GET /cp/forms/{handle}/connect` — Connect tab (`Forms/Connect`, emails, Slack, webhooks).
pub async fn connect(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    connect_cfg: Inject<RuntimeConnectConfig>,
    request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_view_form_config(&user, &roles, &handle) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.view",
            Some(&handle),
            "Forms",
            "view forms",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let now = Utc::now();
    let workspace = build_workspace_header(&graph, &form, &user, &roles, now).await;
    let field_variables = extract_field_variables(&graph, &form);
    let mail_health = MailHealthWireDto::from(mail_health_summary(&laravel::config()));
    let connect_dto = FormConnectWireDto::from(&form.connect);
    let env_status = build_connect_env_status(&form.connect, &connect_cfg);
    let etag = graph.form_etags.get(&handle).cloned();

    // Only expose per-rule delivery receipts (which include submission-derived metadata/errors)
    // when the caller is also authorized to view submissions for this form.
    let mut last_delivery_by_rule: BTreeMap<String, ConnectRuleLastDeliveryDto> = BTreeMap::new();
    if workspace.can_view_submissions {
        let latest_raw = FormSubmissionService::latest_deliveries_by_rule(&handle)
            .await
            .unwrap_or_default();
        for ((channel, rule_id), dto) in latest_raw {
            let ts = dto.completed_at.unwrap_or(dto.dispatched_at);
            last_delivery_by_rule.insert(
                format!("{channel}:{rule_id}"),
                ConnectRuleLastDeliveryDto {
                    status: dto.status,
                    http_status: dto.http_status,
                    relative_time: format_relative_time(ts, now),
                    error_message: dto.error_message,
                },
            );
        }
    }

    if wants_json_api(&request) {
        return Ok(json_no_store(
            StatusCode::OK,
            json!({
                "workspace": workspace,
                "connect": connect_dto,
                "fieldVariables": field_variables,
                "mailHealth": mail_health,
                "envStatus": env_status,
                "lastDeliveryByRule": last_delivery_by_rule,
                "etag": etag,
            }),
        ));
    }

    Ok(render_cp(
        "Forms/Connect",
        props! {
            workspace,
            connect => connect_dto,
            fieldVariables => field_variables,
            mailHealth => mail_health,
            envStatus => env_status,
            lastDeliveryByRule => last_delivery_by_rule,
            etag,
        },
    )
    .into_response())
}

/// `PUT /cp/forms/{handle}/connect` — Validate & save Connect rules atomically.
pub async fn update_connect(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    connect_cfg: Inject<RuntimeConnectConfig>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_form(&user, &roles, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.manage",
            Some(&handle),
            "Forms",
            "manage forms",
            Some("forms"),
        )
        .await);
    }

    let graph = state.content_store.load();
    let Some(mut form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };
    let before_hash = graph.form_etags.get(&handle).cloned();

    let payload: SaveFormConnectPayload = read_json_payload(&mut request).await?;

    if let Err(errs) = validate_connect_config(&payload.connect, connect_cfg.allow_loopback_for_tests)
    {
        return Err(to_invalid_input(&errs, None).into());
    }

    form.connect = payload.connect;
    let (saved, new_etag) = match state
        .content_store
        .save_form(form, payload.expected_etag.as_deref())
        .await
    {
        Ok(res) => res,
        Err(err) => return map_store_error_response(err),
    };

    record_cp_audit(
        &user,
        "form.connect.update",
        Some(format!("content/forms/{handle}.yaml")),
        Some(format!(
            "Updated Connect rules for form '{}' ({} email, {} Slack, {} webhook)",
            saved.handle,
            saved.connect.emails.len(),
            saved.connect.slack.len(),
            saved.connect.webhooks.len()
        )),
        before_hash,
        Some(new_etag.clone()),
    )
    .await;

    let env_status = build_connect_env_status(&saved.connect, &connect_cfg);
    let connect_dto = FormConnectWireDto::from(&saved.connect);

    Ok(json_no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "etag": new_etag,
            "connect": connect_dto,
            "envStatus": env_status,
        }),
    ))
}

/// `POST /cp/forms/{handle}/connect/test` — Immediately test-send a Connect rule with sample data.
pub async fn test_connect(
    Authenticated(user): Authenticated<User>,
    Params(handle): Params<String>,
    state: Inject<AppState>,
    connect_cfg: Inject<RuntimeConnectConfig>,
    mut request: Request,
) -> laravel::Result<Response> {
    let roles = load_user_roles(&user).await;
    if !user_can_manage_form(&user, &roles, Some(&handle)) {
        return Ok(forbidden_response(
            &user,
            &request,
            &state.config.brand.cp_prefix,
            "forms.manage",
            Some(&handle),
            "Forms",
            "manage forms",
            Some("forms"),
        )
        .await);
    }

    if !check_connect_test_rate_limit(user.id, &handle) {
        return Ok(json_no_store(
            StatusCode::TOO_MANY_REQUESTS,
            json!({
                "ok": false,
                "error": "rate_limited",
                "message": "Too many test deliveries in the last minute. Please wait briefly before trying again.",
            }),
        ));
    }

    let graph = state.content_store.load();
    let Some(form) = graph.form(&handle).map(|f| (**f).clone()) else {
        return Ok(not_found_response(&request, "Form not found."));
    };

    let payload: TestFormConnectPayload = read_json_payload(&mut request).await?;

    match FormConnectService::send_test_rule(
        &state,
        &connect_cfg,
        &form,
        payload.channel.trim(),
        payload.rule_id.trim(),
        payload.override_to.as_deref(),
    )
    .await
    {
        Ok(outcome) => {
            record_cp_audit(
                &user,
                "form.connect.test",
                Some(format!("content/forms/{handle}.yaml")),
                Some(format!(
                    "Sent test {} delivery for rule '{}'",
                    payload.channel, payload.rule_id
                )),
                None,
                None,
            )
            .await;
            Ok(json_no_store(
                StatusCode::OK,
                json!({
                    "ok": true,
                    "httpStatus": outcome.http_status,
                    "providerMessageId": outcome.provider_message_id,
                    "message": "Test delivery succeeded.",
                }),
            ))
        }
        Err(FormConnectError::NotFound(msg)) => Ok(not_found_response(&request, &msg)),
        Err(FormConnectError::TargetRejected(_)) => Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "test_delivery_blocked",
                "message": "Target endpoint was blocked by SSRF or URL security policy.",
            }),
        )),
        Err(
            err @ (FormConnectError::HeaderInjection { .. }
            | FormConnectError::NoRecipients { .. }
            | FormConnectError::MissingSecretEnv(_)
            | FormConnectError::Template(_)),
        ) => Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "ok": false,
                "error": "test_delivery_failed",
                "message": err.to_string(),
            }),
        )),
        Err(FormConnectError::Delivery {
            http_status,
            message,
            permanent,
        }) => {
            tracing::warn!(
                form = %handle,
                channel = %payload.channel,
                rule_id = %payload.rule_id,
                http_status,
                permanent,
                error = %message,
                "test Connect rule delivery failed"
            );
            let safe_msg = match (http_status, permanent) {
                (Some(code), true) => {
                    format!("Test delivery rejected by remote endpoint (HTTP {code}).")
                }
                (Some(code), false) => {
                    format!("Remote endpoint returned temporary error (HTTP {code}).")
                }
                (None, true) => "Test delivery failed permanently.".to_owned(),
                (None, false) => {
                    "Test delivery failed due to a temporary network or mailer error.".to_owned()
                }
            };
            Ok(json_no_store(
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({
                    "ok": false,
                    "error": "test_delivery_failed",
                    "httpStatus": http_status,
                    "message": safe_msg,
                }),
            ))
        }
        Err(FormConnectError::Conflict(msg)) => Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({ "ok": false, "error": "conflict", "message": msg }),
        )),
        Err(FormConnectError::Database(err)) => {
            tracing::error!(error = %err, form = %handle, "test Connect database error");
            Err(io::Error::other("Internal error while executing test delivery.").into())
        }
    }
}
