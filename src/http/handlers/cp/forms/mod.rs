//! Control Panel Forms Index, Visual Form Builder, Connect & Settings Handlers
//! (`T11.6`, `T11.7`, Paraframe `F1`–`F8`).
//!
//! Endpoints (mounted under `/cp` inside `cp_routes_with_upload_limit` with session auth, CSRF,
//! and RBAC guards):
//! - `GET    /cp/forms`                            — Forms Index (`Forms/Index`, F1 & F2)
//! - `POST   /cp/forms`                            — Create form from starter preset (F3)
//! - `POST   /cp/forms/{handle}/duplicate`         — Duplicate form config & Blueprint
//! - `DELETE /cp/forms/{handle}`                   — Delete form, Blueprint, submissions & private files
//! - `GET    /cp/forms/{handle}/builder`           — 3-Panel Visual Form Builder (`Forms/Builder`, F4 & F5)
//! - `PUT    /cp/forms/{handle}/blueprint`         — Save form Blueprint atomically with ETag check
//! - `POST   /cp/forms/{handle}/blueprint/preview` — Compile YAML + Draft 2020-12 JSON Schema in-memory
//! - `GET    /cp/forms/{handle}/connect`           — Connect tab (`Forms/Connect`, F6 & F7)
//! - `PUT    /cp/forms/{handle}/connect`           — Save Connect rules (emails, Slack, webhooks)
//! - `POST   /cp/forms/{handle}/connect/test`      — Send test Email / Slack / Webhook delivery
//! - `GET    /cp/forms/{handle}/settings`          — Settings & Automagic URL tab (`Forms/Settings`, F8)
//! - `PUT    /cp/forms/{handle}/settings`          — Save Automagic, limits, privacy & anti-spam settings

mod builder;
mod connect;
mod index;
mod settings;

use std::io;

use chrono::{DateTime, Utc};
use laravel::http::{Request, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;
use stoke_core::fs::SafePath;
use stoke_core::models::{
    AutomagicConfig, CaptchaConfig, ConnectConfig, FormCapMode, FormConfig, FormLimits,
    FormRuntimeStatus, PrivacyConfig, SpamConfig,
};
use stoke_core::store::{ContentGraph, StoreError};

use crate::compat::inertia::{FieldError, to_invalid_input};
use crate::compat::mail::MailHealthSummary;
use crate::http::handlers::cp::blueprints::EditableSectionDto;
use crate::http::handlers::cp::entries::{json_no_store, roles_allow_any, roles_allow_permission};
use crate::models::{Role, User};
use crate::services::form_submissions::FormSubmissionService;
use crate::state::AppState;

pub use builder::{builder, preview_blueprint, update_blueprint};
pub use connect::{connect, test_connect, update_connect};
pub use index::{destroy, duplicate, index, store};
pub use settings::{settings, update_settings};

// =============================================================================
// RBAC Permission Matrices (`R11.1 §7`)
// =============================================================================

/// Permissions allowing a user to see the Forms section in sidebar / Forms Index.
pub const FORMS_VIEW_PERMISSIONS: &[&str] = &[
    "forms.view",
    "forms.manage",
    "submissions.view",
    "submissions.manage",
    "submissions.export",
    "submissions.delete",
];

/// Permissions allowing a user to view form configuration tabs (Builder, Connect, Settings).
///
/// Submissions-only reviewers (`submissions.*`) are deliberately excluded from reading form
/// configuration, webhook URLs, or anti-spam/env settings.
pub const FORMS_CONFIG_VIEW_PERMISSIONS: &[&str] = &["forms.view", "forms.manage"];

/// Permissions allowing a user to create, edit, duplicate, or delete forms & Connect/Settings.
pub const FORMS_MANAGE_PERMISSIONS: &[&str] = &["forms.manage"];

/// Permissions allowing a user to inspect submissions and download attachments.
pub const SUBMISSIONS_VIEW_PERMISSIONS: &[&str] = &[
    "submissions.view",
    "submissions.manage",
    "submissions.export",
    "submissions.delete",
];

/// Permissions allowing a user to update submission statuses, rescue spam, retry deliveries, or add notes.
pub const SUBMISSIONS_MANAGE_PERMISSIONS: &[&str] = &["submissions.manage"];

/// Permissions allowing a user to export submissions to CSV or JSON.
pub const SUBMISSIONS_EXPORT_PERMISSIONS: &[&str] = &["submissions.export"];

/// Permissions allowing a user to permanently delete submissions or empty spam.
pub const SUBMISSIONS_DELETE_PERMISSIONS: &[&str] = &["submissions.delete"];

pub(crate) fn user_can_view_form(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_any(user, roles, FORMS_VIEW_PERMISSIONS, Some(handle))
}

pub(crate) fn user_can_view_form_config(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_any(user, roles, FORMS_CONFIG_VIEW_PERMISSIONS, Some(handle))
}

pub(crate) fn user_can_manage_form(user: &User, roles: &[Role], handle: Option<&str>) -> bool {
    roles_allow_any(user, roles, FORMS_MANAGE_PERMISSIONS, handle)
}

pub(crate) fn user_can_view_submissions(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_any(user, roles, SUBMISSIONS_VIEW_PERMISSIONS, Some(handle))
}

pub(crate) fn user_can_manage_submissions(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_permission(user, roles, "submissions.manage", Some(handle))
}

pub(crate) fn user_can_export_submissions(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_permission(user, roles, "submissions.export", Some(handle))
}

pub(crate) fn user_can_delete_submissions(user: &User, roles: &[Role], handle: &str) -> bool {
    roles_allow_permission(user, roles, "submissions.delete", Some(handle))
}

/// Returns `true` when `user` has either an unscoped or handle-scoped permission in
/// [`FORMS_VIEW_PERMISSIONS`] (so handle-scoped `forms.view:<handle>` users can access `/cp/forms`).
pub(crate) fn user_has_any_forms_access(user: &User, roles: &[Role]) -> bool {
    if user.is_super_admin || roles_allow_any(user, roles, FORMS_VIEW_PERMISSIONS, None) {
        return true;
    }
    roles.iter().any(|role| {
        role.permissions_iter().any(|perm| {
            let trimmed = perm.trim();
            if trimmed == "*" {
                return true;
            }
            FORMS_VIEW_PERMISSIONS.iter().any(|base| {
                trimmed == *base
                    || trimmed
                        .strip_prefix(base)
                        .is_some_and(|rest| rest.starts_with(':') && rest.len() > 1)
            })
        })
    })
}

// =============================================================================
// Shared Wire DTOs (Forms Index, Workspace Header, Builder, Connect, Settings)
// =============================================================================

/// Row item for `Forms/Index.tsx` (`frame:3nb3dcqy58`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormIndexRowDto {
    pub handle: String,
    pub title: String,
    pub description: Option<String>,
    pub entry_scoped: bool,
    pub automagic_enabled: bool,
    pub public_path: Option<String>,
    pub public_url: Option<String>,
    pub runtime_status: String,
    pub store: bool,
    pub submissions_count: u64,
    pub cap_max: Option<u64>,
    pub unread_count: u64,
    pub spam_count: u64,
    pub last_submission_at: Option<String>,
    pub last_submission_relative: Option<String>,
    pub can_manage: bool,
    pub can_view_submissions: bool,
    pub builder_url: String,
    pub submissions_url: String,
}

/// Shared header/tab metadata passed to `Builder`, `Connect`, `Settings`, and `Submissions`
/// (`FormWorkspaceHeader`, `frame:8thudjd3ku`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormWorkspaceHeaderDto {
    pub handle: String,
    pub title: String,
    pub runtime_status: String,
    pub automagic_enabled: bool,
    pub entry_scoped: bool,
    pub store: bool,
    pub preview_path: Option<String>,
    pub preview_url: Option<String>,
    pub submissions_count: u64,
    pub unread_count: u64,
    pub spam_count: u64,
    pub archived_count: u64,
    pub can_manage: bool,
    pub can_view_submissions: bool,
    pub can_manage_submissions: bool,
    pub can_export_submissions: bool,
    pub can_delete_submissions: bool,
}

/// Field variable chip metadata for Connect rule composers (`+ {email}`, `+ {name}`, etc.).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormFieldVariableDto {
    pub handle: String,
    pub display: String,
    pub field_type: String,
    pub options: Vec<String>,
}

/// Last delivery badge shown on Connect cards (`200 OK · 14m ago`, `Failed`, etc.).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectRuleLastDeliveryDto {
    pub status: String,
    pub http_status: Option<i32>,
    pub relative_time: String,
    pub error_message: Option<String>,
}

/// Always-array Connect wire DTO so Inertia/JSON responses never omit empty `emails`/`slack`/`webhooks`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormConnectWireDto {
    #[serde(default)]
    pub emails: Vec<stoke_core::models::FormEmailRule>,
    #[serde(default)]
    pub slack: Vec<stoke_core::models::FormSlackRule>,
    #[serde(default)]
    pub webhooks: Vec<stoke_core::models::FormWebhookRule>,
}

impl From<&ConnectConfig> for FormConnectWireDto {
    fn from(c: &ConnectConfig) -> Self {
        Self {
            emails: c.emails.clone(),
            slack: c.slack.clone(),
            webhooks: c.webhooks.clone(),
        }
    }
}

/// Mailer health wire DTO matching `MailHealthSummaryDto` in `resources/js/types/forms.ts`.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MailHealthWireDto {
    pub default_mailer: String,
    pub driver: String,
    pub queued: bool,
    pub configured: bool,
    pub display_label: String,
    pub warning: Option<String>,
}

impl From<MailHealthSummary> for MailHealthWireDto {
    fn from(summary: MailHealthSummary) -> Self {
        let driver_label = match summary.driver.to_ascii_lowercase().as_str() {
            "smtp" => "SMTP",
            "resend" => "Resend",
            "ses" => "SES",
            "log" => "Log",
            "failover" => "Failover",
            _ => summary.driver.as_str(),
        };
        let queued = !summary.queue_name.trim().is_empty();
        let display_label = if queued {
            format!("{driver_label} · queued")
        } else {
            driver_label.to_owned()
        };
        let warning = if !summary.configured {
            Some(format!(
                "Mailer '{}' is not fully configured in .env; test sends will log or fail until credentials are set.",
                summary.default_mailer
            ))
        } else {
            None
        };
        Self {
            default_mailer: summary.default_mailer,
            driver: summary.driver,
            queued,
            configured: summary.configured,
            display_label,
            warning,
        }
    }
}

/// Always-array Spam settings wire DTO so Inertia/JSON responses never omit empty blocklists.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormSpamWireDto {
    pub honeypot_enabled: bool,
    pub honeypot_field: String,
    pub honeypot_silent_success: bool,
    pub min_fill_seconds: u32,
    pub rate_limit_max: u32,
    pub rate_limit_window_minutes: u32,
    #[serde(default)]
    pub blocked_keywords: Vec<String>,
    #[serde(default)]
    pub blocked_emails: Vec<String>,
    #[serde(default)]
    pub blocked_ips: Vec<String>,
    pub captcha: CaptchaConfig,
}

impl From<&SpamConfig> for FormSpamWireDto {
    fn from(s: &SpamConfig) -> Self {
        Self {
            honeypot_enabled: s.honeypot_enabled,
            honeypot_field: s.honeypot_field.clone(),
            honeypot_silent_success: s.honeypot_silent_success,
            min_fill_seconds: s.min_fill_seconds,
            rate_limit_max: s.rate_limit_max,
            rate_limit_window_minutes: s.rate_limit_window_minutes,
            blocked_keywords: s.blocked_keywords.clone(),
            blocked_emails: s.blocked_emails.clone(),
            blocked_ips: s.blocked_ips.clone(),
            captcha: s.captcha.clone(),
        }
    }
}

impl From<FormSpamWireDto> for SpamConfig {
    fn from(s: FormSpamWireDto) -> Self {
        Self {
            honeypot_enabled: s.honeypot_enabled,
            honeypot_field: s.honeypot_field,
            honeypot_silent_success: s.honeypot_silent_success,
            min_fill_seconds: s.min_fill_seconds,
            rate_limit_max: s.rate_limit_max,
            rate_limit_window_minutes: s.rate_limit_window_minutes,
            blocked_keywords: s.blocked_keywords,
            blocked_emails: s.blocked_emails,
            blocked_ips: s.blocked_ips,
            captcha: s.captcha,
        }
    }
}

/// Editable Settings DTO for `Forms/Settings.tsx` (`frame:wn20q2mqnv`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FormSettingsDto {
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub store: bool,
    pub entry_scoped: bool,
    pub require_login: bool,
    pub automagic: AutomagicConfig,
    pub limits: FormLimits,
    pub privacy: PrivacyConfig,
    pub spam: FormSpamWireDto,
}

impl From<&FormConfig> for FormSettingsDto {
    fn from(form: &FormConfig) -> Self {
        Self {
            title: form.title.clone(),
            description: form.description.clone(),
            store: form.store,
            entry_scoped: form.entry_scoped,
            require_login: form.require_login,
            automagic: form.automagic.clone(),
            limits: form.limits.clone(),
            privacy: form.privacy.clone(),
            spam: FormSpamWireDto::from(&form.spam),
        }
    }
}

/// Editable Form Blueprint payload passed to `Forms/Builder.tsx`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditableFormBlueprintDto {
    pub handle: String,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    pub sections: Vec<EditableSectionDto>,
    #[serde(default)]
    pub etag: Option<String>,
}

// =============================================================================
// Shared Helpers
// =============================================================================

pub(crate) fn runtime_status_slug(status: FormRuntimeStatus) -> &'static str {
    match status {
        FormRuntimeStatus::Open => "open",
        FormRuntimeStatus::Scheduled => "scheduled",
        FormRuntimeStatus::Closed => "closed",
        FormRuntimeStatus::LimitReached => "limit_reached",
    }
}

pub(crate) fn public_base_url(graph: &ContentGraph) -> String {
    graph
        .config
        .default_site()
        .map(|s| s.url.trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| {
            laravel::config()
                .app
                .url
                .trim_end_matches('/')
                .to_owned()
        })
}

pub(crate) async fn compute_active_count_for_status(
    form: &FormConfig,
    now: DateTime<Utc>,
    fallback_total: u64,
) -> u64 {
    // Per-entry caps apply per individual entry and never close the form globally.
    if matches!(
        form.limits.cap_mode,
        FormCapMode::Unlimited | FormCapMode::PerEntry
    ) {
        return 0;
    }
    FormSubmissionService::count_active_in_window(form, None, now)
        .await
        .unwrap_or(fallback_total)
}

pub(crate) async fn build_workspace_header(
    graph: &ContentGraph,
    form: &FormConfig,
    user: &User,
    roles: &[Role],
    now: DateTime<Utc>,
) -> FormWorkspaceHeaderDto {
    let can_view_subs = user_can_view_submissions(user, roles, &form.handle);
    let counts = if can_view_subs {
        FormSubmissionService::counts_for_form(&form.handle)
            .await
            .unwrap_or_default()
    } else {
        Default::default()
    };

    let active_in_window = compute_active_count_for_status(form, now, counts.total).await;
    let status = form.runtime_status(now, active_in_window);

    let base_url = public_base_url(graph);
    let preview_path = if form.automagic.enabled && !form.entry_scoped {
        Some(format!("/f/{}", form.handle))
    } else {
        None
    };
    let preview_url = preview_path.as_ref().map(|p| format!("{base_url}{p}"));

    FormWorkspaceHeaderDto {
        handle: form.handle.clone(),
        title: form.title.clone(),
        runtime_status: runtime_status_slug(status).to_owned(),
        automagic_enabled: form.automagic.enabled,
        entry_scoped: form.entry_scoped,
        store: form.store,
        preview_path,
        preview_url,
        submissions_count: counts.total,
        unread_count: counts.unread,
        spam_count: counts.spam,
        archived_count: counts.archived,
        can_manage: user_can_manage_form(user, roles, Some(&form.handle)),
        can_view_submissions: can_view_subs,
        can_manage_submissions: user_can_manage_submissions(user, roles, &form.handle),
        can_export_submissions: user_can_export_submissions(user, roles, &form.handle),
        can_delete_submissions: user_can_delete_submissions(user, roles, &form.handle),
    }
}

/// Computes the BLAKE3 ETag of a form blueprint file (`blueprints/forms/{handle}.yaml`).
pub(crate) fn read_form_blueprint_etag(state: &AppState, blueprint_key: &str) -> Option<String> {
    let rel_path = format!("blueprints/{blueprint_key}.yaml");
    let safe = SafePath::resolve(state.root(), &rel_path).ok()?;
    let bytes = std::fs::read(safe.as_path()).ok()?;
    Some(blake3::hash(&bytes).to_hex().to_string())
}

/// Parses an optional JSON request body; empty/whitespace bodies return `T::default()`, while
/// malformed non-empty JSON returns `422 Unprocessable Entity`.
pub(crate) async fn read_optional_json_payload<T: Default + for<'de> Deserialize<'de>>(
    request: &mut Request,
) -> laravel::Result<T> {
    request.load_input().await?;
    let bytes = request.content().map(|b| b.as_ref()).unwrap_or(&[]);
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice::<T>(bytes).map_err(|err| {
        to_invalid_input(
            &[FieldError::new(
                "payload",
                format!("Invalid JSON payload: {err}"),
            )],
            None,
        )
        .into()
    })
}

/// Maps [`StoreError`] into safe HTTP responses, sanitizing internal I/O errors as `500`
/// rather than exposing filesystem paths or raw OS errors in `422` responses.
pub(crate) fn map_store_error_response(err: StoreError) -> laravel::Result<Response> {
    match err {
        StoreError::EtagMismatch {
            expected, actual, ..
        } => Ok(json_no_store(
            StatusCode::CONFLICT,
            json!({
                "error": "conflict",
                "message": "This form was modified in another session. Reload to get the latest version.",
                "expectedEtag": expected,
                "actualEtag": actual,
            }),
        )),
        StoreError::AlreadyExists { id, .. } => Err(to_invalid_input(
            &[FieldError::new(
                "handle",
                format!("A form with handle '{id}' already exists."),
            )],
            None,
        )
        .into()),
        StoreError::Io { .. } | StoreError::AtomicWrite { .. } => {
            tracing::error!(error = %err, "form store persistence I/O failure");
            Err(io::Error::other("Failed to persist form configuration.").into())
        }
        other => Ok(json_no_store(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({
                "error": "validation_failed",
                "message": other.to_string(),
            }),
        )),
    }
}
